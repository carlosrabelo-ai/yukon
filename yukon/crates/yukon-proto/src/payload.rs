use crate::error::ProtoError;

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    const fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], ProtoError> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or(ProtoError::InvalidPayload("payload length overflow"))?;
        if end > self.buf.len() {
            return Err(ProtoError::InvalidPayload("unexpected end of payload"));
        }
        let slice = &self.buf[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn take_array<const N: usize>(&mut self) -> Result<[u8; N], ProtoError> {
        let slice = self.take(N)?;
        let mut out = [0u8; N];
        out.copy_from_slice(slice);
        Ok(out)
    }

    fn take_u8(&mut self) -> Result<u8, ProtoError> {
        Ok(self.take(1)?[0])
    }

    fn take_u16_le(&mut self) -> Result<u16, ProtoError> {
        Ok(u16::from_le_bytes(self.take_array::<2>()?))
    }

    fn take_i16_le(&mut self) -> Result<i16, ProtoError> {
        Ok(i16::from_le_bytes(self.take_array::<2>()?))
    }

    fn take_string(&mut self) -> Result<String, ProtoError> {
        let len = usize::from(self.take_u16_le()?);
        let bytes = self.take(len)?;
        std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|_| ProtoError::InvalidPayload("invalid UTF-8 string"))
    }

    fn take_string_vec(&mut self) -> Result<Vec<String>, ProtoError> {
        let count = usize::from(self.take_u16_le()?);
        let mut items = Vec::with_capacity(count.min(256));
        for _ in 0..count {
            items.push(self.take_string()?);
        }
        Ok(items)
    }

    fn finish(self) -> Result<(), ProtoError> {
        if self.pos != self.buf.len() {
            return Err(ProtoError::InvalidPayload("trailing bytes in payload"));
        }
        Ok(())
    }
}

fn push_string(out: &mut Vec<u8>, value: &str) -> Result<(), ProtoError> {
    let len = u16::try_from(value.len())
        .map_err(|_| ProtoError::InvalidPayload("string exceeds u16::MAX bytes"))?;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(value.as_bytes());
    Ok(())
}

fn push_string_vec(out: &mut Vec<u8>, values: &[String]) -> Result<(), ProtoError> {
    let count = u16::try_from(values.len())
        .map_err(|_| ProtoError::InvalidPayload("list exceeds u16::MAX items"))?;
    out.extend_from_slice(&count.to_le_bytes());
    for item in values {
        push_string(out, item)?;
    }
    Ok(())
}

/// Authentication method bitflag: OpenSSH / Ed25519 public-key signature.
pub const AUTH_METHOD_ED25519: u8 = 0x01;
/// Authentication method bitflag: shared host password over X25519 + HKDF-SHA256.
pub const AUTH_METHOD_PASSWORD: u8 = 0x02;

const AUTH_METHODS_KNOWN: u8 = AUTH_METHOD_ED25519 | AUTH_METHOD_PASSWORD;

/// Payload for `PacketType::AuthChallenge` (0x01): 65 bytes (or legacy 64 bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthChallenge {
    pub nonce: [u8; 32],
    pub ephemeral_x25519: [u8; 32],
    pub auth_methods: u8,
}

impl AuthChallenge {
    pub const LEGACY_WIRE_LEN: usize = 64;
    pub const WIRE_LEN: usize = 65;

    #[must_use]
    pub const fn supports_ed25519(&self) -> bool {
        (self.auth_methods & AUTH_METHOD_ED25519) != 0
    }

    #[must_use]
    pub const fn supports_password(&self) -> bool {
        (self.auth_methods & AUTH_METHOD_PASSWORD) != 0
    }

    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(Self::WIRE_LEN);
        out.extend_from_slice(&self.nonce);
        out.extend_from_slice(&self.ephemeral_x25519);
        out.push(self.auth_methods);
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProtoError> {
        let mut reader = Reader::new(bytes);
        let nonce = reader.take_array::<32>()?;
        let ephemeral_x25519 = reader.take_array::<32>()?;
        let auth_methods = if bytes.len() == Self::LEGACY_WIRE_LEN {
            AUTH_METHOD_ED25519
        } else {
            let flags = reader.take_u8()?;
            if flags == 0 || (flags & !AUTH_METHODS_KNOWN) != 0 {
                return Err(ProtoError::InvalidPayload("invalid auth_methods flags"));
            }
            flags
        };
        reader.finish()?;
        Ok(Self {
            nonce,
            ephemeral_x25519,
            auth_methods,
        })
    }
}

/// Payload for `PacketType::AuthResponse` (0x02): tagged Ed25519 (129B / legacy 128B) or Password (65B).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthResponse {
    Ed25519 {
        ed25519_pub: [u8; 32],
        ephemeral_x25519: [u8; 32],
        signature: [u8; 64],
    },
    Password {
        ephemeral_x25519: [u8; 32],
        proof: [u8; 32],
    },
}

impl AuthResponse {
    pub const LEGACY_ED25519_WIRE_LEN: usize = 128;
    pub const ED25519_WIRE_LEN: usize = 129;
    pub const PASSWORD_WIRE_LEN: usize = 65;

    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Self::Ed25519 {
                ed25519_pub,
                ephemeral_x25519,
                signature,
            } => {
                let mut out = Vec::with_capacity(Self::ED25519_WIRE_LEN);
                out.push(AUTH_METHOD_ED25519);
                out.extend_from_slice(ed25519_pub);
                out.extend_from_slice(ephemeral_x25519);
                out.extend_from_slice(signature);
                out
            }
            Self::Password {
                ephemeral_x25519,
                proof,
            } => {
                let mut out = Vec::with_capacity(Self::PASSWORD_WIRE_LEN);
                out.push(AUTH_METHOD_PASSWORD);
                out.extend_from_slice(ephemeral_x25519);
                out.extend_from_slice(proof);
                out
            }
        }
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProtoError> {
        let mut reader = Reader::new(bytes);
        if bytes.len() == Self::LEGACY_ED25519_WIRE_LEN {
            let ed25519_pub = reader.take_array::<32>()?;
            let ephemeral_x25519 = reader.take_array::<32>()?;
            let signature = reader.take_array::<64>()?;
            reader.finish()?;
            return Ok(Self::Ed25519 {
                ed25519_pub,
                ephemeral_x25519,
                signature,
            });
        }

        let method = reader.take_u8()?;
        match method {
            AUTH_METHOD_ED25519 => {
                let ed25519_pub = reader.take_array::<32>()?;
                let ephemeral_x25519 = reader.take_array::<32>()?;
                let signature = reader.take_array::<64>()?;
                reader.finish()?;
                Ok(Self::Ed25519 {
                    ed25519_pub,
                    ephemeral_x25519,
                    signature,
                })
            }
            AUTH_METHOD_PASSWORD => {
                let ephemeral_x25519 = reader.take_array::<32>()?;
                let proof = reader.take_array::<32>()?;
                reader.finish()?;
                Ok(Self::Password {
                    ephemeral_x25519,
                    proof,
                })
            }
            _ => Err(ProtoError::InvalidPayload("unknown AuthResponse method")),
        }
    }
}

/// Payload for `PacketType::RegisterHost` (0x10).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisterHost {
    pub host_id: String,
    pub local_port: u16,
    pub endpoints: Vec<String>,
}

impl RegisterHost {
    pub fn encode(&self) -> Result<Vec<u8>, ProtoError> {
        let mut out = Vec::new();
        push_string(&mut out, &self.host_id)?;
        out.extend_from_slice(&self.local_port.to_le_bytes());
        push_string_vec(&mut out, &self.endpoints)?;
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProtoError> {
        let mut reader = Reader::new(bytes);
        let host_id = reader.take_string()?;
        let local_port = reader.take_u16_le()?;
        let endpoints = reader.take_string_vec()?;
        reader.finish()?;
        Ok(Self {
            host_id,
            local_port,
            endpoints,
        })
    }
}

/// Payload for `PacketType::LookupHost` (0x11).
/// An empty `host_id` requests enumeration of all online hosts (`--list`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LookupHost {
    pub host_id: String,
}

impl LookupHost {
    pub fn encode(&self) -> Result<Vec<u8>, ProtoError> {
        let mut out = Vec::new();
        push_string(&mut out, &self.host_id)?;
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProtoError> {
        let mut reader = Reader::new(bytes);
        let host_id = reader.take_string()?;
        reader.finish()?;
        Ok(Self { host_id })
    }
}

/// Payload for `PacketType::LookupResult` (0x12).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LookupResult {
    pub found: bool,
    pub endpoints: Vec<String>,
    pub relay_token: Option<[u8; 16]>,
    pub host_list: Vec<String>,
}

impl LookupResult {
    const FLAG_FOUND: u8 = 0x01;
    const FLAG_HAS_RELAY_TOKEN: u8 = 0x02;

    pub fn encode(&self) -> Result<Vec<u8>, ProtoError> {
        let mut out = Vec::new();
        let mut flags = 0u8;
        if self.found {
            flags |= Self::FLAG_FOUND;
        }
        if self.relay_token.is_some() {
            flags |= Self::FLAG_HAS_RELAY_TOKEN;
        }
        out.push(flags);
        if let Some(token) = &self.relay_token {
            out.extend_from_slice(token);
        }
        push_string_vec(&mut out, &self.endpoints)?;
        push_string_vec(&mut out, &self.host_list)?;
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProtoError> {
        let mut reader = Reader::new(bytes);
        let flags = reader.take_u8()?;
        if flags & !(Self::FLAG_FOUND | Self::FLAG_HAS_RELAY_TOKEN) != 0 {
            return Err(ProtoError::InvalidPayload("unknown LookupResult flags"));
        }
        let found = (flags & Self::FLAG_FOUND) != 0;
        let relay_token = if (flags & Self::FLAG_HAS_RELAY_TOKEN) != 0 {
            Some(reader.take_array::<16>()?)
        } else {
            None
        };
        let endpoints = reader.take_string_vec()?;
        let host_list = reader.take_string_vec()?;
        reader.finish()?;
        Ok(Self {
            found,
            endpoints,
            relay_token,
            host_list,
        })
    }
}

/// Payload for `PacketType::RelayRequest` (0x13) and `PacketType::RelayBind` (0x14): 16 bytes fixed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RelayToken {
    pub session_token: [u8; 16],
}

impl RelayToken {
    pub const WIRE_LEN: usize = 16;

    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        self.session_token.to_vec()
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProtoError> {
        let mut reader = Reader::new(bytes);
        let session_token = reader.take_array::<16>()?;
        reader.finish()?;
        Ok(Self { session_token })
    }
}

/// Payload for `PacketType::MouseMove` (0x30): 4 bytes LE, normalized `0..=65535`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MouseMove {
    pub x: u16,
    pub y: u16,
}

impl MouseMove {
    pub const WIRE_LEN: usize = 4;

    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(Self::WIRE_LEN);
        out.extend_from_slice(&self.x.to_le_bytes());
        out.extend_from_slice(&self.y.to_le_bytes());
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProtoError> {
        let mut reader = Reader::new(bytes);
        let x = reader.take_u16_le()?;
        let y = reader.take_u16_le()?;
        reader.finish()?;
        Ok(Self { x, y })
    }
}

/// Payload for `PacketType::MouseButton` (0x31): 2 bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MouseButton {
    pub button: u8,
    pub state: u8,
}

impl MouseButton {
    pub const WIRE_LEN: usize = 2;

    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        vec![self.button, self.state]
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProtoError> {
        let mut reader = Reader::new(bytes);
        let button = reader.take_u8()?;
        let state = reader.take_u8()?;
        reader.finish()?;
        Ok(Self { button, state })
    }
}

/// Payload for `PacketType::MouseScroll` (0x32): 4 bytes LE.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MouseScroll {
    pub dx: i16,
    pub dy: i16,
}

impl MouseScroll {
    pub const WIRE_LEN: usize = 4;

    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(Self::WIRE_LEN);
        out.extend_from_slice(&self.dx.to_le_bytes());
        out.extend_from_slice(&self.dy.to_le_bytes());
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProtoError> {
        let mut reader = Reader::new(bytes);
        let dx = reader.take_i16_le()?;
        let dy = reader.take_i16_le()?;
        reader.finish()?;
        Ok(Self { dx, dy })
    }
}

/// Payload for `PacketType::KeyEvent` (0x33): 3 bytes LE.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyEvent {
    pub scancode: u16,
    pub state: u8,
}

impl KeyEvent {
    pub const WIRE_LEN: usize = 3;

    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(Self::WIRE_LEN);
        out.extend_from_slice(&self.scancode.to_le_bytes());
        out.push(self.state);
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, ProtoError> {
        let mut reader = Reader::new(bytes);
        let scancode = reader.take_u16_le()?;
        let state = reader.take_u8()?;
        reader.finish()?;
        Ok(Self { scancode, state })
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AuthChallenge, AuthResponse, KeyEvent, LookupHost, LookupResult, MouseButton, MouseMove,
        MouseScroll, RegisterHost, RelayToken, AUTH_METHOD_ED25519, AUTH_METHOD_PASSWORD,
    };
    use crate::error::ProtoError;

    #[test]
    fn test_auth_challenge_roundtrip() {
        let msg = AuthChallenge {
            nonce: [0x11; 32],
            ephemeral_x25519: [0x22; 32],
            auth_methods: AUTH_METHOD_ED25519 | AUTH_METHOD_PASSWORD,
        };
        let raw = msg.encode();
        assert_eq!(raw.len(), AuthChallenge::WIRE_LEN);
        assert_eq!(AuthChallenge::decode(&raw).unwrap(), msg);

        // Legacy 64-byte AuthChallenge defaults to AUTH_METHOD_ED25519.
        let legacy = AuthChallenge::decode(&raw[..64]).unwrap();
        assert_eq!(legacy.auth_methods, AUTH_METHOD_ED25519);

        // Truncated or unknown flags must fail.
        assert!(matches!(
            AuthChallenge::decode(&raw[..63]),
            Err(ProtoError::InvalidPayload(_))
        ));
        let mut bad_flags = raw.clone();
        bad_flags[64] = 0x00;
        assert!(matches!(
            AuthChallenge::decode(&bad_flags),
            Err(ProtoError::InvalidPayload(_))
        ));
        bad_flags[64] = 0x80;
        assert!(matches!(
            AuthChallenge::decode(&bad_flags),
            Err(ProtoError::InvalidPayload(_))
        ));
    }

    #[test]
    fn test_auth_response_roundtrip() {
        let ed = AuthResponse::Ed25519 {
            ed25519_pub: [0xAA; 32],
            ephemeral_x25519: [0xBB; 32],
            signature: [0xCC; 64],
        };
        let raw_ed = ed.encode();
        assert_eq!(raw_ed.len(), AuthResponse::ED25519_WIRE_LEN);
        assert_eq!(AuthResponse::decode(&raw_ed).unwrap(), ed);
        // Legacy 128-byte untagged Ed25519 response still decodes.
        assert_eq!(AuthResponse::decode(&raw_ed[1..]).unwrap(), ed);

        let pw = AuthResponse::Password {
            ephemeral_x25519: [0x44; 32],
            proof: [0x55; 32],
        };
        let raw_pw = pw.encode();
        assert_eq!(raw_pw.len(), AuthResponse::PASSWORD_WIRE_LEN);
        assert_eq!(AuthResponse::decode(&raw_pw).unwrap(), pw);

        let mut bad = raw_pw;
        bad[0] = 0x7F;
        assert!(matches!(
            AuthResponse::decode(&bad),
            Err(ProtoError::InvalidPayload(_))
        ));
    }

    #[test]
    fn test_register_host_roundtrip() {
        let msg = RegisterHost {
            host_id: "workstation-01".to_owned(),
            local_port: 21118,
            endpoints: vec!["192.168.1.50".to_owned(), "10.8.0.2".to_owned()],
        };
        let raw = msg.encode().unwrap();
        assert_eq!(RegisterHost::decode(&raw).unwrap(), msg);

        let mut with_trailing = raw;
        with_trailing.push(0x00);
        assert!(matches!(
            RegisterHost::decode(&with_trailing),
            Err(ProtoError::InvalidPayload(_))
        ));
    }

    #[test]
    fn test_lookup_host_roundtrip() {
        for id in ["", "office-pc"] {
            let msg = LookupHost {
                host_id: id.to_owned(),
            };
            let raw = msg.encode().unwrap();
            assert_eq!(LookupHost::decode(&raw).unwrap(), msg);
        }
    }

    #[test]
    fn test_lookup_result_roundtrip() {
        let found = LookupResult {
            found: true,
            endpoints: vec!["192.168.1.50:21118".to_owned()],
            relay_token: Some([0x5A; 16]),
            host_list: vec![],
        };
        let raw = found.encode().unwrap();
        assert_eq!(LookupResult::decode(&raw).unwrap(), found);

        let list = LookupResult {
            found: true,
            endpoints: vec![],
            relay_token: None,
            host_list: vec!["alpha".to_owned(), "beta".to_owned()],
        };
        let raw_list = list.encode().unwrap();
        assert_eq!(LookupResult::decode(&raw_list).unwrap(), list);
    }

    #[test]
    fn test_relay_token_roundtrip() {
        let msg = RelayToken {
            session_token: [
                0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0x0C, 0x0D, 0x0E,
                0x0F, 0x10,
            ],
        };
        let raw = msg.encode();
        assert_eq!(raw.len(), RelayToken::WIRE_LEN);
        assert_eq!(RelayToken::decode(&raw).unwrap(), msg);
    }

    #[test]
    fn test_mouse_move_roundtrip_le() {
        let msg = MouseMove {
            x: 0x1234,
            y: 0xFFFF,
        };
        let raw = msg.encode();
        assert_eq!(raw, vec![0x34, 0x12, 0xFF, 0xFF]);
        assert_eq!(MouseMove::decode(&raw).unwrap(), msg);
    }

    #[test]
    fn test_mouse_button_roundtrip() {
        let msg = MouseButton {
            button: 1,
            state: 1,
        };
        let raw = msg.encode();
        assert_eq!(raw, vec![1, 1]);
        assert_eq!(MouseButton::decode(&raw).unwrap(), msg);
    }

    #[test]
    fn test_mouse_scroll_roundtrip_le() {
        let msg = MouseScroll { dx: -120, dy: 240 };
        let raw = msg.encode();
        assert_eq!(raw.len(), MouseScroll::WIRE_LEN);
        assert_eq!(MouseScroll::decode(&raw).unwrap(), msg);
    }

    #[test]
    fn test_key_event_roundtrip_le() {
        let msg = KeyEvent {
            scancode: 0x001E,
            state: 1,
        };
        let raw = msg.encode();
        assert_eq!(raw, vec![0x1E, 0x00, 0x01]);
        assert_eq!(KeyEvent::decode(&raw).unwrap(), msg);
    }
}
