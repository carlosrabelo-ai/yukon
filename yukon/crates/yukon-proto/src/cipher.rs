use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::error::ProtoError;
use crate::frame::{FrameHeader, HEADER_LEN};
use crate::packet::PacketType;

/// Poly1305 authentication tag overhead in bytes.
const TAG_LEN: usize = 16;

fn build_nonce(counter: u64) -> Nonce {
    let mut bytes = [0u8; 12];
    bytes[4..12].copy_from_slice(&counter.to_le_bytes());
    *Nonce::from_slice(&bytes)
}

/// Write half of an AEAD-encrypted framed channel.
pub struct EncryptedWriter<W> {
    writer: W,
    cipher: ChaCha20Poly1305,
    nonce: u64,
}

impl<W> EncryptedWriter<W> {
    /// Creates a new encrypted writer from a 32-byte ChaCha20-Poly1305 key.
    #[must_use]
    pub fn new(writer: W, tx_key: &[u8; 32]) -> Self {
        Self {
            writer,
            cipher: ChaCha20Poly1305::new(tx_key.into()),
            nonce: 0,
        }
    }

    /// Encrypts and writes a framed packet, binding the 10-byte header as AAD.
    pub async fn send_packet(
        &mut self,
        msg_type: PacketType,
        timestamp_us: u32,
        plaintext: &[u8],
    ) -> Result<(), ProtoError>
    where
        W: AsyncWrite + Unpin,
    {
        let next_nonce = self.nonce.checked_add(1).ok_or(ProtoError::NonceOverflow)?;
        let ciphertext_len = plaintext
            .len()
            .checked_add(TAG_LEN)
            .and_then(|n| u32::try_from(n).ok())
            .ok_or(ProtoError::PayloadTooLarge(u32::MAX))?;

        let header = FrameHeader::new(msg_type, timestamp_us, ciphertext_len)?;
        let header_bytes = header.to_bytes();
        let nonce = build_nonce(self.nonce);

        let ciphertext = self
            .cipher
            .encrypt(
                &nonce,
                Payload {
                    msg: plaintext,
                    aad: &header_bytes,
                },
            )
            .map_err(|_| ProtoError::EncryptionFailed)?;

        self.nonce = next_nonce;
        self.writer.write_all(&header_bytes).await?;
        self.writer.write_all(&ciphertext).await?;
        self.writer.flush().await?;
        Ok(())
    }

    /// Consumes the writer and returns the inner stream.
    #[must_use]
    pub fn into_inner(self) -> W {
        self.writer
    }
}

/// Read half of an AEAD-encrypted framed channel.
pub struct EncryptedReader<R> {
    reader: R,
    cipher: ChaCha20Poly1305,
    nonce: u64,
}

impl<R> EncryptedReader<R> {
    /// Creates a new encrypted reader from a 32-byte ChaCha20-Poly1305 key.
    #[must_use]
    pub fn new(reader: R, rx_key: &[u8; 32]) -> Self {
        Self {
            reader,
            cipher: ChaCha20Poly1305::new(rx_key.into()),
            nonce: 0,
        }
    }

    /// Reads, authenticates, and decrypts the next framed packet.
    pub async fn recv_packet(&mut self) -> Result<(FrameHeader, Vec<u8>), ProtoError>
    where
        R: AsyncRead + Unpin,
    {
        let next_nonce = self.nonce.checked_add(1).ok_or(ProtoError::NonceOverflow)?;
        let mut header_bytes = [0u8; HEADER_LEN];
        self.reader.read_exact(&mut header_bytes).await?;
        let header = FrameHeader::from_bytes(&header_bytes)?;

        if (header.payload_len as usize) < TAG_LEN {
            return Err(ProtoError::DecryptionFailed);
        }

        let mut ciphertext = vec![0u8; header.payload_len as usize];
        self.reader.read_exact(&mut ciphertext).await?;

        let nonce = build_nonce(self.nonce);
        self.nonce = next_nonce;

        let plaintext = self
            .cipher
            .decrypt(
                &nonce,
                Payload {
                    msg: &ciphertext,
                    aad: &header_bytes,
                },
            )
            .map_err(|_| ProtoError::DecryptionFailed)?;

        Ok((header, plaintext))
    }

    /// Consumes the reader and returns the inner stream.
    #[must_use]
    pub fn into_inner(self) -> R {
        self.reader
    }
}

/// Bidirectional AEAD-encrypted framed stream using ChaCha20-Poly1305 with incremental nonces.
pub struct EncryptedStream<S> {
    stream: S,
    tx_cipher: ChaCha20Poly1305,
    rx_cipher: ChaCha20Poly1305,
    tx_nonce: u64,
    rx_nonce: u64,
}

impl<S> EncryptedStream<S> {
    /// Wraps an async stream with directional ChaCha20-Poly1305 keys.
    #[must_use]
    pub fn new(stream: S, tx_key: &[u8; 32], rx_key: &[u8; 32]) -> Self {
        Self {
            stream,
            tx_cipher: ChaCha20Poly1305::new(tx_key.into()),
            rx_cipher: ChaCha20Poly1305::new(rx_key.into()),
            tx_nonce: 0,
            rx_nonce: 0,
        }
    }

    /// Encrypts and sends a packet with the 10-byte header bound as AAD.
    pub async fn send_packet(
        &mut self,
        msg_type: PacketType,
        timestamp_us: u32,
        plaintext: &[u8],
    ) -> Result<(), ProtoError>
    where
        S: AsyncWrite + Unpin,
    {
        let next_nonce = self
            .tx_nonce
            .checked_add(1)
            .ok_or(ProtoError::NonceOverflow)?;
        let ciphertext_len = plaintext
            .len()
            .checked_add(TAG_LEN)
            .and_then(|n| u32::try_from(n).ok())
            .ok_or(ProtoError::PayloadTooLarge(u32::MAX))?;

        let header = FrameHeader::new(msg_type, timestamp_us, ciphertext_len)?;
        let header_bytes = header.to_bytes();
        let nonce = build_nonce(self.tx_nonce);

        let ciphertext = self
            .tx_cipher
            .encrypt(
                &nonce,
                Payload {
                    msg: plaintext,
                    aad: &header_bytes,
                },
            )
            .map_err(|_| ProtoError::EncryptionFailed)?;

        self.tx_nonce = next_nonce;
        self.stream.write_all(&header_bytes).await?;
        self.stream.write_all(&ciphertext).await?;
        self.stream.flush().await?;
        Ok(())
    }

    /// Receives, authenticates, and decrypts the next packet.
    pub async fn recv_packet(&mut self) -> Result<(FrameHeader, Vec<u8>), ProtoError>
    where
        S: AsyncRead + Unpin,
    {
        let next_nonce = self
            .rx_nonce
            .checked_add(1)
            .ok_or(ProtoError::NonceOverflow)?;
        let mut header_bytes = [0u8; HEADER_LEN];
        self.stream.read_exact(&mut header_bytes).await?;
        let header = FrameHeader::from_bytes(&header_bytes)?;

        if (header.payload_len as usize) < TAG_LEN {
            return Err(ProtoError::DecryptionFailed);
        }

        let mut ciphertext = vec![0u8; header.payload_len as usize];
        self.stream.read_exact(&mut ciphertext).await?;

        let nonce = build_nonce(self.rx_nonce);
        self.rx_nonce = next_nonce;

        let plaintext = self
            .rx_cipher
            .decrypt(
                &nonce,
                Payload {
                    msg: &ciphertext,
                    aad: &header_bytes,
                },
            )
            .map_err(|_| ProtoError::DecryptionFailed)?;

        Ok((header, plaintext))
    }

    /// Splits a bidirectional encrypted stream using a custom stream splitter.
    #[must_use]
    pub fn split_with<R, W, F>(self, splitter: F) -> (EncryptedReader<R>, EncryptedWriter<W>)
    where
        F: FnOnce(S) -> (R, W),
    {
        let (r, w) = splitter(self.stream);
        (
            EncryptedReader {
                reader: r,
                cipher: self.rx_cipher,
                nonce: self.rx_nonce,
            },
            EncryptedWriter {
                writer: w,
                cipher: self.tx_cipher,
                nonce: self.tx_nonce,
            },
        )
    }

    /// Returns a reference to the underlying stream.
    #[must_use]
    pub fn get_ref(&self) -> &S {
        &self.stream
    }

    /// Consumes the wrapper and returns the inner stream.
    #[must_use]
    pub fn into_inner(self) -> S {
        self.stream
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::{EncryptedReader, EncryptedStream, EncryptedWriter};
    use crate::error::ProtoError;
    use crate::frame::HEADER_LEN;
    use crate::packet::PacketType;

    #[tokio::test]
    async fn test_incremental_nonce_and_tamper_detection() {
        let key_a = [0x42u8; 32];
        let key_b = [0x24u8; 32];

        // 1. Encrypt identical plaintexts twice and ensure wire ciphertexts differ (incremental nonce).
        let mut writer = EncryptedWriter::new(Vec::<u8>::new(), &key_a);
        writer
            .send_packet(PacketType::Ping, 100, b"same-payload")
            .await
            .unwrap();
        writer
            .send_packet(PacketType::Ping, 100, b"same-payload")
            .await
            .unwrap();
        let wire1 = writer.into_inner();
        let first_len = wire1.len() / 2;
        let frame1 = &wire1[..first_len];
        let frame2 = &wire1[first_len..];
        assert_eq!(frame1.len(), frame2.len());
        assert_ne!(&frame1[HEADER_LEN..], &frame2[HEADER_LEN..]);

        // 2. Decrypt both frames in order.
        let mut reader = EncryptedReader::new(Cursor::new(wire1.clone()), &key_a);
        let (h1, p1) = reader.recv_packet().await.unwrap();
        assert_eq!(h1.msg_type, PacketType::Ping);
        assert_eq!(p1, b"same-payload");

        let (h2, p2) = reader.recv_packet().await.unwrap();
        assert_eq!(h2.msg_type, PacketType::Ping);
        assert_eq!(p2, b"same-payload");

        // 3. Ciphertext tamper detection.
        let mut tampered_ct = frame1.to_vec();
        let last = tampered_ct.len() - 1;
        tampered_ct[last] ^= 0x01;
        let mut bad_ct_reader = EncryptedReader::new(Cursor::new(tampered_ct), &key_a);
        assert!(matches!(
            bad_ct_reader.recv_packet().await,
            Err(ProtoError::DecryptionFailed)
        ));

        // 4. Header AAD tamper detection (flip timestamp byte).
        let mut tampered_hdr = frame1.to_vec();
        tampered_hdr[2] ^= 0xFF;
        let mut bad_hdr_reader = EncryptedReader::new(Cursor::new(tampered_hdr), &key_a);
        assert!(matches!(
            bad_hdr_reader.recv_packet().await,
            Err(ProtoError::DecryptionFailed)
        ));

        // 5. Nonce overflow check on EncryptedStream.
        let mut overflow_stream = EncryptedStream::new(Vec::<u8>::new(), &key_a, &key_b);
        overflow_stream.tx_nonce = u64::MAX;
        assert!(matches!(
            overflow_stream.send_packet(PacketType::Ping, 0, b"x").await,
            Err(ProtoError::NonceOverflow)
        ));
    }
}
