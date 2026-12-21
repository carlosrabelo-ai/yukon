use std::fmt;

use openh264::decoder::{Decoder, DecoderConfig};
use openh264::formats::YUVSource;
use openh264::OpenH264API;

/// Errors produced by H.264 video decoding.
#[derive(Debug)]
pub enum VideoError {
    Init(String),
    Decode(String),
    EmptyBitstream,
}

impl fmt::Display for VideoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Init(msg) => write!(f, "video decoder initialization failed: {msg}"),
            Self::Decode(msg) => write!(f, "video decode failed: {msg}"),
            Self::EmptyBitstream => write!(f, "cannot decode empty H.264 packet"),
        }
    }
}

impl std::error::Error for VideoError {}

/// Decoded RGBA8 video frame produced by [`VideoDecoder`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Static OpenH264 H.264 Annex-B decoder that outputs RGBA8 frames.
pub struct VideoDecoder {
    decoder: Decoder,
}

impl VideoDecoder {
    /// Creates a new OpenH264 software decoder.
    pub fn new() -> Result<Self, VideoError> {
        let decoder = Decoder::with_api_config(OpenH264API::from_source(), DecoderConfig::new())
            .map_err(|e| VideoError::Init(e.to_string()))?;
        Ok(Self { decoder })
    }

    /// Decodes a single H.264 packet (keyframe or delta) into an RGBA8 frame.
    ///
    /// Returns `Ok(None)` if the packet only carried parameter sets (e.g. SPS/PPS) without picture data.
    pub fn decode(&mut self, h264_packet: &[u8]) -> Result<Option<DecodedFrame>, VideoError> {
        if h264_packet.is_empty() {
            return Err(VideoError::EmptyBitstream);
        }

        let Some(yuv) = self
            .decoder
            .decode(h264_packet)
            .map_err(|e| VideoError::Decode(e.to_string()))?
        else {
            return Ok(None);
        };

        let (width, height) = yuv.dimensions();
        let byte_len = width
            .checked_mul(height)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| VideoError::Decode("decoded frame dimensions overflow".into()))?;

        let mut rgba = vec![0u8; byte_len];
        yuv420p_to_rgba(
            yuv.y(),
            yuv.u(),
            yuv.v(),
            yuv.strides(),
            width,
            height,
            &mut rgba,
        );

        let width = u32::try_from(width)
            .map_err(|_| VideoError::Decode("decoded frame width exceeds u32".into()))?;
        let height = u32::try_from(height)
            .map_err(|_| VideoError::Decode("decoded frame height exceeds u32".into()))?;

        Ok(Some(DecodedFrame {
            width,
            height,
            rgba,
        }))
    }
}

/// Converts YUV420p planar buffers (BT.601 full-swing clamped) into packed RGBA8 bytes (`A = 255`).
pub fn yuv420p_to_rgba(
    y_plane: &[u8],
    u_plane: &[u8],
    v_plane: &[u8],
    strides: (usize, usize, usize),
    width: usize,
    height: usize,
    out_rgba: &mut [u8],
) {
    let (y_stride, u_stride, v_stride) = strides;

    for row in 0..height {
        let y_row = row * y_stride;
        let uv_row = row / 2;
        let u_row = uv_row * u_stride;
        let v_row = uv_row * v_stride;
        let dst_row = row * width * 4;

        for col in 0..width {
            let y = i32::from(y_plane[y_row + col]);
            let u = i32::from(u_plane[u_row + (col / 2)]) - 128;
            let v = i32::from(v_plane[v_row + (col / 2)]) - 128;

            let c = (y - 16).max(0);
            let r = ((298 * c + 409 * v + 128) >> 8).clamp(0, 255) as u8;
            let g = ((298 * c - 100 * u - 208 * v + 128) >> 8).clamp(0, 255) as u8;
            let b = ((298 * c + 516 * u + 128) >> 8).clamp(0, 255) as u8;

            let idx = dst_row + col * 4;
            out_rgba[idx] = r;
            out_rgba[idx + 1] = g;
            out_rgba[idx + 2] = b;
            out_rgba[idx + 3] = 255;
        }
    }
}

#[cfg(test)]
mod tests {
    use openh264::encoder::{
        BitRate, Encoder, EncoderConfig, FrameRate, RateControlMode, UsageType,
    };
    use openh264::formats::{RgbaSliceU8, YUVBuffer};
    use openh264::OpenH264API;

    use super::{VideoDecoder, VideoError};

    fn make_color_bars_rgba(width: usize, height: usize) -> Vec<u8> {
        let mut rgba = vec![0u8; width * height * 4];
        let third = width / 3;
        for y in 0..height {
            for x in 0..width {
                let (r, g, b) = if x < third {
                    (230, 20, 20)
                } else if x < 2 * third {
                    (20, 220, 20)
                } else {
                    (20, 20, 230)
                };
                let idx = (y * width + x) * 4;
                rgba[idx] = r;
                rgba[idx + 1] = g;
                rgba[idx + 2] = b;
                rgba[idx + 3] = 255;
            }
        }
        rgba
    }

    #[test]
    fn test_openh264_decode_yuv420p_to_rgba() {
        let width = 300usize;
        let height = 200usize;
        let source_rgba = make_color_bars_rgba(width, height);

        let config = EncoderConfig::new()
            .usage_type(UsageType::ScreenContentRealTime)
            .rate_control_mode(RateControlMode::Bitrate)
            .bitrate(BitRate::from_bps(2_000_000))
            .max_frame_rate(FrameRate::from_hz(30.0))
            .skip_frames(false);
        let mut encoder = Encoder::with_api_config(OpenH264API::from_source(), config).unwrap();
        encoder.force_intra_frame();

        let yuv = YUVBuffer::from_rgb_source(RgbaSliceU8::new(&source_rgba, (width, height)));
        let keyframe_bytes = encoder.encode(&yuv).unwrap().to_vec();
        assert!(!keyframe_bytes.is_empty());

        let mut decoder = VideoDecoder::new().unwrap();
        assert!(matches!(
            decoder.decode(&[]),
            Err(VideoError::EmptyBitstream)
        ));

        let decoded = decoder
            .decode(&keyframe_bytes)
            .unwrap()
            .expect("keyframe should decode to a full RGBA frame");

        assert_eq!(decoded.width, width as u32);
        assert_eq!(decoded.height, height as u32);
        assert_eq!(decoded.rgba.len(), width * height * 4);
        assert!(decoded
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .all(|px| px[3] == 255));

        let sample_px = |x: usize, y: usize| -> (u8, u8, u8) {
            let idx = (y * width + x) * 4;
            (
                decoded.rgba[idx],
                decoded.rgba[idx + 1],
                decoded.rgba[idx + 2],
            )
        };

        // Left bar: red dominant
        let (r, g, b) = sample_px(50, 100);
        assert!(
            r > 180 && g < 80 && b < 80,
            "expected red bar, got ({r},{g},{b})"
        );

        // Middle bar: green dominant
        let (r, g, b) = sample_px(150, 100);
        assert!(
            g > 180 && r < 80 && b < 80,
            "expected green bar, got ({r},{g},{b})"
        );

        // Right bar: blue dominant
        let (r, g, b) = sample_px(250, 100);
        assert!(
            b > 180 && r < 80 && g < 80,
            "expected blue bar, got ({r},{g},{b})"
        );

        // Subsequent delta frame also decodes cleanly.
        let delta_bytes = encoder.encode(&yuv).unwrap().to_vec();
        let delta_frame = decoder
            .decode(&delta_bytes)
            .unwrap()
            .expect("delta frame should decode cleanly");
        assert_eq!(delta_frame.width, width as u32);
        assert_eq!(delta_frame.height, height as u32);
    }
}
