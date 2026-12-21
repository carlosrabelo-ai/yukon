use std::collections::BTreeMap;
use std::env;
use std::fmt;
use std::fs;
use std::io;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use rand::rngs::OsRng;
use rand::RngCore;
use sha2::{Digest, Sha256};
use yukon_proto::{
    default_ssh_dir, encode_hex, encode_password_psk, generate_session_password,
    load_authorized_keys, load_or_generate_keypair, AuthorizedKeysSource, HostAuthPolicy,
    ProtoError, SigningKey,
};

pub const DEFAULT_LISTEN_ADDR: &str = "0.0.0.0:4095";
pub const DEFAULT_CONTROL_LISTEN_ADDR: &str = "0.0.0.0:4096";
pub const DEFAULT_FPS: u32 = 30;
pub const DEFAULT_BITRATE: u32 = 2_000_000;
const ADMIN_HASH_ROUNDS: u32 = 10_000;
const ADMIN_HASH_DOMAIN: &[u8] = b"yukon-admin-v1:";

pub const USAGE: &str = "\
yukon-host - Yukon remote desktop host agent

USAGE:
    yukon-host --listen [ip:port] [OPTIONS]
    yukon-host <CONFIG_OPTIONS> [--config <path>]
    yukon-host --hash-password

BEHAVIOR:
    - Running with no arguments prints this help.
    - Configuration flags (--password, --view-only, --fps, --bitrate, etc.) are persisted to host.conf.
    - Without --listen, yukon-host saves the options to host.conf and exits.
    - With --listen [ip:port], yukon-host saves any provided options to host.conf and starts serving.

OPTIONS:
    --config <path>              Config file path (default: ~/.config/yukon/host.conf or /etc/yukon/host.conf)
    --listen [ip:port]           Start host listener (default: host.conf value or 0.0.0.0:4095; saves if address given)
    --control-listen [addr|off]  Web Control Panel address or 'off' (default: 0.0.0.0:4096)
    --server <ip:port>           Optional rendezvous server address (requires --id when running)
    --id <host_id>               Optional host identifier for rendezvous registration (requires --server when running)
    --password <secret>          Save encrypted viewer password (psk:<hex>) to host.conf (or YUKON_PASSWORD)
    --ssh-auth [bool]            Enable/disable OpenSSH key auth via ~/.ssh/authorized_keys (default: true)
    --authorized-keys <file>     Path to authorized_keys file (OpenSSH ssh-ed25519 or hex, hot-reloaded)
    --managed [bool]             Enable/disable managed/classroom mode (ignores SIGHUP, requires explicit auth)
    --service                    Run as a Windows Service under the Win32 Service Control Manager (Windows only)
    --view-only [bool]           Enable/disable remote mouse and keyboard input blocking (default: true)
    --admin-password <secret>    Save hashed admin password (sha256:...) to host.conf (or YUKON_ADMIN_PASSWORD)
    --monitor <index|all>        Monitor to capture (0-based index or 'all', default: 0)
    --capture <backend>          Capture backend: auto, drm, wayland, x11 (default: auto)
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
        state = round.finalize().into();
    }
    state
}

fn decode_hex_fixed<const N: usize>(hex: &str) -> Result<[u8; N], String> {
    if hex.len() != N * 2 {
        return Err(format!(
            "expected {} hex characters, got {}",
            N * 2,
            hex.len()
        ));
    }
    let mut out = [0u8; N];
    for (idx, chunk) in hex.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        let hi = hex_nibble(chunk[0]).ok_or_else(|| "invalid hex character".to_owned())?;
        let lo = hex_nibble(chunk[1]).ok_or_else(|| "invalid hex character".to_owned())?;
        out[idx] = (hi << 4) | lo;
    }
    Ok(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Generates a salted SHA-256 administrator password hash (`sha256:<hex_salt>:<hex_digest>`).
#[must_use]
pub fn hash_admin_password(password: &str) -> String {
    let mut salt = [0u8; 16];
    OsRng.fill_bytes(&mut salt);
    let digest = derive_admin_digest(&salt, password);
    format!("sha256:{}:{}", encode_hex(&salt), encode_hex(&digest))
}

impl AdminCredential {
    /// Parses either a salted `sha256:<hex_salt>:<hex_digest>` hash or a plaintext secret.
    pub fn parse(raw: &str) -> Result<Self, String> {
        if raw.is_empty() {
            return Err("administrator password must not be empty".to_owned());
        }
        if let Some(rest) = raw.strip_prefix("sha256:") {
            let Some((salt_hex, digest_hex)) = rest.split_once(':') else {
                return Err(
                    "invalid admin password hash (expected sha256:<32-hex-salt>:<64-hex-digest>)"
                        .to_owned(),
                );
            };
            let salt = decode_hex_fixed::<16>(salt_hex)
                .map_err(|e| format!("invalid admin password salt: {e}"))?;
            let digest = decode_hex_fixed::<32>(digest_hex)
                .map_err(|e| format!("invalid admin password digest: {e}"))?;
            Ok(Self::SaltedSha256 { salt, digest })
        } else {
            Ok(Self::Plain(raw.to_owned()))
        }
    }

    /// Verifies a candidate administrator password in constant time.
    #[must_use]
    pub fn verify(&self, candidate: &str) -> bool {
        match self {
            Self::Plain(secret) => constant_time_eq(secret.as_bytes(), candidate.as_bytes()),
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
    pub resolved_config_path: Option<PathBuf>,
    pub pending_config_writes: Vec<(String, String)>,
    pub listen: SocketAddr,
    pub rendezvous: Option<RendezvousConfig>,
    pub password: Option<String>,
    pub ssh_auth: bool,
    pub authorized_keys_override: Option<PathBuf>,
    pub managed: bool,
    pub service: bool,
    pub view_only: bool,
    pub admin_password: Option<String>,
    pub control_listen: Option<SocketAddr>,
    pub monitor: MonitorSelection,
    pub capture: CaptureBackend,
    pub fps: u32,
    pub bitrate: u32,
    pub key_dir: Option<PathBuf>,
}

/// Configuration persistence request when CLI options are provided without `--listen`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveConfigRequest {
    pub config_path: PathBuf,
    pub entries: Vec<(String, String)>,
}

/// Top-level CLI outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliAction {
    Help,
    Version,
    HashPassword,
    SaveConfig(SaveConfigRequest),
    Run(Box<HostConfig>),
}

/// Loaded host identity (optional Ed25519 key for rendezvous), viewer auth policy, and admin auth.
pub struct HostIdentity {
    pub signing_key: Option<SigningKey>,
    pub auth_policy: HostAuthPolicy,
    pub generated_password: Option<String>,
    pub admin_credential: Option<AdminCredential>,
}

/// Returns the default `host.conf` path for the current platform and privilege level.
#[must_use]
pub fn default_config_path() -> Option<PathBuf> {
    #[cfg(unix)]
    {
        // SAFETY: `libc::geteuid()` is always safe to call.
        if unsafe { libc::geteuid() == 0 } {
            return Some(PathBuf::from("/etc/yukon/host.conf"));
        }
        if let Ok(xdg) = env::var("XDG_CONFIG_HOME") {
            if !xdg.is_empty() {
                return Some(PathBuf::from(xdg).join("yukon").join("host.conf"));
            }
        }
        env::var("HOME").ok().filter(|h| !h.is_empty()).map(|h| {
            PathBuf::from(h)
                .join(".config")
                .join("yukon")
                .join("host.conf")
        })
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(pd) = env::var("ProgramData") {
            if !pd.is_empty() {
                return Some(PathBuf::from(pd).join("Yukon").join("host.conf"));
            }
        }
        env::var("APPDATA")
            .ok()
            .filter(|a| !a.is_empty())
            .map(|a| PathBuf::from(a).join("Yukon").join("host.conf"))
    }
    #[cfg(not(any(unix, target_os = "windows")))]
    {
        None
    }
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

fn parse_control_listen(raw: &str) -> Result<Option<SocketAddr>, String> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("off") || trimmed.eq_ignore_ascii_case("none") {
        return Ok(None);
    }
    trimmed
        .parse::<SocketAddr>()
        .map(Some)
        .map_err(|e| format!("invalid control_listen address '{trimmed}': {e}"))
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

/// Updates or appends `key = value` inside `path`, creating parent directories and restricting
/// permissions to `0600` on Unix.
pub fn persist_config_entry(path: &Path, key: &str, value: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let existing = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => String::new(),
        Err(err) => return Err(err),
    };

    let target_key = key.trim().to_ascii_lowercase().replace('-', "_");
    let new_line = format!("{target_key} = {value}");
    let mut lines: Vec<String> = existing.lines().map(ToOwned::to_owned).collect();
    let mut replaced = false;

    for line in &mut lines {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if let Some((k, _)) = trimmed.split_once('=') {
            let norm = k.trim().to_ascii_lowercase().replace('-', "_");
            if norm == target_key {
                *line = new_line.clone();
                replaced = true;
            }
        }
    }

    if !replaced {
        lines.push(new_line);
    }

    let mut content = lines.join("\n");
    content.push('\n');
    fs::write(path, content)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }

    Ok(())
}

/// Persists a list of `(key, value)` entries into `path`, creating parent directories and
/// restricting permissions to `0600` on Unix.
pub fn persist_config_entries(path: &Path, entries: &[(String, String)]) -> io::Result<()> {
    for (k, v) in entries {
        persist_config_entry(path, k, v)?;
    }
    Ok(())
}

/// Persists CLI-provided configuration overrides from a `Run` config into its resolved `host.conf`,
/// returning the written path if any entries were persisted.
pub fn persist_host_config_writes(config: &HostConfig) -> io::Result<Option<PathBuf>> {
    if config.pending_config_writes.is_empty() {
        return Ok(None);
    }
    let Some(path) = &config.resolved_config_path else {
        return Ok(None);
    };
    persist_config_entries(path, &config.pending_config_writes)?;
    Ok(Some(path.clone()))
}

fn record_write(writes: &mut Vec<(String, String)>, key: &str, value: String) {
    if let Some(existing) = writes.iter_mut().find(|(k, _)| k == key) {
        existing.1 = value;
    } else {
        writes.push((key.to_owned(), value));
    }
}

/// Parses command-line arguments (excluding argv[0]), automatically loading `default_config_path()`
/// when present unless overridden by `--config <path>`.
pub fn parse_args<I, S>(args: I) -> Result<CliAction, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    parse_args_with_default_config(args, default_config_path())
}

/// Parses command-line arguments using an explicit default config path (pass `None` in tests).
pub fn parse_args_with_default_config<I, S>(
    args: I,
    default_cfg: Option<PathBuf>,
) -> Result<CliAction, String>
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
    let mut has_non_config_flags = false;
    let mut scan = 0;
    while scan < items.len() {
        if items[scan] == "--config" {
            let val = next_value(&items, &mut scan, "--config")?;
            config_file = Some(PathBuf::from(val));
        } else {
            has_non_config_flags = true;
        }
        scan += 1;
    }

    let resolved_config_path = config_file.clone().or(default_cfg);

    let mut listen: SocketAddr = DEFAULT_LISTEN_ADDR
        .parse()
        .expect("valid default listen addr");
    let mut control_listen: Option<SocketAddr> = Some(
        DEFAULT_CONTROL_LISTEN_ADDR
            .parse()
            .expect("valid default control listen addr"),
    );
    let mut server: Option<SocketAddr> = None;
    let mut host_id: Option<String> = None;
    let mut password: Option<String> = None;
    let mut ssh_auth = false;
    let mut authorized_keys_override: Option<PathBuf> = None;
    let mut managed = false;
    let mut service = false;
    let mut view_only = false;
    let mut admin_password: Option<String> = None;
    let mut monitor = MonitorSelection::default();
    let mut capture = CaptureBackend::default();
    let mut fps: u32 = DEFAULT_FPS;
    let mut bitrate: u32 = DEFAULT_BITRATE;
    let mut key_dir: Option<PathBuf> = None;

    // Load existing config file if present. When an explicit `--config <path>` does not exist yet:
    // allow creating it if configuration flags are being written, otherwise fail clearly.
    let file_to_load = if let Some(ref explicit) = config_file {
        (explicit.exists() || !has_non_config_flags).then_some(explicit.as_path())
    } else {
        resolved_config_path.as_deref().filter(|p| p.exists())
    };

    if let Some(cfg_path) = file_to_load {
        let map = load_config_map(cfg_path)?;
        for (k, v) in map {
            match k.as_str() {
                "listen" => {
                    listen = v
                        .parse::<SocketAddr>()
                        .map_err(|e| format!("invalid config listen '{v}': {e}"))?;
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
                "ssh_auth" => {
                    ssh_auth = parse_bool(&k, &v)?;
                }
                "authorized_keys" => {
                    authorized_keys_override = Some(PathBuf::from(v));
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
                "control_listen" => {
                    control_listen = parse_control_listen(&v)?;
                }
                "monitor" => {
                    monitor = MonitorSelection::parse_str(&v)?;
                }
                "capture" => {
                    capture = CaptureBackend::parse_str(&v)?;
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

    let mut should_run = false;
    let mut pending_writes: Vec<(String, String)> = Vec::new();

    let mut i = 0;
    while i < items.len() {
        match items[i].as_str() {
            "--config" => {
                let _ = next_value(&items, &mut i, "--config")?;
            }
            "--listen" => {
                should_run = true;
                if let Some(val) = next_optional_value(&items, &mut i) {
                    listen = val
                        .parse::<SocketAddr>()
                        .map_err(|e| format!("invalid --listen address '{val}': {e}"))?;
                    record_write(&mut pending_writes, "listen", listen.to_string());
                }
            }
            "--server" => {
                let val = next_value(&items, &mut i, "--server")?;
                let parsed = val
                    .parse::<SocketAddr>()
                    .map_err(|e| format!("invalid --server address '{val}': {e}"))?;
                server = Some(parsed);
                record_write(&mut pending_writes, "server", parsed.to_string());
            }
            "--id" => {
                let val = next_value(&items, &mut i, "--id")?;
                if val.trim().is_empty() {
                    return Err("--id must not be empty".to_owned());
                }
                host_id = Some(val.to_owned());
                record_write(&mut pending_writes, "id", val.to_owned());
            }
            "--password" => {
                let val = next_value(&items, &mut i, "--password")?;
                if val.is_empty() {
                    return Err("--password must not be empty".to_owned());
                }
                let encoded = encode_password_psk(val);
                password = Some(val.to_owned());
                record_write(&mut pending_writes, "password", encoded);
            }
            "--ssh-auth" => {
                ssh_auth = next_optional_bool(&items, &mut i, "--ssh-auth")?;
                record_write(&mut pending_writes, "ssh_auth", ssh_auth.to_string());
            }
            "--authorized-keys" => {
                let val = next_value(&items, &mut i, "--authorized-keys")?;
                authorized_keys_override = Some(PathBuf::from(val));
                record_write(&mut pending_writes, "authorized_keys", val.to_owned());
            }
            "--managed" => {
                managed = next_optional_bool(&items, &mut i, "--managed")?;
                record_write(&mut pending_writes, "managed", managed.to_string());
            }
            "--service" => {
                service = true;
                should_run = true;
            }
            "--view-only" => {
                view_only = next_optional_bool(&items, &mut i, "--view-only")?;
                record_write(&mut pending_writes, "view_only", view_only.to_string());
            }
            "--admin-password" => {
                let val = next_value(&items, &mut i, "--admin-password")?;
                if val.is_empty() {
                    return Err("--admin-password must not be empty".to_owned());
                }
                let stored = if val.starts_with("sha256:") {
                    val.to_owned()
                } else {
                    hash_admin_password(val)
                };
                admin_password = Some(val.to_owned());
                record_write(&mut pending_writes, "admin_password", stored);
            }
            "--control-listen" => {
                if let Some(val) = next_optional_value(&items, &mut i) {
                    control_listen = parse_control_listen(val)?;
                } else {
                    control_listen = Some(
                        DEFAULT_CONTROL_LISTEN_ADDR
                            .parse()
                            .expect("valid default control listen addr"),
                    );
                }
                let serialized = control_listen
                    .map(|a| a.to_string())
                    .unwrap_or_else(|| "off".to_owned());
                record_write(&mut pending_writes, "control_listen", serialized);
            }
            "--monitor" => {
                let val = next_value(&items, &mut i, "--monitor")?;
                monitor = MonitorSelection::parse_str(val)?;
                record_write(&mut pending_writes, "monitor", monitor.to_string());
            }
            "--capture" => {
                let val = next_value(&items, &mut i, "--capture")?;
                capture = CaptureBackend::parse_str(val)?;
                record_write(&mut pending_writes, "capture", capture.as_str().to_owned());
            }
            "--fps" => {
                let val = next_value(&items, &mut i, "--fps")?;
                fps = val
                    .parse::<u32>()
                    .map_err(|e| format!("invalid --fps value '{val}': {e}"))?;
                if fps == 0 {
                    return Err("--fps must be greater than 0".to_owned());
                }
                record_write(&mut pending_writes, "fps", fps.to_string());
            }
            "--bitrate" => {
                let val = next_value(&items, &mut i, "--bitrate")?;
                bitrate = val
                    .parse::<u32>()
                    .map_err(|e| format!("invalid --bitrate value '{val}': {e}"))?;
                if bitrate == 0 {
                    return Err("--bitrate must be greater than 0".to_owned());
                }
                record_write(&mut pending_writes, "bitrate", bitrate.to_string());
            }
            "--key-dir" => {
                let val = next_value(&items, &mut i, "--key-dir")?;
                key_dir = Some(PathBuf::from(val));
                record_write(&mut pending_writes, "key_dir", val.to_owned());
            }
            other => {
                return Err(format!("unknown argument: {other}"));
            }
        }
        i += 1;
    }

    if !should_run {
        if pending_writes.is_empty() {
            return Err(
                "nothing to do: pass --listen to start the host or configuration options (e.g. --password, --fps, --view-only) to update host.conf"
                    .to_owned(),
            );
        }
        let config_path = resolved_config_path.ok_or_else(|| {
            "cannot determine host.conf path; pass --config <path> explicitly".to_owned()
        })?;
        return Ok(CliAction::SaveConfig(SaveConfigRequest {
            config_path,
            entries: pending_writes,
        }));
    }

    // If an explicit `--config` was given without any config writes and does not exist, report it.
    if let Some(ref explicit) = config_file {
        if !explicit.exists() && pending_writes.is_empty() {
            return Err(format!(
                "failed to read config file '{}': No such file or directory",
                explicit.display()
            ));
        }
    }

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
        resolved_config_path,
        pending_config_writes: pending_writes,
        listen,
        rendezvous,
        password,
        ssh_auth,
        authorized_keys_override,
        managed,
        service,
        view_only,
        admin_password,
        control_listen,
        monitor,
        capture,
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

fn next_optional_value<'a>(items: &'a [String], index: &mut usize) -> Option<&'a str> {
    if let Some(next) = items.get(*index + 1) {
        if !next.starts_with('-') {
            *index += 1;
            return Some(next.as_str());
        }
    }
    None
}

fn next_optional_bool(items: &[String], index: &mut usize, flag: &str) -> Result<bool, String> {
    match next_optional_value(items, index) {
        Some(raw) => parse_bool(flag, raw),
        None => Ok(true),
    }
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

    let mut password = config.password.clone().or(env_password);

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
        if config.managed {
            return Err(ProtoError::InvalidKeyFile(
                "no authentication method configured (required when --managed is set)",
            ));
        }
        let ephemeral = generate_session_password();
        password = Some(ephemeral.clone());
        generated_password = Some(ephemeral);
    }

    let raw_admin = config.admin_password.clone().or(env_admin_password);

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
        PASSWORD_PSK_PREFIX,
    };

    use super::{
        hash_admin_password, load_identity_with_sources, parse_args_with_default_config,
        parse_config_file, persist_config_entries, persist_host_config_writes, AdminCredential,
        CaptureBackend, CliAction, MonitorSelection, DEFAULT_BITRATE, DEFAULT_CONTROL_LISTEN_ADDR,
        DEFAULT_FPS, DEFAULT_LISTEN_ADDR,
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
        // Running with zero args shows help.
        assert_eq!(
            parse_args_with_default_config(std::iter::empty::<&str>(), None).unwrap(),
            CliAction::Help
        );

        // Passing `--listen` without an address runs with defaults (0.0.0.0:4095 / 0.0.0.0:4096).
        let CliAction::Run(default_cfg) =
            parse_args_with_default_config(["--listen"], None).unwrap()
        else {
            panic!("expected Run action");
        };
        assert_eq!(default_cfg.listen, DEFAULT_LISTEN_ADDR.parse().unwrap());
        assert_eq!(
            default_cfg.control_listen,
            Some(DEFAULT_CONTROL_LISTEN_ADDR.parse().unwrap())
        );
        assert_eq!(default_cfg.fps, DEFAULT_FPS);
        assert_eq!(default_cfg.bitrate, DEFAULT_BITRATE);
        assert_eq!(default_cfg.key_dir, None);
        assert!(!default_cfg.ssh_auth);
        assert!(!default_cfg.managed);
        assert!(!default_cfg.view_only);
        assert_eq!(default_cfg.monitor, MonitorSelection::Index(0));
        assert_eq!(default_cfg.capture, CaptureBackend::Auto);
        assert!(default_cfg.pending_config_writes.is_empty());

        let action = parse_args_with_default_config(
            [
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
            ],
            None,
        )
        .unwrap();
        let CliAction::Run(cfg) = action else {
            panic!("expected Run action");
        };
        assert_eq!(cfg.listen, "0.0.0.0:22222".parse().unwrap());
        assert_eq!(cfg.fps, 60);
        assert_eq!(cfg.bitrate, 4_000_000);
        assert_eq!(cfg.key_dir, Some(PathBuf::from("/tmp/yukon-keys")));
        assert_eq!(cfg.password.as_deref(), Some("s3cr3t"));
        assert!(cfg.ssh_auth);
        assert!(cfg.managed);
        assert!(cfg.view_only);
        assert_eq!(cfg.monitor, MonitorSelection::Index(1));
        assert_eq!(cfg.capture, CaptureBackend::Drm);
        assert_eq!(cfg.control_listen, Some("127.0.0.1:4051".parse().unwrap()));
        assert_eq!(cfg.admin_password.as_deref(), Some("admin-pw"));
        assert!(cfg
            .pending_config_writes
            .iter()
            .any(|(k, v)| k == "password" && v.starts_with(PASSWORD_PSK_PREFIX)));
        assert!(cfg
            .pending_config_writes
            .iter()
            .any(|(k, v)| k == "fps" && v == "60"));
        assert!(cfg
            .pending_config_writes
            .iter()
            .any(|(k, v)| k == "view_only" && v == "true"));

        let CliAction::Run(off_cfg) =
            parse_args_with_default_config(["--listen", "--control-listen", "off"], None).unwrap()
        else {
            panic!("expected Run action");
        };
        assert_eq!(off_cfg.control_listen, None);

        assert_eq!(
            parse_args_with_default_config(["--help"], None).unwrap(),
            CliAction::Help
        );
        assert_eq!(
            parse_args_with_default_config(["--hash-password"], None).unwrap(),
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
                 listen = 0.0.0.0:4095\n\
                 password = \"class-pass\"\n\
                 managed = true\n\
                 view_only = true\n\
                 monitor = all\n\
                 capture = x11\n\
                 control_listen = 0.0.0.0:4096\n\
                 admin_password = '{hashed}'\n\
                 fps = 24\n"
            ),
        )
        .unwrap();

        let map = parse_config_file(&fs::read_to_string(&conf_path).unwrap()).unwrap();
        assert_eq!(map.get("monitor").map(String::as_str), Some("all"));

        // CLI flags with `--listen` override config file defaults and queue persistence writes.
        let CliAction::Run(cfg) = parse_args_with_default_config(
            [
                "--config",
                conf_path.to_str().unwrap(),
                "--listen",
                "--fps",
                "30",
                "--monitor",
                "2",
                "--view-only",
                "false",
            ],
            None,
        )
        .unwrap() else {
            panic!("expected Run action");
        };
        assert_eq!(cfg.listen, "0.0.0.0:4095".parse().unwrap());
        assert_eq!(cfg.password.as_deref(), Some("class-pass"));
        assert!(cfg.managed);
        assert!(!cfg.view_only);
        assert_eq!(cfg.monitor, MonitorSelection::Index(2));
        assert_eq!(cfg.capture, CaptureBackend::X11);
        assert_eq!(cfg.control_listen, Some("0.0.0.0:4096".parse().unwrap()));
        assert_eq!(cfg.fps, 30);

        let saved_path = persist_host_config_writes(&cfg).unwrap();
        assert_eq!(saved_path.as_deref(), Some(conf_path.as_path()));
        let persisted_map = parse_config_file(&fs::read_to_string(&conf_path).unwrap()).unwrap();
        assert_eq!(persisted_map.get("fps").map(String::as_str), Some("30"));
        assert_eq!(persisted_map.get("monitor").map(String::as_str), Some("2"));
        assert_eq!(
            persisted_map.get("view_only").map(String::as_str),
            Some("false")
        );

        let identity = load_identity_with_sources(&cfg, None, None, None).unwrap();
        let admin = identity
            .admin_credential
            .expect("expected admin credential");
        assert!(admin.verify("teacher-secret"));
        assert!(!admin.verify("wrong-secret"));

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn test_cli_options_without_listen_save_config_and_exit() {
        let dir = unique_temp_dir("persist_cfg");
        let conf_path = dir.join("host.conf");

        // Config flags without `--listen` return SaveConfig and do not start the host.
        let CliAction::SaveConfig(save) = parse_args_with_default_config(
            [
                "--password",
                "lab-secret",
                "--admin-password",
                "admin-123",
                "--view-only",
                "--fps",
                "60",
                "--bitrate",
                "4000000",
            ],
            Some(conf_path.clone()),
        )
        .unwrap() else {
            panic!("expected SaveConfig");
        };
        assert_eq!(save.config_path, conf_path);

        persist_config_entries(&save.config_path, &save.entries).unwrap();

        let text = fs::read_to_string(&conf_path).unwrap();
        assert!(!text.contains("lab-secret"));
        assert!(!text.contains("admin-123"));
        assert!(text.contains(&format!("password = {PASSWORD_PSK_PREFIX}")));
        assert!(text.contains("admin_password = sha256:"));
        assert!(text.contains("view_only = true"));
        assert!(text.contains("fps = 60"));
        assert!(text.contains("bitrate = 4000000"));

        // Explicit `--config <nonexistent> --password ...` also works without pre-existing file.
        let explicit_conf = dir.join("explicit.conf");
        let CliAction::SaveConfig(explicit_save) = parse_args_with_default_config(
            [
                "--config",
                explicit_conf.to_str().unwrap(),
                "--password",
                "only-viewer",
            ],
            None,
        )
        .unwrap() else {
            panic!("expected SaveConfig for explicit --config");
        };
        persist_config_entries(&explicit_save.config_path, &explicit_save.entries).unwrap();
        assert!(fs::read_to_string(&explicit_conf)
            .unwrap()
            .contains(&format!("password = {PASSWORD_PSK_PREFIX}")));

        // Subsequent launch with `--listen` automatically reloads all persisted settings.
        let CliAction::Run(reloaded) =
            parse_args_with_default_config(["--listen"], Some(conf_path.clone())).unwrap()
        else {
            panic!("expected Run");
        };
        assert!(reloaded
            .password
            .as_deref()
            .is_some_and(|p| p.starts_with(PASSWORD_PSK_PREFIX)));
        assert!(reloaded.view_only);
        assert_eq!(reloaded.fps, 60);
        assert_eq!(reloaded.bitrate, 4_000_000);
        let id = load_identity_with_sources(&reloaded, None, None, None).unwrap();
        assert!(id.admin_credential.unwrap().verify("admin-123"));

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
    fn test_parse_rejects_invalid_flags_and_zero_fps() {
        assert!(parse_args_with_default_config(["--fps", "0"], None).is_err());
        assert!(parse_args_with_default_config(["--bitrate", "0"], None).is_err());
        assert!(parse_args_with_default_config(["--reselect"], None).is_err());
        assert!(parse_args_with_default_config(["--password-file", "/tmp/pw"], None).is_err());
        assert!(parse_args_with_default_config(["--no-random-password"], None).is_err());
        assert!(parse_args_with_default_config(["--capture", "bogus"], None).is_err());
        assert!(parse_args_with_default_config(["--monitor", "abc"], None).is_err());
    }

    #[test]
    fn test_parse_rendezvous_pair_and_reject_partial_flags() {
        let CliAction::Run(cfg) = parse_args_with_default_config(
            ["--listen", "--server", "127.0.0.1:21116", "--id", "work-pc"],
            None,
        )
        .unwrap() else {
            panic!("expected Run action");
        };
        let rdv = cfg.rendezvous.expect("expected rendezvous config");
        assert_eq!(rdv.server, "127.0.0.1:21116".parse().unwrap());
        assert_eq!(rdv.host_id, "work-pc");

        // Providing only one of --server or --id when running (--listen) must fail.
        assert!(
            parse_args_with_default_config(["--listen", "--server", "127.0.0.1:21116"], None)
                .is_err()
        );
        assert!(parse_args_with_default_config(["--listen", "--id", "work-pc"], None).is_err());
        assert!(parse_args_with_default_config(
            ["--listen", "--server", "127.0.0.1:21116", "--id", "   "],
            None
        )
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

        let action =
            parse_args_with_default_config(["--listen", "--key-dir", dir.to_str().unwrap()], None)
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
    fn test_load_identity_zero_config_ephemeral_password_and_env_fallback() {
        // Zero-config direct mode generates ephemeral password and creates no signing key.
        let CliAction::Run(cfg) = parse_args_with_default_config(["--listen"], None).unwrap()
        else {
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

        // --managed fails closed when no auth is configured.
        let CliAction::Run(managed_cfg) =
            parse_args_with_default_config(["--listen", "--managed"], None).unwrap()
        else {
            panic!("expected Run action");
        };
        assert!(load_identity_with_sources(&managed_cfg, None, None, None).is_err());

        let env_id =
            load_identity_with_sources(&cfg, Some("env-secret".into()), None, None).unwrap();
        assert_eq!(env_id.auth_policy.password.as_deref(), Some("env-secret"));
        assert!(env_id.generated_password.is_none());
    }

    #[test]
    fn test_parse_service_flag_and_config_key() {
        let CliAction::Run(cfg) = parse_args_with_default_config(["--service"], None).unwrap()
        else {
            panic!("expected Run");
        };
        assert!(cfg.service);
    }
}
