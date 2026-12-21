use std::collections::BTreeMap;
use std::env;
use std::fmt;
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use rand::rngs::OsRng;
use rand::RngCore;
use sha2::{Digest, Sha256};
use yukon_proto::{
    default_ssh_dir, encode_hex, generate_session_password, load_authorized_keys,
    load_or_generate_keypair, AuthorizedKeysSource, HostAuthPolicy, ProtoError, SigningKey,
};

pub const DEFAULT_FPS: u32 = 30;
pub const DEFAULT_BITRATE: u32 = 2_000_000;
const ADMIN_HASH_ROUNDS: u32 = 10_000;
const ADMIN_HASH_DOMAIN: &[u8] = b"yukon-admin-v1:";

pub const USAGE: &str = "\
yukon-host - Yukon remote desktop host agent

USAGE:
    yukon-host --listen <ip:port> [OPTIONS]
    yukon-host --config <path> [OPTIONS]
    yukon-host --hash-password

OPTIONS:
    --config <path>              Load defaults from key=value host.conf (CLI flags override file)
    --listen <ip:port>           Local address for direct viewer connections (required)
    --server <ip:port>           Optional rendezvous server address (requires --id)
    --id <host_id>               Optional host identifier for rendezvous registration (requires --server)
    --password <secret>          Enable password authentication (also reads YUKON_PASSWORD env var)
    --password-file <path>       Read password authentication secret from file
    --ssh-auth                   Enable OpenSSH key auth using ~/.ssh/authorized_keys (hot-reloaded)
    --authorized-keys <file>     Path to authorized_keys file (OpenSSH ssh-ed25519 or hex, hot-reloaded)
    --no-random-password         Disable automatic ephemeral session password when no auth is set
    --managed                    Run in managed/classroom mode (ignores portal close and SIGHUP, requires explicit auth)
    --service                    Run as a Windows Service under the Win32 Service Control Manager (Windows only)
    --view-only                  Start with remote mouse and keyboard input disabled
    --admin-password <secret>    Administrator password or sha256:<salt>:<digest> hash (or YUKON_ADMIN_PASSWORD)
    --admin-password-file <path> Read administrator password or hash from file
    --control-listen <ip:port>   Enable embedded local Web Control Panel (e.g. 127.0.0.1:4051)
    --monitor <index|all>        Monitor to capture (0-based index or 'all', default: 0)
    --capture <backend>          Capture backend: auto, drm, wayland, x11 (default: auto)
    --reselect                   Force Wayland screen/input sharing dialog (clears saved portal token)
    --fps <u32>                  Target frames per second (default: 30)
    --bitrate <u32>              Target video bitrate in bps (default: 2000000)
    --key-dir <dir>              Directory for host.key / host.pub (used with --server or legacy keys)
    --hash-password              Prompt for a password and print a salted sha256:<salt>:<digest> hash
    -h, --help                   Print help information
    -V, --version                Print version information
";

/// Preferred desktop capture backend.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CaptureBackend {
    #[default]
    Auto,
    Drm,
    Wayland,
    X11,
}

impl CaptureBackend {
    pub fn parse_str(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "drm" => Ok(Self::Drm),
            "wayland" => Ok(Self::Wayland),
            "x11" => Ok(Self::X11),
            other => Err(format!(
                "invalid --capture backend '{other}' (expected: auto, drm, wayland, x11)"
            )),
        }
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Drm => "drm",
            Self::Wayland => "wayland",
            Self::X11 => "x11",
        }
    }
}

/// Target monitor selection for screen capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MonitorSelection {
    Index(usize),
    All,
}

impl Default for MonitorSelection {
    fn default() -> Self {
        Self::Index(0)
    }
}

impl MonitorSelection {
    pub fn parse_str(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("all") {
            return Ok(Self::All);
        }
        let idx = trimmed.parse::<usize>().map_err(|e| {
            format!("invalid --monitor value '{trimmed}' (expected index or 'all'): {e}")
        })?;
        Ok(Self::Index(idx))
    }
}

impl fmt::Display for MonitorSelection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Index(i) => write!(f, "{i}"),
            Self::All => f.write_str("all"),
        }
    }
}

/// Administrator credential used to authorize Control Panel configuration and shutdown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdminCredential {
    Plain(String),
    SaltedSha256 { salt: [u8; 16], digest: [u8; 32] },
}

fn derive_admin_digest(salt: &[u8; 16], password: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(ADMIN_HASH_DOMAIN);
    hasher.update(salt);
    hasher.update(b":");
    hasher.update(password.as_bytes());
    let mut state: [u8; 32] = hasher.finalize().into();

    for _ in 1..ADMIN_HASH_ROUNDS {
        let mut round = Sha256::new();
        round.update(state);
        round.update(salt);
        round.update(password.as_bytes());
        state = round.finalize().into();
    }
    state
}

fn decode_hex_bytes(hex: &str) -> Result<Vec<u8>, String> {
    if !hex.len().is_multiple_of(2) {
        return Err("odd hex length".to_owned());
    }
    let bytes = hex.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        let hi = (pair[0] as char)
            .to_digit(16)
            .ok_or_else(|| "invalid hex digit".to_owned())?;
        let lo = (pair[1] as char)
            .to_digit(16)
            .ok_or_else(|| "invalid hex digit".to_owned())?;
        out.push(((hi << 4) | lo) as u8);
    }
    Ok(out)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let max_len = a.len().max(b.len());
    let mut diff = a.len() ^ b.len();
    for i in 0..max_len {
        let ba = a.get(i).copied().unwrap_or(0);
        let bb = b.get(i).copied().unwrap_or(0);
        diff |= usize::from(ba ^ bb);
    }
    diff == 0
}

/// Generates a salted SHA-256 administrator password hash (`sha256:<32-hex-salt>:<64-hex-digest>`).
#[must_use]
pub fn hash_admin_password(password: &str) -> String {
    let mut salt = [0u8; 16];
    OsRng.fill_bytes(&mut salt);
    let digest = derive_admin_digest(&salt, password);
    format!("sha256:{}:{}", encode_hex(&salt), encode_hex(&digest))
}

impl AdminCredential {
    /// Parses either a `sha256:<hex_salt>:<hex_digest>` hash or a plaintext password.
    pub fn parse(raw: &str) -> Result<Self, String> {
        if raw.is_empty() {
            return Err("administrator password must not be empty".to_owned());
        }
        if let Some(rest) = raw.strip_prefix("sha256:") {
            let mut parts = rest.split(':');
            let Some(salt_hex) = parts.next() else {
                return Err("malformed sha256 admin password hash: missing salt".to_owned());
            };
            let Some(digest_hex) = parts.next() else {
                return Err("malformed sha256 admin password hash: missing digest".to_owned());
            };
            if parts.next().is_some() {
                return Err("malformed sha256 admin password hash: extra segments".to_owned());
            }
            let salt_bytes = decode_hex_bytes(salt_hex)
                .map_err(|_| "malformed sha256 admin password hash: invalid salt hex".to_owned())?;
            let digest_bytes = decode_hex_bytes(digest_hex).map_err(|_| {
                "malformed sha256 admin password hash: invalid digest hex".to_owned()
            })?;
            let salt: [u8; 16] = salt_bytes.try_into().map_err(|_| {
                "malformed sha256 admin password hash: salt must be 16 bytes (32 hex chars)"
                    .to_owned()
            })?;
            let digest: [u8; 32] = digest_bytes.try_into().map_err(|_| {
                "malformed sha256 admin password hash: digest must be 32 bytes (64 hex chars)"
                    .to_owned()
            })?;
            Ok(Self::SaltedSha256 { salt, digest })
        } else {
            Ok(Self::Plain(raw.to_owned()))
        }
    }

    /// Verifies a candidate administrator password in constant time.
    #[must_use]
    pub fn verify(&self, candidate: &str) -> bool {
        match self {
            Self::Plain(expected) => constant_time_eq(expected.as_bytes(), candidate.as_bytes()),
            Self::SaltedSha256 { salt, digest } => {
                let computed = derive_admin_digest(salt, candidate);
                constant_time_eq(digest, &computed)
            }
        }
    }
}

/// Optional outbound rendezvous registration configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RendezvousConfig {
    pub server: SocketAddr,
    pub host_id: String,
}

/// Parsed direct-mode (and optional rendezvous / managed) configuration for `yukon-host`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostConfig {
    pub config_file: Option<PathBuf>,
    pub listen: SocketAddr,
    pub rendezvous: Option<RendezvousConfig>,
    pub password: Option<String>,
    pub password_file: Option<PathBuf>,
    pub ssh_auth: bool,
    pub authorized_keys_override: Option<PathBuf>,
    pub no_random_password: bool,
    pub managed: bool,
    pub service: bool,
    pub view_only: bool,
    pub admin_password: Option<String>,
    pub admin_password_file: Option<PathBuf>,
    pub control_listen: Option<SocketAddr>,
    pub monitor: MonitorSelection,
    pub capture: CaptureBackend,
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
    HashPassword,
    Run(Box<HostConfig>),
}

/// Loaded host identity (optional Ed25519 key for rendezvous), viewer auth policy, and admin auth.
pub struct HostIdentity {
    pub signing_key: Option<SigningKey>,
    pub auth_policy: HostAuthPolicy,
    pub generated_password: Option<String>,
    pub admin_credential: Option<AdminCredential>,
}

fn parse_bool(key: &str, raw: &str) -> Result<bool, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Ok(true),
        "false" | "0" | "no" | "off" => Ok(false),
        other => Err(format!(
            "invalid boolean value '{other}' for config key '{key}'"
        )),
    }
}

/// Parses a simple `key = value` INI-style configuration file (comments start with `#` or `;`).
pub fn parse_config_file(content: &str) -> Result<BTreeMap<String, String>, String> {
    let mut map = BTreeMap::new();
    for (idx, raw_line) in content.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            return Err(format!(
                "config syntax error on line {}: expected 'key = value'",
                idx + 1
            ));
        };
        let key = k.trim().to_ascii_lowercase().replace('-', "_");
        if key.is_empty() {
            return Err(format!("empty config key on line {}", idx + 1));
        }
        let mut val = v.trim().to_owned();
        if val.len() >= 2
            && ((val.starts_with('"') && val.ends_with('"'))
                || (val.starts_with('\'') && val.ends_with('\'')))
        {
            val = val[1..val.len() - 1].to_owned();
        }
        map.insert(key, val);
    }
    Ok(map)
}

fn load_config_map(path: &Path) -> Result<BTreeMap<String, String>, String> {
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("failed to read config file '{}': {e}", path.display()))?;
    parse_config_file(&raw)
}

/// Parses command-line arguments (excluding argv[0]), loading optional `--config <path>` defaults first.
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
    if items.iter().any(|a| a == "--hash-password") {
        return Ok(CliAction::HashPassword);
    }

    // Locate `--config <path>` first so CLI flags always override config file values.
    let mut config_file: Option<PathBuf> = None;
    let mut scan = 0;
    while scan < items.len() {
        if items[scan] == "--config" {
            let val = next_value(&items, &mut scan, "--config")?;
            config_file = Some(PathBuf::from(val));
        }
        scan += 1;
    }

    let mut listen: Option<SocketAddr> = None;
    let mut server: Option<SocketAddr> = None;
    let mut host_id: Option<String> = None;
    let mut password: Option<String> = None;
    let mut password_file: Option<PathBuf> = None;
    let mut ssh_auth = false;
    let mut authorized_keys_override: Option<PathBuf> = None;
    let mut no_random_password = false;
    let mut managed = false;
    let mut service = false;
    let mut view_only = false;
    let mut admin_password: Option<String> = None;
    let mut admin_password_file: Option<PathBuf> = None;
    let mut control_listen: Option<SocketAddr> = None;
    let mut monitor = MonitorSelection::default();
    let mut capture = CaptureBackend::default();
    let mut reselect = false;
    let mut fps: u32 = DEFAULT_FPS;
    let mut bitrate: u32 = DEFAULT_BITRATE;
    let mut key_dir: Option<PathBuf> = None;

    if let Some(ref cfg_path) = config_file {
        let map = load_config_map(cfg_path)?;
        for (k, v) in map {
            match k.as_str() {
                "listen" => {
                    listen = Some(
                        v.parse::<SocketAddr>()
                            .map_err(|e| format!("invalid config listen '{v}': {e}"))?,
                    );
                }
                "server" => {
                    server = Some(
                        v.parse::<SocketAddr>()
                            .map_err(|e| format!("invalid config server '{v}': {e}"))?,
                    );
                }
                "id" => {
                    if v.trim().is_empty() {
                        return Err("config id must not be empty".to_owned());
                    }
                    host_id = Some(v);
                }
                "password" => {
                    if v.is_empty() {
                        return Err("config password must not be empty".to_owned());
                    }
                    password = Some(v);
                }
                "password_file" => {
                    password_file = Some(PathBuf::from(v));
                }
                "ssh_auth" => {
                    ssh_auth = parse_bool(&k, &v)?;
                }
                "authorized_keys" => {
                    authorized_keys_override = Some(PathBuf::from(v));
                }
                "no_random_password" => {
                    no_random_password = parse_bool(&k, &v)?;
                }
                "managed" => {
                    managed = parse_bool(&k, &v)?;
                }
                "service" => {
                    service = parse_bool(&k, &v)?;
                }
                "view_only" => {
                    view_only = parse_bool(&k, &v)?;
                }
                "admin_password" => {
                    if v.is_empty() {
                        return Err("config admin_password must not be empty".to_owned());
                    }
                    admin_password = Some(v);
                }
                "admin_password_file" => {
                    admin_password_file = Some(PathBuf::from(v));
                }
                "control_listen" => {
                    control_listen = Some(
                        v.parse::<SocketAddr>()
                            .map_err(|e| format!("invalid config control_listen '{v}': {e}"))?,
                    );
                }
                "monitor" => {
                    monitor = MonitorSelection::parse_str(&v)?;
                }
                "capture" => {
                    capture = CaptureBackend::parse_str(&v)?;
                }
                "reselect" => {
                    reselect = parse_bool(&k, &v)?;
                }
                "fps" => {
                    fps = v
                        .parse::<u32>()
                        .map_err(|e| format!("invalid config fps '{v}': {e}"))?;
                    if fps == 0 {
                        return Err("config fps must be greater than 0".to_owned());
                    }
                }
                "bitrate" => {
                    bitrate = v
                        .parse::<u32>()
                        .map_err(|e| format!("invalid config bitrate '{v}': {e}"))?;
                    if bitrate == 0 {
                        return Err("config bitrate must be greater than 0".to_owned());
                    }
                }
                "key_dir" => {
                    key_dir = Some(PathBuf::from(v));
                }
                other => {
                    return Err(format!("unknown config key: {other}"));
                }
            }
        }
    }

    let mut i = 0;
    while i < items.len() {
        match items[i].as_str() {
            "--config" => {
                let _ = next_value(&items, &mut i, "--config")?;
            }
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
                password_file = None;
            }
            "--password-file" => {
                if password.is_some() && config_file.is_none() {
                    return Err("--password cannot be combined with --password-file".to_owned());
                }
                let val = next_value(&items, &mut i, "--password-file")?;
                password_file = Some(PathBuf::from(val));
                password = None;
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
            "--managed" => {
                managed = true;
            }
            "--service" => {
                service = true;
            }
            "--view-only" => {
                view_only = true;
            }
            "--admin-password" => {
                let val = next_value(&items, &mut i, "--admin-password")?;
                if val.is_empty() {
                    return Err("--admin-password must not be empty".to_owned());
                }
                admin_password = Some(val.to_owned());
                admin_password_file = None;
            }
            "--admin-password-file" => {
                let val = next_value(&items, &mut i, "--admin-password-file")?;
                admin_password_file = Some(PathBuf::from(val));
                admin_password = None;
            }
            "--control-listen" => {
                let val = next_value(&items, &mut i, "--control-listen")?;
                control_listen = Some(
                    val.parse::<SocketAddr>()
                        .map_err(|e| format!("invalid --control-listen address '{val}': {e}"))?,
                );
            }
            "--monitor" => {
                let val = next_value(&items, &mut i, "--monitor")?;
                monitor = MonitorSelection::parse_str(val)?;
            }
            "--capture" => {
                let val = next_value(&items, &mut i, "--capture")?;
                capture = CaptureBackend::parse_str(val)?;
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

    // Reject explicit CLI combination of both `--password` and `--password-file` or both admin flags.
    let cli_has_pw = items.iter().any(|a| a == "--password");
    let cli_has_pw_file = items.iter().any(|a| a == "--password-file");
    if cli_has_pw && cli_has_pw_file {
        return Err("--password cannot be combined with --password-file".to_owned());
    }
    let cli_has_admin = items.iter().any(|a| a == "--admin-password");
    let cli_has_admin_file = items.iter().any(|a| a == "--admin-password-file");
    if cli_has_admin && cli_has_admin_file {
        return Err("--admin-password cannot be combined with --admin-password-file".to_owned());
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

    Ok(CliAction::Run(Box::new(HostConfig {
        config_file,
        listen,
        rendezvous,
        password,
        password_file,
        ssh_auth,
        authorized_keys_override,
        no_random_password,
        managed,
        service,
        view_only,
        admin_password,
        admin_password_file,
        control_listen,
        monitor,
        capture,
        reselect,
        fps,
        bitrate,
        key_dir,
    })))
}

fn next_value<'a>(items: &'a [String], index: &mut usize, flag: &str) -> Result<&'a str, String> {
    *index += 1;
    items
        .get(*index)
        .map(String::as_str)
        .ok_or_else(|| format!("missing value for {flag}"))
}

/// Loads host identity (only when `--server` or `--key-dir` is configured), builds the active
/// `HostAuthPolicy`, and parses the optional administrator credential.
pub fn load_identity(config: &HostConfig) -> Result<HostIdentity, ProtoError> {
    let env_password = env::var("YUKON_PASSWORD").ok().filter(|s| !s.is_empty());
    let env_admin = env::var("YUKON_ADMIN_PASSWORD")
        .ok()
        .filter(|s| !s.is_empty());
    load_identity_with_sources(config, env_password, env_admin, default_ssh_dir())
}

fn load_identity_with_sources(
    config: &HostConfig,
    env_password: Option<String>,
    env_admin_password: Option<String>,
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
        if config.no_random_password || config.managed {
            return Err(ProtoError::InvalidKeyFile(
                "no authentication method configured (required when --no-random-password or --managed is set)",
            ));
        }
        let ephemeral = generate_session_password();
        password = Some(ephemeral.clone());
        generated_password = Some(ephemeral);
    }

    let raw_admin = if let Some(pw) = &config.admin_password {
        Some(pw.clone())
    } else if let Some(path) = &config.admin_password_file {
        let raw = fs::read_to_string(path)?;
        let trimmed = raw.trim_end_matches(['\r', '\n']).to_owned();
        if trimmed.is_empty() {
            return Err(ProtoError::InvalidKeyFile("admin password file is empty"));
        }
        Some(trimmed)
    } else {
        env_admin_password
    };

    let admin_credential = match raw_admin {
        Some(raw) => Some(
            AdminCredential::parse(&raw)
                .map_err(|_| ProtoError::InvalidKeyFile("invalid administrator password hash"))?,
        ),
        None => None,
    };

    Ok(HostIdentity {
        signing_key,
        auth_policy: HostAuthPolicy {
            password,
            authorized_keys,
        },
        generated_password,
        admin_credential,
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

    use super::{
        hash_admin_password, load_identity_with_sources, parse_args, parse_config_file,
        AdminCredential, CaptureBackend, CliAction, MonitorSelection, DEFAULT_BITRATE, DEFAULT_FPS,
    };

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
        assert!(!cfg.managed);
        assert!(!cfg.view_only);
        assert!(!cfg.reselect);
        assert_eq!(cfg.monitor, MonitorSelection::Index(0));
        assert_eq!(cfg.capture, CaptureBackend::Auto);
        assert_eq!(cfg.control_listen, None);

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
            "--managed",
            "--view-only",
            "--monitor",
            "1",
            "--capture",
            "drm",
            "--control-listen",
            "127.0.0.1:4051",
            "--admin-password",
            "admin-pw",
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
        assert!(cfg.managed);
        assert!(cfg.view_only);
        assert_eq!(cfg.monitor, MonitorSelection::Index(1));
        assert_eq!(cfg.capture, CaptureBackend::Drm);
        assert_eq!(cfg.control_listen, Some("127.0.0.1:4051".parse().unwrap()));
        assert_eq!(cfg.admin_password.as_deref(), Some("admin-pw"));

        assert_eq!(
            parse_args(["--hash-password"]).unwrap(),
            CliAction::HashPassword
        );
    }

    #[test]
    fn test_parse_config_file_and_cli_overrides() {
        let dir = unique_temp_dir("host_conf");
        let conf_path = dir.join("host.conf");
        let hashed = hash_admin_password("teacher-secret");
        fs::write(
            &conf_path,
            format!(
                "# Classroom host configuration\n\
                 listen = 0.0.0.0:4050\n\
                 password = \"class-pass\"\n\
                 managed = true\n\
                 view_only = true\n\
                 monitor = all\n\
                 capture = x11\n\
                 control_listen = 127.0.0.1:4051\n\
                 admin_password = '{hashed}'\n\
                 fps = 24\n"
            ),
        )
        .unwrap();

        let map = parse_config_file(&fs::read_to_string(&conf_path).unwrap()).unwrap();
        assert_eq!(map.get("monitor").map(String::as_str), Some("all"));

        // CLI flags override config file defaults.
        let CliAction::Run(cfg) = parse_args([
            "--config",
            conf_path.to_str().unwrap(),
            "--fps",
            "30",
            "--monitor",
            "2",
        ])
        .unwrap() else {
            panic!("expected Run action");
        };
        assert_eq!(cfg.listen, "0.0.0.0:4050".parse().unwrap());
        assert_eq!(cfg.password.as_deref(), Some("class-pass"));
        assert!(cfg.managed);
        assert!(cfg.view_only);
        assert_eq!(cfg.monitor, MonitorSelection::Index(2));
        assert_eq!(cfg.capture, CaptureBackend::X11);
        assert_eq!(cfg.control_listen, Some("127.0.0.1:4051".parse().unwrap()));
        assert_eq!(cfg.fps, 30);

        let identity = load_identity_with_sources(&cfg, None, None, None).unwrap();
        let admin = identity
            .admin_credential
            .expect("expected admin credential");
        assert!(admin.verify("teacher-secret"));
        assert!(!admin.verify("wrong-secret"));

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn test_admin_password_hash_and_constant_time_verify() {
        let h1 = hash_admin_password("s3cr3t-admin");
        let h2 = hash_admin_password("s3cr3t-admin");
        assert!(h1.starts_with("sha256:"));
        // Random salt ensures distinct encodings for identical passwords.
        assert_ne!(h1, h2);

        let cred = AdminCredential::parse(&h1).unwrap();
        assert!(cred.verify("s3cr3t-admin"));
        assert!(!cred.verify("s3cr3t-admi"));
        assert!(!cred.verify("s3cr3t-admin!"));

        let plain = AdminCredential::parse("plain-admin").unwrap();
        assert!(plain.verify("plain-admin"));
        assert!(!plain.verify("other"));

        assert!(AdminCredential::parse("").is_err());
        assert!(AdminCredential::parse("sha256:badhex:00").is_err());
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
        assert!(parse_args(["--listen", "127.0.0.1:21118", "--capture", "bogus"]).is_err());
        assert!(parse_args(["--listen", "127.0.0.1:21118", "--monitor", "abc"]).is_err());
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

        let identity = load_identity_with_sources(&cfg, None, None, None).unwrap();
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
        let identity = load_identity_with_sources(&cfg, None, None, None).unwrap();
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

        // --no-random-password and --managed fail closed when no auth is configured.
        let CliAction::Run(fail_cfg) =
            parse_args(["--listen", "127.0.0.1:21118", "--no-random-password"]).unwrap()
        else {
            panic!("expected Run action");
        };
        assert!(load_identity_with_sources(&fail_cfg, None, None, None).is_err());

        let CliAction::Run(managed_cfg) =
            parse_args(["--listen", "127.0.0.1:21118", "--managed"]).unwrap()
        else {
            panic!("expected Run action");
        };
        assert!(load_identity_with_sources(&managed_cfg, None, None, None).is_err());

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
        let pw_id =
            load_identity_with_sources(&pw_cfg, Some("env-ignored".into()), None, None).unwrap();
        assert_eq!(pw_id.auth_policy.password.as_deref(), Some("file-secret"));

        let env_id =
            load_identity_with_sources(&cfg, Some("env-secret".into()), None, None).unwrap();
        assert_eq!(env_id.auth_policy.password.as_deref(), Some("env-secret"));
        assert!(env_id.generated_password.is_none());

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn test_parse_service_flag_and_config_key() {
        let CliAction::Run(cfg) = parse_args(["--listen", "0.0.0.0:4050", "--service"]).unwrap()
        else {
            panic!("expected Run");
        };
        assert!(cfg.service);
    }
}
