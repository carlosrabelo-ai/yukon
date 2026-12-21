use std::fmt;
use std::io;

/// Errors returned by protocol framing, decoding, and transport operations.
#[derive(Debug)]
pub enum ProtoError {
    /// Frame header began with a magic byte other than `0x52`.
    InvalidMagic(u8),
    /// Frame header contained an unrecognized `PacketType` byte.
    UnknownPacketType(u8),
    /// Frame header declared a payload length exceeding `MAX_PAYLOAD_LEN`.
    PayloadTooLarge(u32),
    /// Packet payload failed structural or length validation.
    InvalidPayload(&'static str),
    /// Key or `authorized_keys` file could not be parsed.
    InvalidKeyFile(&'static str),
    /// Underlying transport I/O error.
    Io(io::Error),
}

impl fmt::Display for ProtoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidMagic(byte) => write!(f, "invalid frame magic: 0x{byte:02X}"),
            Self::UnknownPacketType(byte) => write!(f, "unknown packet type: 0x{byte:02X}"),
            Self::PayloadTooLarge(len) => write!(f, "payload length exceeds limit: {len} bytes"),
            Self::InvalidPayload(reason) => write!(f, "invalid payload: {reason}"),
            Self::InvalidKeyFile(reason) => write!(f, "invalid key file: {reason}"),
            Self::Io(err) => write!(f, "I/O error: {err}"),
        }
    }
}

impl std::error::Error for ProtoError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for ProtoError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}
