use std::net::SocketAddr;
use std::path::PathBuf;

use proto::{load_or_generate_keypair, ProtoError, SigningKey};

pub const USAGE: &str = "\
remote-viewer - Yukon native remote desktop viewer

USAGE:
    remote-viewer --ip <ip:port> [--key-dir <dir>]

OPTIONS:
    --ip <ip:port>         Connect directly to a remote host (required)
    --key-dir <dir>        Directory for viewer.key / viewer.pub (default: .)
    -h, --help             Print help information
    -V, --version          Print version information
";

/// Parsed direct-mode configuration for `remote-viewer`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewerConfig {
    pub ip: SocketAddr,
    pub key_dir: PathBuf,
}

/// Top-level CLI outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliAction {
    Help,
    Version,
    Run(ViewerConfig),
}

/// Parses command-line arguments (excluding argv[0]).
pub fn parse_args<I, S>(args: I) -> Result<CliAction, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let items: Vec<String> = args.into_iter().map(|s| s.as_ref().to_owned()).collect();
    if items.is_empty() || items.iter().any(|a| a == "-h" || a == "--help") {
        return Ok(CliAction::Help);
    }
    if items.iter().any(|a| a == "-V" || a == "--version") {
        return Ok(CliAction::Version);
    }

    let mut ip: Option<SocketAddr> = None;
    let mut key_dir = PathBuf::from(".");

    let mut i = 0;
    while i < items.len() {
        match items[i].as_str() {
            "--ip" => {
                let val = next_value(&items, &mut i, "--ip")?;
                ip = Some(
                    val.parse::<SocketAddr>()
                        .map_err(|e| format!("invalid --ip address '{val}': {e}"))?,
                );
            }
            "--key-dir" => {
                let val = next_value(&items, &mut i, "--key-dir")?;
                key_dir = PathBuf::from(val);
            }
            other => {
                return Err(format!("unknown argument: {other}"));
            }
        }
        i += 1;
    }

    let ip = ip.ok_or_else(|| "missing required option --ip <ip:port>".to_owned())?;

    Ok(CliAction::Run(ViewerConfig { ip, key_dir }))
}

fn next_value<'a>(items: &'a [String], index: &mut usize, flag: &str) -> Result<&'a str, String> {
    *index += 1;
    items
        .get(*index)
        .map(String::as_str)
        .ok_or_else(|| format!("missing value for {flag}"))
}

/// Loads or generates `viewer.key` and `viewer.pub` inside `config.key_dir`.
pub fn load_identity(config: &ViewerConfig) -> Result<SigningKey, ProtoError> {
    load_or_generate_keypair(&config.key_dir, "viewer")
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{load_identity, parse_args, CliAction};

    fn unique_temp_dir(label: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "yukon_viewer_cfg_{label}_{}_{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn test_parse_direct_cli_ip_and_key_dir() {
        let action = parse_args(["--ip", "127.0.0.1:21118"]).unwrap();
        let CliAction::Run(cfg) = action else {
            panic!("expected Run action");
        };
        assert_eq!(cfg.ip, "127.0.0.1:21118".parse().unwrap());
        assert_eq!(cfg.key_dir, PathBuf::from("."));

        let action = parse_args(["--ip", "192.168.1.50:21118", "--key-dir", "/tmp/keys"]).unwrap();
        let CliAction::Run(cfg) = action else {
            panic!("expected Run action");
        };
        assert_eq!(cfg.ip, "192.168.1.50:21118".parse().unwrap());
        assert_eq!(cfg.key_dir, PathBuf::from("/tmp/keys"));
    }

    #[test]
    fn test_parse_rejects_missing_or_invalid_ip() {
        assert!(parse_args(["--key-dir", "/tmp/keys"]).is_err());
        assert!(parse_args(["--ip"]).is_err());
        assert!(parse_args(["--ip", "not-an-addr"]).is_err());
        assert!(parse_args(["--unknown"]).is_err());
    }

    #[test]
    fn test_load_identity_generates_and_reloads_viewer_keys() {
        let dir = unique_temp_dir("identity");
        let action = parse_args([
            "--ip",
            "127.0.0.1:21118",
            "--key-dir",
            dir.to_str().unwrap(),
        ])
        .unwrap();
        let CliAction::Run(cfg) = action else {
            panic!("expected Run action");
        };

        let first = load_identity(&cfg).unwrap();
        assert!(dir.join("viewer.key").exists());
        assert!(dir.join("viewer.pub").exists());

        let second = load_identity(&cfg).unwrap();
        assert_eq!(
            first.verifying_key().as_bytes(),
            second.verifying_key().as_bytes()
        );

        fs::remove_dir_all(&dir).unwrap();
    }
}
