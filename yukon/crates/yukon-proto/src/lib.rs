//! Shared wire protocol and cryptography primitives for Yukon.

pub mod cipher;
pub mod error;
pub mod frame;
pub mod handshake;
pub mod keys;
pub mod packet;
pub mod payload;
pub mod transport;

pub use cipher::{EncryptedReader, EncryptedStream, EncryptedWriter};
pub use error::ProtoError;
pub use frame::{FrameHeader, HEADER_LEN, MAX_PAYLOAD_LEN, PROTOCOL_MAGIC};
pub use handshake::{
    accept_handshake, accept_handshake_with_policy, complete_initiator_handshake,
    complete_initiator_password_handshake, derive_password_psk, encode_password_psk,
    initiate_handshake, initiate_handshake_password, read_auth_challenge, resolve_password_psk,
    AuthorizedKeysSource, HostAuthPolicy, PeerIdentity, DEFAULT_AUTH_FAILURE_DELAY,
    PASSWORD_PSK_PREFIX,
};
pub use keys::{
    decode_hex_32, default_ssh_dir, encode_hex, generate_session_password, load_authorized_keys,
    load_or_generate_keypair, load_ssh_private_key, SigningKey, VerifyingKey,
};
pub use packet::PacketType;
pub use payload::{
    AuthChallenge, AuthResponse, KeyEvent, LookupHost, LookupResult, MouseButton, MouseMove,
    MouseScroll, RegisterHost, RelayToken, AUTH_METHOD_ED25519, AUTH_METHOD_PASSWORD,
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
