use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

pub use ed25519_dalek::{SigningKey, VerifyingKey};
use rand::rngs::OsRng;

use crate::error::ProtoError;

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

/// Loads `<dir>/<name>.key` (32-byte raw seed or 64-char hex) or generates a new Ed25519 keypair,
/// writing `<name>.key` (`0600` on Unix) and `<name>.pub` (lowercase hex + newline).
pub fn load_or_generate_keypair(dir: &Path, name: &str) -> Result<SigningKey, ProtoError> {
    let key_path = dir.join(format!("{name}.key"));
    let pub_path = dir.join(format!("{name}.pub"));

    if key_path.exists() {
        let raw = fs::read(&key_path)?;
        let seed: [u8; 32] = if raw.len() == 32 {
            let mut arr = [0u8; 32];
            arr.copy_from_slice(&raw);
            arr
        } else {
            let text = std::str::from_utf8(&raw).map_err(|_| {
                ProtoError::InvalidKeyFile("private key file must be 32 raw bytes or hex")
            })?;
            decode_hex_32(text)?
        };
        let signing_key = SigningKey::from_bytes(&seed);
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

/// Parses an `authorized_keys`-style file containing one 64-char hex Ed25519 public key per line.
/// Empty lines and lines starting with `#` are ignored.
pub fn load_authorized_keys(path: &Path) -> Result<HashSet<[u8; 32]>, ProtoError> {
    let contents = fs::read_to_string(path)?;
    let mut keys = HashSet::new();

    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let token = trimmed
            .split_whitespace()
            .next()
            .ok_or(ProtoError::InvalidKeyFile("empty key entry"))?;
        let pub_bytes = decode_hex_32(token)?;
        // Validate that the bytes decode to a valid Ed25519 public key.
        VerifyingKey::from_bytes(&pub_bytes)
            .map_err(|_| ProtoError::InvalidKeyFile("invalid Ed25519 public key point"))?;
        keys.insert(pub_bytes);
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

    use super::{encode_hex, load_authorized_keys, load_or_generate_keypair};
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
}
