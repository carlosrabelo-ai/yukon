use std::fmt;
use std::io;

use crate::packet::PacketType;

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
    /// Encrypted OpenSSH private key requires a passphrase to decrypt.
    PassphraseRequired,
    /// Peer Ed25519 public key is not present in the authorized set.
    UnauthorizedPeer,
    /// Peer authentication failed (invalid signature, password, or key passphrase).
    AuthenticationFailed,
    /// Received a different packet type than expected by the protocol state.
    UnexpectedPacket {
        expected: PacketType,
        actual: PacketType,
    },
    /// AEAD nonce counter reached `u64::MAX`.
    NonceOverflow,
    /// AEAD encryption failed.
    EncryptionFailed,
    /// AEAD authentication tag or AAD verification failed.
    DecryptionFailed,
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
            Self::PassphraseRequired => {
                write!(f, "SSH private key is encrypted and requires a passphrase")
            }
            Self::UnauthorizedPeer => write!(f, "peer public key is not authorized"),
            Self::AuthenticationFailed => write!(f, "peer authentication failed"),
            Self::UnexpectedPacket { expected, actual } => {
                write!(f, "unexpected packet {actual:?} (expected {expected:?})")
            }
            Self::NonceOverflow => write!(f, "AEAD nonce counter overflow"),
            Self::EncryptionFailed => write!(f, "AEAD encryption failed"),
            Self::DecryptionFailed => write!(f, "AEAD decryption or authentication failed"),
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
