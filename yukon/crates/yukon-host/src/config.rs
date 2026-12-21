use std::collections::HashSet;
use std::net::SocketAddr;
use std::path::PathBuf;

use yukon_proto::{load_authorized_keys, load_or_generate_keypair, ProtoError, SigningKey};

pub const DEFAULT_FPS: u32 = 30;
pub const DEFAULT_BITRATE: u32 = 2_000_000;

pub const USAGE: &str = "\
yukon-host - Yukon remote desktop host agent

USAGE:
    yukon-host --listen <ip:port> [--server <ip:port> --id <host_id>] [--fps <u32>] [--bitrate <u32>] [--key-dir <dir>] [--authorized-keys <file>]

OPTIONS:
    --listen <ip:port>          Local address for direct viewer connections (required)
    --server <ip:port>          Optional rendezvous server address (requires --id)
    --id <host_id>              Optional host identifier for rendezvous registration (requires --server)
    --fps <u32>                 Target frames per second (default: 30)
    --bitrate <u32>             Target video bitrate in bps (default: 2000000)
    --key-dir <dir>             Directory for host.key / host.pub (default: .)
    --authorized-keys <file>    Path to authorized_keys file (default: <key-dir>/authorized_keys)
    -h, --help                  Print help information
    -V, --version               Print version information
";

/// Optional outbound rendezvous registration configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RendezvousConfig {
    pub server: SocketAddr,
    pub host_id: String,
}

/// Parsed direct-mode (and optional rendezvous) configuration for `yukon-host`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostConfig {
    pub listen: SocketAddr,
    pub rendezvous: Option<RendezvousConfig>,
    pub fps: u32,
    pub bitrate: u32,
    pub key_dir: PathBuf,
    pub authorized_keys_path: PathBuf,
}

/// Top-level CLI outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliAction {
    Help,
    Version,
    Run(HostConfig),
}

/// Loaded Ed25519 host identity and authorized viewer public keys.
pub struct HostIdentity {
    pub signing_key: SigningKey,
    pub authorized_keys: HashSet<[u8; 32]>,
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

    let mut listen: Option<SocketAddr> = None;
    let mut server: Option<SocketAddr> = None;
    let mut host_id: Option<String> = None;
    let mut fps: u32 = DEFAULT_FPS;
    let mut bitrate: u32 = DEFAULT_BITRATE;
    let mut key_dir = PathBuf::from(".");
    let mut authorized_keys_override: Option<PathBuf> = None;

    let mut i = 0;
    while i < items.len() {
        match items[i].as_str() {
            "--listen" => {
                let val = next_value(&items, &mut i, "--listen")?;
                listen = Some(
                    val.parse::<SocketAddr>()
                        .map_err(|e| format!("invalid --listen address '{val}': {e}"))?,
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
            "--fps" => {
                let val = next_value(&items, &mut i, "--fps")?;
                fps = val
                    .parse::<u32>()
                    .map_err(|e| format!("invalid --fps value '{val}': {e}"))?;
                if fps == 0 {
                    return Err("--fps must be greater than 0".to_owned());
                }
            }
            "--bitrate" => {
                let val = next_value(&items, &mut i, "--bitrate")?;
                bitrate = val
                    .parse::<u32>()
                    .map_err(|e| format!("invalid --bitrate value '{val}': {e}"))?;
                if bitrate == 0 {
                    return Err("--bitrate must be greater than 0".to_owned());
                }
            }
            "--key-dir" => {
                let val = next_value(&items, &mut i, "--key-dir")?;
                key_dir = PathBuf::from(val);
            }
            "--authorized-keys" => {
                let val = next_value(&items, &mut i, "--authorized-keys")?;
                authorized_keys_override = Some(PathBuf::from(val));
            }
            other => {
                return Err(format!("unknown argument: {other}"));
            }
        }
        i += 1;
    }

    let listen = listen.ok_or_else(|| "missing required option --listen <ip:port>".to_owned())?;
    let rendezvous = match (server, host_id) {
        (Some(server), Some(host_id)) => Some(RendezvousConfig { server, host_id }),
        (None, None) => None,
        (Some(_), None) => {
            return Err("--server requires --id <host_id>".to_owned());
        }
        (None, Some(_)) => {
            return Err("--id requires --server <ip:port>".to_owned());
        }
    };
    let authorized_keys_path =
        authorized_keys_override.unwrap_or_else(|| key_dir.join("authorized_keys"));

    Ok(CliAction::Run(HostConfig {
        listen,
        rendezvous,
        fps,
        bitrate,
        key_dir,
        authorized_keys_path,
    }))
}

fn next_value<'a>(items: &'a [String], index: &mut usize, flag: &str) -> Result<&'a str, String> {
    *index += 1;
    items
        .get(*index)
        .map(String::as_str)
        .ok_or_else(|| format!("missing value for {flag}"))
}

/// Loads or generates `host.key`/`host.pub` and loads `authorized_keys` (fail-closed if absent).
pub fn load_identity(config: &HostConfig) -> Result<HostIdentity, ProtoError> {
    let signing_key = load_or_generate_keypair(&config.key_dir, "host")?;
    let authorized_keys = if config.authorized_keys_path.exists() {
        load_authorized_keys(&config.authorized_keys_path)?
    } else {
        HashSet::new()
    };

    Ok(HostIdentity {
        signing_key,
        authorized_keys,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use yukon_proto::{encode_hex, load_or_generate_keypair};

    use super::{load_identity, parse_args, CliAction, DEFAULT_BITRATE, DEFAULT_FPS};

    fn unique_temp_dir(label: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "yukon_host_cfg_{label}_{}_{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn test_parse_direct_cli_defaults_and_overrides() {
        let action = parse_args(["--listen", "127.0.0.1:21118"]).unwrap();
        let CliAction::Run(cfg) = action else {
            panic!("expected Run action");
        };
        assert_eq!(cfg.listen, "127.0.0.1:21118".parse().unwrap());
        assert_eq!(cfg.fps, DEFAULT_FPS);
        assert_eq!(cfg.bitrate, DEFAULT_BITRATE);
        assert_eq!(cfg.authorized_keys_path, PathBuf::from("./authorized_keys"));

        let action = parse_args([
            "--listen",
            "0.0.0.0:22222",
            "--fps",
            "60",
            "--bitrate",
            "4000000",
            "--key-dir",
            "/tmp/yukon-keys",
        ])
        .unwrap();
        let CliAction::Run(cfg) = action else {
            panic!("expected Run action");
        };
        assert_eq!(cfg.fps, 60);
        assert_eq!(cfg.bitrate, 4_000_000);
        assert_eq!(
            cfg.authorized_keys_path,
            PathBuf::from("/tmp/yukon-keys/authorized_keys")
        );
    }

    #[test]
    fn test_parse_rejects_missing_listen_or_zero_fps() {
        assert!(parse_args(["--fps", "30"]).is_err());
        assert!(parse_args(["--listen", "127.0.0.1:21118", "--fps", "0"]).is_err());
        assert!(parse_args(["--listen", "127.0.0.1:21118", "--bitrate", "0"]).is_err());
    }

    #[test]
    fn test_parse_rendezvous_pair_and_reject_partial_flags() {
        let CliAction::Run(cfg) = parse_args([
            "--listen",
            "0.0.0.0:21118",
            "--server",
            "127.0.0.1:21116",
            "--id",
            "work-pc",
        ])
        .unwrap() else {
            panic!("expected Run action");
        };
        let rdv = cfg.rendezvous.expect("expected rendezvous config");
        assert_eq!(rdv.server, "127.0.0.1:21116".parse().unwrap());
        assert_eq!(rdv.host_id, "work-pc");

        // Providing only one of --server or --id must fail.
        assert!(
            parse_args(["--listen", "127.0.0.1:21118", "--server", "127.0.0.1:21116"]).is_err()
        );
        assert!(parse_args(["--listen", "127.0.0.1:21118", "--id", "work-pc"]).is_err());
        assert!(parse_args([
            "--listen",
            "127.0.0.1:21118",
            "--server",
            "127.0.0.1:21116",
            "--id",
            "   ",
        ])
        .is_err());
    }

    #[test]
    fn test_load_identity_generates_keys_and_loads_authorized() {
        let dir = unique_temp_dir("identity");
        let viewer = load_or_generate_keypair(&dir, "viewer").unwrap();
        let auth_path = dir.join("authorized_keys");
        fs::write(
            &auth_path,
            format!("{}\n", encode_hex(viewer.verifying_key().as_bytes())),
        )
        .unwrap();

        let action = parse_args([
            "--listen",
            "127.0.0.1:21118",
            "--key-dir",
            dir.to_str().unwrap(),
        ])
        .unwrap();
        let CliAction::Run(cfg) = action else {
            panic!("expected Run action");
        };

        let identity = load_identity(&cfg).unwrap();
        assert!(dir.join("host.key").exists());
        assert!(dir.join("host.pub").exists());
        assert_eq!(identity.authorized_keys.len(), 1);
        assert!(identity
            .authorized_keys
            .contains(viewer.verifying_key().as_bytes()));

        fs::remove_dir_all(&dir).unwrap();
    }
}
