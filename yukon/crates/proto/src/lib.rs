//! Shared wire protocol and cryptography primitives for Yukon.

pub mod error;
pub mod packet;

pub use error::ProtoError;
pub use packet::PacketType;

/// Fixed 1-byte protocol magic prefix (`'R'`).
pub const PROTOCOL_MAGIC: u8 = 0x52;

#[cfg(test)]
mod tests {
    use super::PROTOCOL_MAGIC;

    #[test]
    fn protocol_magic_is_r() {
        assert_eq!(PROTOCOL_MAGIC, 0x52);
        assert_eq!(PROTOCOL_MAGIC, b'R');
    }
}
