//! Managed `sing-box` sidecar for native VLESS (Reality / TLS) and Hysteria2 bridges.
//!
//! Security model (Linux):
//! - Ephemeral `0o600` JSON configs live under `$XDG_RUNTIME_DIR/apsis-messenger/singbox` and
//!   bind strictly to `127.0.0.1:<port>` with per-session CSPRNG RFC 1929 auth.
//! - Children are spawned exclusively from a dedicated, process-lifetime supervisor thread
//!   so Linux `PR_SET_PDEATHSIG(SIGTERM)` tracks application lifetime (never short-lived
//!   worker threads).
//! - Before writing any RFC 1929 credentials to an upstream loopback socket (both during
//!   startup and on every proxied connection), Messenger verifies via `/proc/net/tcp` and
//!   `/proc/<child_pid>/fd` (while holding the child lock and checking `try_wait()` so the
//!   PID cannot be recycled) that the exact established reverse TCP socket inode belongs to
//!   our live `sing-box` child. Non-Linux builds fail closed rather than skipping ownership
//!   verification.
//! - Child stdio is redirected to `/dev/null` and errors use fixed generic messages so
//!   credentials cannot leak via stderr. Ownership is RAII-guarded end-to-end via `Drop`.

use std::collections::HashSet;
use std::fmt;
use std::io::Read;
use std::io::Write;
use std::net::Ipv6Addr;
use std::net::SocketAddr;
use std::net::TcpListener;
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::Child;
use std::process::Command;
use std::process::Stdio;
use std::str::FromStr;
use std::sync::mpsc;
use std::sync::Arc;
use std::sync::Mutex;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use base64::engine::general_purpose::STANDARD as B64_STD;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64_URL;
use base64::Engine as _;
use gtk::glib;
use serde_json::json;
use serde_json::Map;
use serde_json::Value;

use crate::proxy_bridge;
use crate::security;
use crate::tor_sidecar;
use crate::tor_sidecar::SharedChild;
use crate::utils;

const STARTUP_TIMEOUT: Duration = Duration::from_secs(5);
const PEER_VERIFY_TIMEOUT: Duration = Duration::from_millis(250);
const ALLOWED_UTLS_FINGERPRINTS: &[&str] = &[
    "chrome",
    "firefox",
    "safari",
    "ios",
    "android",
    "edge",
    "360",
    "qq",
    "random",
    "randomized",
];
const SINGLE_VALUE_SECURITY_KEYS: &[&str] = &[
    "security",
    "encryption",
    "sni",
    "pbk",
    "sid",
    "fp",
    "pin",
    "pinsha256",
    "insecure",
    "allowinsecure",
    "type",
    "flow",
    "obfs",
    "obfs-password",
    "alpn",
    "up",
    "upmbps",
    "down",
    "downmbps",
    "mport",
];

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum VlessSecurity {
    Reality {
        sni: String,
        /// Base64url-encoded 32-byte X25519 public key (no padding).
        public_key: String,
        /// Optional even-length lowercase hex short ID (0..=16 hex chars).
        short_id: String,
        /// uTLS ClientHello fingerprint (default `"chrome"`).
        fingerprint: String,
    },
    Tls {
        sni: Option<String>,
        alpn: Vec<String>,
        fingerprint: Option<String>,
        spki_pin_sha256: Option<[u8; 32]>,
    },
}

impl fmt::Debug for VlessSecurity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Reality {
                sni,
                short_id,
                fingerprint,
                ..
            } => f
                .debug_struct("Reality")
                .field("sni", sni)
                .field("public_key", &"[REDACTED]")
                .field("has_short_id", &!short_id.is_empty())
                .field("fingerprint", fingerprint)
                .finish(),
            Self::Tls {
                sni,
                alpn,
                fingerprint,
                spki_pin_sha256,
            } => f
                .debug_struct("Tls")
                .field("sni", sni)
                .field("alpn", alpn)
                .field("fingerprint", fingerprint)
                .field("pinned", &spki_pin_sha256.is_some())
                .finish(),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum VlessTransport {
    Tcp,
    Ws {
        path: String,
        host: Option<String>,
    },
    Grpc {
        service_name: String,
    },
    HttpUpgrade {
        path: String,
        host: Option<String>,
    },
}

impl fmt::Debug for VlessTransport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tcp => f.write_str("Tcp"),
            Self::Ws { host, .. } => f
                .debug_struct("Ws")
                .field("path", &"[REDACTED]")
                .field("host", host)
                .finish(),
            Self::Grpc { .. } => f
                .debug_struct("Grpc")
                .field("service_name", &"[REDACTED]")
                .finish(),
            Self::HttpUpgrade { host, .. } => f
                .debug_struct("HttpUpgrade")
                .field("path", &"[REDACTED]")
                .field("host", host)
                .finish(),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct VlessParams {
    pub host: String,
    pub port: u16,
    pub uuid: String,
    pub flow: Option<String>,
    pub security: VlessSecurity,
    pub transport: VlessTransport,
}

impl fmt::Debug for VlessParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VlessParams")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("uuid", &"[REDACTED]")
            .field("flow", &self.flow)
            .field("security", &self.security)
            .field("transport", &self.transport)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Hysteria2Params {
    pub host: String,
    pub port: u16,
    pub password: String,
    pub sni: Option<String>,
    pub obfs_salamander_password: Option<String>,
    pub spki_pin_sha256: Option<[u8; 32]>,
    pub up_mbps: Option<u32>,
    pub down_mbps: Option<u32>,
}

impl fmt::Debug for Hysteria2Params {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Hysteria2Params")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("password", &"[REDACTED]")
            .field("sni", &self.sni)
            .field("obfs_salamander", &self.obfs_salamander_password.is_some())
            .field("pinned", &self.spki_pin_sha256.is_some())
            .field("up_mbps", &self.up_mbps)
            .field("down_mbps", &self.down_mbps)
            .finish()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SingBoxOutbound {
    Vless(VlessParams),
    Hysteria2(Hysteria2Params),
}

impl SingBoxOutbound {
    pub(crate) fn kind_label(&self) -> &'static str {
        match self {
            Self::Vless(_) => "VLESS",
            Self::Hysteria2(_) => "Hysteria2",
        }
    }

    pub(crate) fn host(&self) -> &str {
        match self {
            Self::Vless(v) => &v.host,
            Self::Hysteria2(h) => &h.host,
        }
    }

    pub(crate) fn port(&self) -> u16 {
        match self {
            Self::Vless(v) => v.port,
            Self::Hysteria2(h) => h.port,
        }
    }

    /// Safe human-readable endpoint summary with zero secrets, UUIDs, passwords, or keys.
    pub(crate) fn display_endpoint(&self) -> String {
        match self {
            Self::Vless(v) => match &v.security {
                VlessSecurity::Reality { .. } => format!("{}:{} (Reality)", v.host, v.port),
                VlessSecurity::Tls {
                    spki_pin_sha256, ..
                } => {
                    let pin = if spki_pin_sha256.is_some() {
                        " [SPKI pinned]"
                    } else {
                        ""
                    };
                    format!("{}:{} (TLS){pin}", v.host, v.port)
                }
            },
            Self::Hysteria2(h) => {
                let obfs = if h.obfs_salamander_password.is_some() {
                    " (salamander)"
                } else {
                    ""
                };
                let pin = if h.spki_pin_sha256.is_some() {
                    " [SPKI pinned]"
                } else {
                    ""
                };
                format!("{}:{}{obfs}{pin}", h.host, h.port)
            }
        }
    }

    pub(crate) fn address(&self) -> String {
        format!("{}:{}", self.host(), self.port())
    }

    /// Canonical URI representation that validates field boundaries before serializing
    /// so untrusted form inputs cannot inject URI delimiters (`@`, `?`, `#`, `%`).
    pub(crate) fn to_uri(&self) -> Result<String, String> {
        let enc = utils::percent_encode;
        let fmt_host = |raw: &str| -> Result<String, String> {
            let clean = validate_host(raw)?;
            if clean.contains(':') {
                Ok(format!("[{clean}]"))
            } else {
                Ok(enc(&clean))
            }
        };
        match self {
            Self::Vless(v) => {
                if v.port == 0 {
                    return Err("Invalid port number".to_string());
                }
                let uuid = validate_uuid(&v.uuid)?;
                let host = fmt_host(&v.host)?;
                let mut q = Vec::new();
                q.push("encryption=none".to_string());
                match &v.security {
                    VlessSecurity::Reality {
                        sni,
                        public_key,
                        short_id,
                        fingerprint,
                    } => {
                        let sni = validate_host(sni)?;
                        let pbk = validate_reality_public_key(public_key)?;
                        let sid = validate_reality_short_id(short_id)?;
                        let fp = validate_fingerprint(fingerprint)?;
                        q.push("security=reality".to_string());
                        q.push(format!("sni={}", enc(&sni)));
                        q.push(format!("pbk={}", enc(&pbk)));
                        if !sid.is_empty() {
                            q.push(format!("sid={}", enc(&sid)));
                        }
                        q.push(format!("fp={}", enc(&fp)));
                    }
                    VlessSecurity::Tls {
                        sni,
                        alpn,
                        fingerprint,
                        spki_pin_sha256,
                    } => {
                        q.push("security=tls".to_string());
                        if let Some(s) = sni {
                            let s = validate_host(s)?;
                            q.push(format!("sni={}", enc(&s)));
                        }
                        if !alpn.is_empty() {
                            for token in alpn {
                                validate_alpn_token(token)?;
                            }
                            q.push(format!("alpn={}", enc(&alpn.join(","))));
                        }
                        if let Some(fp) = fingerprint {
                            let fp = validate_fingerprint(fp)?;
                            q.push(format!("fp={}", enc(&fp)));
                        }
                        if let Some(pin) = spki_pin_sha256 {
                            q.push(format!(
                                "pin={}",
                                enc(&proxy_bridge::format_spki_pin_b64(pin))
                            ));
                        }
                    }
                }
                match &v.transport {
                    VlessTransport::Tcp => {
                        q.push("type=tcp".to_string());
                    }
                    VlessTransport::Ws { path, host: ws_h } => {
                        if path.chars().any(char::is_control) {
                            return Err("Invalid WebSocket path".to_string());
                        }
                        q.push("type=ws".to_string());
                        q.push(format!("path={}", enc(path)));
                        if let Some(h) = ws_h {
                            let h = validate_host(h)?;
                            q.push(format!("host={}", enc(&h)));
                        }
                    }
                    VlessTransport::Grpc { service_name } => {
                        if service_name.is_empty()
                            || service_name.chars().any(|c| c.is_control() || c.is_whitespace())
                        {
                            return Err("Invalid gRPC serviceName".to_string());
                        }
                        q.push("type=grpc".to_string());
                        q.push(format!("serviceName={}", enc(service_name)));
                    }
                    VlessTransport::HttpUpgrade { path, host: up_h } => {
                        if path.chars().any(char::is_control) {
                            return Err("Invalid HTTPUpgrade path".to_string());
                        }
                        q.push("type=httpupgrade".to_string());
                        q.push(format!("path={}", enc(path)));
                        if let Some(h) = up_h {
                            let h = validate_host(h)?;
                            q.push(format!("host={}", enc(&h)));
                        }
                    }
                }
                if let Some(flow) = &v.flow {
                    if !flow.eq_ignore_ascii_case("xtls-rprx-vision") {
                        return Err(format!("Unsupported VLESS flow '{flow}'"));
                    }
                    if !matches!(v.transport, VlessTransport::Tcp) {
                        return Err(
                            "VLESS flow xtls-rprx-vision can only be used with TCP transport"
                                .to_string(),
                        );
                    }
                    q.push("flow=xtls-rprx-vision".to_string());
                }
                Ok(format!(
                    "vless://{}@{host}:{}?{}",
                    enc(&uuid),
                    v.port,
                    q.join("&")
                ))
            }
            Self::Hysteria2(h) => {
                if h.port == 0 {
                    return Err("Invalid port number".to_string());
                }
                if h.password.is_empty() || h.password.chars().any(char::is_control) {
                    return Err("Hysteria2 password cannot be empty".to_string());
                }
                let host = fmt_host(&h.host)?;
                let mut q = Vec::new();
                if let Some(sni) = &h.sni {
                    let sni = validate_host(sni)?;
                    q.push(format!("sni={}", enc(&sni)));
                }
                if let Some(obfs_pw) = &h.obfs_salamander_password {
                    if obfs_pw.is_empty() || obfs_pw.chars().any(char::is_control) {
                        return Err("Invalid Hysteria2 obfs-password".to_string());
                    }
                    q.push("obfs=salamander".to_string());
                    q.push(format!("obfs-password={}", enc(obfs_pw)));
                }
                if let Some(pin) = &h.spki_pin_sha256 {
                    q.push(format!(
                        "pin={}",
                        enc(&proxy_bridge::format_spki_pin_b64(pin))
                    ));
                }
                if let Some(up) = h.up_mbps {
                    if !(1..=10_000).contains(&up) {
                        return Err("Invalid Hysteria2 up bandwidth".to_string());
                    }
                    q.push(format!("up={up}"));
                }
                if let Some(down) = h.down_mbps {
                    if !(1..=10_000).contains(&down) {
                        return Err("Invalid Hysteria2 down bandwidth".to_string());
                    }
                    q.push(format!("down={down}"));
                }
                let qs = if q.is_empty() {
                    String::new()
                } else {
                    format!("?{}", q.join("&"))
                };
                Ok(format!(
                    "hysteria2://{}@{host}:{}{qs}",
                    enc(&h.password),
                    h.port
                ))
            }
        }
    }

    /// Generates a `sing-box` 1.14-compatible JSON configuration binding strictly to
    /// `127.0.0.1:<listen_port>` with per-session RFC 1929 SOCKS5 authentication.
    pub(crate) fn to_singbox_json(
        &self,
        listen_port: u16,
        socks_user: &str,
        socks_pass: &str,
    ) -> Value {
        let outbound = match self {
            Self::Vless(v) => {
                let mut ob = Map::new();
                ob.insert("type".into(), json!("vless"));
                ob.insert("tag".into(), json!("proxy"));
                ob.insert("server".into(), json!(v.host));
                ob.insert("server_port".into(), json!(v.port));
                ob.insert("uuid".into(), json!(v.uuid));
                if let Some(flow) = &v.flow {
                    ob.insert("flow".into(), json!(flow));
                }
                let mut tls = Map::new();
                tls.insert("enabled".into(), json!(true));
                match &v.security {
                    VlessSecurity::Reality {
                        sni,
                        public_key,
                        short_id,
                        fingerprint,
                    } => {
                        tls.insert("server_name".into(), json!(sni));
                        tls.insert(
                            "utls".into(),
                            json!({ "enabled": true, "fingerprint": fingerprint }),
                        );
                        let mut reality = Map::new();
                        reality.insert("enabled".into(), json!(true));
                        reality.insert("public_key".into(), json!(public_key));
                        if !short_id.is_empty() {
                            reality.insert("short_id".into(), json!(short_id));
                        }
                        tls.insert("reality".into(), Value::Object(reality));
                    }
                    VlessSecurity::Tls {
                        sni,
                        alpn,
                        fingerprint,
                        spki_pin_sha256,
                    } => {
                        if let Some(s) = sni {
                            tls.insert("server_name".into(), json!(s));
                        }
                        if !alpn.is_empty() {
                            tls.insert("alpn".into(), json!(alpn));
                        }
                        if let Some(fp) = fingerprint {
                            tls.insert(
                                "utls".into(),
                                json!({ "enabled": true, "fingerprint": fp }),
                            );
                        }
                        if let Some(pin) = spki_pin_sha256 {
                            tls.insert(
                                "certificate_public_key_sha256".into(),
                                json!([B64_STD.encode(pin)]),
                            );
                        }
                    }
                }
                ob.insert("tls".into(), Value::Object(tls));
                match &v.transport {
                    VlessTransport::Tcp => {}
                    VlessTransport::Ws { path, host } => {
                        let mut tr = Map::new();
                        tr.insert("type".into(), json!("ws"));
                        tr.insert("path".into(), json!(path));
                        if let Some(h) = host {
                            tr.insert("headers".into(), json!({ "Host": h }));
                        }
                        ob.insert("transport".into(), Value::Object(tr));
                    }
                    VlessTransport::Grpc { service_name } => {
                        ob.insert(
                            "transport".into(),
                            json!({ "type": "grpc", "service_name": service_name }),
                        );
                    }
                    VlessTransport::HttpUpgrade { path, host } => {
                        let mut tr = Map::new();
                        tr.insert("type".into(), json!("httpupgrade"));
                        tr.insert("path".into(), json!(path));
                        if let Some(h) = host {
                            tr.insert("host".into(), json!(h));
                        }
                        ob.insert("transport".into(), Value::Object(tr));
                    }
                }
                Value::Object(ob)
            }
            Self::Hysteria2(h) => {
                let mut ob = Map::new();
                ob.insert("type".into(), json!("hysteria2"));
                ob.insert("tag".into(), json!("proxy"));
                ob.insert("server".into(), json!(h.host));
                ob.insert("server_port".into(), json!(h.port));
                ob.insert("password".into(), json!(h.password));
                if let Some(up) = h.up_mbps {
                    ob.insert("up_mbps".into(), json!(up));
                }
                if let Some(down) = h.down_mbps {
                    ob.insert("down_mbps".into(), json!(down));
                }
                if let Some(obfs_pw) = &h.obfs_salamander_password {
                    ob.insert(
                        "obfs".into(),
                        json!({ "type": "salamander", "password": obfs_pw }),
                    );
                }
                let mut tls = Map::new();
                tls.insert("enabled".into(), json!(true));
                if let Some(sni) = &h.sni {
                    tls.insert("server_name".into(), json!(sni));
                }
                if let Some(pin) = &h.spki_pin_sha256 {
                    tls.insert(
                        "certificate_public_key_sha256".into(),
                        json!([B64_STD.encode(pin)]),
                    );
                }
                ob.insert("tls".into(), Value::Object(tls));
                Value::Object(ob)
            }
        };

        json!({
            "log": { "level": "error", "timestamp": false },
            "inbounds": [
                {
                    "type": "socks",
                    "tag": "socks-in",
                    "listen": "127.0.0.1",
                    "listen_port": listen_port,
                    "users": [
                        {
                            "username": socks_user,
                            "password": socks_pass
                        }
                    ]
                }
            ],
            "outbounds": [outbound],
            "route": { "final": "proxy" }
        })
    }
}

pub(crate) fn find_singbox_binary() -> Option<PathBuf> {
    tor_sidecar::find_executable("sing-box")
}

pub(crate) fn is_installed() -> bool {
    find_singbox_binary().is_some()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Strictly decodes percent-encoding directly from raw bytes (never slices UTF-8 strings
/// on arbitrary offsets) and rejects malformed `%` escapes or non-UTF-8 sequences.
fn percent_decode_strict(input: &str) -> Result<String, String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err("Malformed percent-encoding in URI".to_string());
            }
            let hi = hex_nibble(bytes[i + 1])
                .ok_or_else(|| "Malformed percent-encoding in URI".to_string())?;
            let lo = hex_nibble(bytes[i + 2])
                .ok_or_else(|| "Malformed percent-encoding in URI".to_string())?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out)
        .map_err(|_| "URI contains invalid UTF-8 after percent-decoding".to_string())
}

fn parse_query_strict(query: &str) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    let mut seen_security: HashSet<String> = HashSet::new();
    for pair in query.split('&').filter(|s| !s.is_empty()) {
        let (k, v) = match pair.split_once('=') {
            Some((k, v)) => (
                percent_decode_strict(k)?.to_ascii_lowercase(),
                percent_decode_strict(v)?,
            ),
            None => (
                percent_decode_strict(pair)?.to_ascii_lowercase(),
                String::new(),
            ),
        };
        if SINGLE_VALUE_SECURITY_KEYS.contains(&k.as_str()) && !seen_security.insert(k.clone()) {
            return Err(format!("Duplicate '{k}' parameter in proxy URI"));
        }
        out.push((k, v));
    }
    Ok(out)
}

/// Validates a hostname, IPv4 address, or unbracketed IPv6 address. Rejects URI delimiters,
/// percent signs, brackets, whitespace, and control characters so raw form fields cannot
/// smuggle authority/query/fragment boundaries during URI serialization.
pub(crate) fn validate_host(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 253 {
        return Err("Invalid server address".to_string());
    }
    if trimmed.contains(':') {
        let addr = Ipv6Addr::from_str(trimmed)
            .map_err(|_| "Invalid IPv6 server address".to_string())?;
        return Ok(addr.to_string());
    }
    if trimmed.chars().any(|c| {
        c.is_control()
            || c.is_whitespace()
            || matches!(
                c,
                '/' | '?'
                    | '#'
                    | '@'
                    | '\\'
                    | '\''
                    | '"'
                    | ';'
                    | '|'
                    | '&'
                    | '`'
                    | '$'
                    | '<'
                    | '>'
                    | '['
                    | ']'
                    | '%'
            )
    }) {
        return Err("Server address contains invalid characters".to_string());
    }
    Ok(trimmed.to_string())
}

fn validate_alpn_token(token: &str) -> Result<String, String> {
    let t = token.trim();
    if t.is_empty()
        || t.len() > 64
        || !t
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'/' | b'_'))
    {
        return Err(format!("Invalid ALPN protocol '{t}'"));
    }
    Ok(t.to_string())
}

fn parse_host_port(raw: &str, default_port: u16) -> Result<(String, u16), String> {
    let (host, port) = if let Some(after) = raw.strip_prefix('[') {
        let (h, rest) = after
            .split_once(']')
            .ok_or_else(|| "Unclosed IPv6 bracket in host".to_string())?;
        let decoded_h = percent_decode_strict(h)?;
        let ipv6 = Ipv6Addr::from_str(&decoded_h)
            .map_err(|_| "Invalid IPv6 address inside [brackets]".to_string())?;
        let p = if rest.is_empty() {
            default_port
        } else {
            rest.strip_prefix(':')
                .and_then(|s| s.parse::<u16>().ok())
                .ok_or_else(|| "Invalid port number".to_string())?
        };
        (ipv6.to_string(), p)
    } else if let Some((h, p)) = raw.rsplit_once(':') {
        if h.contains(':') {
            return Err("IPv6 addresses must be enclosed in [brackets]".to_string());
        }
        let port = p
            .parse::<u16>()
            .map_err(|_| "Invalid port number".to_string())?;
        (validate_host(&percent_decode_strict(h)?)?, port)
    } else {
        (validate_host(&percent_decode_strict(raw)?)?, default_port)
    };
    if port == 0 {
        return Err("Invalid port number".to_string());
    }
    Ok((host, port))
}

pub(crate) fn validate_uuid(raw: &str) -> Result<String, String> {
    let u = raw.trim().to_ascii_lowercase();
    let parts: Vec<&str> = u.split('-').collect();
    let expected = [8, 4, 4, 4, 12];
    if parts.len() != 5
        || parts
            .iter()
            .zip(expected)
            .any(|(p, len)| p.len() != len || !p.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return Err("VLESS UUID must be in standard 8-4-4-4-12 hex format".to_string());
    }
    Ok(u)
}

fn validate_reality_public_key(raw: &str) -> Result<String, String> {
    let t = raw.trim();
    if t.is_empty() {
        return Err("VLESS Reality requires a public key (pbk)".to_string());
    }
    let decoded = B64_URL
        .decode(t)
        .or_else(|_| B64_STD.decode(t))
        .or_else(|_| {
            let mut padded = t.replace('-', "+").replace('_', "/");
            while padded.len() % 4 != 0 {
                padded.push('=');
            }
            B64_STD.decode(padded)
        })
        .map_err(|_| "Invalid VLESS Reality public key (expected base64url)".to_string())?;
    if decoded.len() != 32 {
        return Err("VLESS Reality public key must decode to 32 bytes".to_string());
    }
    Ok(B64_URL.encode(&decoded))
}

fn validate_reality_short_id(raw: &str) -> Result<String, String> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() {
        return Ok(String::new());
    }
    if s.len() > 16 || s.len() % 2 != 0 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(
            "VLESS Reality short ID (sid) must be even-length hex up to 16 characters".to_string(),
        );
    }
    Ok(s)
}

fn validate_fingerprint(raw: &str) -> Result<String, String> {
    let fp = raw.trim().to_ascii_lowercase();
    if ALLOWED_UTLS_FINGERPRINTS.contains(&fp.as_str()) {
        Ok(fp)
    } else {
        Err(format!("Unsupported TLS fingerprint '{fp}'"))
    }
}

fn is_truthy_flag(v: &str) -> bool {
    matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes")
}

fn parse_optional_mbps(raw: Option<String>, name: &str) -> Result<Option<u32>, String> {
    let Some(v) = raw else {
        return Ok(None);
    };
    let n = v
        .trim()
        .parse::<u32>()
        .ok()
        .filter(|&n| (1..=10_000).contains(&n))
        .ok_or_else(|| format!("Invalid Hysteria2 {name} bandwidth (expected 1..10000 Mbps)"))?;
    Ok(Some(n))
}

/// Parses and strictly validates a `vless://`, `hysteria2://`, or `hy2://` URI.
pub(crate) fn parse_uri(raw: &str) -> Result<SingBoxOutbound, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control()) {
        return Err("Proxy URI is empty or contains control characters".to_string());
    }
    let (scheme_raw, rest) = trimmed
        .split_once("://")
        .ok_or_else(|| "Proxy URI must contain scheme://".to_string())?;
    let scheme = scheme_raw.to_ascii_lowercase();
    let without_frag = rest.split('#').next().unwrap_or("");
    let (authority_and_path, query_str) = match without_frag.split_once('?') {
        Some((a, q)) => (a, q),
        None => (without_frag, ""),
    };
    let authority = authority_and_path.split('/').next().unwrap_or("");
    let params = parse_query_strict(query_str)?;
    let get = |k: &str| -> Option<String> {
        params
            .iter()
            .find(|(pk, _)| pk == k)
            .map(|(_, v)| v.clone())
            .filter(|v| !v.is_empty())
    };

    if get("insecure").as_deref().is_some_and(is_truthy_flag)
        || get("allowinsecure").as_deref().is_some_and(is_truthy_flag)
    {
        return Err(
            "Insecure TLS (insecure=1) is disabled; use valid TLS certificates or an SPKI pin"
                .to_string(),
        );
    }

    match scheme.as_str() {
        "vless" => {
            let (raw_uuid, host_port) = authority
                .rsplit_once('@')
                .ok_or_else(|| "VLESS URI must be vless://uuid@host:port".to_string())?;
            let uuid = validate_uuid(&percent_decode_strict(raw_uuid)?)?;
            let (host, port) = parse_host_port(host_port, 443)?;
            if let Some(enc) = get("encryption") {
                if !enc.eq_ignore_ascii_case("none") {
                    return Err(format!("Unsupported VLESS encryption '{enc}' (expected none)"));
                }
            }
            let sec_mode = get("security")
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_else(|| {
                    if get("pbk").is_some() {
                        "reality".to_string()
                    } else {
                        "tls".to_string()
                    }
                });
            let security = match sec_mode.as_str() {
                "reality" => {
                    let sni_raw = get("sni").ok_or_else(|| {
                        "VLESS Reality requires an SNI hostname (sni=...)".to_string()
                    })?;
                    let sni = validate_host(&sni_raw)?;
                    let pbk_raw = get("pbk").ok_or_else(|| {
                        "VLESS Reality requires a public key (pbk=...)".to_string()
                    })?;
                    let public_key = validate_reality_public_key(&pbk_raw)?;
                    let short_id = validate_reality_short_id(get("sid").as_deref().unwrap_or(""))?;
                    let fingerprint = match get("fp") {
                        Some(fp) => validate_fingerprint(&fp)?,
                        None => "chrome".to_string(),
                    };
                    VlessSecurity::Reality {
                        sni,
                        public_key,
                        short_id,
                        fingerprint,
                    }
                }
                "tls" => {
                    let sni = match get("sni") {
                        Some(s) => Some(validate_host(&s)?),
                        None => None,
                    };
                    let alpn = match get("alpn") {
                        Some(a) => a
                            .split(',')
                            .map(validate_alpn_token)
                            .collect::<Result<Vec<_>, _>>()?,
                        None => Vec::new(),
                    };
                    let fingerprint = match get("fp") {
                        Some(fp) => Some(validate_fingerprint(&fp)?),
                        None => None,
                    };
                    let spki_pin_sha256 = match get("pin") {
                        Some(p) => Some(proxy_bridge::parse_spki_pin(&p).ok_or_else(|| {
                            "Invalid SPKI SHA-256 pin format (use sha256/<base64>)".to_string()
                        })?),
                        None => None,
                    };
                    VlessSecurity::Tls {
                        sni,
                        alpn,
                        fingerprint,
                        spki_pin_sha256,
                    }
                }
                "none" => {
                    return Err("Unencrypted VLESS (security=none) is not supported; use Reality or TLS".to_string());
                }
                other => {
                    return Err(format!(
                        "Unsupported VLESS security '{other}' (use reality or tls)"
                    ));
                }
            };

            let tr_type = get("type")
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_else(|| "tcp".to_string());
            let transport = match tr_type.as_str() {
                "tcp" | "raw" => VlessTransport::Tcp,
                "ws" => {
                    let path = get("path").unwrap_or_else(|| "/".to_string());
                    if path.chars().any(char::is_control) {
                        return Err("Invalid WebSocket path".to_string());
                    }
                    let ws_host = match get("host") {
                        Some(h) => Some(validate_host(&h)?),
                        None => None,
                    };
                    VlessTransport::Ws {
                        path,
                        host: ws_host,
                    }
                }
                "grpc" => {
                    let service_name = get("servicename").ok_or_else(|| {
                        "VLESS gRPC transport requires serviceName".to_string()
                    })?;
                    if service_name.chars().any(|c| c.is_control() || c.is_whitespace()) {
                        return Err("Invalid gRPC serviceName".to_string());
                    }
                    VlessTransport::Grpc { service_name }
                }
                "httpupgrade" => {
                    let path = get("path").unwrap_or_else(|| "/".to_string());
                    if path.chars().any(char::is_control) {
                        return Err("Invalid HTTPUpgrade path".to_string());
                    }
                    let up_host = match get("host") {
                        Some(h) => Some(validate_host(&h)?),
                        None => None,
                    };
                    VlessTransport::HttpUpgrade {
                        path,
                        host: up_host,
                    }
                }
                other => {
                    return Err(format!(
                        "Unsupported VLESS transport '{other}' (use tcp, ws, grpc, or httpupgrade)"
                    ));
                }
            };

            let flow = match get("flow") {
                None => None,
                Some(f) if f.eq_ignore_ascii_case("xtls-rprx-vision") => {
                    if !matches!(transport, VlessTransport::Tcp) {
                        return Err(
                            "VLESS flow xtls-rprx-vision can only be used with TCP transport"
                                .to_string(),
                        );
                    }
                    Some("xtls-rprx-vision".to_string())
                }
                Some(other) => {
                    return Err(format!("Unsupported VLESS flow '{other}'"));
                }
            };

            Ok(SingBoxOutbound::Vless(VlessParams {
                host,
                port,
                uuid,
                flow,
                security,
                transport,
            }))
        }
        "hysteria2" | "hy2" => {
            let (raw_auth, host_port) = authority
                .rsplit_once('@')
                .ok_or_else(|| "Hysteria2 URI must be hysteria2://password@host:port".to_string())?;
            let decoded_auth = percent_decode_strict(raw_auth)?;
            if decoded_auth.is_empty() || decoded_auth.chars().any(char::is_control) {
                return Err("Hysteria2 password cannot be empty".to_string());
            }
            let password = decoded_auth;
            let (host, port) = parse_host_port(host_port, 443)?;
            if get("pinsha256").is_some() {
                return Err(
                    "Hysteria2 whole-certificate pinSHA256 is not supported by sing-box 1.14; use an SPKI pin (pin=sha256/<base64>) instead"
                        .to_string(),
                );
            }
            if get("mport").is_some() {
                return Err("Hysteria2 port hopping (mport) is not supported yet".to_string());
            }
            let sni = match get("sni") {
                Some(s) => Some(validate_host(&s)?),
                None => None,
            };
            let obfs_salamander_password = match get("obfs").as_deref().map(str::to_ascii_lowercase)
            {
                None => None,
                Some(ref o) if o == "none" => None,
                Some(ref o) if o == "salamander" => {
                    let pw = get("obfs-password").ok_or_else(|| {
                        "Hysteria2 salamander obfs requires obfs-password".to_string()
                    })?;
                    if pw.chars().any(char::is_control) {
                        return Err("Invalid Hysteria2 obfs-password".to_string());
                    }
                    Some(pw)
                }
                Some(other) => {
                    return Err(format!(
                        "Unsupported Hysteria2 obfuscation '{other}' (use salamander)"
                    ));
                }
            };
            let spki_pin_sha256 = match get("pin") {
                Some(p) => Some(proxy_bridge::parse_spki_pin(&p).ok_or_else(|| {
                    "Invalid SPKI SHA-256 pin format (use sha256/<base64>)".to_string()
                })?),
                None => None,
            };
            let up_mbps = parse_optional_mbps(get("up").or_else(|| get("upmbps")), "up")?;
            let down_mbps = parse_optional_mbps(get("down").or_else(|| get("downmbps")), "down")?;

            Ok(SingBoxOutbound::Hysteria2(Hysteria2Params {
                host,
                port,
                password,
                sni,
                obfs_salamander_password,
                spki_pin_sha256,
                up_mbps,
                down_mbps,
            }))
        }
        _ => Err(format!("Unsupported sing-box URI scheme '{scheme}://'")),
    }
}

/// RAII owner of a running managed `sing-box` child process and its `0o600` config file.
/// Dropping without calling [`Self::into_parts`] kills/reaps the child and deletes the config.
pub(crate) struct ManagedSingBox {
    child: SharedChild,
    config_path: Mutex<Option<PathBuf>>,
    pub socks_port: u16,
    pub socks_user: String,
    pub socks_pass: String,
}

impl fmt::Debug for ManagedSingBox {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ManagedSingBox")
            .field("socks_port", &self.socks_port)
            .field("socks_user", &"[REDACTED]")
            .field("socks_pass", &"[REDACTED]")
            .finish()
    }
}

impl ManagedSingBox {
    pub(crate) fn stop(&self) {
        tor_sidecar::stop_child(&self.child);
        if let Some(path) = self
            .config_path
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            let _ = std::fs::remove_file(path);
        }
    }

    /// Atomically transfers child and config-file cleanup ownership to the caller so
    /// [`Drop`] on `ManagedSingBox` becomes a no-op.
    pub(crate) fn into_parts(self) -> (SharedChild, Option<PathBuf>, u16, String, String) {
        let child = {
            let mut g = self.child.lock().unwrap_or_else(|p| p.into_inner());
            Arc::new(Mutex::new(g.take()))
        };
        let path = self
            .config_path
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        (
            child,
            path,
            self.socks_port,
            self.socks_user.clone(),
            self.socks_pass.clone(),
        )
    }

    #[cfg(test)]
    fn config_path_snapshot(&self) -> Option<PathBuf> {
        self.config_path
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    #[cfg(test)]
    fn child_pid(&self) -> Option<u32> {
        self.child
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
            .map(Child::id)
    }
}

impl Drop for ManagedSingBox {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Removes an ephemeral config file on early return or panic unwind before `ManagedSingBox`
/// takes ownership.
struct ConfigFileGuard(Option<PathBuf>);

impl ConfigFileGuard {
    fn take(&mut self) -> Option<PathBuf> {
        self.0.take()
    }
}

impl Drop for ConfigFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn runtime_config_dir() -> PathBuf {
    glib::user_runtime_dir().join("apsis-messenger").join("singbox")
}

// ---------------------------------------------------------------------------
// Dedicated process-lifetime supervisor thread (keeps PR_SET_PDEATHSIG tied
// to application lifetime even when start() runs on short-lived worker threads)
// ---------------------------------------------------------------------------

struct SpawnRequest {
    cmd: Command,
    reply: mpsc::SyncSender<Result<Child, String>>,
}

static SUPERVISOR_TX: Mutex<Option<mpsc::Sender<SpawnRequest>>> = Mutex::new(None);

#[cfg(target_os = "linux")]
extern "C" {
    fn prctl(option: i32, arg2: usize, arg3: usize, arg4: usize, arg5: usize) -> i32;
    fn getppid() -> i32;
}

fn spawn_on_supervisor(bin: PathBuf, config_path: PathBuf) -> Result<Child, String> {
    let mut cmd = Command::new(bin);
    cmd.args(["run", "-c"])
        .arg(config_path)
        // Redirect stdio to /dev/null: avoids pipe-fill deadlocks, unbounded reader buffers,
        // and any possibility of child stderr leaking short/escaped credentials into UI or logs.
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    spawn_with_pdeathsig(cmd)
}

/// Spawns `cmd` from the application-lifetime supervisor thread with
/// `PR_SET_PDEATHSIG(SIGTERM)`, so the child dies with the application even if
/// it is never reaped (the signal tracks the spawning thread, which therefore
/// must not be a short-lived worker).
pub(crate) fn spawn_with_pdeathsig(cmd: Command) -> Result<Child, String> {
    let tx = {
        let mut guard = SUPERVISOR_TX.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(existing) = guard.as_ref() {
            existing.clone()
        } else {
            let (tx, rx) = mpsc::channel::<SpawnRequest>();
            thread::Builder::new()
                .name("messenger-singbox-supervisor".into())
                .spawn(move || {
                    // This thread stays alive for the lifetime of the Messenger process so
                    // Linux `PR_SET_PDEATHSIG(SIGTERM)` fires ONLY when the process dies,
                    // never when a short-lived caller thread (e.g. gio::spawn_blocking) exits.
                    while let Ok(req) = rx.recv() {
                        let res = spawn_direct(req.cmd);
                        let _ = req.reply.send(res);
                    }
                })
                .map_err(|e| format!("Failed starting child supervisor thread: {e}"))?;
            *guard = Some(tx.clone());
            tx
        }
    };
    let (reply_tx, reply_rx) = mpsc::sync_channel(1);
    tx.send(SpawnRequest {
        cmd,
        reply: reply_tx,
    })
    .map_err(|_| "Child supervisor thread is unavailable".to_string())?;
    reply_rx
        .recv()
        .map_err(|_| "Child supervisor did not answer".to_string())?
}

fn spawn_direct(mut cmd: Command) -> Result<Child, String> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        let parent_pid = std::process::id() as i32;
        const PR_SET_PDEATHSIG: i32 = 1;
        const SIGTERM: usize = 15;
        const EPIPE: i32 = 32;
        // SAFETY: only async-signal-safe syscalls (`prctl`, `getppid`) and non-allocating
        // `std::io::Error::last_os_error` / `from_raw_os_error` are called inside `pre_exec`.
        unsafe {
            cmd.pre_exec(move || {
                if prctl(PR_SET_PDEATHSIG, SIGTERM, 0, 0, 0) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if getppid() != parent_pid {
                    return Err(std::io::Error::from_raw_os_error(EPIPE));
                }
                Ok(())
            });
        }
    }

    let program = cmd.get_program().to_string_lossy().into_owned();
    cmd.spawn()
        .map_err(|e| format!("Could not start {program}: {e}"))
}

// ---------------------------------------------------------------------------
// Kernel-backed Linux per-connection peer socket authentication
// ---------------------------------------------------------------------------

/// Verifies on Linux that the **actual established peer socket** connected to `stream`
/// belongs to an open file descriptor of our live, un-reaped `child` process, BEFORE any
/// RFC 1929 credentials or application bytes are sent over `stream`.
///
/// Holding the `SharedChild` lock while checking `try_wait()` and scanning `/proc/<pid>/fd`
/// prevents PID recycling races; matching the exact reverse established TCP 4-tuple
/// `(127.0.0.1:peer_port -> 127.0.0.1:local_port, state 01)` eliminates listen-vs-connect
/// TOCTOU and post-crash port-replacement hijacks.
///
/// Non-Linux targets fail closed (`false`) because `/proc` socket-inode verification is
/// unavailable there.
pub(crate) fn verify_connected_peer_owned_by_child(
    stream: &TcpStream,
    child: &SharedChild,
) -> bool {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (stream, child);
        false
    }

    #[cfg(target_os = "linux")]
    {
        let Ok(local) = stream.local_addr() else {
            return false;
        };
        let Ok(peer) = stream.peer_addr() else {
            return false;
        };
        if !local.ip().is_loopback() || !peer.ip().is_loopback() {
            return false;
        }
        // Reverse 4-tuple from the server (sing-box) perspective:
        // local_address = 127.0.0.1:peer_port, rem_address = 127.0.0.1:local_port, st = 01 (ESTABLISHED)
        let want_local = format!("0100007F:{:04X}", peer.port());
        let want_rem = format!("0100007F:{:04X}", local.port());

        let deadline = Instant::now() + PEER_VERIFY_TIMEOUT;
        while Instant::now() < deadline {
            let matched = {
                let mut guard = child.lock().unwrap_or_else(|p| p.into_inner());
                let Some(c) = guard.as_mut() else {
                    return false;
                };
                // Fail closed immediately if child exited (and keep lock so PID cannot be reaped/reused).
                if !matches!(c.try_wait(), Ok(None)) {
                    return false;
                }
                let pid = c.id();
                match find_established_reverse_inode(&want_local, &want_rem) {
                    Some(inode) => pid_owns_socket_inode(pid, &inode),
                    None => false,
                }
            };
            if matched {
                return true;
            }
            // Wait briefly for sing-box's accept() syscall to attach the accepted socket to an FD.
            thread::sleep(Duration::from_millis(5));
        }
        false
    }
}

#[cfg(target_os = "linux")]
fn find_established_reverse_inode(want_local: &str, want_rem: &str) -> Option<String> {
    let table = std::fs::read_to_string("/proc/net/tcp").ok()?;
    for line in table.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        // /proc/net/tcp columns: sl local_address rem_address st ... inode
        if cols.len() >= 10 && cols[1] == want_local && cols[2] == want_rem && cols[3] == "01" {
            let inode = cols[9];
            if inode != "0" && inode.bytes().all(|b| b.is_ascii_digit()) {
                return Some(format!("socket:[{inode}]"));
            }
        }
    }
    None
}

#[cfg(target_os = "linux")]
fn pid_owns_socket_inode(pid: u32, want_target: &str) -> bool {
    let fd_dir = format!("/proc/{pid}/fd");
    let Ok(entries) = std::fs::read_dir(&fd_dir) else {
        return false;
    };
    for entry in entries.flatten() {
        if let Ok(target) = std::fs::read_link(entry.path()) {
            if target.to_string_lossy() == want_target {
                return true;
            }
        }
    }
    false
}

/// Connects to `addr`, authenticates the **established peer socket** against our live
/// `sing-box` child BEFORE writing any bytes, and verifies RFC 1929 session auth.
fn verify_authenticated_peer_ready(
    addr: &SocketAddr,
    child: &SharedChild,
    user: &str,
    pass: &str,
) -> bool {
    let Ok(mut stream) = TcpStream::connect_timeout(addr, Duration::from_millis(150)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(300)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(300)));
    if !verify_connected_peer_owned_by_child(&stream, child) {
        return false;
    }
    if stream.write_all(&[0x05, 0x01, 0x02]).is_err() {
        return false;
    }
    let mut choice = [0u8; 2];
    if stream.read_exact(&mut choice).is_err() || choice != [0x05, 0x02] {
        return false;
    }
    let u = user.as_bytes();
    let p = pass.as_bytes();
    if u.len() > 255 || p.len() > 255 {
        return false;
    }
    let mut auth = Vec::with_capacity(3 + u.len() + p.len());
    auth.push(0x01);
    auth.push(u.len() as u8);
    auth.extend_from_slice(u);
    auth.push(p.len() as u8);
    auth.extend_from_slice(p);
    if stream.write_all(&auth).is_err() {
        return false;
    }
    let mut reply = [0u8; 2];
    stream.read_exact(&mut reply).is_ok() && reply == [0x01, 0x00]
}

/// Starts a managed `sing-box` child on the application-lifetime supervisor thread and
/// waits until established peer socket ownership and RFC 1929 readiness are confirmed.
/// Call off the GTK main thread.
pub(crate) fn start(outbound: &SingBoxOutbound) -> Result<ManagedSingBox, String> {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = outbound;
        return Err(
            "Managed sing-box bridges require Linux peer-socket verification and are unsupported on this platform"
                .to_string(),
        );
    }

    #[cfg(target_os = "linux")]
    {
        let bin = find_singbox_binary().ok_or_else(|| {
            "sing-box is not installed; install the sing-box package (deb.sagernet.org) to use VLESS or Hysteria2"
                .to_string()
        })?;

        let socks_user = security::random_hex(8)?;
        let socks_pass = security::random_hex(16)?;
        let probe = TcpListener::bind("127.0.0.1:0")
            .map_err(|e| format!("Failed picking sing-box loopback port: {e}"))?;
        let socks_port = probe
            .local_addr()
            .map_err(|e| format!("sing-box loopback port error: {e}"))?
            .port();
        drop(probe);

        let cfg_dir = runtime_config_dir();
        utils::ensure_private_dir(&cfg_dir)?;
        let cfg_name = format!("cfg-{}.json", security::random_hex(8)?);
        let config_path = cfg_dir.join(cfg_name);
        let cfg_json = outbound.to_singbox_json(socks_port, &socks_user, &socks_pass);
        let cfg_bytes = serde_json::to_vec(&cfg_json)
            .map_err(|e| format!("Failed encoding sing-box config: {e}"))?;
        utils::write_private_file_atomic(&config_path, &cfg_bytes)?;
        let mut cfg_guard = ConfigFileGuard(Some(config_path.clone()));

        let child = spawn_on_supervisor(bin, config_path)?;

        // Transfer immediately into RAII `ManagedSingBox` so any early return or panic unwind
        // deterministically kills/reaps the child and deletes the `0o600` config file.
        let managed = ManagedSingBox {
            child: Arc::new(Mutex::new(Some(child))),
            config_path: Mutex::new(cfg_guard.take()),
            socks_port,
            socks_user: socks_user.clone(),
            socks_pass: socks_pass.clone(),
        };

        let addr: SocketAddr = format!("127.0.0.1:{socks_port}")
            .parse()
            .map_err(|_| "Invalid sing-box loopback address".to_string())?;
        let deadline = Instant::now() + STARTUP_TIMEOUT;
        let mut ready = false;
        while Instant::now() < deadline {
            {
                let mut guard = managed.child.lock().unwrap_or_else(|p| p.into_inner());
                if let Some(c) = guard.as_mut() {
                    if let Ok(Some(status)) = c.try_wait() {
                        let code = status
                            .code()
                            .map(|n| format!("exit code {n}"))
                            .unwrap_or_else(|| "signal".to_string());
                        return Err(format!(
                            "sing-box exited before starting ({code}); check the proxy settings"
                        ));
                    }
                }
            }
            if verify_authenticated_peer_ready(&addr, &managed.child, &socks_user, &socks_pass) {
                ready = true;
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }

        if !ready {
            return Err("Timed out waiting for sing-box local SOCKS5 listener".to_string());
        }

        Ok(managed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_UUID: &str = "11111111-2222-3333-4444-555555555555";
    const SAMPLE_PBK: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    const SAMPLE_PIN: &str = "sha256/47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";

    #[test]
    fn vless_reality_roundtrips_and_redacts_debug() {
        let uri = format!(
            "vless://{SAMPLE_UUID}@edge.example.com:443?encryption=none&security=reality&sni=www.cloudflare.com&fp=chrome&pbk={SAMPLE_PBK}&sid=0123abcd&flow=xtls-rprx-vision&type=tcp#MyNode"
        );
        let parsed = parse_uri(&uri).expect("parse reality");
        assert_eq!(parsed.kind_label(), "VLESS");
        assert_eq!(parsed.display_endpoint(), "edge.example.com:443 (Reality)");
        assert!(!parsed.display_endpoint().contains(SAMPLE_UUID));
        assert!(!parsed.display_endpoint().contains(SAMPLE_PBK));
        let dbg = format!("{parsed:?}");
        assert!(!dbg.contains(SAMPLE_UUID));
        assert!(!dbg.contains(SAMPLE_PBK));
        assert!(!dbg.contains("0123abcd"));

        let rebuilt = parsed.to_uri().expect("serialize reality");
        let reparsed = parse_uri(&rebuilt).expect("reparse rebuilt reality");
        assert_eq!(parsed, reparsed);

        let cfg = parsed.to_singbox_json(18090, "u_test", "p_test");
        assert_eq!(cfg["inbounds"][0]["listen"], "127.0.0.1");
        assert_eq!(cfg["inbounds"][0]["listen_port"], 18090);
        assert_eq!(cfg["outbounds"][0]["type"], "vless");
        assert_eq!(cfg["outbounds"][0]["flow"], "xtls-rprx-vision");
        assert_eq!(cfg["outbounds"][0]["tls"]["reality"]["enabled"], true);
        assert_eq!(cfg["outbounds"][0]["tls"]["reality"]["short_id"], "0123abcd");
    }

    #[test]
    fn vless_tls_ws_grpc_httpupgrade_ipv6_and_redacted_transport_debug() {
        let ws = format!(
            "vless://{SAMPLE_UUID}@[2001:db8::1]:443?security=tls&sni=cdn.example.com&alpn=h2,http/1.1&fp=firefox&type=ws&path=%2Fsecret-ws-token&host=cdn.example.com&pin={}",
            utils::percent_encode(SAMPLE_PIN)
        );
        let parsed = parse_uri(&ws).expect("parse ipv6 ws");
        assert_eq!(parsed.host(), "2001:db8::1");
        assert!(!format!("{parsed:?}").contains("secret-ws-token"));
        assert_eq!(parse_uri(&parsed.to_uri().unwrap()).unwrap(), parsed);

        let grpc = format!(
            "vless://{SAMPLE_UUID}@grpc.example.com:443?security=tls&type=grpc&serviceName=secret-grpc-svc"
        );
        let parsed_g = parse_uri(&grpc).expect("parse grpc");
        assert!(!format!("{parsed_g:?}").contains("secret-grpc-svc"));
        assert_eq!(parse_uri(&parsed_g.to_uri().unwrap()).unwrap(), parsed_g);

        let hu = format!(
            "vless://{SAMPLE_UUID}@hu.example.com:443?security=tls&type=httpupgrade&path=%2Fsecret-up&host=front.example"
        );
        let parsed_h = parse_uri(&hu).expect("parse httpupgrade");
        assert!(!format!("{parsed_h:?}").contains("secret-up"));
        assert_eq!(parse_uri(&parsed_h.to_uri().unwrap()).unwrap(), parsed_h);
    }

    #[test]
    fn uri_serialization_rejects_uuid_and_host_injection() {
        let injected_uuid = SingBoxOutbound::Vless(VlessParams {
            host: "intended.example".to_string(),
            port: 443,
            uuid: format!("{SAMPLE_UUID}@attacker.example:443?security=tls#"),
            flow: None,
            security: VlessSecurity::Reality {
                sni: "www.cloudflare.com".to_string(),
                public_key: SAMPLE_PBK.to_string(),
                short_id: String::new(),
                fingerprint: "chrome".to_string(),
            },
            transport: VlessTransport::Tcp,
        });
        assert!(injected_uuid.to_uri().is_err());

        let injected_host = SingBoxOutbound::Hysteria2(Hysteria2Params {
            host: "evil.example?insecure=1#".to_string(),
            port: 443,
            password: "pw".to_string(),
            sni: None,
            obfs_salamander_password: None,
            spki_pin_sha256: None,
            up_mbps: None,
            down_mbps: None,
        });
        assert!(injected_host.to_uri().is_err());

        let percent_host = SingBoxOutbound::Hysteria2(Hysteria2Params {
            host: "host%25bad.example".to_string(),
            port: 443,
            password: "pw".to_string(),
            sni: None,
            obfs_salamander_password: None,
            spki_pin_sha256: None,
            up_mbps: None,
            down_mbps: None,
        });
        assert!(percent_host.to_uri().is_err());
    }

    #[test]
    fn strict_parser_rejects_duplicates_bad_alpn_bad_ipv6_and_malformed_unicode() {
        assert!(parse_uri(&format!("vless://{SAMPLE_UUID}@host.example:443?security=tls&sni=%€")).is_err());
        assert!(parse_uri(&format!("vless://{SAMPLE_UUID}@host.example:443?security=tls&sni=%ZZ")).is_err());
        assert!(parse_uri(&format!("vless://{SAMPLE_UUID}@host.example:443?security=tls&sni=%2")).is_err());
        assert!(parse_uri("hysteria2://%FF@host.example:443").is_err());
        assert!(parse_uri("hysteria2://pw@[not-an-ipv6]:443").is_err());
        assert!(parse_uri(&format!(
            "vless://{SAMPLE_UUID}@host.example:443?security=tls&security=reality&sni=a.com&pbk={SAMPLE_PBK}"
        ))
        .is_err());
        assert!(parse_uri(&format!(
            "vless://{SAMPLE_UUID}@host.example:443?security=tls&alpn=h2,bad%20alpn"
        ))
        .is_err());
        assert!(parse_uri("hysteria2://pw@host.example:443?insecure=1").is_err());
        assert!(parse_uri("hysteria2://pw@host.example:443?pinSHA256=aabbcc").is_err());
        assert!(parse_uri(&format!("vless://{SAMPLE_UUID}@host.example:443?security=none")).is_err());
        assert!(parse_uri(&format!(
            "vless://{SAMPLE_UUID}@host.example:443?security=tls&type=ws&flow=xtls-rprx-vision"
        ))
        .is_err());
    }

    #[test]
    fn singbox_live_matrix_supervisor_peer_auth_and_rogue_port_rejection() {
        let Some(bin) = find_singbox_binary() else {
            return;
        };
        let pin_enc = utils::percent_encode(SAMPLE_PIN);
        let matrix = [
            (
                "vless_reality_tcp.json",
                format!("vless://{SAMPLE_UUID}@198.51.100.10:443?security=reality&sni=www.cloudflare.com&pbk={SAMPLE_PBK}&sid=0123456789abcdef&fp=chrome&flow=xtls-rprx-vision"),
            ),
            (
                "vless_tls_utls_spki.json",
                format!("vless://{SAMPLE_UUID}@198.51.100.10:443?security=tls&sni=edge.example.com&alpn=h2,http/1.1&fp=firefox&pin={pin_enc}"),
            ),
            (
                "vless_tls_ws.json",
                format!("vless://{SAMPLE_UUID}@198.51.100.10:443?security=tls&sni=cdn.example.com&type=ws&path=%2Fws&host=cdn.example.com"),
            ),
            (
                "vless_tls_grpc.json",
                format!("vless://{SAMPLE_UUID}@198.51.100.10:443?security=tls&sni=grpc.example.com&type=grpc&serviceName=tg"),
            ),
            (
                "vless_tls_httpupgrade.json",
                format!("vless://{SAMPLE_UUID}@198.51.100.10:443?security=tls&sni=up.example.com&alpn=http/1.1&type=httpupgrade&path=%2Fup&host=up.example.com"),
            ),
            (
                "hy2_plain.json",
                "hysteria2://ab@198.51.100.11:8443?sni=example.com".to_string(),
            ),
            (
                "hy2_salamander_spki_bw.json",
                format!("hysteria2://user%3Apass@198.51.100.11:8443?sni=example.com&obfs=salamander&obfs-password=xy&up=100&down=500&pin={pin_enc}"),
            ),
        ];

        // 1. Validate all 7 supported config variants via `sing-box check`.
        let tmp = utils::PrivateTempDir::with_prefix("sb-matrix").expect("tmp dir");
        for (name, uri) in &matrix {
            let ob = parse_uri(uri).unwrap_or_else(|e| panic!("parse {name}: {e}"));
            let p = tmp.path().join(name);
            let bytes = serde_json::to_vec(&ob.to_singbox_json(18099, "u1", "p1")).unwrap();
            utils::write_private_file_atomic(&p, &bytes).unwrap();
            let out = Command::new(&bin)
                .args(["check", "-c"])
                .arg(&p)
                .output()
                .expect("run sing-box check");
            assert!(
                out.status.success(),
                "sing-box check failed for {name}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
        }

        // 2. Regression test for PR_SET_PDEATHSIG on short-lived starter threads:
        //    start() inside a temporary thread, join that thread completely, wait 250ms,
        //    and assert sing-box is STILL alive and authenticated!
        let reality = parse_uri(&matrix[0].1).unwrap();
        let reality_clone = reality.clone();
        let managed = thread::spawn(move || start(&reality_clone))
            .join()
            .expect("starter thread panicked")
            .expect("start managed sing-box from worker thread");
        thread::sleep(Duration::from_millis(250));

        let cfg_path = managed.config_path_snapshot().expect("config path");
        let pid = managed.child_pid().expect("child pid");
        let port = managed.socks_port;
        assert!(cfg_path.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&cfg_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let addr: SocketAddr = format!("127.0.0.1:{port}").parse().unwrap();
        assert!(
            verify_authenticated_peer_ready(&addr, &managed.child, &managed.socks_user, &managed.socks_pass),
            "sing-box must survive short-lived starter thread exit and pass per-connection peer ownership"
        );
        assert!(!verify_authenticated_peer_ready(&addr, &managed.child, &managed.socks_user, "wrong-password"));

        // 3. Port-replacement attack test: kill sing-box, bind a rogue listener on the exact
        //    same loopback port, connect, and verify peer ownership FAILS CLOSED before
        //    any credentials are sent.
        let child_ref = managed.child.clone();
        drop(managed);
        assert!(!cfg_path.exists(), "Drop must delete 0o600 sing-box config");
        #[cfg(target_os = "linux")]
        assert!(
            !std::path::Path::new(&format!("/proc/{pid}")).exists(),
            "Drop must kill and reap sing-box child"
        );
        if let Ok(rogue) = TcpListener::bind(addr) {
            let rogue_thread = thread::spawn(move || {
                let _ = rogue.accept();
            });
            let rogue_stream = TcpStream::connect_timeout(&addr, Duration::from_secs(1)).unwrap();
            assert!(
                !verify_connected_peer_owned_by_child(&rogue_stream, &child_ref),
                "rogue replacement listener must be rejected before credentials are sent"
            );
            drop(rogue_stream);
            let _ = rogue_thread.join();
        }
    }
}
