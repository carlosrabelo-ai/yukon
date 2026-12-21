use std::fmt;

#[cfg(target_os = "linux")]
pub mod linux;
pub mod openh264_enc;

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
