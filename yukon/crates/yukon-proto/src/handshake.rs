use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use hkdf::Hkdf;
use rand::rngs::OsRng;
use rand::RngCore;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncWrite};
use x25519_dalek::{EphemeralSecret, PublicKey};

use crate::cipher::EncryptedStream;
use crate::error::ProtoError;
use crate::keys::{decode_hex_32, encode_hex, load_authorized_keys};
use crate::packet::PacketType;
use crate::payload::{AuthChallenge, AuthResponse, AUTH_METHOD_ED25519, AUTH_METHOD_PASSWORD};
use crate::transport::{read_raw_frame, write_raw_frame};

const TRANSCRIPT_DOMAIN_V1: &[u8; 8] = b"yukon-v1";
const TRANSCRIPT_DOMAIN_V2: &[u8; 8] = b"yukon-v2";
const PSK_DOMAIN: &[u8] = b"yukon-psk-v1";
/// Prefix used when storing a pre-derived password PSK in configuration files.
pub const PASSWORD_PSK_PREFIX: &str = "psk:";
const INFO_PROOF_PREFIX: &[u8] = b"proof";
const INFO_RESPONDER_TO_INITIATOR: &[u8] = b"r2i";
const INFO_INITIATOR_TO_RESPONDER: &[u8] = b"i2r";

/// Default responder-side delay applied after a failed password attempt to throttle brute-force attacks.
pub const DEFAULT_AUTH_FAILURE_DELAY: Duration = Duration::from_millis(500);

/// Source of authorized Ed25519 public keys for responder authentication.
#[derive(Debug, Clone)]
pub enum AuthorizedKeysSource {
    /// Fixed in-memory allowlist of 32-byte Ed25519 public keys.
    InMemory(HashSet<[u8; 32]>),
    /// Path to an `authorized_keys` file reloaded on every incoming handshake.
    File(PathBuf),
}

impl AuthorizedKeysSource {
    pub fn resolve(&self) -> Result<HashSet<[u8; 32]>, ProtoError> {
        match self {
            Self::InMemory(set) => Ok(set.clone()),
            Self::File(path) => {
                if path.exists() {
                    load_authorized_keys(path)
                } else {
                    Ok(HashSet::new())
                }
            }
        }
    }
}

/// Host authentication policy configuring password and/or OpenSSH Ed25519 key authentication.
#[derive(Debug, Clone, Default)]
pub struct HostAuthPolicy {
    pub password: Option<String>,
    pub authorized_keys: Option<AuthorizedKeysSource>,
}

impl HostAuthPolicy {
    #[must_use]
    pub fn password_only(password: impl Into<String>) -> Self {
        Self {
            password: Some(password.into()),
            authorized_keys: None,
        }
    }

    #[must_use]
    pub fn keys_only(keys: HashSet<[u8; 32]>) -> Self {
        Self {
            password: None,
            authorized_keys: Some(AuthorizedKeysSource::InMemory(keys)),
        }
    }

    #[must_use]
    pub fn key_file_only(path: impl Into<PathBuf>) -> Self {
        Self {
            password: None,
            authorized_keys: Some(AuthorizedKeysSource::File(path.into())),
        }
    }

    #[must_use]
    pub fn dual(password: impl Into<String>, keys: AuthorizedKeysSource) -> Self {
        Self {
            password: Some(password.into()),
            authorized_keys: Some(keys),
        }
    }

    /// Returns the bitmask of `AUTH_METHOD_*` flags advertised in `AuthChallenge`.
    #[must_use]
    pub fn auth_methods(&self) -> u8 {
        let mut flags = 0u8;
        if self.authorized_keys.is_some() {
            flags |= AUTH_METHOD_ED25519;
        }
        if self.password.is_some() {
            flags |= AUTH_METHOD_PASSWORD;
        }
        flags
    }
}

/// Identity established for an authenticated viewer session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerIdentity {
    Ed25519([u8; 32]),
    Password,
}

fn build_ed25519_transcript(nonce: &[u8; 32], pub_r: &[u8; 32], pub_i: &[u8; 32]) -> [u8; 104] {
    let mut transcript = [0u8; 104];
    transcript[0..8].copy_from_slice(TRANSCRIPT_DOMAIN_V1);
    transcript[8..40].copy_from_slice(nonce);
    transcript[40..72].copy_from_slice(pub_r);
    transcript[72..104].copy_from_slice(pub_i);
    transcript
}

fn build_password_transcript(nonce: &[u8; 32], pub_r: &[u8; 32], pub_i: &[u8; 32]) -> [u8; 105] {
    let mut transcript = [0u8; 105];
    transcript[0..8].copy_from_slice(TRANSCRIPT_DOMAIN_V2);
    transcript[8] = AUTH_METHOD_PASSWORD;
    transcript[9..41].copy_from_slice(nonce);
    transcript[41..73].copy_from_slice(pub_r);
    transcript[73..105].copy_from_slice(pub_i);
    transcript
}

/// Derives the 32-byte protocol PSK from a plaintext viewer password.
#[must_use]
pub fn derive_password_psk(password: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(PSK_DOMAIN);
    hasher.update(password.as_bytes());
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

/// Encodes a viewer password as `psk:<64-hex>` for safe storage in configuration files.
///
/// If `password` is already a valid `psk:<64-hex>` string, it is returned normalized as-is.
#[must_use]
pub fn encode_password_psk(password: &str) -> String {
    if let Some(hex) = password.strip_prefix(PASSWORD_PSK_PREFIX) {
        if let Ok(bytes) = decode_hex_32(hex) {
            return format!("{PASSWORD_PSK_PREFIX}{}", encode_hex(&bytes));
        }
    }
    format!(
        "{PASSWORD_PSK_PREFIX}{}",
        encode_hex(&derive_password_psk(password))
    )
}

/// Resolves either a plaintext password or a stored `psk:<64-hex>` string into the 32-byte PSK.
pub fn resolve_password_psk(raw: &str) -> Result<[u8; 32], ProtoError> {
    if let Some(hex) = raw.strip_prefix(PASSWORD_PSK_PREFIX) {
        decode_hex_32(hex)
    } else {
        Ok(derive_password_psk(raw))
    }
}

fn derive_psk(password: &str) -> [u8; 32] {
    derive_password_psk(password)
}

fn derive_directional_keys(
    ikm: &[u8],
    nonce: &[u8; 32],
) -> Result<([u8; 32], [u8; 32]), ProtoError> {
    let hk = Hkdf::<Sha256>::new(Some(nonce), ikm);
    let mut r2i = [0u8; 32];
    let mut i2r = [0u8; 32];
    hk.expand(INFO_RESPONDER_TO_INITIATOR, &mut r2i)
        .map_err(|_| ProtoError::EncryptionFailed)?;
    hk.expand(INFO_INITIATOR_TO_RESPONDER, &mut i2r)
        .map_err(|_| ProtoError::EncryptionFailed)?;
    Ok((r2i, i2r))
}

struct PasswordSessionMaterial {
    proof: [u8; 32],
    r2i: [u8; 32],
    i2r: [u8; 32],
}

fn derive_password_proof_and_keys(
    shared_secret: &[u8; 32],
    psk: &[u8; 32],
    nonce: &[u8; 32],
    pub_r: &[u8; 32],
    pub_i: &[u8; 32],
) -> Result<PasswordSessionMaterial, ProtoError> {
    let mut ikm = [0u8; 64];
    ikm[0..32].copy_from_slice(shared_secret);
    ikm[32..64].copy_from_slice(psk);

    let transcript = build_password_transcript(nonce, pub_r, pub_i);
    let mut proof_info = Vec::with_capacity(INFO_PROOF_PREFIX.len() + transcript.len());
    proof_info.extend_from_slice(INFO_PROOF_PREFIX);
    proof_info.extend_from_slice(&transcript);

    let hk = Hkdf::<Sha256>::new(Some(nonce), &ikm);
    let mut proof = [0u8; 32];
    let mut r2i = [0u8; 32];
    let mut i2r = [0u8; 32];
    hk.expand(&proof_info, &mut proof)
        .map_err(|_| ProtoError::EncryptionFailed)?;
    hk.expand(INFO_RESPONDER_TO_INITIATOR, &mut r2i)
        .map_err(|_| ProtoError::EncryptionFailed)?;
    hk.expand(INFO_INITIATOR_TO_RESPONDER, &mut i2r)
        .map_err(|_| ProtoError::EncryptionFailed)?;
    Ok(PasswordSessionMaterial { proof, r2i, i2r })
}

fn ct_eq_32(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for idx in 0..32 {
        diff |= a[idx] ^ b[idx];
    }
    diff == 0
}

/// Reads the initial `AuthChallenge` packet sent by a responder.
pub async fn read_auth_challenge<S>(stream: &mut S) -> Result<AuthChallenge, ProtoError>
where
    S: AsyncRead + Unpin,
{
    let (header, body) = read_raw_frame(stream).await?;
    if header.msg_type != PacketType::AuthChallenge {
        return Err(ProtoError::UnexpectedPacket {
            expected: PacketType::AuthChallenge,
            actual: header.msg_type,
        });
    }
    AuthChallenge::decode(&body)
}

/// Runs the responder side of the dual-method (Ed25519 and/or Password) E2E handshake.
pub async fn accept_handshake_with_policy<S>(
    mut stream: S,
    policy: &HostAuthPolicy,
    failure_delay: Duration,
) -> Result<(EncryptedStream<S>, PeerIdentity), ProtoError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let auth_methods = policy.auth_methods();
    if auth_methods == 0 {
        return Err(ProtoError::UnauthorizedPeer);
    }

    let mut nonce = [0u8; 32];
    OsRng.fill_bytes(&mut nonce);

    let secret_r = EphemeralSecret::random_from_rng(OsRng);
    let pub_r = PublicKey::from(&secret_r).to_bytes();

    let challenge = AuthChallenge {
        nonce,
        ephemeral_x25519: pub_r,
        auth_methods,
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

    match response {
        AuthResponse::Ed25519 {
            ed25519_pub,
            ephemeral_x25519,
            signature,
        } => {
            let Some(keys_source) = &policy.authorized_keys else {
                return Err(ProtoError::UnauthorizedPeer);
            };
            let allowed = keys_source.resolve()?;
            if !allowed.contains(&ed25519_pub) {
                return Err(ProtoError::UnauthorizedPeer);
            }

            let verifying_key = VerifyingKey::from_bytes(&ed25519_pub)
                .map_err(|_| ProtoError::AuthenticationFailed)?;
            let sig = Signature::from_bytes(&signature);
            let transcript = build_ed25519_transcript(&nonce, &pub_r, &ephemeral_x25519);
            verifying_key
                .verify_strict(&transcript, &sig)
                .map_err(|_| ProtoError::AuthenticationFailed)?;

            let shared = secret_r.diffie_hellman(&PublicKey::from(ephemeral_x25519));
            let (r2i_key, i2r_key) = derive_directional_keys(shared.as_bytes(), &nonce)?;

            Ok((
                EncryptedStream::new(stream, &r2i_key, &i2r_key),
                PeerIdentity::Ed25519(ed25519_pub),
            ))
        }
        AuthResponse::Password {
            ephemeral_x25519,
            proof,
        } => {
            let Some(expected_password) = &policy.password else {
                if !failure_delay.is_zero() {
                    tokio::time::sleep(failure_delay).await;
                }
                return Err(ProtoError::UnauthorizedPeer);
            };

            let psk = resolve_password_psk(expected_password)
                .map_err(|_| ProtoError::AuthenticationFailed)?;
            let shared = secret_r.diffie_hellman(&PublicKey::from(ephemeral_x25519));
            let material = derive_password_proof_and_keys(
                shared.as_bytes(),
                &psk,
                &nonce,
                &pub_r,
                &ephemeral_x25519,
            )?;

            if !ct_eq_32(&proof, &material.proof) {
                if !failure_delay.is_zero() {
                    tokio::time::sleep(failure_delay).await;
                }
                return Err(ProtoError::AuthenticationFailed);
            }

            Ok((
                EncryptedStream::new(stream, &material.r2i, &material.i2r),
                PeerIdentity::Password,
            ))
        }
    }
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
        auth_methods: AUTH_METHOD_ED25519,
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
    let AuthResponse::Ed25519 {
        ed25519_pub,
        ephemeral_x25519,
        signature,
    } = AuthResponse::decode(&body)?
    else {
        return Err(ProtoError::UnauthorizedPeer);
    };

    if let Some(allowed) = authorized_keys {
        if !allowed.contains(&ed25519_pub) {
            return Err(ProtoError::UnauthorizedPeer);
        }
    }

    let verifying_key =
        VerifyingKey::from_bytes(&ed25519_pub).map_err(|_| ProtoError::AuthenticationFailed)?;
    let sig = Signature::from_bytes(&signature);
    let transcript = build_ed25519_transcript(&nonce, &pub_r, &ephemeral_x25519);
    verifying_key
        .verify_strict(&transcript, &sig)
        .map_err(|_| ProtoError::AuthenticationFailed)?;

    let shared = secret_r.diffie_hellman(&PublicKey::from(ephemeral_x25519));
    let (r2i_key, i2r_key) = derive_directional_keys(shared.as_bytes(), &nonce)?;

    Ok((
        EncryptedStream::new(stream, &r2i_key, &i2r_key),
        ed25519_pub,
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
    let challenge = read_auth_challenge(&mut stream).await?;
    complete_initiator_handshake(stream, challenge, signing_key).await
}

/// Completes the initiator side of the Ed25519 handshake after `AuthChallenge` has already been read.
pub async fn complete_initiator_handshake<S>(
    mut stream: S,
    challenge: AuthChallenge,
    signing_key: &SigningKey,
) -> Result<EncryptedStream<S>, ProtoError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    if !challenge.supports_ed25519() {
        return Err(ProtoError::UnauthorizedPeer);
    }

    let secret_i = EphemeralSecret::random_from_rng(OsRng);
    let pub_i = PublicKey::from(&secret_i).to_bytes();

    let transcript =
        build_ed25519_transcript(&challenge.nonce, &challenge.ephemeral_x25519, &pub_i);
    let signature = signing_key.sign(&transcript);

    let response = AuthResponse::Ed25519 {
        ed25519_pub: signing_key.verifying_key().to_bytes(),
        ephemeral_x25519: pub_i,
        signature: signature.to_bytes(),
    };
    write_raw_frame(&mut stream, PacketType::AuthResponse, 0, &response.encode()).await?;

    let shared = secret_i.diffie_hellman(&PublicKey::from(challenge.ephemeral_x25519));
    let (r2i_key, i2r_key) = derive_directional_keys(shared.as_bytes(), &challenge.nonce)?;

    Ok(EncryptedStream::new(stream, &i2r_key, &r2i_key))
}

/// Runs the initiator side of the X25519+PSK password authenticated handshake.
pub async fn initiate_handshake_password<S>(
    mut stream: S,
    password: &str,
) -> Result<EncryptedStream<S>, ProtoError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let challenge = read_auth_challenge(&mut stream).await?;
    complete_initiator_password_handshake(stream, challenge, password).await
}

/// Completes the initiator side of the password handshake after `AuthChallenge` has already been read.
pub async fn complete_initiator_password_handshake<S>(
    mut stream: S,
    challenge: AuthChallenge,
    password: &str,
) -> Result<EncryptedStream<S>, ProtoError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    if !challenge.supports_password() {
        return Err(ProtoError::UnauthorizedPeer);
    }

    let secret_i = EphemeralSecret::random_from_rng(OsRng);
    let pub_i = PublicKey::from(&secret_i).to_bytes();

    let psk = derive_psk(password);
    let shared = secret_i.diffie_hellman(&PublicKey::from(challenge.ephemeral_x25519));
    let material = derive_password_proof_and_keys(
        shared.as_bytes(),
        &psk,
        &challenge.nonce,
        &challenge.ephemeral_x25519,
        &pub_i,
    )?;

    let response = AuthResponse::Password {
        ephemeral_x25519: pub_i,
        proof: material.proof,
    };
    write_raw_frame(&mut stream, PacketType::AuthResponse, 0, &response.encode()).await?;

    Ok(EncryptedStream::new(stream, &material.i2r, &material.r2i))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::time::{Duration, Instant};

    use ed25519_dalek::SigningKey;
    use rand::rngs::OsRng;
    use tokio::net::{TcpListener, TcpStream};

    use super::{
        accept_handshake, accept_handshake_with_policy, initiate_handshake,
        initiate_handshake_password, AuthorizedKeysSource, HostAuthPolicy, PeerIdentity,
    };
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

        let forged = AuthResponse::Ed25519 {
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

    #[tokio::test]
    async fn test_password_handshake_success_and_encrypted_roundtrip() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let policy = HostAuthPolicy::password_only("k7m2-p9x4");

        let server = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            configure_socket(&sock).unwrap();
            let (mut enc, identity) = accept_handshake_with_policy(sock, &policy, Duration::ZERO)
                .await
                .unwrap();
            assert_eq!(identity, PeerIdentity::Password);

            let (hdr, msg) = enc.recv_packet().await.unwrap();
            assert_eq!(hdr.msg_type, PacketType::Ping);
            assert_eq!(msg, b"ping-pw");

            enc.send_packet(PacketType::Pong, 99, b"pong-pw")
                .await
                .unwrap();
        });

        let sock = TcpStream::connect(addr).await.unwrap();
        configure_socket(&sock).unwrap();
        let mut enc = initiate_handshake_password(sock, "k7m2-p9x4")
            .await
            .unwrap();

        enc.send_packet(PacketType::Ping, 10, b"ping-pw")
            .await
            .unwrap();
        let (hdr, reply) = enc.recv_packet().await.unwrap();
        assert_eq!(hdr.msg_type, PacketType::Pong);
        assert_eq!(hdr.timestamp_us, 99);
        assert_eq!(reply, b"pong-pw");

        server.await.unwrap();
    }

    #[tokio::test]
    async fn test_password_handshake_rejects_wrong_password() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let policy = HostAuthPolicy::password_only("correct-secret");
        let delay = Duration::from_millis(40);

        let server = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            let started = Instant::now();
            let res = accept_handshake_with_policy(sock, &policy, delay).await;
            (res, started.elapsed())
        });

        let sock = TcpStream::connect(addr).await.unwrap();
        let _ = initiate_handshake_password(sock, "wrong-secret").await;

        let (res, elapsed) = server.await.unwrap();
        assert!(matches!(res, Err(ProtoError::AuthenticationFailed)));
        assert!(
            elapsed >= Duration::from_millis(30),
            "expected failure delay on wrong password, got {elapsed:?}"
        );
    }

    #[tokio::test]
    async fn test_dual_policy_accepts_both_ed25519_and_password() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let viewer_key = SigningKey::generate(&mut OsRng);
        let viewer_pub = viewer_key.verifying_key().to_bytes();
        let mut allowed = HashSet::new();
        allowed.insert(viewer_pub);
        let policy = HostAuthPolicy::dual("dual-pass", AuthorizedKeysSource::InMemory(allowed));

        let server = tokio::spawn(async move {
            // Connection 1: Ed25519 viewer
            let (s1, _) = listener.accept().await.unwrap();
            let (mut enc1, id1) = accept_handshake_with_policy(s1, &policy, Duration::ZERO)
                .await
                .unwrap();
            assert_eq!(id1, PeerIdentity::Ed25519(viewer_pub));
            let (_, msg1) = enc1.recv_packet().await.unwrap();
            assert_eq!(msg1, b"via-ssh-key");

            // Connection 2: Password viewer
            let (s2, _) = listener.accept().await.unwrap();
            let (mut enc2, id2) = accept_handshake_with_policy(s2, &policy, Duration::ZERO)
                .await
                .unwrap();
            assert_eq!(id2, PeerIdentity::Password);
            let (_, msg2) = enc2.recv_packet().await.unwrap();
            assert_eq!(msg2, b"via-password");
        });

        let c1 = TcpStream::connect(addr).await.unwrap();
        let mut enc1 = initiate_handshake(c1, &viewer_key).await.unwrap();
        enc1.send_packet(PacketType::Ping, 1, b"via-ssh-key")
            .await
            .unwrap();

        let c2 = TcpStream::connect(addr).await.unwrap();
        let mut enc2 = initiate_handshake_password(c2, "dual-pass").await.unwrap();
        enc2.send_packet(PacketType::Ping, 2, b"via-password")
            .await
            .unwrap();

        server.await.unwrap();
    }

    #[tokio::test]
    async fn test_password_handshake_accepts_encoded_psk_policy() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let encoded = super::encode_password_psk("classroom-pass");
        assert!(encoded.starts_with(super::PASSWORD_PSK_PREFIX));
        assert!(!encoded.contains("classroom-pass"));
        // Re-encoding an already encoded PSK is idempotent.
        assert_eq!(super::encode_password_psk(&encoded), encoded);

        let policy = HostAuthPolicy::password_only(encoded);
        let server = tokio::spawn(async move {
            let (s, _) = listener.accept().await.unwrap();
            let (mut enc, id) = accept_handshake_with_policy(s, &policy, Duration::ZERO)
                .await
                .unwrap();
            assert_eq!(id, PeerIdentity::Password);
            let (_, msg) = enc.recv_packet().await.unwrap();
            assert_eq!(msg, b"psk-ok");
        });

        let c = TcpStream::connect(addr).await.unwrap();
        let mut enc = initiate_handshake_password(c, "classroom-pass")
            .await
            .unwrap();
        enc.send_packet(PacketType::Ping, 1, b"psk-ok")
            .await
            .unwrap();

        server.await.unwrap();
    }
}
