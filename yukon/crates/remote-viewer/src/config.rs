use std::net::SocketAddr;
use std::path::PathBuf;

use proto::{load_or_generate_keypair, ProtoError, SigningKey};

pub const USAGE: &str = "\
remote-viewer - Yukon native remote desktop viewer

USAGE:
    remote-viewer --ip <ip:port> [--key-dir <dir>]
    remote-viewer --server <ip:port> --id <host_id> [--key-dir <dir>]
    remote-viewer --server <ip:port> --list

OPTIONS:
    --ip <ip:port>         Connect directly to a remote host
    --server <ip:port>     Rendezvous server address
    --id <host_id>         Target host identifier (requires --server)
    --list                 List online hosts registered on --server
    --key-dir <dir>        Directory for viewer.key / viewer.pub (default: .)
    -h, --help             Print help information
    -V, --version          Print version information
";

/// Connection target mode for `remote-viewer`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectMode {
    Direct(SocketAddr),
    SmartConnect { server: SocketAddr, host_id: String },
}

/// Parsed session configuration for `remote-viewer`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewerConfig {
    pub mode: ConnectMode,
    pub key_dir: PathBuf,
}

/// Top-level CLI outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliAction {
    Help,
    Version,
    List { server: SocketAddr },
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
    let mut server: Option<SocketAddr> = None;
    let mut host_id: Option<String> = None;
    let mut list = false;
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
            "--server" => {
                let val = next_value(&items, &mut i, "--server")?;
                server = Some(
                    val.parse::<SocketAddr>()
                        .map_err(|e| format!("invalid --server address '{val}': {e}"))?,
                );
            }
            "--id" => {
                let val = next_value(&items, &mut i, "--id")?;
                if val.trim().is_empty() {
                    return Err("--id must not be empty".to_owned());
                }
                host_id = Some(val.to_owned());
            }
            "--list" => {
                list = true;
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

    if let Some(direct_ip) = ip {
        if server.is_some() || host_id.is_some() || list {
            return Err("--ip cannot be combined with --server, --id, or --list".to_owned());
        }
        return Ok(CliAction::Run(ViewerConfig {
            mode: ConnectMode::Direct(direct_ip),
            key_dir,
        }));
    }

    if let Some(srv) = server {
        if list && host_id.is_some() {
            return Err("--list cannot be combined with --id".to_owned());
        }
        if list {
            return Ok(CliAction::List { server: srv });
        }
        if let Some(id) = host_id {
            return Ok(CliAction::Run(ViewerConfig {
                mode: ConnectMode::SmartConnect {
                    server: srv,
                    host_id: id,
                },
                key_dir,
            }));
        }
        return Err("--server requires either --id <host_id> or --list".to_owned());
    }

    if list {
        return Err("--list requires --server <ip:port>".to_owned());
    }
    if host_id.is_some() {
        return Err("--id requires --server <ip:port>".to_owned());
    }

    Err("missing connection target: specify --ip <ip:port> or --server <ip:port>".to_owned())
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

    use super::{load_identity, parse_args, CliAction, ConnectMode};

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
        assert_eq!(
            cfg.mode,
            ConnectMode::Direct("127.0.0.1:21118".parse().unwrap())
        );
        assert_eq!(cfg.key_dir, PathBuf::from("."));

        let action = parse_args(["--ip", "192.168.1.50:21118", "--key-dir", "/tmp/keys"]).unwrap();
        let CliAction::Run(cfg) = action else {
            panic!("expected Run action");
        };
        assert_eq!(
            cfg.mode,
            ConnectMode::Direct("192.168.1.50:21118".parse().unwrap())
        );
        assert_eq!(cfg.key_dir, PathBuf::from("/tmp/keys"));
    }

    #[test]
    fn test_parse_rendezvous_smart_connect_and_list() {
        let action = parse_args(["--server", "127.0.0.1:21116", "--list"]).unwrap();
        assert_eq!(
            action,
            CliAction::List {
                server: "127.0.0.1:21116".parse().unwrap()
            }
        );

        let action = parse_args(["--server", "127.0.0.1:21116", "--id", "work-pc"]).unwrap();
        let CliAction::Run(cfg) = action else {
            panic!("expected Run action");
        };
        assert_eq!(
            cfg.mode,
            ConnectMode::SmartConnect {
                server: "127.0.0.1:21116".parse().unwrap(),
                host_id: "work-pc".to_owned(),
            }
        );
    }

    #[test]
    fn test_parse_rejects_missing_or_invalid_ip() {
        assert!(parse_args(["--key-dir", "/tmp/keys"]).is_err());
        assert!(parse_args(["--ip"]).is_err());
        assert!(parse_args(["--ip", "not-an-addr"]).is_err());
        assert!(parse_args(["--unknown"]).is_err());
        assert!(parse_args(["--list"]).is_err());
        assert!(parse_args(["--id", "work-pc"]).is_err());
        assert!(parse_args(["--server", "127.0.0.1:21116"]).is_err());
        assert!(parse_args(["--server", "127.0.0.1:21116", "--id", "work-pc", "--list",]).is_err());
        assert!(parse_args([
            "--ip",
            "127.0.0.1:21118",
            "--server",
            "127.0.0.1:21116",
            "--id",
            "work-pc",
        ])
        .is_err());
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
