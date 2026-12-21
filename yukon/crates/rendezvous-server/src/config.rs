use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::PathBuf;

use proto::{load_authorized_keys, ProtoError};

pub const USAGE: &str = "\
rendezvous-server - Yukon rendezvous registry and zero-copy relay

USAGE:
    rendezvous-server --bind <ip:port> [--auth-hosts <file>]

OPTIONS:
    --bind <ip:port>       Local address to listen on (required)
    --auth-hosts <file>    Path to authorized host Ed25519 public keys
    -h, --help             Print help information
    -V, --version          Print version information
";

/// Parsed CLI configuration for `rendezvous-server`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerConfig {
    pub bind: SocketAddr,
    pub auth_hosts: Option<PathBuf>,
}

/// Top-level CLI outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliAction {
    Help,
    Version,
    Run(ServerConfig),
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

    let mut bind: Option<SocketAddr> = None;
    let mut auth_hosts: Option<PathBuf> = None;

    let mut i = 0;
    while i < items.len() {
        match items[i].as_str() {
            "--bind" => {
                let val = next_value(&items, &mut i, "--bind")?;
                bind = Some(
                    val.parse::<SocketAddr>()
                        .map_err(|e| format!("invalid --bind address '{val}': {e}"))?,
                );
            }
            "--auth-hosts" => {
                let val = next_value(&items, &mut i, "--auth-hosts")?;
                auth_hosts = Some(PathBuf::from(val));
            }
            other => {
                return Err(format!("unknown argument: {other}"));
            }
        }
        i += 1;
    }

    let bind = bind.ok_or_else(|| "missing required option --bind <ip:port>".to_owned())?;

    Ok(CliAction::Run(ServerConfig { bind, auth_hosts }))
}

fn next_value<'a>(items: &'a [String], index: &mut usize, flag: &str) -> Result<&'a str, String> {
    *index += 1;
    items
        .get(*index)
        .map(String::as_str)
        .ok_or_else(|| format!("missing value for {flag}"))
}

/// Loads the optional `--auth-hosts` allowlist file into a set of 32-byte Ed25519 public keys.
pub fn load_auth_hosts(config: &ServerConfig) -> Result<Option<HashSet<[u8; 32]>>, ProtoError> {
    match &config.auth_hosts {
        Some(path) => Ok(Some(load_authorized_keys(path)?)),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use proto::{encode_hex, load_or_generate_keypair};

    use super::{load_auth_hosts, parse_args, CliAction};

    fn unique_temp_dir(label: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("yukon_rdv_cfg_{label}_{}_{id}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn test_parse_cli_bind_and_optional_auth_hosts() {
        let action = parse_args(["--bind", "0.0.0.0:21116"]).unwrap();
        let CliAction::Run(cfg) = action else {
            panic!("expected Run action");
        };
        assert_eq!(cfg.bind, "0.0.0.0:21116".parse().unwrap());
        assert_eq!(cfg.auth_hosts, None);

        let action = parse_args([
            "--bind",
            "127.0.0.1:21116",
            "--auth-hosts",
            "/etc/yukon/hosts.pub",
        ])
        .unwrap();
        let CliAction::Run(cfg) = action else {
            panic!("expected Run action");
        };
        assert_eq!(cfg.bind, "127.0.0.1:21116".parse().unwrap());
        assert_eq!(cfg.auth_hosts, Some(PathBuf::from("/etc/yukon/hosts.pub")));
    }

    #[test]
    fn test_parse_cli_rejects_missing_or_invalid_args() {
        assert!(parse_args(["--auth-hosts", "hosts.pub"]).is_err());
        assert!(parse_args(["--bind"]).is_err());
        assert!(parse_args(["--bind", "bad-addr"]).is_err());
        assert!(parse_args(["--unknown"]).is_err());
    }

    #[test]
    fn test_load_auth_hosts_parses_ed25519_keys() {
        let dir = unique_temp_dir("auth_hosts");
        let host_key = load_or_generate_keypair(&dir, "host").unwrap();
        let list_path = dir.join("auth_hosts");
        fs::write(
            &list_path,
            format!("{}\n", encode_hex(host_key.verifying_key().as_bytes())),
        )
        .unwrap();

        let CliAction::Run(cfg) = parse_args([
            "--bind",
            "127.0.0.1:21116",
            "--auth-hosts",
            list_path.to_str().unwrap(),
        ])
        .unwrap() else {
            panic!("expected Run action");
        };

        let keys = load_auth_hosts(&cfg).unwrap().unwrap();
        assert_eq!(keys.len(), 1);
        assert!(keys.contains(host_key.verifying_key().as_bytes()));

        fs::remove_dir_all(&dir).unwrap();
    }
}
