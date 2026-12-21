//! Embedded pure-Rust HTTP/1.1 local Web Control Panel for `yukon-host`.
//!
//! Binds on loopback (`127.0.0.1:<port>`) by default with zero external web framework
//! dependencies, authenticating mutating actions via constant-time administrator password
//! verification and ephemeral 256-bit `HttpOnly; SameSite=Strict` session cookies.

use std::collections::{HashMap, HashSet};
use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rand::rngs::OsRng;
use rand::RngCore;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;
use yukon_proto::{encode_hex, encode_password_psk, DEFAULT_AUTH_FAILURE_DELAY};

use crate::config::{persist_config_entry, AdminCredential, MonitorSelection};
use crate::net::HostState;

const INDEX_HTML: &str = include_str!("control_panel.html");
const COOKIE_NAME: &str = "yukon_admin";
const MAX_REQUEST_BYTES: usize = 16 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_ACTIVE_SESSIONS: usize = 64;

/// Runtime context shared across HTTP connections handled by the Control Panel.
pub struct ControlPanelContext {
    pub state: Arc<HostState>,
    pub listen_addr: SocketAddr,
    pub rendezvous_id: Option<String>,
    pub managed: bool,
    pub admin_credential: Option<AdminCredential>,
    pub config_path: Option<PathBuf>,
    pub auth_failure_delay: Duration,
    pub shutdown_notify: Arc<Notify>,
    sessions: Mutex<HashSet<String>>,
}

impl ControlPanelContext {
    /// Creates a new Control Panel context with the standard 500ms auth failure delay.
    #[must_use]
    pub fn new(
        state: Arc<HostState>,
        listen_addr: SocketAddr,
        rendezvous_id: Option<String>,
        managed: bool,
        admin_credential: Option<AdminCredential>,
        config_path: Option<PathBuf>,
        shutdown_notify: Arc<Notify>,
    ) -> Arc<Self> {
        Self::with_failure_delay(
            state,
            listen_addr,
            rendezvous_id,
            managed,
            admin_credential,
            config_path,
            DEFAULT_AUTH_FAILURE_DELAY,
            shutdown_notify,
        )
    }

    /// Creates a Control Panel context with a custom auth failure delay (useful in tests).
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn with_failure_delay(
        state: Arc<HostState>,
        listen_addr: SocketAddr,
        rendezvous_id: Option<String>,
        managed: bool,
        admin_credential: Option<AdminCredential>,
        config_path: Option<PathBuf>,
        auth_failure_delay: Duration,
        shutdown_notify: Arc<Notify>,
    ) -> Arc<Self> {
        Arc::new(Self {
            state,
            listen_addr,
            rendezvous_id,
            managed,
            admin_credential,
            config_path,
            auth_failure_delay,
            shutdown_notify,
            sessions: Mutex::new(HashSet::new()),
        })
    }

    fn issue_session_token(&self) -> String {
        let mut raw = [0u8; 32];
        OsRng.fill_bytes(&mut raw);
        let token = encode_hex(&raw);
        if let Ok(mut guard) = self.sessions.lock() {
            if guard.len() >= MAX_ACTIVE_SESSIONS {
                guard.clear();
            }
            guard.insert(token.clone());
        }
        token
    }

    fn revoke_session_token(&self, token: &str) {
        if let Ok(mut guard) = self.sessions.lock() {
            guard.remove(token);
        }
    }

    fn has_valid_session_token(&self, candidate: &str) -> bool {
        let Ok(guard) = self.sessions.lock() else {
            return false;
        };
        let mut matched = false;
        for existing in guard.iter() {
            if constant_time_eq_str(existing, candidate) {
                matched = true;
            }
        }
        matched
    }

    fn is_request_authenticated(&self, req: &HttpRequest) -> bool {
        match &self.admin_credential {
            Some(cred) => {
                if let Some(pw) = req.header("x-yukon-admin-password") {
                    if cred.verify(pw) {
                        return true;
                    }
                }
                if let Some(token) = req.cookie(COOKIE_NAME) {
                    if self.has_valid_session_token(&token) {
                        return true;
                    }
                }
                false
            }
            // In managed mode, mutations are never allowed without an explicit admin password.
            None => !self.managed,
        }
    }

    fn build_status_json(&self, authenticated: bool) -> String {
        let backend = self
            .state
            .capture_backend
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| "none".to_owned());
        let monitors = self
            .state
            .monitors
            .lock()
            .map(|g| g.clone())
            .unwrap_or_default();
        let selected_monitor = self
            .state
            .selected_monitor
            .lock()
            .map(|g| g.to_string())
            .unwrap_or_else(|_| "0".to_owned());
        let allow_input = self.state.is_input_allowed();
        let active_viewers = self.state.active_viewer_count();
        let admin_protected = self.admin_credential.is_some();

        let mut out = String::with_capacity(256);
        out.push('{');
        out.push_str("\"listening\":");
        push_json_string(&mut out, &self.listen_addr.to_string());
        out.push_str(",\"rendezvous_id\":");
        match &self.rendezvous_id {
            Some(id) => push_json_string(&mut out, id),
            None => out.push_str("null"),
        }
        out.push_str(",\"managed\":");
        out.push_str(if self.managed { "true" } else { "false" });
        out.push_str(",\"capture_backend\":");
        push_json_string(&mut out, &backend);
        out.push_str(",\"monitors\":[");
        for (idx, m) in monitors.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            out.push_str("{\"index\":");
            out.push_str(&m.index.to_string());
            out.push_str(",\"name\":");
            push_json_string(&mut out, &m.name);
            out.push_str(",\"width\":");
            out.push_str(&m.width.to_string());
            out.push_str(",\"height\":");
            out.push_str(&m.height.to_string());
            out.push('}');
        }
        out.push_str("],\"selected_monitor\":");
        push_json_string(&mut out, &selected_monitor);
        out.push_str(",\"allow_input\":");
        out.push_str(if allow_input { "true" } else { "false" });
        out.push_str(",\"active_viewers\":");
        out.push_str(&active_viewers.to_string());
        out.push_str(",\"admin_protected\":");
        out.push_str(if admin_protected { "true" } else { "false" });
        out.push_str(",\"authenticated\":");
        out.push_str(if authenticated { "true" } else { "false" });
        out.push('}');
        out
    }
}

/// Runs the embedded HTTP/1.1 Control Panel accept loop until the listener fails or task aborts.
pub async fn run_control_server(
    listener: TcpListener,
    ctx: Arc<ControlPanelContext>,
) -> io::Result<()> {
    loop {
        let (stream, _peer) = listener.accept().await?;
        let conn_ctx = Arc::clone(&ctx);
        tokio::spawn(async move {
            let _ = handle_http_connection(stream, conn_ctx).await;
        });
    }
}

async fn handle_http_connection(
    mut stream: TcpStream,
    ctx: Arc<ControlPanelContext>,
) -> io::Result<()> {
    let req = match tokio::time::timeout(REQUEST_TIMEOUT, read_http_request(&mut stream)).await {
        Ok(Ok(Some(req))) => req,
        Ok(Ok(None)) => return Ok(()),
        Ok(Err(err)) => {
            let resp = HttpResponse::json(
                400,
                &format!("{{\"ok\":false,\"error\":{}}}", json_escape(&err)),
            );
            write_http_response(&mut stream, &resp).await?;
            return Ok(());
        }
        Err(_) => return Ok(()),
    };

    let (resp, trigger_shutdown) = route_request(&req, &ctx).await;
    write_http_response(&mut stream, &resp).await?;
    let _ = stream.shutdown().await;

    if trigger_shutdown {
        ctx.shutdown_notify.notify_waiters();
    }
    Ok(())
}

async fn route_request(req: &HttpRequest, ctx: &ControlPanelContext) -> (HttpResponse, bool) {
    let path = req.path.split('?').next().unwrap_or(&req.path);
    match (req.method.as_str(), path) {
        ("GET", "/") | ("GET", "/index.html") => (HttpResponse::html(200, INDEX_HTML), false),
        ("GET", "/api/status") => {
            let authed = ctx.is_request_authenticated(req);
            (
                HttpResponse::json(200, &ctx.build_status_json(authed)),
                false,
            )
        }
        ("POST", "/api/auth") => {
            let Some(cred) = &ctx.admin_credential else {
                if ctx.managed {
                    tokio::time::sleep(ctx.auth_failure_delay).await;
                    return (
                        HttpResponse::json(
                            401,
                            "{\"ok\":false,\"error\":\"managed mode requires an admin password\"}",
                        ),
                        false,
                    );
                }
                return (
                    HttpResponse::json(200, "{\"ok\":true,\"authenticated\":true}"),
                    false,
                );
            };

            let supplied = req
                .header("x-yukon-admin-password")
                .map(ToOwned::to_owned)
                .or_else(|| extract_password_from_body(&req.body));

            if supplied.as_deref().is_some_and(|pw| cred.verify(pw)) {
                let token = ctx.issue_session_token();
                let mut resp = HttpResponse::json(200, "{\"ok\":true,\"authenticated\":true}");
                resp.extra_headers.push((
                    "Set-Cookie".to_owned(),
                    format!("{COOKIE_NAME}={token}; HttpOnly; SameSite=Strict; Path=/"),
                ));
                (resp, false)
            } else {
                tokio::time::sleep(ctx.auth_failure_delay).await;
                (
                    HttpResponse::json(401, "{\"ok\":false,\"error\":\"invalid admin password\"}"),
                    false,
                )
            }
        }
        ("POST", "/api/logout") => {
            if let Some(token) = req.cookie(COOKIE_NAME) {
                ctx.revoke_session_token(&token);
            }
            let mut resp = HttpResponse::json(200, "{\"ok\":true}");
            resp.extra_headers.push((
                "Set-Cookie".to_owned(),
                format!("{COOKIE_NAME}=; Max-Age=0; HttpOnly; SameSite=Strict; Path=/"),
            ));
            (resp, false)
        }
        ("POST", "/api/config") => {
            if !ctx.is_request_authenticated(req) {
                tokio::time::sleep(ctx.auth_failure_delay).await;
                return (
                    HttpResponse::json(
                        401,
                        "{\"ok\":false,\"error\":\"admin authentication required\"}",
                    ),
                    false,
                );
            }

            let fields = match parse_flat_json_object(&req.body) {
                Ok(f) => f,
                Err(err) => {
                    return (
                        HttpResponse::json(
                            400,
                            &format!("{{\"ok\":false,\"error\":{}}}", json_escape(&err)),
                        ),
                        false,
                    );
                }
            };

            if let Some(val) = fields.get("allow_input") {
                match val {
                    JsonVal::Bool(b) => ctx.state.set_allow_input(*b),
                    _ => {
                        return (
                            HttpResponse::json(
                                400,
                                "{\"ok\":false,\"error\":\"allow_input must be a boolean\"}",
                            ),
                            false,
                        );
                    }
                }
            }

            if let Some(val) = fields.get("selected_monitor") {
                let raw = match val {
                    JsonVal::Str(s) => s.clone(),
                    JsonVal::Num(n) => n.clone(),
                    _ => {
                        return (
                            HttpResponse::json(
                                400,
                                "{\"ok\":false,\"error\":\"selected_monitor must be an index or 'all'\"}",
                            ),
                            false,
                        );
                    }
                };
                match MonitorSelection::parse_str(&raw) {
                    Ok(sel) => ctx.state.request_monitor_switch(sel),
                    Err(err) => {
                        return (
                            HttpResponse::json(
                                400,
                                &format!("{{\"ok\":false,\"error\":{}}}", json_escape(&err)),
                            ),
                            false,
                        );
                    }
                }
            }

            if let Some(val) = fields.get("viewer_password") {
                match val {
                    JsonVal::Str(pw) if !pw.is_empty() => {
                        let encoded = encode_password_psk(pw);
                        ctx.state.set_viewer_password(Some(encoded.clone()));
                        if let Some(ref cfg_path) = ctx.config_path {
                            if let Err(err) = persist_config_entry(cfg_path, "password", &encoded) {
                                eprintln!(
                                    "yukon-host: failed to persist viewer password to {}: {err}",
                                    cfg_path.display()
                                );
                            }
                        }
                    }
                    _ => {
                        return (
                            HttpResponse::json(
                                400,
                                "{\"ok\":false,\"error\":\"viewer_password must be a non-empty string\"}",
                            ),
                            false,
                        );
                    }
                }
            }

            (HttpResponse::json(200, &ctx.build_status_json(true)), false)
        }
        ("POST", "/api/shutdown") => {
            if !ctx.is_request_authenticated(req) {
                tokio::time::sleep(ctx.auth_failure_delay).await;
                return (
                    HttpResponse::json(
                        401,
                        "{\"ok\":false,\"error\":\"admin authentication required\"}",
                    ),
                    false,
                );
            }
            (
                HttpResponse::json(200, "{\"ok\":true,\"shutting_down\":true}"),
                true,
            )
        }
        (
            _,
            "/" | "/index.html" | "/api/status" | "/api/auth" | "/api/logout" | "/api/config"
            | "/api/shutdown",
        ) => (
            HttpResponse::json(405, "{\"ok\":false,\"error\":\"method not allowed\"}"),
            false,
        ),
        _ => (
            HttpResponse::json(404, "{\"ok\":false,\"error\":\"not found\"}"),
            false,
        ),
    }
}

// ---------------------------------------------------------------------------
// Minimal HTTP/1.1 request parser & response writer
// ---------------------------------------------------------------------------

struct HttpRequest {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: String,
}

impl HttpRequest {
    fn header(&self, lower_name: &str) -> Option<&str> {
        self.headers.get(lower_name).map(String::as_str)
    }

    fn cookie(&self, name: &str) -> Option<String> {
        let header = self.header("cookie")?;
        for pair in header.split(';') {
            let trimmed = pair.trim();
            if let Some((k, v)) = trimmed.split_once('=') {
                if k.trim() == name {
                    return Some(v.trim().to_owned());
                }
            }
        }
        None
    }
}

struct HttpResponse {
    status: u16,
    content_type: &'static str,
    body: String,
    extra_headers: Vec<(String, String)>,
}

impl HttpResponse {
    fn html(status: u16, body: &str) -> Self {
        Self {
            status,
            content_type: "text/html; charset=utf-8",
            body: body.to_owned(),
            extra_headers: Vec::new(),
        }
    }

    fn json(status: u16, body: &str) -> Self {
        Self {
            status,
            content_type: "application/json; charset=utf-8",
            body: body.to_owned(),
            extra_headers: Vec::new(),
        }
    }

    fn reason(&self) -> &'static str {
        match self.status {
            200 => "OK",
            400 => "Bad Request",
            401 => "Unauthorized",
            404 => "Not Found",
            405 => "Method Not Allowed",
            _ => "Internal Server Error",
        }
    }
}

async fn read_http_request(stream: &mut TcpStream) -> Result<Option<HttpRequest>, String> {
    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 1024];

    let header_end = loop {
        if let Some(pos) = find_header_end(&buf) {
            break pos;
        }
        if buf.len() >= MAX_REQUEST_BYTES {
            return Err("request headers exceed size limit".into());
        }
        let n = stream
            .read(&mut tmp)
            .await
            .map_err(|e| format!("read error: {e}"))?;
        if n == 0 {
            if buf.is_empty() {
                return Ok(None);
            }
            return Err("unexpected EOF while reading HTTP headers".into());
        }
        buf.extend_from_slice(&tmp[..n]);
    };

    let head_str = std::str::from_utf8(&buf[..header_end])
        .map_err(|_| "HTTP headers are not valid UTF-8".to_owned())?;
    let mut lines = head_str.split("\r\n");
    let request_line = lines.next().ok_or("missing HTTP request line")?;
    let mut parts = request_line.split_whitespace();
    let method = parts
        .next()
        .ok_or("missing HTTP method")?
        .to_ascii_uppercase();
    let path = parts.next().ok_or("missing HTTP path")?.to_owned();

    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }

    let content_len = match headers.get("content-length") {
        Some(raw) => raw
            .parse::<usize>()
            .map_err(|_| "invalid Content-Length header".to_owned())?,
        None => 0,
    };

    let body_start = header_end + 4;
    if body_start + content_len > MAX_REQUEST_BYTES {
        return Err("request body exceeds size limit".into());
    }

    while buf.len() < body_start + content_len {
        let n = stream
            .read(&mut tmp)
            .await
            .map_err(|e| format!("read body error: {e}"))?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.len() > MAX_REQUEST_BYTES {
            return Err("request body exceeds size limit".into());
        }
    }

    let body_end = (body_start + content_len).min(buf.len());
    let body = String::from_utf8(buf[body_start..body_end].to_vec())
        .map_err(|_| "request body is not valid UTF-8".to_owned())?;

    Ok(Some(HttpRequest {
        method,
        path,
        headers,
        body,
    }))
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

async fn write_http_response(stream: &mut TcpStream, resp: &HttpResponse) -> io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\nConnection: close\r\n",
        resp.status,
        resp.reason(),
        resp.content_type,
        resp.body.len(),
    );
    for (k, v) in &resp.extra_headers {
        head.push_str(k);
        head.push_str(": ");
        head.push_str(v);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await?;
    stream.write_all(resp.body.as_bytes()).await?;
    stream.flush().await
}

// ---------------------------------------------------------------------------
// Minimal pure-Rust JSON helpers (zero external dependencies)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum JsonVal {
    Str(String),
    Bool(bool),
    Num(String),
    Null,
}

fn push_json_string(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    push_json_string(&mut out, s);
    out
}

fn extract_password_from_body(body: &str) -> Option<String> {
    let trimmed = body.trim();
    if trimmed.starts_with('{') {
        if let Ok(map) = parse_flat_json_object(trimmed) {
            if let Some(JsonVal::Str(pw)) = map.get("password") {
                return Some(pw.clone());
            }
        }
        return None;
    }
    // Support simple `password=<value>` form bodies.
    for pair in trimmed.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == "password" {
                return Some(percent_decode(v));
            }
        }
    }
    None
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                    continue;
                }
                out.push(b'%');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn parse_flat_json_object(input: &str) -> Result<HashMap<String, JsonVal>, String> {
    let bytes = input.as_bytes();
    let mut idx = 0usize;
    skip_ws(bytes, &mut idx);
    if bytes.get(idx) != Some(&b'{') {
        return Err("expected JSON object".into());
    }
    idx += 1;
    let mut map = HashMap::new();
    skip_ws(bytes, &mut idx);
    if bytes.get(idx) == Some(&b'}') {
        return Ok(map);
    }
    loop {
        skip_ws(bytes, &mut idx);
        let key = parse_json_str(bytes, &mut idx)?;
        skip_ws(bytes, &mut idx);
        if bytes.get(idx) != Some(&b':') {
            return Err("expected ':' after JSON key".into());
        }
        idx += 1;
        skip_ws(bytes, &mut idx);
        let val = parse_json_val(bytes, &mut idx)?;
        map.insert(key, val);
        skip_ws(bytes, &mut idx);
        match bytes.get(idx) {
            Some(&b',') => {
                idx += 1;
            }
            Some(&b'}') => {
                return Ok(map);
            }
            _ => return Err("expected ',' or '}' in JSON object".into()),
        }
    }
}

fn skip_ws(bytes: &[u8], idx: &mut usize) {
    while matches!(bytes.get(*idx), Some(b' ' | b'\t' | b'\r' | b'\n')) {
        *idx += 1;
    }
}

fn parse_json_str(bytes: &[u8], idx: &mut usize) -> Result<String, String> {
    if bytes.get(*idx) != Some(&b'"') {
        return Err("expected JSON string".into());
    }
    *idx += 1;
    let mut out = String::new();
    while let Some(&b) = bytes.get(*idx) {
        *idx += 1;
        match b {
            b'"' => return Ok(out),
            b'\\' => {
                let Some(&esc) = bytes.get(*idx) else {
                    return Err("unterminated JSON escape".into());
                };
                *idx += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        if *idx + 4 > bytes.len() {
                            return Err("incomplete \\u escape".into());
                        }
                        let hex = std::str::from_utf8(&bytes[*idx..*idx + 4])
                            .map_err(|_| "invalid \\u escape".to_owned())?;
                        let code = u32::from_str_radix(hex, 16)
                            .map_err(|_| "invalid hex in \\u escape".to_owned())?;
                        if let Some(ch) = char::from_u32(code) {
                            out.push(ch);
                        }
                        *idx += 4;
                    }
                    _ => return Err("unsupported JSON escape".into()),
                }
            }
            _ => {
                // Collect contiguous UTF-8 bytes up to next quote or backslash.
                let start = *idx - 1;
                while let Some(&next) = bytes.get(*idx) {
                    if next == b'"' || next == b'\\' {
                        break;
                    }
                    *idx += 1;
                }
                let slice = std::str::from_utf8(&bytes[start..*idx])
                    .map_err(|_| "invalid UTF-8 in JSON string".to_owned())?;
                out.push_str(slice);
            }
        }
    }
    Err("unterminated JSON string".into())
}

fn parse_json_val(bytes: &[u8], idx: &mut usize) -> Result<JsonVal, String> {
    match bytes.get(*idx) {
        Some(&b'"') => Ok(JsonVal::Str(parse_json_str(bytes, idx)?)),
        Some(&b't') if bytes[*idx..].starts_with(b"true") => {
            *idx += 4;
            Ok(JsonVal::Bool(true))
        }
        Some(&b'f') if bytes[*idx..].starts_with(b"false") => {
            *idx += 5;
            Ok(JsonVal::Bool(false))
        }
        Some(&b'n') if bytes[*idx..].starts_with(b"null") => {
            *idx += 4;
            Ok(JsonVal::Null)
        }
        Some(&b) if b == b'-' || b.is_ascii_digit() => {
            let start = *idx;
            while let Some(&ch) = bytes.get(*idx) {
                if ch.is_ascii_digit() || matches!(ch, b'-' | b'.') {
                    *idx += 1;
                } else {
                    break;
                }
            }
            let num = std::str::from_utf8(&bytes[start..*idx])
                .map_err(|_| "invalid JSON number".to_owned())?
                .to_owned();
            Ok(JsonVal::Num(num))
        }
        _ => Err("unsupported JSON value".into()),
    }
}

fn constant_time_eq_str(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::net::SocketAddr;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::Notify;
    use tokio::time::timeout;

    use crate::config::{hash_admin_password, AdminCredential, MonitorSelection};
    use crate::net::HostState;
    use crate::platform::MonitorInfo;

    use super::{run_control_server, ControlPanelContext};

    async fn send_http(addr: SocketAddr, raw_request: &str) -> String {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.write_all(raw_request.as_bytes()).await.unwrap();
        stream.flush().await.unwrap();
        let mut out = Vec::new();
        stream.read_to_end(&mut out).await.unwrap();
        String::from_utf8(out).unwrap()
    }

    fn extract_set_cookie_token(resp: &str) -> Option<String> {
        for line in resp.lines() {
            if let Some(rest) = line.strip_prefix("Set-Cookie: ") {
                if let Some(kv) = rest.split(';').next() {
                    return Some(kv.trim().to_owned());
                }
            }
        }
        None
    }

    #[tokio::test]
    async fn test_control_panel_status_auth_config_and_shutdown() {
        let (state, _cmd_rx) = HostState::new(HashSet::new());
        state.set_allow_input(false);
        *state.capture_backend.lock().unwrap() = "drm".to_owned();
        *state.monitors.lock().unwrap() = vec![
            MonitorInfo {
                index: 0,
                name: "DP-1".into(),
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            MonitorInfo {
                index: 1,
                name: "DP-2".into(),
                x: 1920,
                y: 0,
                width: 1920,
                height: 1080,
            },
        ];

        let hashed = hash_admin_password("teacher-secret");
        let cred = AdminCredential::parse(&hashed).unwrap();
        let shutdown = Arc::new(Notify::new());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();

        let ctx = ControlPanelContext::with_failure_delay(
            Arc::clone(&state),
            "0.0.0.0:4095".parse().unwrap(),
            Some("lab-pc-01".to_owned()),
            true,
            Some(cred),
            None,
            Duration::from_millis(120),
            Arc::clone(&shutdown),
        );
        let server_task = tokio::spawn(run_control_server(listener, ctx));

        // 1. GET / serves embedded HTML UI.
        let html_resp = send_http(
            addr,
            "GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(html_resp.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(html_resp.contains("Yukon Host Control Panel"));

        // 2. GET /api/status returns non-sensitive runtime state without secrets.
        let status_resp = send_http(
            addr,
            "GET /api/status HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(status_resp.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(status_resp.contains("\"capture_backend\":\"drm\""));
        assert!(status_resp.contains("\"allow_input\":false"));
        assert!(status_resp.contains("\"admin_protected\":true"));
        assert!(status_resp.contains("\"authenticated\":false"));
        assert!(status_resp.contains("\"DP-1\""));
        assert!(!status_resp.contains("teacher-secret"));

        // 3. Unauthenticated POST /api/config and POST /api/shutdown return 401 with delay.
        let t0 = Instant::now();
        let unauth_cfg = send_http(
            addr,
            "POST /api/config HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 20\r\n\r\n{\"allow_input\":true}",
        )
        .await;
        assert!(unauth_cfg.starts_with("HTTP/1.1 401 Unauthorized\r\n"));
        assert!(t0.elapsed() >= Duration::from_millis(100));
        assert!(!state.is_input_allowed());

        let unauth_stop = send_http(
            addr,
            "POST /api/shutdown HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 2\r\n\r\n{}",
        )
        .await;
        assert!(unauth_stop.starts_with("HTTP/1.1 401 Unauthorized\r\n"));

        // 4. Wrong admin password on POST /api/auth fails with 401 + delay.
        let t1 = Instant::now();
        let bad_auth = send_http(
            addr,
            "POST /api/auth HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 22\r\n\r\n{\"password\":\"wrongpw\"}",
        )
        .await;
        assert!(bad_auth.starts_with("HTTP/1.1 401 Unauthorized\r\n"));
        assert!(t1.elapsed() >= Duration::from_millis(100));

        // 5. Correct admin password issues HttpOnly SameSite=Strict cookie.
        let auth_body = "{\"password\":\"teacher-secret\"}";
        let ok_auth = send_http(
            addr,
            &format!(
                "POST /api/auth HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\n\r\n{auth_body}",
                auth_body.len()
            ),
        )
        .await;
        assert!(ok_auth.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(ok_auth.contains("HttpOnly; SameSite=Strict"));
        let cookie = extract_set_cookie_token(&ok_auth).expect("session cookie");

        // 6. Authenticated POST /api/config toggles allow_input, switches monitor, and rotates password.
        let cfg_body =
            "{\"allow_input\":true,\"selected_monitor\":\"1\",\"viewer_password\":\"new-class-pw\"}";
        let ok_cfg = send_http(
            addr,
            &format!(
                "POST /api/config HTTP/1.1\r\nHost: 127.0.0.1\r\nCookie: {cookie}\r\nContent-Length: {}\r\n\r\n{cfg_body}",
                cfg_body.len()
            ),
        )
        .await;
        assert!(ok_cfg.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(ok_cfg.contains("\"allow_input\":true"));
        assert!(ok_cfg.contains("\"selected_monitor\":\"1\""));
        assert!(!ok_cfg.contains("new-class-pw"));
        assert!(state.is_input_allowed());
        assert_eq!(
            *state.selected_monitor.lock().unwrap(),
            MonitorSelection::Index(1)
        );
        assert_eq!(
            *state.pending_monitor_switch.lock().unwrap(),
            Some(MonitorSelection::Index(1))
        );
        assert_eq!(
            state.auth_policy_snapshot().password.as_deref(),
            Some(yukon_proto::encode_password_psk("new-class-pw").as_str())
        );

        // 7. Header-authenticated POST /api/shutdown triggers shutdown_notify.
        let waiter = shutdown.notified();
        let ok_stop = send_http(
            addr,
            "POST /api/shutdown HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Yukon-Admin-Password: teacher-secret\r\nContent-Length: 2\r\n\r\n{}",
        )
        .await;
        assert!(ok_stop.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(ok_stop.contains("\"shutting_down\":true"));
        timeout(Duration::from_secs(1), waiter)
            .await
            .expect("shutdown_notify should fire");

        server_task.abort();
    }
}
