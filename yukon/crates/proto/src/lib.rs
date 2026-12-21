//! Shared wire protocol and cryptography primitives for Yukon.

pub mod error;
pub mod frame;
pub mod packet;
pub mod payload;
pub mod transport;

pub use error::ProtoError;
pub use frame::{FrameHeader, HEADER_LEN, MAX_PAYLOAD_LEN, PROTOCOL_MAGIC};
pub use packet::PacketType;
pub use payload::{
    AuthChallenge, AuthResponse, KeyEvent, LookupHost, LookupResult, MouseButton, MouseMove,
    MouseScroll, RegisterHost, RelayToken,
};
pub use transport::{configure_socket, read_raw_frame, write_raw_frame};

#[cfg(test)]
mod tests {
    use super::PROTOCOL_MAGIC;

    #[test]
    fn protocol_magic_is_r() {
        assert_eq!(PROTOCOL_MAGIC, 0x52);
        assert_eq!(PROTOCOL_MAGIC, b'R');
    }
}
