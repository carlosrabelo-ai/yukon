use std::mem::size_of;
use std::ptr;

use windows::core::Interface;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    IDXGIAdapter, IDXGIDevice, IDXGIOutput1, IDXGIOutputDuplication, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_DESC, DXGI_OUTDUPL_FRAME_INFO,
};
use windows::Win32::Media::MediaFoundation::{
    MFMediaType_Video, MFStartup, MFTEnumEx, MFVideoFormat_H264, MFSTARTUP_NOSOCKET,
    MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
    MFT_REGISTER_TYPE_INFO, MF_VERSION,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT, KEYEVENTF_KEYUP,
    KEYEVENTF_SCANCODE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE,
    MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL,
    MOUSEINPUT,
};

use super::openh264_enc::OpenH264Encoder;
use super::{CapturedFrame, HostError, InputInjector, ScreenCapturer, VideoEncoder};

/// Windows desktop capturer backed by DXGI `IDXGIOutputDuplication`.
pub struct DxgiCapturer {
    _device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    staging: ID3D11Texture2D,
    width: u32,
    height: u32,
    rgba_buf: Vec<u8>,
}

// SAFETY: `DxgiCapturer` is exclusively owned by a single capture worker thread.
unsafe impl Send for DxgiCapturer {}

impl DxgiCapturer {
    /// Initializes DXGI Desktop Duplication on the primary display output.
    pub fn new() -> Result<Self, HostError> {
        let (device, context) = create_d3d11_device()?;
        let dxgi_device: IDXGIDevice = device
            .cast()
            .map_err(|e| HostError::Capture(format!("IDXGIDevice cast failed: {e}")))?;

        // SAFETY: Standard DXGI COM calls on valid device/adapter/output interfaces.
        let (duplication, width, height) = unsafe {
            let adapter: IDXGIAdapter = dxgi_device
                .GetAdapter()
                .map_err(|e| HostError::Capture(format!("GetAdapter failed: {e}")))?;
            let output = adapter
                .EnumOutputs(0)
                .map_err(|e| HostError::Capture(format!("EnumOutputs(0) failed: {e}")))?;
            let output1: IDXGIOutput1 = output
                .cast()
                .map_err(|e| HostError::Capture(format!("IDXGIOutput1 cast failed: {e}")))?;
            let duplication = output1
                .DuplicateOutput(&device)
                .map_err(|e| HostError::Capture(format!("DuplicateOutput failed: {e}")))?;

            let mut desc = DXGI_OUTDUPL_DESC::default();
            duplication.GetDesc(&mut desc);
            (duplication, desc.ModeDesc.Width, desc.ModeDesc.Height)
        };

        let staging_desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };

        let mut staging: Option<ID3D11Texture2D> = None;
        // SAFETY: `staging_desc` is fully initialized for CPU-readable BGRA staging.
        unsafe {
            device
                .CreateTexture2D(&staging_desc, None, Some(&mut staging))
                .map_err(|e| HostError::Capture(format!("CreateTexture2D staging failed: {e}")))?;
        }
        let staging = staging
            .ok_or_else(|| HostError::Capture("CreateTexture2D returned null staging".into()))?;

        Ok(Self {
            _device: device,
            context,
            duplication,
            staging,
            width,
            height,
            rgba_buf: Vec::with_capacity((width * height * 4) as usize),
        })
    }
}

fn create_d3d11_device() -> Result<(ID3D11Device, ID3D11DeviceContext), HostError> {
    for driver in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
        let mut device = None;
        let mut context = None;
        // SAFETY: Standard D3D11 device creation with valid output pointers.
        let res = unsafe {
            D3D11CreateDevice(
                None,
                driver,
                None,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        };
        if res.is_ok() {
            if let (Some(d), Some(c)) = (device, context) {
                return Ok((d, c));
            }
        }
    }
    Err(HostError::Capture(
        "failed to create D3D11 hardware or WARP device".into(),
    ))
}

impl ScreenCapturer for DxgiCapturer {
    fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    fn capture_frame(&mut self) -> Result<Option<CapturedFrame>, HostError> {
        let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut desktop_resource = None;

        // SAFETY: Acquiring next desktop duplication frame with 16ms timeout.
        let acquire_res = unsafe {
            self.duplication
                .AcquireNextFrame(16, &mut frame_info, &mut desktop_resource)
        };

        if let Err(err) = acquire_res {
            if err.code() == DXGI_ERROR_WAIT_TIMEOUT {
                return Ok(None);
            }
            return Err(HostError::Capture(format!(
                "AcquireNextFrame failed: {err}"
            )));
        }

        let copy_result = (|| -> Result<CapturedFrame, HostError> {
            let resource = desktop_resource
                .ok_or_else(|| HostError::Capture("AcquireNextFrame returned null".into()))?;
            let texture: ID3D11Texture2D = resource
                .cast()
                .map_err(|e| HostError::Capture(format!("ID3D11Texture2D cast failed: {e}")))?;

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            // SAFETY: Copy GPU surface to CPU-readable staging texture and map it.
            unsafe {
                self.context.CopyResource(&self.staging, &texture);
                self.context
                    .Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                    .map_err(|e| HostError::Capture(format!("Map staging failed: {e}")))?;
            }

            self.rgba_buf.clear();
            self.rgba_buf
                .reserve((self.width * self.height * 4) as usize);

            let row_pitch = mapped.RowPitch as usize;
            let row_bytes = (self.width as usize) * 4;
            let base = mapped.pData.cast::<u8>();

            for y in 0..(self.height as usize) {
                // SAFETY: `base` points to valid mapped texture memory of `height * row_pitch` bytes.
                let row = unsafe { std::slice::from_raw_parts(base.add(y * row_pitch), row_bytes) };
                for px in row.as_chunks::<4>().0 {
                    self.rgba_buf.push(px[2]); // R
                    self.rgba_buf.push(px[1]); // G
                    self.rgba_buf.push(px[0]); // B
                    self.rgba_buf.push(255); // A
                }
            }

            // SAFETY: Unmapping the staging texture before releasing the DXGI frame.
            unsafe {
                self.context.Unmap(&self.staging, 0);
            }

            Ok(CapturedFrame {
                width: self.width,
                height: self.height,
                rgba: self.rgba_buf.clone(),
            })
        })();

        // SAFETY: Every successful `AcquireNextFrame` must be paired with `ReleaseFrame`.
        unsafe {
            let _ = self.duplication.ReleaseFrame();
        }

        copy_result.map(Some)
    }
}

/// Probes whether a Windows Media Foundation hardware H.264 encoder MFT is registered.
#[must_use]
pub fn media_foundation_h264_available() -> bool {
    // SAFETY: Standard Media Foundation startup and hardware encoder enumeration.
    unsafe {
        if MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).is_err() {
            return false;
        }
        let output_type = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_H264,
        };
        let mut activates = ptr::null_mut();
        let mut count = 0u32;
        let ok = MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            None,
            Some(&output_type),
            &mut activates,
            &mut count,
        )
        .is_ok();
        if !activates.is_null() {
            CoTaskMemFree(Some(activates.cast()));
        }
        ok && count > 0
    }
}

/// Creates the Windows H.264 encoder (probes Media Foundation H.264 and uses static OpenH264
/// Baseline zerolatency software fallback for deterministic Annex-B streaming).
pub fn create_video_encoder(fps: u32, bitrate: u32) -> Result<Box<dyn VideoEncoder>, HostError> {
    let _mf_hw = media_foundation_h264_available();
    Ok(Box::new(OpenH264Encoder::new(fps, bitrate)?))
}

/// Windows input injector backed by Win32 `SendInput` (`MOUSEEVENTF_ABSOLUTE` + scan codes).
pub struct Win32InputInjector;

impl Win32InputInjector {
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    fn send_inputs(inputs: &[INPUT]) -> Result<(), HostError> {
        // SAFETY: `inputs` is a valid slice of `INPUT` structs with exact `size_of::<INPUT>()`.
        let sent = unsafe { SendInput(inputs, size_of::<INPUT>() as i32) };
        if sent as usize != inputs.len() {
            return Err(HostError::Input(format!(
                "SendInput injected {sent} of {} events",
                inputs.len()
            )));
        }
        Ok(())
    }
}

impl Default for Win32InputInjector {
    fn default() -> Self {
        Self::new()
    }
}

impl InputInjector for Win32InputInjector {
    fn mouse_move(&mut self, x_norm: u16, y_norm: u16) -> Result<(), HostError> {
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: i32::from(x_norm),
                    dy: i32::from(y_norm),
                    mouseData: 0,
                    dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        Self::send_inputs(&[input])
    }

    fn mouse_button(&mut self, button: u8, pressed: bool) -> Result<(), HostError> {
        let flags = match (button, pressed) {
            (0 | 1, true) => MOUSEEVENTF_LEFTDOWN,
            (0 | 1, false) => MOUSEEVENTF_LEFTUP,
            (2, true) => MOUSEEVENTF_MIDDLEDOWN,
            (2, false) => MOUSEEVENTF_MIDDLEUP,
            (3, true) => MOUSEEVENTF_RIGHTDOWN,
            (3, false) => MOUSEEVENTF_RIGHTUP,
            _ => return Ok(()),
        };
        let input = INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx: 0,
                    dy: 0,
                    mouseData: 0,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        Self::send_inputs(&[input])
    }

    fn mouse_scroll(&mut self, dx: i16, dy: i16) -> Result<(), HostError> {
        let mut inputs = Vec::with_capacity(2);
        if dy != 0 {
            inputs.push(INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        mouseData: i32::from(dy) as u32,
                        dwFlags: MOUSEEVENTF_WHEEL,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            });
        }
        if dx != 0 {
            inputs.push(INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx: 0,
                        dy: 0,
                        mouseData: i32::from(dx) as u32,
                        dwFlags: MOUSEEVENTF_HWHEEL,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            });
        }
        if !inputs.is_empty() {
            Self::send_inputs(&inputs)?;
        }
        Ok(())
    }

    fn key_event(&mut self, scancode: u16, pressed: bool) -> Result<(), HostError> {
        let flags = if pressed {
            KEYEVENTF_SCANCODE
        } else {
            KEYEVENTF_SCANCODE | KEYEVENTF_KEYUP
        };
        let input = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: Default::default(),
                    wScan: scancode,
                    dwFlags: flags,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        };
        Self::send_inputs(&[input])
    }
}
