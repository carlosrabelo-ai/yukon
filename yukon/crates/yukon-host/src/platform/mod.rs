use std::fmt;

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

/// Instantiates desktop screen capture and input injection together.
///
/// On Linux Wayland sessions, this opens a single unified `xdg-desktop-portal`
/// RemoteDesktop + ScreenCast session so screen capture and input injection share
/// one user authorization prompt.
pub async fn create_default_desktop_backends(
    fps: u32,
    reselect: bool,
    managed: bool,
    shutdown_notify: std::sync::Arc<tokio::sync::Notify>,
) -> (
    Result<Box<dyn ScreenCapturer>, HostError>,
    Result<Box<dyn InputInjector>, HostError>,
) {
    #[cfg(target_os = "linux")]
    {
        if wayland::is_wayland_session() {
            return match wayland::create_wayland_backends(fps, reselect, managed, shutdown_notify)
                .await
            {
                Ok((capturer, Some(injector))) => (Ok(capturer), Ok(injector)),
                Ok((capturer, None)) => (Ok(capturer), linux::create_input_injector()),
                Err(err) => (Err(err), linux::create_input_injector()),
            };
        }
        let capturer = linux::X11ShmCapturer::new().map(|c| Box::new(c) as Box<dyn ScreenCapturer>);
        let injector = linux::create_input_injector();
        (capturer, injector)
    }
    #[cfg(target_os = "windows")]
    {
        let _ = (fps, reselect, managed, shutdown_notify);
        let capturer = windows::DxgiCapturer::new().map(|c| Box::new(c) as Box<dyn ScreenCapturer>);
        let injector = Ok(Box::new(windows::Win32InputInjector::new()) as Box<dyn InputInjector>);
        (capturer, injector)
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let _ = (fps, reselect, managed, shutdown_notify);
        (create_default_capturer(), create_default_input_injector())
    }
}
