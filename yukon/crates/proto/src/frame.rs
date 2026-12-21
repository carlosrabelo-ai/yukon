use crate::error::ProtoError;
use crate::packet::PacketType;

/// Fixed 1-byte protocol magic prefix (`'R'`).
pub const PROTOCOL_MAGIC: u8 = 0x52;

/// Fixed wire header size in bytes.
pub const HEADER_LEN: usize = 10;

/// Maximum permitted payload length (16 MiB) to bound memory allocation.
pub const MAX_PAYLOAD_LEN: u32 = 16 * 1024 * 1024;

/// Fixed 10-byte Little-Endian frame header preceding every packet payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameHeader {
    pub magic: u8,
    pub msg_type: PacketType,
    pub timestamp_us: u32,
    pub payload_len: u32,
}

impl FrameHeader {
    /// Creates a validated header using [`PROTOCOL_MAGIC`].
    pub fn new(
        msg_type: PacketType,
        timestamp_us: u32,
        payload_len: u32,
    ) -> Result<Self, ProtoError> {
        if payload_len > MAX_PAYLOAD_LEN {
            return Err(ProtoError::PayloadTooLarge(payload_len));
        }
        Ok(Self {
            magic: PROTOCOL_MAGIC,
            msg_type,
            timestamp_us,
            payload_len,
        })
    }

    /// Serializes the header into its 10-byte Little-Endian wire representation.
    #[must_use]
    pub fn to_bytes(&self) -> [u8; HEADER_LEN] {
        let mut buf = [0u8; HEADER_LEN];
        buf[0] = self.magic;
        buf[1] = self.msg_type.as_u8();
        buf[2..6].copy_from_slice(&self.timestamp_us.to_le_bytes());
        buf[6..10].copy_from_slice(&self.payload_len.to_le_bytes());
        buf
    }

    /// Parses and validates a 10-byte Little-Endian wire header.
    pub fn from_bytes(buf: &[u8; HEADER_LEN]) -> Result<Self, ProtoError> {
        let magic = buf[0];
        if magic != PROTOCOL_MAGIC {
            return Err(ProtoError::InvalidMagic(magic));
        }

        let msg_type = PacketType::try_from(buf[1])?;
        let timestamp_us = u32::from_le_bytes([buf[2], buf[3], buf[4], buf[5]]);
        let payload_len = u32::from_le_bytes([buf[6], buf[7], buf[8], buf[9]]);

        if payload_len > MAX_PAYLOAD_LEN {
            return Err(ProtoError::PayloadTooLarge(payload_len));
        }

        Ok(Self {
            magic,
            msg_type,
            timestamp_us,
            payload_len,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{FrameHeader, HEADER_LEN, MAX_PAYLOAD_LEN, PROTOCOL_MAGIC};
    use crate::error::ProtoError;
    use crate::packet::PacketType;

    #[test]
    fn test_header_roundtrip_le() {
        let header = FrameHeader::new(PacketType::VideoKeyframe, 0x1234_5678, 0x0001_0203).unwrap();
        let bytes = header.to_bytes();

        assert_eq!(bytes.len(), HEADER_LEN);
        assert_eq!(bytes[0], PROTOCOL_MAGIC);
        assert_eq!(bytes[1], 0x20);
        // Little-Endian timestamp_us: 0x1234_5678 -> [0x78, 0x56, 0x34, 0x12]
        assert_eq!(&bytes[2..6], &[0x78, 0x56, 0x34, 0x12]);
        // Little-Endian payload_len: 0x0001_0203 -> [0x03, 0x02, 0x01, 0x00]
        assert_eq!(&bytes[6..10], &[0x03, 0x02, 0x01, 0x00]);

        let decoded = FrameHeader::from_bytes(&bytes).unwrap();
        assert_eq!(decoded, header);
    }

    #[test]
    fn test_header_rejects_bad_magic() {
        let mut bytes = FrameHeader::new(PacketType::Ping, 1, 0).unwrap().to_bytes();
        bytes[0] = 0x53;

        let err = FrameHeader::from_bytes(&bytes).unwrap_err();
        assert!(matches!(err, ProtoError::InvalidMagic(0x53)));
    }

    #[test]
    fn test_header_rejects_oversized_payload() {
        let oversized = MAX_PAYLOAD_LEN + 1;
        let err = FrameHeader::new(PacketType::VideoDelta, 0, oversized).unwrap_err();
        assert!(matches!(err, ProtoError::PayloadTooLarge(n) if n == oversized));

        let mut bytes = FrameHeader::new(PacketType::VideoDelta, 42, MAX_PAYLOAD_LEN)
            .unwrap()
            .to_bytes();
        bytes[6..10].copy_from_slice(&oversized.to_le_bytes());

        let err = FrameHeader::from_bytes(&bytes).unwrap_err();
        assert!(matches!(err, ProtoError::PayloadTooLarge(n) if n == oversized));
    }
}
