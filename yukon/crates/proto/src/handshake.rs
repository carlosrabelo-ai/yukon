use std::collections::HashSet;

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use hkdf::Hkdf;
use rand::rngs::OsRng;
use rand::RngCore;
use sha2::Sha256;
use tokio::io::{AsyncRead, AsyncWrite};
use x25519_dalek::{EphemeralSecret, PublicKey};

use crate::cipher::EncryptedStream;
use crate::error::ProtoError;
use crate::packet::PacketType;
use crate::payload::{AuthChallenge, AuthResponse};
use crate::transport::{read_raw_frame, write_raw_frame};

const TRANSCRIPT_DOMAIN: &[u8; 8] = b"yukon-v1";
const INFO_RESPONDER_TO_INITIATOR: &[u8] = b"r2i";
const INFO_INITIATOR_TO_RESPONDER: &[u8] = b"i2r";

fn build_transcript(nonce: &[u8; 32], pub_r: &[u8; 32], pub_i: &[u8; 32]) -> [u8; 104] {
    let mut transcript = [0u8; 104];
    transcript[0..8].copy_from_slice(TRANSCRIPT_DOMAIN);
    transcript[8..40].copy_from_slice(nonce);
    transcript[40..72].copy_from_slice(pub_r);
    transcript[72..104].copy_from_slice(pub_i);
    transcript
}

fn derive_directional_keys(
    shared_secret: &[u8; 32],
    nonce: &[u8; 32],
) -> Result<([u8; 32], [u8; 32]), ProtoError> {
    let hk = Hkdf::<Sha256>::new(Some(nonce), shared_secret);
    let mut r2i = [0u8; 32];
    let mut i2r = [0u8; 32];
    hk.expand(INFO_RESPONDER_TO_INITIATOR, &mut r2i)
        .map_err(|_| ProtoError::EncryptionFailed)?;
    hk.expand(INFO_INITIATOR_TO_RESPONDER, &mut i2r)
        .map_err(|_| ProtoError::EncryptionFailed)?;
    Ok((r2i, i2r))
}

/// Runs the responder side of the X25519+Ed25519 authenticated handshake.
///
/// Returns the upgraded [`EncryptedStream`] and the authenticated peer's 32-byte Ed25519 public key.
pub async fn accept_handshake<S>(
    mut stream: S,
    authorized_keys: Option<&HashSet<[u8; 32]>>,
) -> Result<(EncryptedStream<S>, [u8; 32]), ProtoError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut nonce = [0u8; 32];
    OsRng.fill_bytes(&mut nonce);

    let secret_r = EphemeralSecret::random_from_rng(OsRng);
    let pub_r = PublicKey::from(&secret_r).to_bytes();

    let challenge = AuthChallenge {
        nonce,
        ephemeral_x25519: pub_r,
    };
    write_raw_frame(
        &mut stream,
        PacketType::AuthChallenge,
        0,
        &challenge.encode(),
    )
    .await?;

    let (header, body) = read_raw_frame(&mut stream).await?;
    if header.msg_type != PacketType::AuthResponse {
        return Err(ProtoError::UnexpectedPacket {
            expected: PacketType::AuthResponse,
            actual: header.msg_type,
        });
    }
    let response = AuthResponse::decode(&body)?;

    if let Some(allowed) = authorized_keys {
        if !allowed.contains(&response.ed25519_pub) {
            return Err(ProtoError::UnauthorizedPeer);
        }
    }

    let verifying_key = VerifyingKey::from_bytes(&response.ed25519_pub)
        .map_err(|_| ProtoError::AuthenticationFailed)?;
    let signature = Signature::from_bytes(&response.signature);
    let transcript = build_transcript(&nonce, &pub_r, &response.ephemeral_x25519);
    verifying_key
        .verify_strict(&transcript, &signature)
        .map_err(|_| ProtoError::AuthenticationFailed)?;

    let shared = secret_r.diffie_hellman(&PublicKey::from(response.ephemeral_x25519));
    let (r2i_key, i2r_key) = derive_directional_keys(shared.as_bytes(), &nonce)?;

    Ok((
        EncryptedStream::new(stream, &r2i_key, &i2r_key),
        response.ed25519_pub,
    ))
}

/// Runs the initiator side of the X25519+Ed25519 authenticated handshake.
pub async fn initiate_handshake<S>(
    mut stream: S,
    signing_key: &SigningKey,
) -> Result<EncryptedStream<S>, ProtoError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (header, body) = read_raw_frame(&mut stream).await?;
    if header.msg_type != PacketType::AuthChallenge {
        return Err(ProtoError::UnexpectedPacket {
            expected: PacketType::AuthChallenge,
            actual: header.msg_type,
        });
    }
    let challenge = AuthChallenge::decode(&body)?;
    complete_initiator_handshake(stream, challenge, signing_key).await
}

/// Completes the initiator side of the handshake after `AuthChallenge` has already been read.
pub async fn complete_initiator_handshake<S>(
    mut stream: S,
    challenge: AuthChallenge,
    signing_key: &SigningKey,
) -> Result<EncryptedStream<S>, ProtoError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let secret_i = EphemeralSecret::random_from_rng(OsRng);
    let pub_i = PublicKey::from(&secret_i).to_bytes();

    let transcript = build_transcript(&challenge.nonce, &challenge.ephemeral_x25519, &pub_i);
    let signature = signing_key.sign(&transcript);

    let response = AuthResponse {
        ed25519_pub: signing_key.verifying_key().to_bytes(),
        ephemeral_x25519: pub_i,
        signature: signature.to_bytes(),
    };
    write_raw_frame(&mut stream, PacketType::AuthResponse, 0, &response.encode()).await?;

    let shared = secret_i.diffie_hellman(&PublicKey::from(challenge.ephemeral_x25519));
    let (r2i_key, i2r_key) = derive_directional_keys(shared.as_bytes(), &challenge.nonce)?;

    Ok(EncryptedStream::new(stream, &i2r_key, &r2i_key))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use ed25519_dalek::SigningKey;
    use rand::rngs::OsRng;
    use tokio::net::{TcpListener, TcpStream};

    use super::{accept_handshake, initiate_handshake};
    use crate::error::ProtoError;
    use crate::packet::PacketType;
    use crate::payload::{AuthChallenge, AuthResponse};
    use crate::transport::{configure_socket, read_raw_frame, write_raw_frame};

    #[tokio::test]
    async fn test_handshake_success_and_encrypted_roundtrip() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let viewer_key = SigningKey::generate(&mut OsRng);
        let viewer_pub = viewer_key.verifying_key().to_bytes();
        let mut allowed = HashSet::new();
        allowed.insert(viewer_pub);

        let server = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            configure_socket(&sock).unwrap();
            let (mut enc, peer_pub) = accept_handshake(sock, Some(&allowed)).await.unwrap();
            assert_eq!(peer_pub, viewer_pub);

            let (hdr, msg) = enc.recv_packet().await.unwrap();
            assert_eq!(hdr.msg_type, PacketType::Ping);
            assert_eq!(msg, b"hello-host");

            enc.send_packet(PacketType::Pong, 77, b"hello-viewer")
                .await
                .unwrap();
        });

        let sock = TcpStream::connect(addr).await.unwrap();
        configure_socket(&sock).unwrap();
        let mut enc = initiate_handshake(sock, &viewer_key).await.unwrap();

        enc.send_packet(PacketType::Ping, 55, b"hello-host")
            .await
            .unwrap();
        let (hdr, reply) = enc.recv_packet().await.unwrap();
        assert_eq!(hdr.msg_type, PacketType::Pong);
        assert_eq!(hdr.timestamp_us, 77);
        assert_eq!(reply, b"hello-viewer");

        server.await.unwrap();
    }

    #[tokio::test]
    async fn test_handshake_rejects_unauthorized_peer() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let allowed_key = SigningKey::generate(&mut OsRng);
        let intruder_key = SigningKey::generate(&mut OsRng);
        let mut allowed = HashSet::new();
        allowed.insert(allowed_key.verifying_key().to_bytes());

        let server = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            accept_handshake(sock, Some(&allowed)).await
        });

        let sock = TcpStream::connect(addr).await.unwrap();
        let _ = initiate_handshake(sock, &intruder_key).await;

        let res = server.await.unwrap();
        assert!(matches!(res, Err(ProtoError::UnauthorizedPeer)));
    }

    #[tokio::test]
    async fn test_handshake_rejects_forged_signature() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let viewer_key = SigningKey::generate(&mut OsRng);
        let viewer_pub = viewer_key.verifying_key().to_bytes();
        let mut allowed = HashSet::new();
        allowed.insert(viewer_pub);

        let server = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            accept_handshake(sock, Some(&allowed)).await
        });

        let mut sock = TcpStream::connect(addr).await.unwrap();
        let (hdr, body) = read_raw_frame(&mut sock).await.unwrap();
        assert_eq!(hdr.msg_type, PacketType::AuthChallenge);
        let _challenge = AuthChallenge::decode(&body).unwrap();

        let forged = AuthResponse {
            ed25519_pub: viewer_pub,
            ephemeral_x25519: [0x33; 32],
            signature: [0x99; 64],
        };
        write_raw_frame(&mut sock, PacketType::AuthResponse, 0, &forged.encode())
            .await
            .unwrap();

        let res = server.await.unwrap();
        assert!(matches!(res, Err(ProtoError::AuthenticationFailed)));
    }
}
