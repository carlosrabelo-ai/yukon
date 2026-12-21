use crate::error::ProtoError;

/// Wire-level packet discriminator stored at header offset 1.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PacketType {
    AuthChallenge = 0x01,
    AuthResponse = 0x02,
    RegisterHost = 0x10,
    LookupHost = 0x11,
    LookupResult = 0x12,
    RelayRequest = 0x13,
    RelayBind = 0x14,
    VideoKeyframe = 0x20,
    VideoDelta = 0x21,
    RequestKeyframe = 0x22,
    MouseMove = 0x30,
    MouseButton = 0x31,
    MouseScroll = 0x32,
    KeyEvent = 0x33,
    Ping = 0xFE,
    Pong = 0xFF,
}

impl PacketType {
    /// Returns the raw wire byte for this packet type.
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }
}

impl From<PacketType> for u8 {
    fn from(value: PacketType) -> Self {
        value.as_u8()
    }
}

impl TryFrom<u8> for PacketType {
    type Error = ProtoError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0x01 => Ok(Self::AuthChallenge),
            0x02 => Ok(Self::AuthResponse),
            0x10 => Ok(Self::RegisterHost),
            0x11 => Ok(Self::LookupHost),
            0x12 => Ok(Self::LookupResult),
            0x13 => Ok(Self::RelayRequest),
            0x14 => Ok(Self::RelayBind),
            0x20 => Ok(Self::VideoKeyframe),
            0x21 => Ok(Self::VideoDelta),
            0x22 => Ok(Self::RequestKeyframe),
            0x30 => Ok(Self::MouseMove),
            0x31 => Ok(Self::MouseButton),
            0x32 => Ok(Self::MouseScroll),
            0x33 => Ok(Self::KeyEvent),
            0xFE => Ok(Self::Ping),
            0xFF => Ok(Self::Pong),
            other => Err(ProtoError::UnknownPacketType(other)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::PacketType;
    use crate::error::ProtoError;

    #[test]
    fn test_all_packet_types_roundtrip() {
        let all = [
            (0x01, PacketType::AuthChallenge),
            (0x02, PacketType::AuthResponse),
            (0x10, PacketType::RegisterHost),
            (0x11, PacketType::LookupHost),
            (0x12, PacketType::LookupResult),
            (0x13, PacketType::RelayRequest),
            (0x14, PacketType::RelayBind),
            (0x20, PacketType::VideoKeyframe),
            (0x21, PacketType::VideoDelta),
            (0x22, PacketType::RequestKeyframe),
            (0x30, PacketType::MouseMove),
            (0x31, PacketType::MouseButton),
            (0x32, PacketType::MouseScroll),
            (0x33, PacketType::KeyEvent),
            (0xFE, PacketType::Ping),
            (0xFF, PacketType::Pong),
        ];

        for (code, expected) in all {
            assert_eq!(expected.as_u8(), code);
            assert_eq!(u8::from(expected), code);
            assert_eq!(PacketType::try_from(code).unwrap(), expected);
        }
    }

    #[test]
    fn test_unknown_packet_type_rejected() {
        for invalid in [0x00u8, 0x03, 0x15, 0x23, 0x34, 0x99, 0xFD] {
            let err = PacketType::try_from(invalid).unwrap_err();
            assert!(matches!(err, ProtoError::UnknownPacketType(b) if b == invalid));
        }
    }
}
