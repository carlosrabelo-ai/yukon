use openh264::encoder::{
    BitRate, Encoder, EncoderConfig, FrameRate, FrameType, RateControlMode, UsageType,
};
use openh264::formats::{RgbaSliceU8, YUVBuffer};
use openh264::OpenH264API;

use super::{CapturedFrame, EncodedPacket, HostError, VideoEncoder};

/// Static OpenH264 software encoder configured for Baseline, no B-frames, zerolatency streaming.
pub struct OpenH264Encoder {
    encoder: Encoder,
    fps: u32,
    bitrate: u32,
    width: usize,
    height: usize,
}

impl OpenH264Encoder {
    /// Creates a new OpenH264 encoder configured with target `fps` and `bitrate` (bps).
    pub fn new(fps: u32, bitrate: u32) -> Result<Self, HostError> {
        let encoder = build_encoder(fps, bitrate)?;
        Ok(Self {
            encoder,
            fps,
            bitrate,
            width: 0,
            height: 0,
        })
    }
}

fn build_encoder(fps: u32, bitrate: u32) -> Result<Encoder, HostError> {
    let config = EncoderConfig::new()
        .usage_type(UsageType::ScreenContentRealTime)
        .rate_control_mode(RateControlMode::Bitrate)
        .bitrate(BitRate::from_bps(bitrate))
        .max_frame_rate(FrameRate::from_hz(fps as f32))
        .skip_frames(false);

    Encoder::with_api_config(OpenH264API::from_source(), config)
        .map_err(|e| HostError::Encode(format!("failed to initialize OpenH264 encoder: {e}")))
}

impl VideoEncoder for OpenH264Encoder {
    fn encode(
        &mut self,
        frame: &CapturedFrame,
        force_keyframe: bool,
    ) -> Result<EncodedPacket, HostError> {
        // YUV420p requires even width and height.
        let width = (frame.width as usize) & !1;
        let height = (frame.height as usize) & !1;
        if width == 0 || height == 0 {
            return Err(HostError::Encode("frame dimensions must be >= 2x2".into()));
        }

        let expected = (frame.width as usize)
            .checked_mul(frame.height as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| HostError::Encode("frame byte size overflow".into()))?;
        if frame.rgba.len() < expected {
            return Err(HostError::Encode(format!(
                "RGBA buffer too small: got {}, expected at least {expected}",
                frame.rgba.len()
            )));
        }

        let mut must_keyframe = force_keyframe;
        if self.width != width || self.height != height {
            self.encoder = build_encoder(self.fps, self.bitrate)?;
            self.width = width;
            self.height = height;
            must_keyframe = true;
        }

        if must_keyframe {
            self.encoder.force_intra_frame();
        }

        // Crop tightly if source dimensions were odd; otherwise borrow directly.
        let yuv = if width == frame.width as usize && height == frame.height as usize {
            let src = RgbaSliceU8::new(&frame.rgba[..expected], (width, height));
            YUVBuffer::from_rgb_source(src)
        } else {
            let src_stride = (frame.width as usize) * 4;
            let dst_stride = width * 4;
            let mut cropped = Vec::with_capacity(dst_stride * height);
            for row in 0..height {
                let start = row * src_stride;
                cropped.extend_from_slice(&frame.rgba[start..start + dst_stride]);
            }
            let src = RgbaSliceU8::new(&cropped, (width, height));
            YUVBuffer::from_rgb_source(src)
        };

        let bitstream = self
            .encoder
            .encode(&yuv)
            .map_err(|e| HostError::Encode(format!("OpenH264 encode failed: {e}")))?;

        let frame_type = bitstream.frame_type();
        let data = bitstream.to_vec();
        if data.is_empty() {
            return Err(HostError::Encode(
                "OpenH264 produced empty bitstream".into(),
            ));
        }

        match frame_type {
            FrameType::IDR | FrameType::I => Ok(EncodedPacket::Keyframe(data)),
            _ => Ok(EncodedPacket::Delta(data)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::OpenH264Encoder;
    use crate::platform::{CapturedFrame, EncodedPacket, VideoEncoder};

    fn synthetic_rgba(width: u32, height: u32, seed: u8) -> CapturedFrame {
        let mut rgba = vec![0u8; (width * height * 4) as usize];
        for y in 0..height {
            for x in 0..width {
                let idx = ((y * width + x) * 4) as usize;
                rgba[idx] = ((x as u8).wrapping_add(seed)).wrapping_mul(3);
                rgba[idx + 1] = ((y as u8).wrapping_add(seed)).wrapping_mul(5);
                rgba[idx + 2] = seed.wrapping_mul(7);
                rgba[idx + 3] = 255;
            }
        }
        CapturedFrame {
            width,
            height,
            rgba,
        }
    }

    fn contains_annex_b_start_code(bytes: &[u8]) -> bool {
        bytes.windows(4).any(|w| w == [0, 0, 0, 1]) || bytes.windows(3).any(|w| w == [0, 0, 1])
    }

    #[test]
    fn test_openh264_encodes_keyframe_and_delta() {
        let mut enc = OpenH264Encoder::new(30, 1_500_000).unwrap();

        let f1 = synthetic_rgba(320, 240, 1);
        let p1 = enc.encode(&f1, true).unwrap();
        let EncodedPacket::Keyframe(idr) = p1 else {
            panic!("first frame with force_keyframe=true must be a Keyframe");
        };
        assert!(contains_annex_b_start_code(&idr));

        let f2 = synthetic_rgba(320, 240, 2);
        let p2 = enc.encode(&f2, false).unwrap();
        match p2 {
            EncodedPacket::Delta(bytes) | EncodedPacket::Keyframe(bytes) => {
                assert!(contains_annex_b_start_code(&bytes));
            }
        }

        let f3 = synthetic_rgba(320, 240, 3);
        let p3 = enc.encode(&f3, true).unwrap();
        assert!(
            matches!(p3, EncodedPacket::Keyframe(ref bytes) if contains_annex_b_start_code(bytes))
        );
    }
}
