use std::fmt;
use std::sync::Arc;

use tokio::sync::Notify;

use crate::config::{CaptureBackend, MonitorSelection};

#[cfg(target_os = "linux")]
pub mod drm_capture;
#[cfg(target_os = "linux")]
pub mod linux;
pub mod openh264_enc;
#[cfg(target_os = "linux")]
pub mod wayland;
#[cfg(target_os = "windows")]
pub mod windows;

/// Errors returned by platform screen capture, video encoding, or input injection backends.
#[derive(Debug)]
pub enum HostError {
    Capture(String),
    Encode(String),
    Input(String),
}

impl fmt::Display for HostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Capture(msg) => write!(f, "screen capture error: {msg}"),
            Self::Encode(msg) => write!(f, "video encode error: {msg}"),
            Self::Input(msg) => write!(f, "input injection error: {msg}"),
        }
    }
}

impl std::error::Error for HostError {}

/// Metadata describing a connected desktop monitor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorInfo {
    pub index: usize,
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// Raw RGBA8888 desktop frame produced by a [`ScreenCapturer`].
#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Annex-B H.264 encoded frame produced by a [`VideoEncoder`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EncodedPacket {
    Keyframe(Vec<u8>),
    Delta(Vec<u8>),
}

/// Platform screen capture abstraction.
pub trait ScreenCapturer: Send {
    fn dimensions(&self) -> (u32, u32);
    fn capture_frame(&mut self) -> Result<Option<CapturedFrame>, HostError>;

    /// Short identifier of the active capture backend (e.g. `drm`, `wayland`, `x11`, `dxgi`).
    fn backend_name(&self) -> &'static str {
        "unknown"
    }

    /// Returns the list of monitors known to this capture backend.
    fn list_monitors(&self) -> Vec<MonitorInfo> {
        let (w, h) = self.dimensions();
        if w == 0 || h == 0 {
            Vec::new()
        } else {
            vec![MonitorInfo {
                index: 0,
                name: "default".to_owned(),
                x: 0,
                y: 0,
                width: w,
                height: h,
            }]
        }
    }

    /// Switches capture target to another monitor at runtime when supported.
    fn select_monitor(&mut self, _selection: MonitorSelection) -> Result<(), HostError> {
        Ok(())
    }
}

/// Platform H.264 video encoder abstraction.
pub trait VideoEncoder: Send {
    fn encode(
        &mut self,
        frame: &CapturedFrame,
        force_keyframe: bool,
    ) -> Result<EncodedPacket, HostError>;
}

/// Platform mouse and keyboard input injection abstraction.
pub trait InputInjector: Send {
    fn mouse_move(&mut self, x_norm: u16, y_norm: u16) -> Result<(), HostError>;
    fn mouse_button(&mut self, button: u8, pressed: bool) -> Result<(), HostError>;
    fn mouse_scroll(&mut self, dx: i16, dy: i16) -> Result<(), HostError>;
    fn key_event(&mut self, scancode: u16, pressed: bool) -> Result<(), HostError>;
}

/// Instantiates the native screen capturer for the target OS.
pub fn create_default_capturer() -> Result<Box<dyn ScreenCapturer>, HostError> {
    #[cfg(target_os = "linux")]
    {
        Ok(Box::new(linux::X11ShmCapturer::new()?))
    }
    #[cfg(target_os = "windows")]
    {
        Ok(Box::new(windows::DxgiCapturer::new()?))
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        Err(HostError::Capture(
            "unsupported target OS for screen capture".into(),
        ))
    }
}

/// Instantiates the native H.264 video encoder for the target OS.
pub fn create_default_encoder(fps: u32, bitrate: u32) -> Result<Box<dyn VideoEncoder>, HostError> {
    #[cfg(target_os = "linux")]
    {
        linux::create_video_encoder(fps, bitrate)
    }
    #[cfg(target_os = "windows")]
    {
        windows::create_video_encoder(fps, bitrate)
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        Ok(Box::new(openh264_enc::OpenH264Encoder::new(fps, bitrate)?))
    }
}

/// Instantiates the native input injector for the target OS.
pub fn create_default_input_injector() -> Result<Box<dyn InputInjector>, HostError> {
    #[cfg(target_os = "linux")]
    {
        linux::create_input_injector()
    }
    #[cfg(target_os = "windows")]
    {
        Ok(Box::new(windows::Win32InputInjector::new()))
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        Err(HostError::Input(
            "unsupported target OS for input injection".into(),
        ))
    }
}

/// Instantiates desktop screen capture and input injection together, honoring `--capture` and `--monitor`.
pub async fn create_default_desktop_backends(
    capture: CaptureBackend,
    monitor: MonitorSelection,
    fps: u32,
    reselect: bool,
    managed: bool,
    shutdown_notify: Arc<Notify>,
) -> (
    Result<Box<dyn ScreenCapturer>, HostError>,
    Result<Box<dyn InputInjector>, HostError>,
) {
    #[cfg(target_os = "linux")]
    {
        match capture {
            CaptureBackend::Drm => {
                let cap = drm_capture::DrmKmsCapturer::new(monitor)
                    .map(|c| Box::new(c) as Box<dyn ScreenCapturer>);
                let inj = linux::create_input_injector();
                (cap, inj)
            }
            CaptureBackend::Wayland => {
                match wayland::create_wayland_backends(fps, reselect, managed, shutdown_notify)
                    .await
                {
                    Ok((capturer, Some(injector))) => (Ok(capturer), Ok(injector)),
                    Ok((capturer, None)) => (Ok(capturer), linux::create_input_injector()),
                    Err(err) => (Err(err), linux::create_input_injector()),
                }
            }
            CaptureBackend::X11 => match linux::X11ShmCapturer::with_monitor(monitor) {
                Ok(cap) => {
                    let rect_handle = cap.active_rect_handle();
                    let inj = linux::create_input_injector_for_rect(rect_handle);
                    (Ok(Box::new(cap) as Box<dyn ScreenCapturer>), inj)
                }
                Err(err) => (Err(err), linux::create_input_injector()),
            },
            CaptureBackend::Auto => {
                // Privileged services (e.g. systemd root) prefer zero-prompt DRM/KMS + /dev/uinput.
                // SAFETY: `libc::geteuid()` is always safe to call.
                let is_root = unsafe { libc::geteuid() == 0 };
                if is_root {
                    if let Ok(drm) = drm_capture::DrmKmsCapturer::new(monitor) {
                        return (
                            Ok(Box::new(drm) as Box<dyn ScreenCapturer>),
                            linux::create_input_injector(),
                        );
                    }
                }
                if wayland::is_wayland_session() {
                    return match wayland::create_wayland_backends(
                        fps,
                        reselect,
                        managed,
                        shutdown_notify,
                    )
                    .await
                    {
                        Ok((capturer, Some(injector))) => (Ok(capturer), Ok(injector)),
                        Ok((capturer, None)) => (Ok(capturer), linux::create_input_injector()),
                        Err(err) => (Err(err), linux::create_input_injector()),
                    };
                }
                match linux::X11ShmCapturer::with_monitor(monitor) {
                    Ok(cap) => {
                        let rect_handle = cap.active_rect_handle();
                        let inj = linux::create_input_injector_for_rect(rect_handle);
                        (Ok(Box::new(cap) as Box<dyn ScreenCapturer>), inj)
                    }
                    Err(err) => (Err(err), linux::create_input_injector()),
                }
            }
        }
    }
    #[cfg(target_os = "windows")]
    {
        let _ = (capture, fps, reselect, managed, shutdown_notify);
        match windows::DxgiCapturer::with_monitor(monitor) {
            Ok(cap) => {
                let rect_handle = cap.active_rect_handle();
                let inj = Ok(
                    Box::new(windows::Win32InputInjector::with_monitor_rect(rect_handle))
                        as Box<dyn InputInjector>,
                );
                (Ok(Box::new(cap) as Box<dyn ScreenCapturer>), inj)
            }
            Err(err) => (
                Err(err),
                Ok(Box::new(windows::Win32InputInjector::new()) as Box<dyn InputInjector>),
            ),
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let _ = (capture, monitor, fps, reselect, managed, shutdown_notify);
        (create_default_capturer(), create_default_input_injector())
    }
}
