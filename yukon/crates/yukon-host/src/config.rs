use std::env;
use std::fs;
use std::net::SocketAddr;
use std::path::PathBuf;

use yukon_proto::{
    default_ssh_dir, generate_session_password, load_authorized_keys, load_or_generate_keypair,
    AuthorizedKeysSource, HostAuthPolicy, ProtoError, SigningKey,
};

pub const DEFAULT_FPS: u32 = 30;
pub const DEFAULT_BITRATE: u32 = 2_000_000;

pub const USAGE: &str = "\
yukon-host - Yukon remote desktop host agent

USAGE:
    yukon-host --listen <ip:port> [--server <ip:port> --id <host_id>] [--password <secret> | --password-file <path>] [--ssh-auth] [--authorized-keys <file>] [--no-random-password] [--reselect] [--fps <u32>] [--bitrate <u32>] [--key-dir <dir>]

OPTIONS:
    --listen <ip:port>          Local address for direct viewer connections (required)
    --server <ip:port>          Optional rendezvous server address (requires --id)
    --id <host_id>              Optional host identifier for rendezvous registration (requires --server)
    --password <secret>         Enable password authentication (also reads YUKON_PASSWORD env var)
    --password-file <path>      Read password authentication secret from file
    --ssh-auth                  Enable OpenSSH key auth using ~/.ssh/authorized_keys (hot-reloaded)
    --authorized-keys <file>    Path to authorized_keys file (OpenSSH ssh-ed25519 or hex, hot-reloaded)
    --no-random-password        Disable automatic ephemeral session password when no auth is set
    --reselect                  Force Wayland screen/input sharing dialog (clears saved portal token)
    --fps <u32>                 Target frames per second (default: 30)
    --bitrate <u32>             Target video bitrate in bps (default: 2000000)
    --key-dir <dir>             Directory for host.key / host.pub (used with --server or legacy keys)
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
    pub password: Option<String>,
    pub password_file: Option<PathBuf>,
    pub ssh_auth: bool,
    pub authorized_keys_override: Option<PathBuf>,
    pub no_random_password: bool,
    pub reselect: bool,
    pub fps: u32,
    pub bitrate: u32,
    pub key_dir: Option<PathBuf>,
}

/// Top-level CLI outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliAction {
    Help,
    Version,
    Run(HostConfig),
}

/// Loaded host identity (optional Ed25519 key for rendezvous) and viewer authentication policy.
pub struct HostIdentity {
    pub signing_key: Option<SigningKey>,
    pub auth_policy: HostAuthPolicy,
    pub generated_password: Option<String>,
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
    let mut password: Option<String> = None;
    let mut password_file: Option<PathBuf> = None;
    let mut ssh_auth = false;
    let mut authorized_keys_override: Option<PathBuf> = None;
    let mut no_random_password = false;
    let mut reselect = false;
    let mut fps: u32 = DEFAULT_FPS;
    let mut bitrate: u32 = DEFAULT_BITRATE;
    let mut key_dir: Option<PathBuf> = None;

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
            "--password" => {
                let val = next_value(&items, &mut i, "--password")?;
                if val.is_empty() {
                    return Err("--password must not be empty".to_owned());
                }
                password = Some(val.to_owned());
            }
            "--password-file" => {
                let val = next_value(&items, &mut i, "--password-file")?;
                password_file = Some(PathBuf::from(val));
            }
            "--ssh-auth" => {
                ssh_auth = true;
            }
            "--authorized-keys" => {
                let val = next_value(&items, &mut i, "--authorized-keys")?;
                authorized_keys_override = Some(PathBuf::from(val));
            }
            "--no-random-password" => {
                no_random_password = true;
            }
            "--reselect" => {
                reselect = true;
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
                key_dir = Some(PathBuf::from(val));
            }
            other => {
                return Err(format!("unknown argument: {other}"));
            }
        }
        i += 1;
    }

    if password.is_some() && password_file.is_some() {
        return Err("--password cannot be combined with --password-file".to_owned());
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

    Ok(CliAction::Run(HostConfig {
        listen,
        rendezvous,
        password,
        password_file,
        ssh_auth,
        authorized_keys_override,
        no_random_password,
        reselect,
        fps,
        bitrate,
        key_dir,
    }))
}

fn next_value<'a>(items: &'a [String], index: &mut usize, flag: &str) -> Result<&'a str, String> {
    *index += 1;
    items
        .get(*index)
        .map(String::as_str)
        .ok_or_else(|| format!("missing value for {flag}"))
}

/// Loads host identity (only when `--server` or `--key-dir` is configured) and builds the active
/// `HostAuthPolicy` (password, hot-reloaded `authorized_keys`, or ephemeral session password).
pub fn load_identity(config: &HostConfig) -> Result<HostIdentity, ProtoError> {
    let env_password = env::var("YUKON_PASSWORD").ok().filter(|s| !s.is_empty());
    load_identity_with_sources(config, env_password, default_ssh_dir())
}

fn load_identity_with_sources(
    config: &HostConfig,
    env_password: Option<String>,
    ssh_dir: Option<PathBuf>,
) -> Result<HostIdentity, ProtoError> {
    let signing_key = if config.rendezvous.is_some() || config.key_dir.is_some() {
        let dir = config.key_dir.clone().unwrap_or_else(|| PathBuf::from("."));
        Some(load_or_generate_keypair(&dir, "host")?)
    } else {
        None
    };

    let mut password = if let Some(pw) = &config.password {
        Some(pw.clone())
    } else if let Some(path) = &config.password_file {
        let raw = fs::read_to_string(path)?;
        let trimmed = raw.trim_end_matches(['\r', '\n']).to_owned();
        if trimmed.is_empty() {
            return Err(ProtoError::InvalidKeyFile("password file is empty"));
        }
        Some(trimmed)
    } else {
        env_password
    };

    let authorized_keys = if let Some(path) = &config.authorized_keys_override {
        if path.exists() {
            let _ = load_authorized_keys(path)?;
        }
        Some(AuthorizedKeysSource::File(path.clone()))
    } else if config.ssh_auth {
        let ssh = ssh_dir.ok_or(ProtoError::InvalidKeyFile(
            "could not determine ~/.ssh directory for --ssh-auth",
        ))?;
        let path = ssh.join("authorized_keys");
        if path.exists() {
            let _ = load_authorized_keys(&path)?;
        }
        Some(AuthorizedKeysSource::File(path))
    } else if let Some(dir) = &config.key_dir {
        let candidate = dir.join("authorized_keys");
        if candidate.exists() {
            let _ = load_authorized_keys(&candidate)?;
            Some(AuthorizedKeysSource::File(candidate))
        } else {
            None
        }
    } else {
        None
    };

    let mut generated_password = None;
    if password.is_none() && authorized_keys.is_none() {
        if config.no_random_password {
            return Err(ProtoError::InvalidKeyFile(
                "no authentication method configured and --no-random-password is set",
            ));
        }
        let ephemeral = generate_session_password();
        password = Some(ephemeral.clone());
        generated_password = Some(ephemeral);
    }

    Ok(HostIdentity {
        signing_key,
        auth_policy: HostAuthPolicy {
            password,
            authorized_keys,
        },
        generated_password,
    })
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use yukon_proto::{
        encode_hex, load_or_generate_keypair, AUTH_METHOD_ED25519, AUTH_METHOD_PASSWORD,
    };

    use super::{load_identity_with_sources, parse_args, CliAction, DEFAULT_BITRATE, DEFAULT_FPS};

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
        assert_eq!(cfg.key_dir, None);
        assert!(!cfg.ssh_auth);
        assert!(!cfg.no_random_password);
        assert!(!cfg.reselect);

        let action = parse_args([
            "--listen",
            "0.0.0.0:22222",
            "--fps",
            "60",
            "--bitrate",
            "4000000",
            "--key-dir",
            "/tmp/yukon-keys",
            "--password",
            "s3cr3t",
            "--ssh-auth",
            "--reselect",
        ])
        .unwrap();
        let CliAction::Run(cfg) = action else {
            panic!("expected Run action");
        };
        assert_eq!(cfg.fps, 60);
        assert_eq!(cfg.bitrate, 4_000_000);
        assert_eq!(cfg.key_dir, Some(PathBuf::from("/tmp/yukon-keys")));
        assert_eq!(cfg.password.as_deref(), Some("s3cr3t"));
        assert!(cfg.ssh_auth);
        assert!(cfg.reselect);
    }

    #[test]
    fn test_parse_rejects_missing_listen_or_zero_fps() {
        assert!(parse_args(["--fps", "30"]).is_err());
        assert!(parse_args(["--listen", "127.0.0.1:21118", "--fps", "0"]).is_err());
        assert!(parse_args(["--listen", "127.0.0.1:21118", "--bitrate", "0"]).is_err());
        assert!(parse_args([
            "--listen",
            "127.0.0.1:21118",
            "--password",
            "a",
            "--password-file",
            "/tmp/pw",
        ])
        .is_err());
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

        let identity = load_identity_with_sources(&cfg, None, None).unwrap();
        assert!(identity.signing_key.is_some());
        assert!(dir.join("host.key").exists());
        assert!(dir.join("host.pub").exists());
        assert_eq!(identity.auth_policy.auth_methods(), AUTH_METHOD_ED25519);
        assert!(identity.generated_password.is_none());
        let resolved = identity
            .auth_policy
            .authorized_keys
            .unwrap()
            .resolve()
            .unwrap();
        assert_eq!(resolved.len(), 1);
        assert!(resolved.contains(viewer.verifying_key().as_bytes()));

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn test_load_identity_zero_config_ephemeral_password_and_password_file() {
        // Zero-config direct mode generates ephemeral password and creates no signing key.
        let CliAction::Run(cfg) = parse_args(["--listen", "127.0.0.1:21118"]).unwrap() else {
            panic!("expected Run action");
        };
        let identity = load_identity_with_sources(&cfg, None, None).unwrap();
        assert!(identity.signing_key.is_none());
        assert_eq!(identity.auth_policy.auth_methods(), AUTH_METHOD_PASSWORD);
        let generated = identity
            .generated_password
            .expect("expected generated session password");
        assert_eq!(generated.len(), 9);
        assert_eq!(
            identity.auth_policy.password.as_deref(),
            Some(generated.as_str())
        );

        // --no-random-password fails closed when no auth is configured.
        let CliAction::Run(fail_cfg) =
            parse_args(["--listen", "127.0.0.1:21118", "--no-random-password"]).unwrap()
        else {
            panic!("expected Run action");
        };
        assert!(load_identity_with_sources(&fail_cfg, None, None).is_err());

        // --password-file trims trailing newlines and YUKON_PASSWORD works as env fallback.
        let dir = unique_temp_dir("pwfile");
        let pw_file = dir.join("pw.txt");
        fs::write(&pw_file, "file-secret\r\n").unwrap();
        let CliAction::Run(pw_cfg) = parse_args([
            "--listen",
            "127.0.0.1:21118",
            "--password-file",
            pw_file.to_str().unwrap(),
        ])
        .unwrap() else {
            panic!("expected Run action");
        };
        let pw_id = load_identity_with_sources(&pw_cfg, Some("env-ignored".into()), None).unwrap();
        assert_eq!(pw_id.auth_policy.password.as_deref(), Some("file-secret"));

        let env_id = load_identity_with_sources(&cfg, Some("env-secret".into()), None).unwrap();
        assert_eq!(env_id.auth_policy.password.as_deref(), Some("env-secret"));
        assert!(env_id.generated_password.is_none());

        fs::remove_dir_all(&dir).unwrap();
    }
}
