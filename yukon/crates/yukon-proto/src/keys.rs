use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

pub use ed25519_dalek::{SigningKey, VerifyingKey};
use rand::rngs::OsRng;
use rand::RngCore;
use ssh_key::private::KeypairData;
use ssh_key::public::KeyData;
use ssh_key::{PrivateKey as OpenSshPrivateKey, PublicKey as OpenSshPublicKey};

use crate::error::ProtoError;

const SESSION_PASSWORD_ALPHABET: &[u8; 32] = b"abcdefghijkmnpqrstuvwxyz23456789";

/// Encodes bytes as lowercase hexadecimal.
#[must_use]
pub fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

/// Decodes a 64-character hexadecimal string into a 32-byte array.
pub fn decode_hex_32(input: &str) -> Result<[u8; 32], ProtoError> {
    let trimmed = input.trim();
    if trimmed.len() != 64 {
        return Err(ProtoError::InvalidKeyFile(
            "expected 64 hex characters for 32-byte key",
        ));
    }
    let bytes = trimmed.as_bytes();
    let mut out = [0u8; 32];
    for (idx, chunk) in bytes.as_chunks::<2>().0.iter().enumerate() {
        let hi = hex_nibble(chunk[0])?;
        let lo = hex_nibble(chunk[1])?;
        out[idx] = (hi << 4) | lo;
    }
    Ok(out)
}

fn hex_nibble(byte: u8) -> Result<u8, ProtoError> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(ProtoError::InvalidKeyFile("invalid hex character")),
    }
}

fn write_secret_file(path: &Path, bytes: &[u8]) -> Result<(), ProtoError> {
    let mut opts = OpenOptions::new();
    opts.write(true).create(true).truncate(true);

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }

    let mut file = opts.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }

    Ok(())
}

/// Resolves the user's default `.ssh` directory (`$HOME/.ssh` on Unix, `%USERPROFILE%\.ssh` on Windows).
#[must_use]
pub fn default_ssh_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"));
    #[cfg(not(windows))]
    let home = std::env::var_os("HOME");

    home.filter(|value| !value.is_empty())
        .map(|value| PathBuf::from(value).join(".ssh"))
}

/// Generates an ephemeral 8-character session password formatted as `xxxx-xxxx`.
#[must_use]
pub fn generate_session_password() -> String {
    let mut random = [0u8; 8];
    OsRng.fill_bytes(&mut random);

    let mut out = String::with_capacity(9);
    for (idx, byte) in random.iter().enumerate() {
        if idx == 4 {
            out.push('-');
        }
        let ch = SESSION_PASSWORD_ALPHABET[usize::from(byte & 0x1F)] as char;
        out.push(ch);
    }
    out
}

fn parse_raw_or_hex_signing_key(raw: &[u8]) -> Result<SigningKey, ProtoError> {
    let seed: [u8; 32] = if raw.len() == 32 {
        let mut arr = [0u8; 32];
        arr.copy_from_slice(raw);
        arr
    } else {
        let text = std::str::from_utf8(raw).map_err(|_| {
            ProtoError::InvalidKeyFile("private key file must be OpenSSH, 32 raw bytes, or hex")
        })?;
        decode_hex_32(text)?
    };
    Ok(SigningKey::from_bytes(&seed))
}

/// Loads an OpenSSH Ed25519 private key (plain or passphrase-encrypted) or a legacy 32-byte raw/hex key file.
pub fn load_ssh_private_key(
    path: &Path,
    passphrase: Option<&str>,
) -> Result<SigningKey, ProtoError> {
    let raw = fs::read(path)?;
    if let Ok(text) = std::str::from_utf8(&raw) {
        if text.contains("BEGIN OPENSSH PRIVATE KEY") {
            let private_key = OpenSshPrivateKey::from_openssh(text)
                .map_err(|_| ProtoError::InvalidKeyFile("invalid OpenSSH private key"))?;
            let decrypted = if private_key.is_encrypted() {
                let secret = passphrase.ok_or(ProtoError::PassphraseRequired)?;
                private_key
                    .decrypt(secret)
                    .map_err(|_| ProtoError::AuthenticationFailed)?
            } else {
                private_key
            };
            return match decrypted.key_data() {
                KeypairData::Ed25519(kp) => Ok(SigningKey::from_bytes(&kp.private.to_bytes())),
                _ => Err(ProtoError::InvalidKeyFile(
                    "SSH private key must use Ed25519",
                )),
            };
        }
    }

    parse_raw_or_hex_signing_key(&raw)
}

/// Loads `<dir>/<name>.key` (32-byte raw seed or 64-char hex) or generates a new Ed25519 keypair,
/// writing `<name>.key` (`0600` on Unix) and `<name>.pub` (lowercase hex + newline).
pub fn load_or_generate_keypair(dir: &Path, name: &str) -> Result<SigningKey, ProtoError> {
    let key_path = dir.join(format!("{name}.key"));
    let pub_path = dir.join(format!("{name}.pub"));

    if key_path.exists() {
        let raw = fs::read(&key_path)?;
        let signing_key = parse_raw_or_hex_signing_key(&raw)?;
        if !pub_path.exists() {
            let pub_hex = format!("{}\n", encode_hex(signing_key.verifying_key().as_bytes()));
            fs::write(&pub_path, pub_hex)?;
        }
        return Ok(signing_key);
    }

    fs::create_dir_all(dir)?;
    let signing_key = SigningKey::generate(&mut OsRng);
    write_secret_file(&key_path, &signing_key.to_bytes())?;
    let pub_hex = format!("{}\n", encode_hex(signing_key.verifying_key().as_bytes()));
    fs::write(&pub_path, pub_hex)?;
    Ok(signing_key)
}

fn is_skipped_openssh_algorithm(token: &str) -> bool {
    matches!(token, "ssh-rsa" | "ssh-dss")
        || token.starts_with("ecdsa-sha2-")
        || token.starts_with("sk-")
        || token.ends_with("-cert-v01@openssh.com")
}

fn find_openssh_algorithm_slice(line: &str) -> Option<(&str, &str)> {
    // OpenSSH authorized_keys lines are either `<alg> <base64> [comment]`
    // or `<options> <alg> <base64> [comment]`, where `<options>` may contain quoted spaces.
    let mut in_quotes = false;
    let mut escaped = false;
    let mut token_start: Option<usize> = None;
    let mut token_index = 0usize;

    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_quotes => escaped = true,
            '"' => {
                in_quotes = !in_quotes;
                if token_start.is_none() {
                    token_start = Some(idx);
                }
            }
            c if c.is_whitespace() && !in_quotes => {
                if let Some(start) = token_start.take() {
                    let token = &line[start..idx];
                    if token == "ssh-ed25519" || is_skipped_openssh_algorithm(token) {
                        return Some((token, &line[start..]));
                    }
                    token_index += 1;
                    if token_index >= 2 {
                        return None;
                    }
                }
            }
            _ => {
                if token_start.is_none() {
                    token_start = Some(idx);
                }
            }
        }
    }

    if let Some(start) = token_start {
        let token = &line[start..];
        if token == "ssh-ed25519" || is_skipped_openssh_algorithm(token) {
            return Some((token, &line[start..]));
        }
    }
    None
}

fn parse_authorized_key_line(trimmed: &str) -> Result<Option<[u8; 32]>, ProtoError> {
    if let Some((alg, key_slice)) = find_openssh_algorithm_slice(trimmed) {
        if is_skipped_openssh_algorithm(alg) {
            return Ok(None);
        }
        let pub_key = OpenSshPublicKey::from_openssh(key_slice)
            .map_err(|_| ProtoError::InvalidKeyFile("invalid OpenSSH ssh-ed25519 public key"))?;
        return match pub_key.key_data() {
            KeyData::Ed25519(pk) => {
                VerifyingKey::from_bytes(&pk.0)
                    .map_err(|_| ProtoError::InvalidKeyFile("invalid Ed25519 public key point"))?;
                Ok(Some(pk.0))
            }
            _ => Ok(None),
        };
    }

    let token = trimmed
        .split_whitespace()
        .next()
        .ok_or(ProtoError::InvalidKeyFile("empty key entry"))?;
    let pub_bytes = decode_hex_32(token)?;
    VerifyingKey::from_bytes(&pub_bytes)
        .map_err(|_| ProtoError::InvalidKeyFile("invalid Ed25519 public key point"))?;
    Ok(Some(pub_bytes))
}

/// Parses an `authorized_keys`-style file containing OpenSSH `ssh-ed25519` lines and/or legacy
/// 64-char hex Ed25519 public keys (one per line). Empty lines, `#` comments, and non-Ed25519
/// OpenSSH key types (such as `ssh-rsa` or `ecdsa-sha2-*`) are ignored.
pub fn load_authorized_keys(path: &Path) -> Result<HashSet<[u8; 32]>, ProtoError> {
    let contents = fs::read_to_string(path)?;
    let mut keys = HashSet::new();

    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(pub_bytes) = parse_authorized_key_line(trimmed)? {
            keys.insert(pub_bytes);
        }
    }

    Ok(keys)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use ed25519_dalek::SigningKey;
    use rand::rngs::OsRng;
    use ssh_key::{Algorithm, LineEnding, PrivateKey as OpenSshPrivateKey};

    use super::{
        encode_hex, generate_session_password, load_authorized_keys, load_or_generate_keypair,
        load_ssh_private_key, SESSION_PASSWORD_ALPHABET,
    };
    use crate::error::ProtoError;

    fn unique_temp_dir(label: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "yukon_proto_keys_{label}_{}_{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn test_keypair_generate_and_reload() {
        let dir = unique_temp_dir("roundtrip");
        let generated = load_or_generate_keypair(&dir, "host").unwrap();

        let key_path = dir.join("host.key");
        let pub_path = dir.join("host.pub");
        assert!(key_path.exists());
        assert!(pub_path.exists());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&key_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let pub_contents = fs::read_to_string(&pub_path).unwrap();
        assert_eq!(
            pub_contents,
            format!("{}\n", encode_hex(generated.verifying_key().as_bytes()))
        );

        let reloaded = load_or_generate_keypair(&dir, "host").unwrap();
        assert_eq!(reloaded.to_bytes(), generated.to_bytes());
        assert_eq!(
            reloaded.verifying_key().to_bytes(),
            generated.verifying_key().to_bytes()
        );

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn test_authorized_keys_parsing() {
        let dir = unique_temp_dir("authkeys");
        let auth_path = dir.join("authorized_keys");

        let k1 = SigningKey::generate(&mut OsRng).verifying_key().to_bytes();
        let k2 = SigningKey::generate(&mut OsRng).verifying_key().to_bytes();

        let content = format!(
            "# Yukon authorized viewers\n\n{}\n{} viewer-laptop\n",
            encode_hex(&k1),
            encode_hex(&k2)
        );
        fs::write(&auth_path, content).unwrap();

        let loaded = load_authorized_keys(&auth_path).unwrap();
        assert_eq!(loaded.len(), 2);
        assert!(loaded.contains(&k1));
        assert!(loaded.contains(&k2));

        // Malformed hex
        let bad_path = dir.join("bad_keys");
        fs::write(&bad_path, "not-valid-hex\n").unwrap();
        assert!(matches!(
            load_authorized_keys(&bad_path),
            Err(ProtoError::InvalidKeyFile(_))
        ));

        // Wrong length
        let short_path = dir.join("short_keys");
        fs::write(&short_path, "abcdef0123456789\n").unwrap();
        assert!(matches!(
            load_authorized_keys(&short_path),
            Err(ProtoError::InvalidKeyFile(_))
        ));

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn test_authorized_keys_parses_openssh_and_skips_rsa() {
        let dir = unique_temp_dir("openssh_auth");
        let auth_path = dir.join("authorized_keys");

        let ssh_priv1 = OpenSshPrivateKey::random(&mut OsRng, Algorithm::Ed25519).unwrap();
        let ssh_priv2 = OpenSshPrivateKey::random(&mut OsRng, Algorithm::Ed25519).unwrap();
        let ssh_pub1_bytes = ssh_priv1.public_key().key_data().ed25519().unwrap().0;
        let ssh_pub2_bytes = ssh_priv2.public_key().key_data().ed25519().unwrap().0;
        let ssh_pub1_line = ssh_priv1.public_key().to_openssh().unwrap();
        let ssh_pub2_line = ssh_priv2.public_key().to_openssh().unwrap();

        let hex_key = SigningKey::generate(&mut OsRng).verifying_key().to_bytes();

        let content = format!(
            "# Mixed ~/.ssh/authorized_keys\n\
             ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQC7fakeRsaKeyData user@legacy\n\
             ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAA fake@ecdsa\n\
             {ssh_pub1_line} carlos@laptop\n\
             no-pty,command=\"echo hi\" {ssh_pub2_line} restricted@box\n\
             {} legacy-hex\n",
            encode_hex(&hex_key)
        );
        fs::write(&auth_path, content).unwrap();

        let loaded = load_authorized_keys(&auth_path).unwrap();
        assert_eq!(loaded.len(), 3);
        assert!(loaded.contains(&ssh_pub1_bytes));
        assert!(loaded.contains(&ssh_pub2_bytes));
        assert!(loaded.contains(&hex_key));

        // Corrupted ssh-ed25519 entry must still fail.
        let bad_ssh = dir.join("bad_ssh");
        fs::write(&bad_ssh, "ssh-ed25519 not_valid_base64!!! bad@host\n").unwrap();
        assert!(matches!(
            load_authorized_keys(&bad_ssh),
            Err(ProtoError::InvalidKeyFile(_))
        ));

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn test_load_ssh_private_key_plain_and_encrypted() {
        let dir = unique_temp_dir("openssh_priv");
        let ssh_priv = OpenSshPrivateKey::random(&mut OsRng, Algorithm::Ed25519).unwrap();
        let expected_pub = ssh_priv.public_key().key_data().ed25519().unwrap().0;

        let plain_path = dir.join("id_ed25519");
        let plain_pem = ssh_priv.to_openssh(LineEnding::LF).unwrap();
        fs::write(&plain_path, plain_pem.as_bytes()).unwrap();

        let loaded_plain = load_ssh_private_key(&plain_path, None).unwrap();
        assert_eq!(loaded_plain.verifying_key().to_bytes(), expected_pub);

        let encrypted = ssh_priv.encrypt(&mut OsRng, "hunter2").unwrap();
        let enc_path = dir.join("id_ed25519_enc");
        let enc_pem = encrypted.to_openssh(LineEnding::LF).unwrap();
        fs::write(&enc_path, enc_pem.as_bytes()).unwrap();

        assert!(matches!(
            load_ssh_private_key(&enc_path, None),
            Err(ProtoError::PassphraseRequired)
        ));
        assert!(matches!(
            load_ssh_private_key(&enc_path, Some("wrong-pass")),
            Err(ProtoError::AuthenticationFailed)
        ));
        let loaded_enc = load_ssh_private_key(&enc_path, Some("hunter2")).unwrap();
        assert_eq!(loaded_enc.verifying_key().to_bytes(), expected_pub);

        // Legacy raw 32-byte key file compatibility.
        let legacy = load_or_generate_keypair(&dir, "legacy").unwrap();
        let loaded_legacy = load_ssh_private_key(&dir.join("legacy.key"), None).unwrap();
        assert_eq!(loaded_legacy.to_bytes(), legacy.to_bytes());

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn test_generate_session_password_format() {
        let p1 = generate_session_password();
        let p2 = generate_session_password();

        for pw in [&p1, &p2] {
            assert_eq!(pw.len(), 9);
            assert_eq!(pw.as_bytes()[4], b'-');
            for (idx, b) in pw.bytes().enumerate() {
                if idx != 4 {
                    assert!(
                        SESSION_PASSWORD_ALPHABET.contains(&b),
                        "unexpected char '{}' in session password",
                        b as char
                    );
                }
            }
        }
        assert_ne!(p1, p2);
    }
}
