use std::env;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use yukon_proto::{
    default_ssh_dir, load_or_generate_keypair, load_ssh_private_key, ProtoError, SigningKey,
};

pub const USAGE: &str = "\
yukon-viewer - Yukon native remote desktop viewer

USAGE:
    yukon-viewer --ip <ip:port> [-i <key_path> | --password <secret> | --password-prompt] [--key-dir <dir>]
    yukon-viewer --server <ip:port> --id <host_id> [-i <key_path> | --password <secret> | --password-prompt] [--key-dir <dir>]
    yukon-viewer --server <ip:port> --list

OPTIONS:
    --ip <ip:port>          Connect directly to a remote host
    --server <ip:port>      Rendezvous server address
    --id <host_id>          Target host identifier (requires --server)
    --list                  List online hosts registered on --server
    -i, --identity <path>   Path to OpenSSH Ed25519 private key (auto-detects ~/.ssh/id_ed25519)
    --password <secret>     Authenticate with host password (also reads YUKON_PASSWORD env var)
    --password-prompt       Force interactive password prompt (echo disabled)
    --key-dir <dir>         Legacy directory for viewer.key / viewer.pub
    -h, --help              Print help information
    -V, --version           Print version information
";

/// Connection target mode for `yukon-viewer`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectMode {
    Direct(SocketAddr),
    SmartConnect { server: SocketAddr, host_id: String },
}

/// Parsed session configuration for `yukon-viewer`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewerConfig {
    pub mode: ConnectMode,
    pub identity: Option<PathBuf>,
    pub password: Option<String>,
    pub password_prompt: bool,
    pub key_dir: Option<PathBuf>,
}

/// Resolved authentication strategy used when negotiating `AuthChallenge`.
#[derive(Debug, Clone)]
pub enum ViewerAuth {
    /// Authenticate exclusively with the given Ed25519 signing key.
    Ed25519(SigningKey),
    /// Authenticate exclusively with a password (prompting if `None`).
    Password(Option<String>),
    /// Auto-negotiate based on `AuthChallenge` flags: prefer `ssh_key` if available and accepted,
    /// otherwise fall back to password prompt when the host accepts password auth.
    Auto { ssh_key: Option<SigningKey> },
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
    let mut identity: Option<PathBuf> = None;
    let mut password: Option<String> = None;
    let mut password_prompt = false;
    let mut key_dir: Option<PathBuf> = None;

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
            "-i" | "--identity" => {
                let flag = items[i].clone();
                let val = next_value(&items, &mut i, &flag)?;
                identity = Some(PathBuf::from(val));
            }
            "--password" => {
                let val = next_value(&items, &mut i, "--password")?;
                if val.is_empty() {
                    return Err("--password must not be empty".to_owned());
                }
                password = Some(val.to_owned());
            }
            "--password-prompt" => {
                password_prompt = true;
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

    if password.is_some() && password_prompt {
        return Err("--password cannot be combined with --password-prompt".to_owned());
    }
    if (password.is_some() || password_prompt) && (identity.is_some() || key_dir.is_some()) {
        return Err(
            "password options (--password / --password-prompt) cannot be combined with -i or --key-dir"
                .to_owned(),
        );
    }
    if identity.is_some() && key_dir.is_some() {
        return Err("-i / --identity cannot be combined with --key-dir".to_owned());
    }

    if let Some(direct_ip) = ip {
        if server.is_some() || host_id.is_some() || list {
            return Err("--ip cannot be combined with --server, --id, or --list".to_owned());
        }
        return Ok(CliAction::Run(ViewerConfig {
            mode: ConnectMode::Direct(direct_ip),
            identity,
            password,
            password_prompt,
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
                identity,
                password,
                password_prompt,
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

/// Prompts the user for a secret on the terminal with echo disabled.
pub fn prompt_secret(prompt: &str) -> io::Result<String> {
    rpassword::prompt_password(prompt)
}

fn load_ssh_key_with_prompt<F>(path: &Path, prompt_fn: &mut F) -> Result<SigningKey, ProtoError>
where
    F: FnMut(&str) -> io::Result<String>,
{
    match load_ssh_private_key(path, None) {
        Ok(key) => Ok(key),
        Err(ProtoError::PassphraseRequired) => {
            let prompt = format!("Enter passphrase for key '{}': ", path.display());
            let passphrase = prompt_fn(&prompt)?;
            load_ssh_private_key(path, Some(&passphrase))
        }
        Err(err) => Err(err),
    }
}

/// Resolves viewer authentication without creating stray key files in `.`.
pub fn resolve_auth<F>(config: &ViewerConfig, prompt_fn: &mut F) -> Result<ViewerAuth, ProtoError>
where
    F: FnMut(&str) -> io::Result<String>,
{
    let env_password = env::var("YUKON_PASSWORD").ok().filter(|s| !s.is_empty());
    resolve_auth_with_sources(config, env_password, default_ssh_dir(), prompt_fn)
}

fn resolve_auth_with_sources<F>(
    config: &ViewerConfig,
    env_password: Option<String>,
    ssh_dir: Option<PathBuf>,
    prompt_fn: &mut F,
) -> Result<ViewerAuth, ProtoError>
where
    F: FnMut(&str) -> io::Result<String>,
{
    if let Some(pw) = &config.password {
        return Ok(ViewerAuth::Password(Some(pw.clone())));
    }
    if config.password_prompt {
        return Ok(ViewerAuth::Password(None));
    }
    if let Some(id_path) = &config.identity {
        let key = load_ssh_key_with_prompt(id_path, prompt_fn)?;
        return Ok(ViewerAuth::Ed25519(key));
    }
    if let Some(dir) = &config.key_dir {
        let key = load_or_generate_keypair(dir, "viewer")?;
        return Ok(ViewerAuth::Ed25519(key));
    }
    if let Some(pw) = env_password {
        return Ok(ViewerAuth::Password(Some(pw)));
    }

    // Auto mode: detect ~/.ssh/id_ed25519 if present (without creating any files).
    let ssh_key = if let Some(default_key) = ssh_dir.map(|d| d.join("id_ed25519")) {
        if default_key.exists() {
            Some(load_ssh_key_with_prompt(&default_key, prompt_fn)?)
        } else {
            None
        }
    } else {
        None
    };

    Ok(ViewerAuth::Auto { ssh_key })
}

/// Legacy helper: loads or generates `viewer.key` and `viewer.pub` inside `config.key_dir`
/// (falling back to `.` if unset).
pub fn load_identity(config: &ViewerConfig) -> Result<SigningKey, ProtoError> {
    let dir = config.key_dir.clone().unwrap_or_else(|| PathBuf::from("."));
    load_or_generate_keypair(&dir, "viewer")
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{
        load_identity, parse_args, resolve_auth_with_sources, CliAction, ConnectMode, ViewerAuth,
    };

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
        assert_eq!(cfg.key_dir, None);
        assert_eq!(cfg.identity, None);
        assert_eq!(cfg.password, None);
        assert!(!cfg.password_prompt);

        let action = parse_args(["--ip", "192.168.1.50:21118", "--key-dir", "/tmp/keys"]).unwrap();
        let CliAction::Run(cfg) = action else {
            panic!("expected Run action");
        };
        assert_eq!(
            cfg.mode,
            ConnectMode::Direct("192.168.1.50:21118".parse().unwrap())
        );
        assert_eq!(cfg.key_dir, Some(PathBuf::from("/tmp/keys")));

        let action = parse_args(["--ip", "192.168.1.50:21118", "-i", "/tmp/id_ed25519"]).unwrap();
        let CliAction::Run(cfg) = action else {
            panic!("expected Run action");
        };
        assert_eq!(cfg.identity, Some(PathBuf::from("/tmp/id_ed25519")));

        let action = parse_args(["--ip", "192.168.1.50:21118", "--password", "abc-123"]).unwrap();
        let CliAction::Run(cfg) = action else {
            panic!("expected Run action");
        };
        assert_eq!(cfg.password.as_deref(), Some("abc-123"));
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

        let action = parse_args([
            "--server",
            "127.0.0.1:21116",
            "--id",
            "work-pc",
            "--password-prompt",
        ])
        .unwrap();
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
        assert!(cfg.password_prompt);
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
        assert!(parse_args(["--server", "127.0.0.1:21116", "--id", "work-pc", "--list"]).is_err());
        assert!(parse_args([
            "--ip",
            "127.0.0.1:21118",
            "--server",
            "127.0.0.1:21116",
            "--id",
            "work-pc",
        ])
        .is_err());
        // Conflicting auth flags
        assert!(parse_args([
            "--ip",
            "127.0.0.1:21118",
            "--password",
            "secret",
            "--password-prompt",
        ])
        .is_err());
        assert!(parse_args([
            "--ip",
            "127.0.0.1:21118",
            "--password",
            "secret",
            "-i",
            "/tmp/id_ed25519",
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

    #[test]
    fn test_resolve_auth_auto_and_env_password_without_creating_files() {
        let empty_ssh = unique_temp_dir("empty_ssh");
        let CliAction::Run(cfg) = parse_args(["--ip", "127.0.0.1:21118"]).unwrap() else {
            panic!("expected Run action");
        };

        let mut no_prompt =
            |_: &str| -> io::Result<String> { Err(io::Error::other("unexpected prompt")) };

        // Without SSH key or env password -> Auto { ssh_key: None }, no stray files created.
        let auth =
            resolve_auth_with_sources(&cfg, None, Some(empty_ssh.clone()), &mut no_prompt).unwrap();
        assert!(matches!(auth, ViewerAuth::Auto { ssh_key: None }));
        assert!(!empty_ssh.join("viewer.key").exists());

        // With YUKON_PASSWORD -> Password(Some(...)).
        let auth_env = resolve_auth_with_sources(
            &cfg,
            Some("env-pw".into()),
            Some(empty_ssh.clone()),
            &mut no_prompt,
        )
        .unwrap();
        assert!(matches!(auth_env, ViewerAuth::Password(Some(ref p)) if p == "env-pw"));

        fs::remove_dir_all(&empty_ssh).unwrap();
    }
}
