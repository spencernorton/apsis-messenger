//! Hardened local encrypted transport bridge engine, unified zero-leak egress
//! proxy policy, auto-failover pool, and strict Kill-Switch ("Never Direct").
//!
//! Transports supported natively beyond TDLib's built-in SOCKS5/HTTP/MTProto:
//! 1. `socks5s://` — Pure-Rust TLS 1.3 encrypted SOCKS5 hop (SNI, ALPN, SPKI SHA-256 pin)
//! 2. `https-proxy://` — Pure-Rust TLS 1.3 encrypted HTTP CONNECT hop (SNI, ALPN, SPKI pin)
//! 3. `ss://` (SIP002) — Pure-Rust Shadowsocks AEAD (`chacha20-ietf-poly1305` / `aes-256-gcm`)
//! 4. `ssh://` — Managed `/usr/bin/ssh -D 127.0.0.1:<port>` dynamic SOCKS5 tunnel (key/ProxyJump)
//! 5. Auto-detected optional sidecars: Tor (`tor://`), `sing-box` (`vless://`, `hysteria2://`),
//!    and Tailscale Exit-Node status.
//!
//! Security invariants:
//! - Loopback bridge binds strictly to `127.0.0.1:0` with per-session CSPRNG RFC 1929
//!   username/password verified in constant time (blocks local-process hijack).
//! - Secrets (passwords, SS keys, proxy URIs with credentials) are NEVER logged or passed
//!   in subprocess `argv`.
//! - Persistent bridge configs live in `0o600` `~/.config/apsis-messenger/proxy_bridges.json`.

use std::io;
use std::io::Read;
use std::io::Write;
use std::net::Ipv4Addr;
use std::net::Ipv6Addr;
use std::net::Shutdown;
use std::net::SocketAddr;
use std::net::TcpListener;
use std::net::TcpStream;
use std::net::ToSocketAddrs;
use std::path::PathBuf;
use std::process::Command;
use std::process::Stdio;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::sync::RwLock;
use std::thread;
use std::time::Duration;
use std::time::Instant;

use aes_gcm::aead::AeadInPlace;
use aes_gcm::Aes256Gcm;
use aes_gcm::KeyInit;
use base64::engine::general_purpose::STANDARD as B64_STD;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64_URL;
use base64::Engine as _;
use chacha20poly1305::ChaCha20Poly1305;
use gtk::glib;
use rustls::client::danger::HandshakeSignatureValid;
use rustls::client::danger::ServerCertVerified;
use rustls::client::danger::ServerCertVerifier;
use rustls::pki_types::CertificateDer;
use rustls::pki_types::ServerName;
use rustls::pki_types::UnixTime;
use rustls::ClientConfig;
use rustls::ClientConnection;
use rustls::DigitallySignedStruct;
use rustls::RootCertStore;
use rustls::SignatureScheme;
use rustls::StreamOwned;
use serde_json::json;
use serde_json::Value;

use crate::proxy_links::percent_decode;
use crate::security;
use crate::utils;

const IO_TIMEOUT: Duration = Duration::from_secs(12);
/// Whole-handshake budget for a client of the local bridge.
const HANDSHAKE_DEADLINE: Duration = Duration::from_secs(5);
const SS_MAX_CHUNK_LEN: usize = 0x3FFF;
const MAX_CONCURRENT_BRIDGE_CLIENTS: usize = 64;
static WORKER_SEQ: AtomicU64 = AtomicU64::new(1);

// Transport definitions & URI parsing

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ShadowsocksCipher {
    ChaCha20IetfPoly1305,
    Aes256Gcm,
}

impl ShadowsocksCipher {
    pub(crate) fn from_str_name(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "chacha20-ietf-poly1305" | "chacha20-poly1305" => Some(Self::ChaCha20IetfPoly1305),
            "aes-256-gcm" => Some(Self::Aes256Gcm),
            _ => None,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::ChaCha20IetfPoly1305 => "chacha20-ietf-poly1305",
            Self::Aes256Gcm => "aes-256-gcm",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TlsTransportParams {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    pub sni: Option<String>,
    pub alpn: Vec<String>,
    /// Optional 32-byte SHA-256 digest of the server leaf certificate SPKI DER.
    pub spki_pin_sha256: Option<[u8; 32]>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BridgeTransport {
    Socks5Tls(TlsTransportParams),
    HttpsConnectTls(TlsTransportParams),
    ShadowsocksAead {
        host: String,
        port: u16,
        cipher: ShadowsocksCipher,
        password: String,
    },
    SshDynamic {
        user: String,
        host: String,
        port: u16,
        identity_file: Option<String>,
        proxy_jump: Option<String>,
    },
    TorSocks {
        host: String,
        port: u16,
    },
    /// Messenger's own Tor (`tor://` with no host), optionally over bridges.
    TorManaged {
        bridges: Vec<String>,
    },
    SingBox(crate::singbox_sidecar::SingBoxOutbound),
}

impl BridgeTransport {
    pub(crate) fn kind_label(&self) -> &'static str {
        match self {
            Self::Socks5Tls(_) => "SOCKS5-TLS",
            Self::HttpsConnectTls(_) => "HTTPS-TLS",
            Self::ShadowsocksAead { .. } => "Shadowsocks AEAD",
            Self::SshDynamic { .. } => "SSH Tunnel",
            Self::TorSocks { .. } => "Tor SOCKS5",
            Self::TorManaged { .. } => "Tor",
            Self::SingBox(ob) => ob.kind_label(),
        }
    }

    pub(crate) fn display_endpoint(&self) -> String {
        match self {
            Self::Socks5Tls(p) | Self::HttpsConnectTls(p) => {
                let pin_tag = if p.spki_pin_sha256.is_some() {
                    " [SPKI pinned]"
                } else {
                    ""
                };
                format!("{}:{}{pin_tag}", p.host, p.port)
            }
            Self::ShadowsocksAead {
                host, port, cipher, ..
            } => format!("{host}:{port} ({})", cipher.as_str()),
            Self::SshDynamic {
                user,
                host,
                port,
                proxy_jump,
                ..
            } => {
                if let Some(j) = proxy_jump {
                    format!("{user}@{host}:{port} via {j}")
                } else {
                    format!("{user}@{host}:{port}")
                }
            }
            Self::TorSocks { host, port } => format!("{host}:{port}"),
            // Bridge lines are semi-secret: show only their transports.
            Self::TorManaged { bridges } => {
                let mut kinds: Vec<&str> = Vec::new();
                for line in bridges {
                    let kind = crate::tor_sidecar::PluggableTransport::of_bridge_line(line)
                        .map_or("relay", crate::tor_sidecar::PluggableTransport::name);
                    if !kinds.contains(&kind) {
                        kinds.push(kind);
                    }
                }
                if kinds.is_empty() {
                    "Messenger's own Tor".to_string()
                } else {
                    format!(
                        "Messenger's own Tor · {} bridge{} ({})",
                        bridges.len(),
                        if bridges.len() == 1 { "" } else { "s" },
                        kinds.join(", ")
                    )
                }
            }
            Self::SingBox(ob) => ob.display_endpoint(),
        }
    }

    pub(crate) fn probe_target(&self) -> Option<(String, u16)> {
        match self {
            Self::Socks5Tls(p) | Self::HttpsConnectTls(p) => Some((p.host.clone(), p.port)),
            Self::ShadowsocksAead { host, port, .. } => Some((host.clone(), *port)),
            Self::SshDynamic { host, port, .. } => Some((host.clone(), *port)),
            Self::TorSocks { host, port } => Some((host.clone(), *port)),
            // VLESS runs over TCP (TCP RTT probe works); Hysteria2 is QUIC/UDP-only so
            // probing TCP would falsely flag healthy UDP servers as unreachable.
            Self::SingBox(crate::singbox_sidecar::SingBoxOutbound::Vless(v)) => {
                Some((v.host.clone(), v.port))
            }
            Self::SingBox(crate::singbox_sidecar::SingBoxOutbound::Hysteria2(_))
            | Self::TorManaged { .. } => None,
        }
    }

    pub(crate) fn display_host(&self) -> Option<&str> {
        match self {
            Self::Socks5Tls(p) | Self::HttpsConnectTls(p) => Some(p.host.as_str()),
            Self::ShadowsocksAead { host, .. }
            | Self::SshDynamic { host, .. }
            | Self::TorSocks { host, .. } => Some(host.as_str()),
            Self::SingBox(ob) => Some(ob.host()),
            Self::TorManaged { .. } => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BridgeProfile {
    pub id: String,
    pub name: String,
    pub uri: String,
    pub enabled: bool,
}

/// Parses an SPKI SHA-256 pin string (`sha256/<b64>`, `sha256:<hex>`, or 64-char hex).
pub(crate) fn parse_spki_pin(raw: &str) -> Option<[u8; 32]> {
    let trimmed = raw.trim();
    let payload = trimmed
        .strip_prefix("sha256/")
        .or_else(|| trimmed.strip_prefix("SHA256/"))
        .or_else(|| trimmed.strip_prefix("sha256:"))
        .or_else(|| trimmed.strip_prefix("SHA256:"))
        .unwrap_or(trimmed);
    if payload.len() == 64 {
        if let Some(bytes) = security::hex_decode(payload) {
            if let Ok(arr) = <[u8; 32]>::try_from(bytes) {
                return Some(arr);
            }
        }
    }
    for decoded in [
        B64_STD.decode(payload).ok(),
        B64_URL.decode(payload).ok(),
    ]
    .into_iter()
    .flatten()
    {
        if let Ok(arr) = <[u8; 32]>::try_from(decoded) {
            return Some(arr);
        }
    }
    None
}

pub(crate) fn format_spki_pin_b64(digest: &[u8; 32]) -> String {
    format!("sha256/{}", B64_STD.encode(digest))
}

fn parse_query(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter(|s| !s.is_empty())
        .map(|pair| match pair.split_once('=') {
            Some((k, v)) => (percent_decode(k).to_ascii_lowercase(), percent_decode(v)),
            None => (percent_decode(pair).to_ascii_lowercase(), String::new()),
        })
        .collect()
}

fn parse_host_port_u16(raw: &str, default_port: u16) -> Option<(String, u16)> {
    if let Some(after) = raw.strip_prefix('[') {
        let (host, rest) = after.split_once(']')?;
        if host.is_empty() {
            return None;
        }
        let port = if rest.is_empty() {
            default_port
        } else {
            rest.strip_prefix(':')?.parse::<u16>().ok()?
        };
        if port == 0 {
            return None;
        }
        return Some((host.to_string(), port));
    }
    match raw.rsplit_once(':') {
        Some((h, p)) if !h.contains(':') => {
            let port = p.parse::<u16>().ok()?;
            if h.is_empty() || port == 0 {
                return None;
            }
            Some((percent_decode(h), port))
        }
        Some(_) => None,
        None => {
            let h = percent_decode(raw);
            if h.is_empty() {
                None
            } else {
                Some((h, default_port))
            }
        }
    }
}

fn is_safe_ssh_token(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && !s.chars().any(|c| {
            c.is_control()
                || c.is_whitespace()
                || matches!(c, ';' | '|' | '&' | '`' | '$' | '<' | '>' | '\'' | '\"' | '\\' | '%')
        })
}

/// A user or host name as it may appear in an ssh destination: no `%` (ssh expands
/// percent tokens), no leading `-`, nothing outside a conservative character set.
fn is_safe_ssh_name(s: &str) -> bool {
    is_safe_ssh_token(s)
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+' | ':' | '[' | ']'))
}

/// Validates an ssh `-J` list: comma-separated `[user@]host[:port]` hops, each checked
/// on its own so a later hop cannot smuggle an option (`-oProxyCommand=...`).
fn is_safe_ssh_jump(jump: &str) -> bool {
    if jump.is_empty() || jump.len() > 512 {
        return false;
    }
    jump.split(',').all(|hop| {
        if hop.is_empty() || hop.starts_with('-') {
            return false;
        }
        let (user, host_port) = match hop.rsplit_once('@') {
            Some((u, hp)) => (Some(u), hp),
            None => (None, hop),
        };
        if let Some(u) = user {
            if !is_safe_ssh_name(u) || u.contains(['[', ']', ':']) {
                return false;
            }
        }
        match parse_host_port_u16(host_port, 22) {
            Some((host, _)) => is_safe_ssh_name(&host),
            None => false,
        }
    })
}

/// Parses an advanced encrypted bridge URI:
/// - `socks5s://[user:pass@]host[:port][?sni=...&alpn=...&pin=sha256/...]`
/// - `https-proxy://[user:pass@]host[:port][?sni=...&alpn=...&pin=sha256/...]`
/// - `ss://<b64-or-method:pass>@host:port[#name]`
/// - `ssh://user@host[:port][?key=/path&jump=bastion]`
/// - `tor://` (Messenger's own Tor), `tor://?transport=snowflake|obfs4`, `tor://?bridge=<line>`
/// - `tor://host[:port]` (a Tor SOCKS listener that already runs)
/// - `vless://...` / `hysteria2://...`
pub(crate) fn parse_bridge_uri(raw: &str) -> Result<BridgeTransport, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control()) {
        return Err("Bridge URI is empty or contains control characters".to_string());
    }
    let (scheme_raw, rest) = trimmed
        .split_once("://")
        .ok_or_else(|| "Bridge URI must contain scheme://".to_string())?;
    let scheme = scheme_raw.to_ascii_lowercase();
    let without_frag = rest.split('#').next().unwrap_or("");
    let (authority_and_path, query_str) = match without_frag.split_once('?') {
        Some((a, q)) => (a, q),
        None => (without_frag, ""),
    };
    let authority = authority_and_path.split('/').next().unwrap_or("");
    let params = parse_query(query_str);
    let get_param = |k: &str| -> Option<String> {
        params
            .iter()
            .find(|(pk, _)| pk == k)
            .map(|(_, v)| v.clone())
            .filter(|v| !v.is_empty())
    };

    match scheme.as_str() {
        "socks5s" | "https-proxy" => {
            let default_port = if scheme == "socks5s" { 1080 } else { 443 };
            let (userinfo, host_port) = match authority.rfind('@') {
                Some(idx) => (&authority[..idx], &authority[idx + 1..]),
                None => ("", authority),
            };
            let (raw_user, raw_pass) = match userinfo.split_once(':') {
                Some((u, p)) => (u, p),
                None => (userinfo, ""),
            };
            let (host, port) = parse_host_port_u16(host_port, default_port)
                .ok_or_else(|| "Invalid host or port in TLS proxy URI".to_string())?;
            let spki_pin_sha256 = match get_param("pin") {
                Some(p) => Some(
                    parse_spki_pin(&p)
                        .ok_or_else(|| "Invalid SPKI SHA-256 pin format".to_string())?,
                ),
                None => None,
            };
            let alpn = get_param("alpn")
                .map(|a| {
                    a.split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            let tls = TlsTransportParams {
                host,
                port,
                username: percent_decode(raw_user),
                password: percent_decode(raw_pass),
                sni: get_param("sni"),
                alpn,
                spki_pin_sha256,
            };
            if scheme == "socks5s" {
                Ok(BridgeTransport::Socks5Tls(tls))
            } else {
                Ok(BridgeTransport::HttpsConnectTls(tls))
            }
        }
        "ss" => {
            // SIP002: ss://<userinfo>@host:port[#tag] or legacy ss://<base64(method:pass@host:port)>
            let (userinfo_raw, host_port_raw) = if let Some((u, hp)) = authority.rsplit_once('@') {
                (u.to_string(), hp.to_string())
            } else {
                // Standard base64 contains '/', so the whole part before '?' is tried
                // first (minus a trailing '/'), then the part before the first '/'.
                let whole = authority_and_path.trim_end_matches('/');
                let decoded = decode_base64_any(whole)
                    .or_else(|| decode_base64_any(authority))
                    .ok_or_else(|| "Invalid base64 Shadowsocks URI".to_string())?;
                let text = String::from_utf8(decoded)
                    .map_err(|_| "Shadowsocks URI is not valid UTF-8".to_string())?;
                let (u, hp) = text
                    .rsplit_once('@')
                    .ok_or_else(|| "Shadowsocks URI missing @host:port".to_string())?;
                (u.to_string(), hp.to_string())
            };
            let creds = if userinfo_raw.contains(':') {
                percent_decode(&userinfo_raw)
            } else {
                let decoded = decode_base64_any(&userinfo_raw)
                    .ok_or_else(|| "Invalid base64 userinfo in SIP002 ss:// URI".to_string())?;
                String::from_utf8(decoded)
                    .map_err(|_| "SIP002 userinfo is not valid UTF-8".to_string())?
            };
            let (method, password) = creds
                .split_once(':')
                .ok_or_else(|| "Shadowsocks URI missing cipher:password".to_string())?;
            let cipher = ShadowsocksCipher::from_str_name(method).ok_or_else(|| {
                format!("Unsupported Shadowsocks cipher '{method}' (use chacha20-ietf-poly1305 or aes-256-gcm)")
            })?;
            if password.is_empty() {
                return Err("Shadowsocks password cannot be empty".to_string());
            }
            let (host, port) = parse_host_port_u16(&host_port_raw, 8388)
                .ok_or_else(|| "Invalid host or port in ss:// URI".to_string())?;
            Ok(BridgeTransport::ShadowsocksAead {
                host,
                port,
                cipher,
                password: password.to_string(),
            })
        }
        "ssh" => {
            let (raw_user, host_port) = authority
                .rsplit_once('@')
                .ok_or_else(|| "SSH URI must include user@host".to_string())?;
            let user = percent_decode(raw_user);
            if !is_safe_ssh_name(&user) || user.contains(['[', ']', ':']) {
                return Err("Invalid SSH username".to_string());
            }
            let (host, port) = parse_host_port_u16(host_port, 22)
                .ok_or_else(|| "Invalid SSH host or port".to_string())?;
            if !is_safe_ssh_name(&host) {
                return Err("Invalid SSH hostname".to_string());
            }
            let identity_file = get_param("key");
            if let Some(ref k) = identity_file {
                if !is_safe_ssh_token(k) {
                    return Err("Invalid SSH key path".to_string());
                }
            }
            let proxy_jump = get_param("jump");
            if let Some(ref j) = proxy_jump {
                if !is_safe_ssh_jump(j) {
                    return Err("Invalid SSH ProxyJump bastion".to_string());
                }
            }
            Ok(BridgeTransport::SshDynamic {
                user,
                host,
                port,
                identity_file,
                proxy_jump,
            })
        }
        "tor" => {
            if authority.is_empty() {
                let mut bridges: Vec<String> = Vec::new();
                for (key, value) in &params {
                    match key.as_str() {
                        "bridge" if !value.trim().is_empty() => {
                            bridges.push(crate::tor_sidecar::validate_bridge_line(value)?);
                        }
                        "transport" if !value.trim().is_empty() => {
                            let builtin = crate::tor_sidecar::builtin_bridges(value).ok_or_else(|| {
                                format!("Unknown built-in Tor transport '{}' (use snowflake or obfs4)", value.trim())
                            })?;
                            bridges.extend(builtin);
                        }
                        _ => {}
                    }
                }
                Ok(BridgeTransport::TorManaged { bridges })
            } else {
                let (host, port) = parse_host_port_u16(authority, 9050)
                    .ok_or_else(|| "Invalid Tor SOCKS host:port".to_string())?;
                Ok(BridgeTransport::TorSocks { host, port })
            }
        }
        "vless" | "hysteria2" | "hy2" => {
            crate::singbox_sidecar::parse_uri(trimmed).map(BridgeTransport::SingBox)
        }
        _ => Err(format!("Unsupported encrypted bridge scheme '{scheme}://'")),
    }
}

fn decode_base64_any(s: &str) -> Option<Vec<u8>> {
    let t = s.trim();
    if let Ok(b) = B64_STD.decode(t) {
        return Some(b);
    }
    if let Ok(b) = B64_URL.decode(t) {
        return Some(b);
    }
    let mut padded = t.replace('-', "+").replace('_', "/");
    while padded.len() % 4 != 0 {
        padded.push('=');
    }
    B64_STD.decode(padded).ok()
}

// Minimal DER X.509 SPKI extractor + custom SPKI-pinning rustls verifier

fn read_der_tlv(data: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let &tag = data.first()?;
    let &len_byte = data.get(1)?;
    let (len, hdr_len) = if len_byte & 0x80 == 0 {
        (usize::from(len_byte), 2usize)
    } else {
        let count = usize::from(len_byte & 0x7f);
        if count == 0 || count > 4 || data.len() < 2 + count {
            return None;
        }
        let mut len = 0usize;
        for &b in &data[2..2 + count] {
            len = (len << 8) | usize::from(b);
        }
        (len, 2 + count)
    };
    let end = hdr_len.checked_add(len)?;
    if end > data.len() {
        return None;
    }
    Some((tag, &data[hdr_len..end], &data[end..]))
}

/// Extracts the raw SubjectPublicKeyInfo (SPKI) DER TLV from an X.509 certificate DER.
pub(crate) fn extract_spki_from_x509_der(cert_der: &[u8]) -> Option<&[u8]> {
    // Certificate ::= SEQUENCE { tbsCertificate, signatureAlgorithm, signatureValue }
    let (tag, cert_seq, _) = read_der_tlv(cert_der)?;
    if tag != 0x30 {
        return None;
    }
    // TBSCertificate ::= SEQUENCE { [0] version?, serialNumber, signature, issuer, validity, subject, subjectPublicKeyInfo, ... }
    let (tbs_tag, mut cursor, _) = read_der_tlv(cert_seq)?;
    if tbs_tag != 0x30 {
        return None;
    }
    // Optional explicit [0] version
    if cursor.first().copied() == Some(0xA0) {
        let (_, _, rest) = read_der_tlv(cursor)?;
        cursor = rest;
    }
    // Skip: serialNumber, signature, issuer, validity, subject (5 TLVs)
    for _ in 0..5 {
        let (_, _, rest) = read_der_tlv(cursor)?;
        cursor = rest;
    }
    // Next TLV is SubjectPublicKeyInfo (SEQUENCE, tag 0x30); capture full TLV slice
    let (spki_tag, _, rest_after_spki) = read_der_tlv(cursor)?;
    if spki_tag != 0x30 {
        return None;
    }
    let spki_len = cursor.len() - rest_after_spki.len();
    Some(&cursor[..spki_len])
}

/// Computes the SPKI SHA-256 digest of a DER-encoded X.509 certificate.
pub(crate) fn cert_spki_sha256(cert_der: &[u8]) -> Option<[u8; 32]> {
    let spki = extract_spki_from_x509_der(cert_der)?;
    Some(security::sha256(spki))
}

#[derive(Debug)]
struct SpkiPinVerifier {
    expected_pin: [u8; 32],
    provider: Arc<rustls::crypto::CryptoProvider>,
}

impl ServerCertVerifier for SpkiPinVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let actual = cert_spki_sha256(end_entity.as_ref()).ok_or_else(|| {
            rustls::Error::InvalidCertificate(rustls::CertificateError::BadEncoding)
        })?;
        if security::const_time_eq(&actual, &self.expected_pin) {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::General(
                "TLS server SPKI SHA-256 certificate pin mismatch".to_string(),
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

fn build_tls_client_config(params: &TlsTransportParams) -> Result<Arc<ClientConfig>, String> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut cfg = if let Some(pin) = params.spki_pin_sha256 {
        ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .map_err(|e| format!("TLS protocol config error: {e}"))?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(SpkiPinVerifier {
                expected_pin: pin,
                provider,
            }))
            .with_no_client_auth()
    } else {
        let mut roots = RootCertStore::empty();
        let native = rustls_native_certs::load_native_certs();
        for cert in native.certs {
            let _ = roots.add(cert);
        }
        ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| format!("TLS protocol config error: {e}"))?
            .with_root_certificates(roots)
            .with_no_client_auth()
    };
    if !params.alpn.is_empty() {
        cfg.alpn_protocols = params.alpn.iter().map(|s| s.as_bytes().to_vec()).collect();
    }
    Ok(Arc::new(cfg))
}

fn open_tls_stream(params: &TlsTransportParams) -> Result<StreamOwned<ClientConnection, TcpStream>, String> {
    let cfg = build_tls_client_config(params)?;
    let sni_host = params.sni.as_deref().unwrap_or(&params.host);
    let server_name = ServerName::try_from(sni_host.to_string())
        .map_err(|_| format!("Invalid TLS SNI server name '{sni_host}'"))?;
    let tcp = connect_host_port(&params.host, params.port, IO_TIMEOUT)?;
    let _ = tcp.set_read_timeout(Some(IO_TIMEOUT));
    let _ = tcp.set_write_timeout(Some(IO_TIMEOUT));
    let conn = ClientConnection::new(cfg, server_name)
        .map_err(|e| format!("TLS client init failed: {e}"))?;
    let mut stream = StreamOwned::new(conn, tcp);
    // Complete TLS handshake eagerly so pin/CA errors surface before SOCKS reply
    while stream.conn.is_handshaking() {
        stream
            .conn
            .complete_io(&mut stream.sock)
            .map_err(|e| format!("TLS handshake failed: {e}"))?;
    }
    Ok(stream)
}

fn connect_host_port(host: &str, port: u16, timeout: Duration) -> Result<TcpStream, String> {
    let addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|e| format!("DNS lookup failed for {host}:{port}: {e}"))?
        .take(8)
        .collect();
    if addrs.is_empty() {
        return Err(format!("No addresses resolved for {host}:{port}"));
    }
    // Try every resolved address (a name often has an unreachable IPv6 and a working
    // IPv4 one, or the reverse) within a bounded overall budget.
    let budget_end = Instant::now() + timeout.saturating_mul(2);
    let mut last_err = String::new();
    for addr in addrs {
        let remaining = budget_end.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match TcpStream::connect_timeout(&addr, timeout.min(remaining)) {
            Ok(stream) => return Ok(stream),
            Err(e) => last_err = e.to_string(),
        }
    }
    Err(format!("TCP connect failed to {host}:{port}: {last_err}"))
}

// Shadowsocks AEAD (SIP002: chacha20-ietf-poly1305 & aes-256-gcm)

pub(crate) fn evp_bytes_to_key_32(password: &[u8]) -> [u8; 32] {
    let d1 = security::md5(password);
    let mut buf = Vec::with_capacity(16 + password.len());
    buf.extend_from_slice(&d1);
    buf.extend_from_slice(password);
    let d2 = security::md5(&buf);
    let mut key = [0u8; 32];
    key[..16].copy_from_slice(&d1);
    key[16..].copy_from_slice(&d2);
    key
}

fn derive_ss_subkey(master_key: &[u8; 32], salt: &[u8; 32]) -> [u8; 32] {
    let okm = security::hkdf_sha1(salt, master_key, b"ss-subkey", 32);
    let mut out = [0u8; 32];
    out.copy_from_slice(&okm[..32]);
    out
}

fn inc_le_nonce(nonce: &mut [u8; 12]) {
    for b in nonce.iter_mut() {
        let (next, overflow) = b.overflowing_add(1);
        *b = next;
        if !overflow {
            break;
        }
    }
}

pub(crate) struct SsAeadCipherState {
    cipher: ShadowsocksCipher,
    subkey: [u8; 32],
    nonce: [u8; 12],
}

impl SsAeadCipherState {
    pub(crate) fn new(cipher: ShadowsocksCipher, master_key: &[u8; 32], salt: &[u8; 32]) -> Self {
        Self {
            cipher,
            subkey: derive_ss_subkey(master_key, salt),
            nonce: [0u8; 12],
        }
    }

    pub(crate) fn seal_chunk(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, String> {
        if plaintext.is_empty() || plaintext.len() > SS_MAX_CHUNK_LEN {
            return Err("Invalid Shadowsocks AEAD chunk length".to_string());
        }
        let len_bytes = (plaintext.len() as u16).to_be_bytes();
        let enc_len = self.seal_one(&len_bytes)?;
        let enc_payload = self.seal_one(plaintext)?;
        let mut out = Vec::with_capacity(enc_len.len() + enc_payload.len());
        out.extend_from_slice(&enc_len);
        out.extend_from_slice(&enc_payload);
        Ok(out)
    }

    fn seal_one(&mut self, data: &[u8]) -> Result<Vec<u8>, String> {
        let mut buf = data.to_vec();
        let nonce_bytes = self.nonce;
        inc_le_nonce(&mut self.nonce);
        match self.cipher {
            ShadowsocksCipher::ChaCha20IetfPoly1305 => {
                let c = ChaCha20Poly1305::new((&self.subkey).into());
                let tag = c
                    .encrypt_in_place_detached((&nonce_bytes).into(), b"", &mut buf)
                    .map_err(|_| "Shadowsocks ChaCha20 seal failed".to_string())?;
                buf.extend_from_slice(tag.as_slice());
            }
            ShadowsocksCipher::Aes256Gcm => {
                let c = Aes256Gcm::new((&self.subkey).into());
                let tag = c
                    .encrypt_in_place_detached((&nonce_bytes).into(), b"", &mut buf)
                    .map_err(|_| "Shadowsocks AES-256-GCM seal failed".to_string())?;
                buf.extend_from_slice(tag.as_slice());
            }
        }
        Ok(buf)
    }

    fn open_one(&mut self, data_and_tag: &[u8]) -> Result<Vec<u8>, String> {
        if data_and_tag.len() < 16 {
            return Err("Shadowsocks AEAD block truncated".to_string());
        }
        let split = data_and_tag.len() - 16;
        let mut buf = data_and_tag[..split].to_vec();
        let tag_slice = &data_and_tag[split..];
        let nonce_bytes = self.nonce;
        inc_le_nonce(&mut self.nonce);
        match self.cipher {
            ShadowsocksCipher::ChaCha20IetfPoly1305 => {
                let c = ChaCha20Poly1305::new((&self.subkey).into());
                c.decrypt_in_place_detached((&nonce_bytes).into(), b"", &mut buf, tag_slice.into())
                    .map_err(|_| "Shadowsocks ChaCha20 auth tag mismatch".to_string())?;
            }
            ShadowsocksCipher::Aes256Gcm => {
                let c = Aes256Gcm::new((&self.subkey).into());
                c.decrypt_in_place_detached((&nonce_bytes).into(), b"", &mut buf, tag_slice.into())
                    .map_err(|_| "Shadowsocks AES-256-GCM auth tag mismatch".to_string())?;
            }
        }
        Ok(buf)
    }

    pub(crate) fn read_chunk<R: Read>(&mut self, reader: &mut R) -> Result<Option<Vec<u8>>, String> {
        let mut enc_len = [0u8; 18];
        match reader.read_exact(&mut enc_len) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(e) => return Err(format!("SS read len error: {e}")),
        }
        let len_plain = self.open_one(&enc_len)?;
        let payload_len = usize::from(u16::from_be_bytes([len_plain[0], len_plain[1]]));
        if payload_len == 0 || payload_len > SS_MAX_CHUNK_LEN {
            return Err("Invalid decrypted SS payload length".to_string());
        }
        let mut enc_payload = vec![0u8; payload_len + 16];
        reader
            .read_exact(&mut enc_payload)
            .map_err(|e| format!("SS read payload error: {e}"))?;
        let plain = self.open_one(&enc_payload)?;
        Ok(Some(plain))
    }
}

fn encode_socks_target_addr(target: &TargetAddr) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    match target {
        TargetAddr::Ipv4(ip, port) => {
            out.push(0x01);
            out.extend_from_slice(&ip.octets());
            out.extend_from_slice(&port.to_be_bytes());
        }
        TargetAddr::Domain(host, port) => {
            if host.len() > 255 {
                return Err("Target domain exceeds 255 bytes".to_string());
            }
            out.push(0x03);
            out.push(host.len() as u8);
            out.extend_from_slice(host.as_bytes());
            out.extend_from_slice(&port.to_be_bytes());
        }
        TargetAddr::Ipv6(ip, port) => {
            out.push(0x04);
            out.extend_from_slice(&ip.octets());
            out.extend_from_slice(&port.to_be_bytes());
        }
    }
    Ok(out)
}

// Authenticated Local Loopback SOCKS5 Bridge Server

#[derive(Clone, Debug)]
enum TargetAddr {
    Ipv4(Ipv4Addr, u16),
    Domain(String, u16),
    Ipv6(Ipv6Addr, u16),
}

impl TargetAddr {
    #[allow(dead_code)]
    fn host_port(&self) -> (String, u16) {
        match self {
            Self::Ipv4(ip, p) => (ip.to_string(), *p),
            Self::Domain(h, p) => (h.clone(), *p),
            Self::Ipv6(ip, p) => (ip.to_string(), *p),
        }
    }

    fn authority_string(&self) -> String {
        match self {
            Self::Ipv4(ip, p) => format!("{ip}:{p}"),
            Self::Domain(h, p) => format!("{h}:{p}"),
            Self::Ipv6(ip, p) => format!("[{ip}]:{p}"),
        }
    }
}

/// Running local loopback SOCKS5 bridge bound strictly to `127.0.0.1:<port>`
/// with per-session CSPRNG RFC 1929 authentication.
/// RAII owner for any sidecar child process and its ephemeral secret config files.
struct SidecarCleanup {
    child: crate::tor_sidecar::SharedChild,
    cleanup_paths: Mutex<Vec<PathBuf>>,
}

impl SidecarCleanup {
    fn new(child: Option<crate::tor_sidecar::SharedChild>, paths: Vec<PathBuf>) -> Self {
        Self {
            child: child.unwrap_or_else(|| Arc::new(Mutex::new(None))),
            cleanup_paths: Mutex::new(paths),
        }
    }

    fn stop_child(&self) {
        crate::tor_sidecar::stop_child(&self.child);
    }

    fn has_exited(&self) -> bool {
        self.child
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_mut()
            .is_some_and(|child| !matches!(child.try_wait(), Ok(None)))
    }

    fn remove_files(&self) {
        let paths: Vec<PathBuf> = self
            .cleanup_paths
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .drain(..)
            .collect();
        for path in paths {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl Drop for SidecarCleanup {
    fn drop(&mut self) {
        self.stop_child();
        self.remove_files();
    }
}

pub(crate) struct LocalBridgeHandle {
    pub listen_addr: SocketAddr,
    pub session_user: String,
    pub session_pass: String,
    pub transport_label: String,
    pub display_endpoint: String,
    /// The upstream is Messenger's own Tor (one data directory, so only one
    /// can run at a time).
    pub managed_tor: bool,
    stop_flag: Arc<AtomicBool>,
    /// Client sockets of the running workers, closed on [`Self::stop`].
    worker_streams: Arc<Mutex<Vec<(u64, TcpStream)>>>,
    sidecar: SidecarCleanup,
    accept_thread: Mutex<Option<thread::JoinHandle<()>>>,
}

impl LocalBridgeHandle {
    pub(crate) fn stop(&self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect_timeout(&self.listen_addr, Duration::from_millis(150));
        // Wake every worker blocked in a read so none outlives the bridge.
        if let Ok(mut g) = self.worker_streams.lock() {
            for (_, s) in g.drain(..) {
                let _ = s.shutdown(Shutdown::Both);
            }
        }
        self.sidecar.stop_child();
        if let Some(handle) = self
            .accept_thread
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            let _ = handle.join();
        }
        self.sidecar.remove_files();
    }
}

impl Drop for LocalBridgeHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Collects the first few KB of an ssh child's stderr (never forwards it to logs).
fn collect_ssh_stderr(stderr: Option<std::process::ChildStderr>) -> Arc<Mutex<String>> {
    let buf = Arc::new(Mutex::new(String::new()));
    if let Some(mut pipe) = stderr {
        let sink = buf.clone();
        let _ = thread::Builder::new()
            .name("messenger-ssh-stderr".into())
            .spawn(move || {
                let mut chunk = [0u8; 512];
                loop {
                    match pipe.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            if let Ok(mut g) = sink.lock() {
                                if g.len() < 4096 {
                                    g.push_str(&String::from_utf8_lossy(&chunk[..n]));
                                }
                            }
                        }
                    }
                }
            });
    }
    buf
}

/// Turns ssh's stderr into a message the user can act on.
fn ssh_failure_message(stderr: &str, fallback: &str) -> String {
    let lower = stderr.to_ascii_lowercase();
    let reason = if lower.contains("host key verification failed")
        || lower.contains("no matching host key")
        || lower.contains("remote host identification has changed")
    {
        "the server's host key is unknown or has changed; connect once with ssh in a terminal to verify and accept it, then retry"
    } else if lower.contains("passphrase") || lower.contains("incorrect passphrase") {
        "the key needs a passphrase, which cannot be asked for here; use a key without one or load it into ssh-agent"
    } else if lower.contains("permission denied") || lower.contains("no more authentication methods") {
        "the server rejected the key (permission denied); check the user name and that the key is authorised"
    } else if lower.contains("connection refused") {
        "the server refused the connection"
    } else if lower.contains("could not resolve hostname") || lower.contains("name or service not known") {
        "the host name could not be resolved"
    } else if lower.contains("timed out") || lower.contains("no route to host") {
        "the server could not be reached"
    } else if lower.contains("identity file") && lower.contains("not accessible") {
        "the key file could not be read"
    } else {
        ""
    };
    if reason.is_empty() {
        let first = stderr
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("");
        if first.is_empty() {
            format!("SSH tunnel failed ({fallback})")
        } else {
            format!("SSH tunnel failed: {}", first.chars().take(160).collect::<String>())
        }
    } else {
        format!("SSH tunnel failed: {reason}")
    }
}

/// Starts a local authenticated loopback SOCKS5 bridge for the given `BridgeTransport`.
pub(crate) fn start_local_bridge(
    transport: BridgeTransport,
) -> Result<Arc<LocalBridgeHandle>, String> {
    start_local_bridge_asked_at(transport, None)
}

/// [`start_local_bridge`]; a managed Tor gives up once a choice newer than
/// `tor_epoch` ([`crate::tor_sidecar::epoch`]) is made.
fn start_local_bridge_asked_at(
    transport: BridgeTransport,
    tor_epoch: Option<u64>,
) -> Result<Arc<LocalBridgeHandle>, String> {
    let session_user = security::random_hex(8)?;
    let session_pass = security::random_hex(16)?;
    let transport_label = transport.kind_label().to_string();
    let display_endpoint = transport.display_endpoint();
    let managed_tor = matches!(transport, BridgeTransport::TorManaged { .. });

    enum ActiveUpstream {
        Direct(BridgeTransport),
        LoopbackSocks {
            port: u16,
            username: String,
            password: String,
            /// When set (managed `sing-box`), every upstream connection verifies that the
            /// established reverse TCP peer socket belongs to this live un-reaped child
            /// BEFORE sending RFC 1929 credentials or forwarding traffic.
            verify_peer_child: Option<crate::tor_sidecar::SharedChild>,
        },
    }

    // Spawn any managed sidecar child (SSH dynamic tunnel, Tor, or sing-box) and
    // record ephemeral config files for deterministic cleanup on stop or error.
    let (effective_upstream, child_opt, cleanup_paths): (
        ActiveUpstream,
        Option<crate::tor_sidecar::SharedChild>,
        Vec<PathBuf>,
    ) = match transport {
        BridgeTransport::SshDynamic {
            user,
            host,
            port,
            identity_file,
            proxy_jump,
        } => {
            let ssh_probe = TcpListener::bind("127.0.0.1:0")
                .map_err(|e| format!("Failed picking SSH loopback port: {e}"))?;
            let ssh_port = ssh_probe
                .local_addr()
                .map_err(|e| format!("SSH port error: {e}"))?
                .port();
            drop(ssh_probe);

            let mut cmd = Command::new("/usr/bin/ssh");
            cmd.args([
                "-D",
                &format!("127.0.0.1:{ssh_port}"),
                "-N",
                "-o",
                "BatchMode=yes",
                "-o",
                "ExitOnForwardFailure=yes",
                "-o",
                "StrictHostKeyChecking=yes",
                "-o",
                "LogLevel=ERROR",
                "-o",
                "ServerAliveInterval=15",
                "-o",
                "ServerAliveCountMax=3",
                // ~/.ssh/config must not add agent/X11 forwarding or local commands to
                // a tunnel that only needs -D.
                "-o",
                "ForwardAgent=no",
                "-o",
                "ForwardX11=no",
                "-o",
                "PermitLocalCommand=no",
                "-p",
                &port.to_string(),
            ]);
            if let Some(ref key) = identity_file {
                cmd.arg("-i").arg(key);
            }
            if let Some(ref jump) = proxy_jump {
                cmd.arg("-J").arg(jump);
            }
            // `--` ends option parsing so a destination can never be read as a flag.
            cmd.arg("--")
                .arg(format!("{user}@{host}"))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped());
            // Spawned from the application-lifetime supervisor so the tunnel dies with us.
            let mut child = crate::singbox_sidecar::spawn_with_pdeathsig(cmd)
                .map_err(|e| format!("Failed spawning /usr/bin/ssh tunnel: {e}"))?;
            let ssh_errors = collect_ssh_stderr(child.stderr.take());
            let shared: crate::tor_sidecar::SharedChild = Arc::new(Mutex::new(Some(child)));

            // Wait up to 8 s for the dynamic SOCKS5 port to begin listening. Another process
            // could have taken the port between picking it and ssh binding it, so every probe
            // must reach a socket that our own ssh child owns.
            let deadline = Instant::now() + Duration::from_secs(8);
            let ssh_addr: SocketAddr = format!("127.0.0.1:{ssh_port}")
                .parse()
                .map_err(|_| "Invalid SSH loopback address".to_string())?;
            let mut ready = false;
            while Instant::now() < deadline {
                {
                    let mut guard = shared.lock().unwrap_or_else(|p| p.into_inner());
                    if let Some(c) = guard.as_mut() {
                        if let Ok(Some(status)) = c.try_wait() {
                            drop(guard);
                            // Give the stderr reader a moment to hit end-of-file.
                            thread::sleep(Duration::from_millis(100));
                            let text = ssh_errors.lock().map(|g| g.clone()).unwrap_or_default();
                            return Err(ssh_failure_message(&text, &status.to_string()));
                        }
                    }
                }
                if let Ok(probe) = TcpStream::connect_timeout(&ssh_addr, Duration::from_millis(120)) {
                    if crate::singbox_sidecar::verify_connected_peer_owned_by_child(&probe, &shared) {
                        ready = true;
                        break;
                    }
                }
                thread::sleep(Duration::from_millis(80));
            }
            if !ready {
                crate::tor_sidecar::stop_child(&shared);
                let text = ssh_errors.lock().map(|g| g.clone()).unwrap_or_default();
                return Err(ssh_failure_message(
                    &text,
                    "timed out waiting for the SOCKS5 listener",
                ));
            }
            (
                ActiveUpstream::LoopbackSocks {
                    port: ssh_port,
                    username: String::new(),
                    password: String::new(),
                    verify_peer_child: Some(shared.clone()),
                },
                Some(shared),
                Vec::new(),
            )
        }
        BridgeTransport::TorManaged { bridges } => {
            let tor = crate::tor_sidecar::start(
                &bridges,
                &|pct, summary| crate::connection::report_tor_progress(pct, summary),
                tor_epoch,
            )?;
            // Tor does not check SOCKS credentials; random ones only give this bridge its
            // own circuit isolation (`IsolateSOCKSAuth`). Access control is the peer check:
            // credentials and traffic go only to a socket our own Tor process owns.
            let verify_child = tor.child.clone();
            (
                ActiveUpstream::LoopbackSocks {
                    port: tor.socks_port,
                    username: security::random_hex(8)?,
                    password: security::random_hex(16)?,
                    verify_peer_child: Some(verify_child),
                },
                Some(tor.child),
                Vec::new(),
            )
        }
        BridgeTransport::SingBox(outbound) => {
            let sb = crate::singbox_sidecar::start(&outbound)?;
            let (child, cfg_path, socks_port, socks_user, socks_pass) = sb.into_parts();
            let verify_child = child.clone();
            (
                ActiveUpstream::LoopbackSocks {
                    port: socks_port,
                    username: socks_user,
                    password: socks_pass,
                    verify_peer_child: Some(verify_child),
                },
                Some(child),
                cfg_path.into_iter().collect(),
            )
        }
        other => (ActiveUpstream::Direct(other), None, Vec::new()),
    };

    // Guard child + ephemeral config files via RAII immediately so every subsequent error
    // or panic unwind cleans up deterministically.
    let sidecar = SidecarCleanup::new(child_opt, cleanup_paths);

    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("Failed binding loopback bridge on 127.0.0.1: {e}"))?;
    let listen_addr = listener
        .local_addr()
        .map_err(|e| format!("Failed reading loopback bridge address: {e}"))?;
    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_clone = stop_flag.clone();
    let user_clone = session_user.clone();
    let pass_clone = session_pass.clone();
    let upstream_arc = Arc::new(effective_upstream);

    let active_workers = Arc::new(AtomicUsize::new(0));
    let worker_streams: Arc<Mutex<Vec<(u64, TcpStream)>>> = Arc::new(Mutex::new(Vec::new()));
    let worker_streams_accept = worker_streams.clone();
    let accept_thread = thread::Builder::new()
        .name("messenger-bridge-accept".into())
        .spawn(move || {
            struct WorkerPermit(Arc<AtomicUsize>);
            impl Drop for WorkerPermit {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, Ordering::AcqRel);
                }
            }

            struct WorkerRegistration {
                id: u64,
                registry: Arc<Mutex<Vec<(u64, TcpStream)>>>,
            }
            impl Drop for WorkerRegistration {
                fn drop(&mut self) {
                    if let Ok(mut g) = self.registry.lock() {
                        g.retain(|(id, _)| *id != self.id);
                    }
                }
            }

            while !stop_clone.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _peer)) => {
                        if stop_clone.load(Ordering::SeqCst) {
                            break;
                        }
                        // Bound concurrent client workers before authentication so local
                        // connection floods cannot exhaust threads or panic the accept loop.
                        let prev = active_workers.fetch_add(1, Ordering::AcqRel);
                        if prev >= MAX_CONCURRENT_BRIDGE_CLIENTS {
                            active_workers.fetch_sub(1, Ordering::AcqRel);
                            drop(stream);
                            continue;
                        }
                        let permit = WorkerPermit(active_workers.clone());
                        let u = user_clone.clone();
                        let p = pass_clone.clone();
                        let up = upstream_arc.clone();
                        let stop = stop_clone.clone();
                        // Keep a handle so stop() can close this worker's client socket.
                        let worker_id = WORKER_SEQ.fetch_add(1, Ordering::Relaxed);
                        if let Ok(clone) = stream.try_clone() {
                            if let Ok(mut g) = worker_streams_accept.lock() {
                                g.push((worker_id, clone));
                            }
                        }
                        // Built before the spawn and moved into the closure: if the thread
                        // cannot start, dropping the rejected closure unregisters the socket.
                        let registered = WorkerRegistration {
                            id: worker_id,
                            registry: worker_streams_accept.clone(),
                        };
                        let spawned = thread::Builder::new()
                            .name("messenger-bridge-client".into())
                            .spawn(move || {
                                let _permit = permit;
                                let _registered = registered;
                                match up.as_ref() {
                                    ActiveUpstream::Direct(t) => {
                                        let _ = handle_local_socks_client(
                                            stream, &u, &p, t, None, None, &stop,
                                        );
                                    }
                                    ActiveUpstream::LoopbackSocks {
                                        port,
                                        username,
                                        password,
                                        verify_peer_child,
                                    } => {
                                        let _ = handle_local_socks_client(
                                            stream,
                                            &u,
                                            &p,
                                            &BridgeTransport::TorSocks {
                                                host: "127.0.0.1".to_string(),
                                                port: *port,
                                            },
                                            Some((username.as_str(), password.as_str())),
                                            verify_peer_child.as_ref(),
                                            &stop,
                                        );
                                    }
                                }
                            });
                        if spawned.is_err() {
                            // `permit` was moved into closure and dropped on Err, releasing slot.
                            log::warn!("Loopback bridge dropped connection: worker thread spawn failed");
                        }
                    }
                    Err(_) => break,
                }
            }
        })
    .map_err(|e| format!("Failed starting loopback bridge thread: {e}"))?;

    Ok(Arc::new(LocalBridgeHandle {
        listen_addr,
        session_user,
        session_pass,
        transport_label,
        display_endpoint,
        managed_tor,
        stop_flag,
        worker_streams,
        sidecar,
        accept_thread: Mutex::new(Some(accept_thread)),
    }))
}

/// Reads exactly `buf.len()` bytes before `deadline`, however slowly they arrive.
fn read_exact_by(stream: &mut TcpStream, buf: &mut [u8], deadline: Instant) -> io::Result<()> {
    let mut filled = 0;
    while filled < buf.len() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "handshake deadline passed"));
        }
        stream.set_read_timeout(Some(remaining))?;
        match stream.read(&mut buf[filled..]) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "handshake deadline passed"));
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn handle_local_socks_client(
    mut client: TcpStream,
    expected_user: &str,
    expected_pass: &str,
    transport: &BridgeTransport,
    upstream_socks_auth: Option<(&str, &str)>,
    verify_peer_child: Option<&crate::tor_sidecar::SharedChild>,
    stop: &Arc<AtomicBool>,
) -> Result<(), String> {
    let _ = client.set_read_timeout(Some(IO_TIMEOUT));
    let _ = client.set_write_timeout(Some(IO_TIMEOUT));
    // One deadline for the whole greeting, auth and request, so a client that drips a
    // byte per read timeout cannot hold one of the worker slots indefinitely.
    let deadline = Instant::now() + HANDSHAKE_DEADLINE;

    // 1. Greeting: VER(0x05) NMETHODS METHODS...
    let mut hdr = [0u8; 2];
    read_exact_by(&mut client, &mut hdr, deadline)
        .map_err(|e| format!("SOCKS greeting read error: {e}"))?;
    if hdr[0] != 0x05 {
        return Err("Unsupported SOCKS version".to_string());
    }
    let mut methods = vec![0u8; usize::from(hdr[1])];
    read_exact_by(&mut client, &mut methods, deadline)
        .map_err(|e| format!("SOCKS methods read error: {e}"))?;
    // Strictly require RFC 1929 Username/Password auth (0x02)
    if !methods.contains(&0x02) {
        let _ = client.write_all(&[0x05, 0xFF]);
        return Err("Client did not offer RFC 1929 authentication".to_string());
    }
    client
        .write_all(&[0x05, 0x02])
        .map_err(|e| format!("SOCKS method select write error: {e}"))?;

    // 2. RFC 1929 auth subnegotiation
    let mut auth_hdr = [0u8; 2];
    read_exact_by(&mut client, &mut auth_hdr, deadline)
        .map_err(|e| format!("RFC1929 read error: {e}"))?;
    if auth_hdr[0] != 0x01 {
        let _ = client.write_all(&[0x01, 0x01]);
        return Err("Invalid RFC1929 version".to_string());
    }
    let mut u_buf = vec![0u8; usize::from(auth_hdr[1])];
    read_exact_by(&mut client, &mut u_buf, deadline)
        .map_err(|e| format!("RFC1929 user read error: {e}"))?;
    let mut plen = [0u8; 1];
    read_exact_by(&mut client, &mut plen, deadline)
        .map_err(|e| format!("RFC1929 plen read error: {e}"))?;
    let mut p_buf = vec![0u8; usize::from(plen[0])];
    read_exact_by(&mut client, &mut p_buf, deadline)
        .map_err(|e| format!("RFC1929 pass read error: {e}"))?;

    let ok_u = security::const_time_eq(&u_buf, expected_user.as_bytes());
    let ok_p = security::const_time_eq(&p_buf, expected_pass.as_bytes());
    if !(ok_u && ok_p) {
        let _ = client.write_all(&[0x01, 0x01]);
        return Err("Loopback bridge rejected invalid per-session credentials".to_string());
    }
    client
        .write_all(&[0x01, 0x00])
        .map_err(|e| format!("RFC1929 reply error: {e}"))?;

    // 3. CONNECT request
    let mut req = [0u8; 4];
    read_exact_by(&mut client, &mut req, deadline)
        .map_err(|e| format!("SOCKS request read error: {e}"))?;
    if req[0] != 0x05 || req[1] != 0x01 {
        let _ = client.write_all(&[0x05, 0x07, 0x00, 0x01, 0, 0, 0, 0, 0, 0]);
        return Err("Only SOCKS5 CONNECT is supported".to_string());
    }
    let target = match req[3] {
        0x01 => {
            let mut b = [0u8; 6];
            read_exact_by(&mut client, &mut b, deadline).map_err(|e| e.to_string())?;
            TargetAddr::Ipv4(
                Ipv4Addr::new(b[0], b[1], b[2], b[3]),
                u16::from_be_bytes([b[4], b[5]]),
            )
        }
        0x03 => {
            let mut l = [0u8; 1];
            read_exact_by(&mut client, &mut l, deadline).map_err(|e| e.to_string())?;
            let mut d = vec![0u8; usize::from(l[0])];
            read_exact_by(&mut client, &mut d, deadline).map_err(|e| e.to_string())?;
            let mut p = [0u8; 2];
            read_exact_by(&mut client, &mut p, deadline).map_err(|e| e.to_string())?;
            let host = String::from_utf8(d).map_err(|_| "Invalid UTF-8 domain".to_string())?;
            TargetAddr::Domain(host, u16::from_be_bytes(p))
        }
        0x04 => {
            let mut b = [0u8; 18];
            read_exact_by(&mut client, &mut b, deadline).map_err(|e| e.to_string())?;
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&b[..16]);
            TargetAddr::Ipv6(Ipv6Addr::from(octets), u16::from_be_bytes([b[16], b[17]]))
        }
        _ => {
            let _ = client.write_all(&[0x05, 0x08, 0x00, 0x01, 0, 0, 0, 0, 0, 0]);
            return Err("Unsupported SOCKS5 ATYP".to_string());
        }
    };

    // Handshake done: back to the per-read timeout for the relay.
    let _ = client.set_read_timeout(Some(IO_TIMEOUT));

    // 4. Dial upstream over the configured encrypted transport
    match transport {
        BridgeTransport::Socks5Tls(params) => {
            let mut tls = match open_tls_stream(params) {
                Ok(s) => s,
                Err(err) => {
                    let _ = client.write_all(&[0x05, 0x01, 0x00, 0x01, 0, 0, 0, 0, 0, 0]);
                    return Err(err);
                }
            };
            if let Err(err) =
                socks5_client_handshake(&mut tls, &params.username, &params.password, &target)
            {
                let _ = client.write_all(&[0x05, 0x05, 0x00, 0x01, 0, 0, 0, 0, 0, 0]);
                return Err(err);
            }
            client
                .write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .map_err(|e| e.to_string())?;
            relay_tcp_and_tls(client, tls, stop)
        }
        BridgeTransport::HttpsConnectTls(params) => {
            let mut tls = match open_tls_stream(params) {
                Ok(s) => s,
                Err(err) => {
                    let _ = client.write_all(&[0x05, 0x01, 0x00, 0x01, 0, 0, 0, 0, 0, 0]);
                    return Err(err);
                }
            };
            if let Err(err) =
                http_connect_client_handshake(&mut tls, &params.username, &params.password, &target)
            {
                let _ = client.write_all(&[0x05, 0x05, 0x00, 0x01, 0, 0, 0, 0, 0, 0]);
                return Err(err);
            }
            client
                .write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .map_err(|e| e.to_string())?;
            relay_tcp_and_tls(client, tls, stop)
        }
        BridgeTransport::ShadowsocksAead {
            host,
            port,
            cipher,
            password,
        } => {
            let mut upstream = match connect_host_port(host, *port, IO_TIMEOUT) {
                Ok(s) => s,
                Err(err) => {
                    let _ = client.write_all(&[0x05, 0x04, 0x00, 0x01, 0, 0, 0, 0, 0, 0]);
                    return Err(err);
                }
            };
            let _ = upstream.set_read_timeout(Some(IO_TIMEOUT));
            let _ = upstream.set_write_timeout(Some(IO_TIMEOUT));
            let master_key = evp_bytes_to_key_32(password.as_bytes());
            let mut tx_salt = [0u8; 32];
            security::fill_random_bytes(&mut tx_salt)?;
            upstream
                .write_all(&tx_salt)
                .map_err(|e| format!("SS salt write failed: {e}"))?;
            let mut enc = SsAeadCipherState::new(*cipher, &master_key, &tx_salt);
            let addr_hdr = encode_socks_target_addr(&target)?;
            let first_chunk = enc.seal_chunk(&addr_hdr)?;
            upstream
                .write_all(&first_chunk)
                .map_err(|e| format!("SS target addr write failed: {e}"))?;
            client
                .write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .map_err(|e| e.to_string())?;
            relay_tcp_and_shadowsocks(client, upstream, *cipher, master_key, enc, stop)
        }
        BridgeTransport::TorSocks { host, port } => {
            let mut upstream = match connect_host_port(host, *port, IO_TIMEOUT) {
                Ok(s) => s,
                Err(err) => {
                    let _ = client.write_all(&[0x05, 0x04, 0x00, 0x01, 0, 0, 0, 0, 0, 0]);
                    return Err(err);
                }
            };
            if let Some(child) = verify_peer_child {
                if !crate::singbox_sidecar::verify_connected_peer_owned_by_child(&upstream, child) {
                    let _ = client.write_all(&[0x05, 0x05, 0x00, 0x01, 0, 0, 0, 0, 0, 0]);
                    return Err(
                        "Upstream peer ownership check failed; refusing to send credentials"
                            .to_string(),
                    );
                }
            }
            let (up_u, up_p) = upstream_socks_auth.unwrap_or(("", ""));
            if let Err(err) = socks5_client_handshake(&mut upstream, up_u, up_p, &target) {
                let _ = client.write_all(&[0x05, 0x05, 0x00, 0x01, 0, 0, 0, 0, 0, 0]);
                return Err(err);
            }
            client
                .write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .map_err(|e| e.to_string())?;
            relay_two_tcp(client, upstream, stop)
        }
        BridgeTransport::SshDynamic { .. }
        | BridgeTransport::TorManaged { .. }
        | BridgeTransport::SingBox(_) => {
            let _ = client.write_all(&[0x05, 0x01, 0x00, 0x01, 0, 0, 0, 0, 0, 0]);
            Err("Transport not bridged directly".to_string())
        }
    }
}

fn socks5_client_handshake<S: Read + Write>(
    stream: &mut S,
    username: &str,
    password: &str,
    target: &TargetAddr,
) -> Result<(), String> {
    let use_auth = !username.is_empty() || !password.is_empty();
    if use_auth {
        stream
            .write_all(&[0x05, 0x01, 0x02])
            .map_err(|e| format!("Upstream SOCKS5 greeting failed: {e}"))?;
    } else {
        stream
            .write_all(&[0x05, 0x01, 0x00])
            .map_err(|e| format!("Upstream SOCKS5 greeting failed: {e}"))?;
    }
    let mut choice = [0u8; 2];
    stream
        .read_exact(&mut choice)
        .map_err(|e| format!("Upstream SOCKS5 choice read failed: {e}"))?;
    if choice[0] != 0x05 || (use_auth && choice[1] != 0x02) || (!use_auth && choice[1] != 0x00) {
        return Err("Upstream SOCKS5 rejected auth method".to_string());
    }
    if use_auth {
        let u = username.as_bytes();
        let p = password.as_bytes();
        if u.len() > 255 || p.len() > 255 {
            return Err("SOCKS5 credentials exceed 255 bytes".to_string());
        }
        let mut msg = Vec::with_capacity(3 + u.len() + p.len());
        msg.push(0x01);
        msg.push(u.len() as u8);
        msg.extend_from_slice(u);
        msg.push(p.len() as u8);
        msg.extend_from_slice(p);
        stream
            .write_all(&msg)
            .map_err(|e| format!("Upstream SOCKS5 auth write failed: {e}"))?;
        let mut auth_resp = [0u8; 2];
        stream
            .read_exact(&mut auth_resp)
            .map_err(|e| format!("Upstream SOCKS5 auth reply failed: {e}"))?;
        if auth_resp[1] != 0x00 {
            return Err("Upstream SOCKS5 authentication failed".to_string());
        }
    }

    let mut req = vec![0x05, 0x01, 0x00];
    req.extend_from_slice(&encode_socks_target_addr(target)?);
    stream
        .write_all(&req)
        .map_err(|e| format!("Upstream SOCKS5 CONNECT write failed: {e}"))?;
    let mut resp = [0u8; 4];
    stream
        .read_exact(&mut resp)
        .map_err(|e| format!("Upstream SOCKS5 CONNECT reply failed: {e}"))?;
    if resp[0] != 0x05 || resp[1] != 0x00 {
        return Err(format!("Upstream SOCKS5 CONNECT failed (code {})", resp[1]));
    }
    match resp[3] {
        0x01 => {
            let mut skip = [0u8; 6];
            stream.read_exact(&mut skip).map_err(|e| e.to_string())?;
        }
        0x03 => {
            let mut l = [0u8; 1];
            stream.read_exact(&mut l).map_err(|e| e.to_string())?;
            let mut skip = vec![0u8; usize::from(l[0]) + 2];
            stream.read_exact(&mut skip).map_err(|e| e.to_string())?;
        }
        0x04 => {
            let mut skip = [0u8; 18];
            stream.read_exact(&mut skip).map_err(|e| e.to_string())?;
        }
        _ => return Err("Invalid upstream SOCKS5 ATYP".to_string()),
    }
    Ok(())
}

fn http_connect_client_handshake<S: Read + Write>(
    stream: &mut S,
    username: &str,
    password: &str,
    target: &TargetAddr,
) -> Result<(), String> {
    let authority = target.authority_string();
    if authority.contains('\r') || authority.contains('\n') {
        return Err("Target authority contains illegal CRLF".to_string());
    }
    let mut req = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
    if !username.is_empty() || !password.is_empty() {
        let token = B64_STD.encode(format!("{username}:{password}"));
        req.push_str(&format!("Proxy-Authorization: Basic {token}\r\n"));
    }
    req.push_str("\r\n");
    stream
        .write_all(req.as_bytes())
        .map_err(|e| format!("HTTPS CONNECT write failed: {e}"))?;
    stream.flush().map_err(|e| e.to_string())?;

    let mut header = Vec::with_capacity(256);
    let mut byte = [0u8; 1];
    let mut complete = false;
    while header.len() < 8192 {
        stream
            .read_exact(&mut byte)
            .map_err(|e| format!("HTTPS CONNECT response read failed: {e}"))?;
        header.push(byte[0]);
        if header.ends_with(b"\r\n\r\n") {
            complete = true;
            break;
        }
    }
    if !complete {
        return Err("Upstream HTTPS CONNECT response headers are too large".to_string());
    }
    let text = String::from_utf8_lossy(&header);
    let status_line = text.lines().next().unwrap_or("");
    if !connect_status_is_ok(status_line) {
        return Err(format!("Upstream HTTPS CONNECT rejected: {status_line}"));
    }
    Ok(())
}

/// `HTTP/1.x 200 [reason]` exactly: the version is checked and the status code is the
/// whole second token (a `200` elsewhere in the line, or `2000`, does not count).
fn connect_status_is_ok(status_line: &str) -> bool {
    let mut parts = status_line.split_whitespace();
    let version = parts.next().unwrap_or("");
    let code = parts.next().unwrap_or("");
    (version == "HTTP/1.1" || version == "HTTP/1.0") && code == "200"
}

/// How often a blocked relay wakes up to look at the idle clock. Stopping does not wait for
/// it: `ProxyBridge::stop` shuts every client socket, which wakes `poll` at once.
const RELAY_TICK_MS: i32 = 10_000;
/// A relayed connection with no bytes in either direction for this long is dropped.
const RELAY_IDLE_LIMIT: Duration = Duration::from_secs(600);
/// Once one side has closed, the other side gets this long to finish.
const RELAY_HALF_CLOSE_LIMIT: Duration = Duration::from_secs(30);

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

extern "C" {
    fn poll(fds: *mut PollFd, nfds: std::os::raw::c_ulong, timeout: i32) -> i32;
}

/// Waits up to `timeout_ms` for any of `socks` to become readable (or hung up or in
/// error, which a following read reports). One entry per socket, in order.
fn poll_readable(socks: &[&TcpStream], timeout_ms: i32) -> Vec<bool> {
    use std::os::unix::io::AsRawFd;
    const POLLIN: i16 = 0x001;
    let mut fds: Vec<PollFd> = socks
        .iter()
        .map(|s| PollFd {
            fd: s.as_raw_fd(),
            events: POLLIN,
            revents: 0,
        })
        .collect();
    // SAFETY: `fds` is a valid, exclusively borrowed array of `fds.len()` pollfd structs.
    let rc = unsafe { poll(fds.as_mut_ptr(), fds.len() as std::os::raw::c_ulong, timeout_ms) };
    if rc <= 0 {
        return vec![false; socks.len()];
    }
    fds.iter().map(|f| f.revents != 0).collect()
}

/// Activity clock shared by the two directions of one relayed connection, so the idle
/// timeout counts silence in both directions together.
struct RelayClock {
    start: Instant,
    last_ms: AtomicU64,
    closed_at_ms: AtomicU64,
}

impl RelayClock {
    fn new() -> Self {
        Self {
            start: Instant::now(),
            last_ms: AtomicU64::new(0),
            closed_at_ms: AtomicU64::new(0),
        }
    }

    fn now_ms(&self) -> u64 {
        self.start.elapsed().as_millis() as u64 + 1
    }

    fn touch(&self) {
        self.last_ms.store(self.now_ms(), Ordering::Relaxed);
    }

    fn note_close(&self) {
        let _ = self
            .closed_at_ms
            .compare_exchange(0, self.now_ms(), Ordering::Relaxed, Ordering::Relaxed);
    }

    fn expired(&self) -> bool {
        let now = self.now_ms();
        let closed = self.closed_at_ms.load(Ordering::Relaxed);
        if closed != 0 && now.saturating_sub(closed) > RELAY_HALF_CLOSE_LIMIT.as_millis() as u64 {
            return true;
        }
        now.saturating_sub(self.last_ms.load(Ordering::Relaxed)) > RELAY_IDLE_LIMIT.as_millis() as u64
    }
}

/// Blocks (in `RELAY_TICK_MS` ticks) until `sock` has data to read. `false` when the bridge
/// stopped or the connection has been idle for too long.
fn wait_for_data(sock: &TcpStream, clock: &RelayClock, stop: &AtomicBool) -> bool {
    loop {
        if stop.load(Ordering::SeqCst) || clock.expired() {
            return false;
        }
        if poll_readable(&[sock], RELAY_TICK_MS)[0] {
            return true;
        }
    }
}

/// Copies `src` to `dst` until EOF, error, stop or idle expiry. A clean EOF half-closes
/// `dst`; anything else closes both so the opposite direction ends too.
fn pump_tcp(mut src: TcpStream, mut dst: TcpStream, clock: &RelayClock, stop: &AtomicBool) {
    let _ = src.set_read_timeout(None);
    let mut buf = vec![0u8; 16 * 1024];
    let clean = loop {
        if !wait_for_data(&src, clock, stop) {
            break false;
        }
        match src.read(&mut buf) {
            Ok(0) => break true,
            Ok(n) => {
                clock.touch();
                if dst.write_all(&buf[..n]).is_err() {
                    break false;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => break false,
        }
    };
    if clean {
        clock.note_close();
        let _ = dst.shutdown(Shutdown::Write);
    } else {
        let _ = src.shutdown(Shutdown::Both);
        let _ = dst.shutdown(Shutdown::Both);
    }
}

fn relay_two_tcp(a: TcpStream, b: TcpStream, stop: &Arc<AtomicBool>) -> Result<(), String> {
    let clock = Arc::new(RelayClock::new());
    clock.touch();
    let a2 = a.try_clone().map_err(|e| e.to_string())?;
    let b2 = b.try_clone().map_err(|e| e.to_string())?;
    let (clock2, stop2) = (clock.clone(), stop.clone());
    let t = thread::Builder::new()
        .name("messenger-bridge-relay".into())
        .spawn(move || pump_tcp(a2, b2, &clock2, &stop2))
        .map_err(|e| format!("Failed starting bridge relay thread: {e}"))?;
    pump_tcp(b, a, &clock, stop);
    let _ = t.join();
    Ok(())
}

/// Multiplexes a blocking `TcpStream` and a `rustls::StreamOwned` on one thread (the TLS
/// stream cannot be cloned) by sleeping in `poll(2)` on both sockets instead of spinning.
fn relay_tcp_and_tls(
    mut client: TcpStream,
    mut tls: StreamOwned<ClientConnection, TcpStream>,
    stop: &Arc<AtomicBool>,
) -> Result<(), String> {
    let _ = client.set_nonblocking(true);
    let _ = tls.sock.set_nonblocking(true);
    let clock = RelayClock::new();
    clock.touch();
    let mut c_buf = [0u8; 16 * 1024];
    let mut t_buf = [0u8; 16 * 1024];
    let mut client_eof = false;
    let mut tls_eof = false;

    while !(client_eof && tls_eof) {
        if stop.load(Ordering::SeqCst) || clock.expired() {
            break;
        }
        let mut progressed = false;

        if !client_eof {
            match client.read(&mut c_buf) {
                Ok(0) => {
                    client_eof = true;
                    clock.note_close();
                    tls.conn.send_close_notify();
                    let _ = tls.sock.set_nonblocking(false);
                    let _ = tls.flush();
                    let _ = tls.sock.set_nonblocking(true);
                    progressed = true;
                }
                Ok(n) => {
                    let _ = tls.sock.set_nonblocking(false);
                    let w = tls.write_all(&c_buf[..n]).and_then(|_| tls.flush());
                    let _ = tls.sock.set_nonblocking(true);
                    if w.is_err() {
                        break;
                    }
                    progressed = true;
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => break,
            }
        }

        if !tls_eof {
            match tls.read(&mut t_buf) {
                Ok(0) => {
                    tls_eof = true;
                    clock.note_close();
                    let _ = client.shutdown(Shutdown::Write);
                    progressed = true;
                }
                Ok(n) => {
                    let _ = client.set_nonblocking(false);
                    let w = client.write_all(&t_buf[..n]);
                    let _ = client.set_nonblocking(true);
                    if w.is_err() {
                        break;
                    }
                    progressed = true;
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => break,
            }
        }

        if progressed {
            clock.touch();
        } else {
            let mut socks: Vec<&TcpStream> = Vec::with_capacity(2);
            if !client_eof {
                socks.push(&client);
            }
            if !tls_eof {
                socks.push(&tls.sock);
            }
            let _ = poll_readable(&socks, RELAY_TICK_MS);
        }
    }
    let _ = client.shutdown(Shutdown::Both);
    let _ = tls.sock.shutdown(Shutdown::Both);
    Ok(())
}

fn relay_tcp_and_shadowsocks(
    mut client: TcpStream,
    mut upstream: TcpStream,
    cipher: ShadowsocksCipher,
    master_key: [u8; 32],
    mut enc: SsAeadCipherState,
    stop: &Arc<AtomicBool>,
) -> Result<(), String> {
    let _ = client.set_read_timeout(None);
    // Reads inside one SS chunk keep a bound; waiting between chunks is done by poll.
    let _ = upstream.set_read_timeout(Some(IO_TIMEOUT));
    let clock = Arc::new(RelayClock::new());
    clock.touch();
    let client_rd = client.try_clone().map_err(|e| e.to_string())?;
    let mut upstream_wr = upstream.try_clone().map_err(|e| e.to_string())?;

    let (tx_clock, tx_stop) = (clock.clone(), stop.clone());
    let tx_thread = thread::spawn(move || {
        let mut client_rd = client_rd;
        let mut buf = vec![0u8; SS_MAX_CHUNK_LEN];
        let clean = loop {
            if !wait_for_data(&client_rd, &tx_clock, &tx_stop) {
                break false;
            }
            match client_rd.read(&mut buf) {
                Ok(0) => break true,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break false,
                Ok(n) => {
                    tx_clock.touch();
                    let Ok(chunk) = enc.seal_chunk(&buf[..n]) else {
                        break false;
                    };
                    if upstream_wr.write_all(&chunk).is_err() {
                        break false;
                    }
                }
            }
        };
        if clean {
            tx_clock.note_close();
            let _ = upstream_wr.shutdown(Shutdown::Write);
        } else {
            let _ = upstream_wr.shutdown(Shutdown::Both);
            let _ = client_rd.shutdown(Shutdown::Both);
        }
    });

    // Server sends its 32-byte salt first
    let mut rx_salt = [0u8; 32];
    if wait_for_data(&upstream, &clock, stop) && upstream.read_exact(&mut rx_salt).is_ok() {
        let mut dec = SsAeadCipherState::new(cipher, &master_key, &rx_salt);
        while wait_for_data(&upstream, &clock, stop) {
            match dec.read_chunk(&mut upstream) {
                Ok(Some(plain)) => {
                    clock.touch();
                    if client.write_all(&plain).is_err() {
                        break;
                    }
                }
                _ => break,
            }
        }
    }
    clock.note_close();
    let _ = client.shutdown(Shutdown::Write);
    let _ = tx_thread.join();
    Ok(())
}

// Unified Zero-Leak Active Egress Proxy State & Kill-Switch Enforcement

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ActiveEgressProxy {
    pub kind_label: String,
    pub display_endpoint: String,
    /// Full proxy URI for internal client wiring (e.g. `socks5h://u:p@127.0.0.1:port`); NEVER log!
    pub internal_proxy_uri: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum EgressDecision {
    AllowDirect,
    UseProxy(String),
    /// Never connect directly is on, or the route is not known yet.
    BlockedByKillSwitch(String),
    /// The route is an MTProto/web proxy that cannot carry web content.
    TelegramOnlyProxy(String),
}

struct GlobalProxyState {
    /// Whether [`sync_active_tdlib_proxy`] has told the route of the account on screen. Until
    /// then no web request goes out: the route may be Tor.
    route_known: bool,
    /// Kind of the enabled TDLib proxy when it can only carry Telegram traffic
    /// (MTProto or a web proxy), so non-Telegram egress has no proxy to use.
    telegram_only_proxy: Option<String>,
    active_proxy: Option<ActiveEgressProxy>,
    active_bridge: Option<Arc<LocalBridgeHandle>>,
    kill_switch_override: Option<bool>,
}

fn global_state() -> &'static RwLock<GlobalProxyState> {
    static STATE: OnceLock<RwLock<GlobalProxyState>> = OnceLock::new();
    STATE.get_or_init(|| {
        RwLock::new(GlobalProxyState {
            route_known: false,
            active_proxy: None,
            active_bridge: None,
            telegram_only_proxy: None,
            kill_switch_override: None,
        })
    })
}

pub(crate) fn is_kill_switch_enabled() -> bool {
    if let Ok(guard) = global_state().read() {
        if let Some(ov) = guard.kill_switch_override {
            return ov;
        }
    }
    utils::setting_bool("proxy-kill-switch", false)
}

/// Test/sandbox helper to override Kill-Switch state without touching user GSettings.
#[cfg(any(test, feature = "qa"))]
pub(crate) fn set_kill_switch_override(val: Option<bool>) {
    if let Ok(mut guard) = global_state().write() {
        guard.kill_switch_override = val;
    }
}

/// Makes TDLib's enabled proxy the route of everything that is not Telegram (Mini Apps, maps,
/// GIF sources). The only writer of that route; a bridge arrives here as the loopback SOCKS5
/// entry TDLib uses for it.
pub(crate) fn sync_active_tdlib_proxy(proxy: Option<&tdlib::types::AddedProxy>) {
    let next = proxy.and_then(|added| {
        if !added.is_enabled {
            return None;
        }
        let p = &added.proxy;
        match &p.r#type {
            tdlib::enums::ProxyType::Socks5(s) => {
                let auth = if !s.username.is_empty() || !s.password.is_empty() {
                    format!(
                        "{}:{}@",
                        percent_encode_userinfo(&s.username),
                        percent_encode_userinfo(&s.password)
                    )
                } else {
                    String::new()
                };
                let host = if p.server.contains(':') {
                    format!("[{}]", p.server)
                } else {
                    p.server.clone()
                };
                Some(ActiveEgressProxy {
                    kind_label: "SOCKS5".to_string(),
                    display_endpoint: format!("{}:{}", p.server, p.port),
                    internal_proxy_uri: format!("socks5h://{auth}{host}:{}", p.port),
                })
            }
            tdlib::enums::ProxyType::Http(h) => {
                let auth = if !h.username.is_empty() || !h.password.is_empty() {
                    format!(
                        "{}:{}@",
                        percent_encode_userinfo(&h.username),
                        percent_encode_userinfo(&h.password)
                    )
                } else {
                    String::new()
                };
                let host = if p.server.contains(':') {
                    format!("[{}]", p.server)
                } else {
                    p.server.clone()
                };
                Some(ActiveEgressProxy {
                    kind_label: "HTTP".to_string(),
                    display_endpoint: format!("{}:{}", p.server, p.port),
                    internal_proxy_uri: format!("http://{auth}{host}:{}", p.port),
                })
            }
            tdlib::enums::ProxyType::Mtproto(_) | tdlib::enums::ProxyType::Web(_) => {
                // MTProto (a web proxy is MTProto through a relay page) is Telegram-only;
                // non-TDLib HTTP traffic cannot tunnel over it.
                None
            }
        }
    });

    let telegram_only = proxy.and_then(|added| {
        if !added.is_enabled {
            return None;
        }
        match &added.proxy.r#type {
            tdlib::enums::ProxyType::Mtproto(_) => Some("MTProto".to_string()),
            tdlib::enums::ProxyType::Web(_) => Some("Web".to_string()),
            _ => None,
        }
    });

    if let Ok(mut guard) = global_state().write() {
        guard.route_known = true;
        guard.active_proxy = next;
        guard.telegram_only_proxy = telegram_only;
    }
}

/// Another account comes on screen: its route is not known before the next
/// [`sync_active_tdlib_proxy`].
pub(crate) fn forget_web_route() {
    if let Ok(mut guard) = global_state().write() {
        guard.route_known = false;
        guard.active_proxy = None;
        guard.telegram_only_proxy = None;
    }
}

pub(crate) fn web_route_known() -> bool {
    global_state().read().is_ok_and(|g| g.route_known)
}

/// Starts and publishes a bridge and routes web traffic through it, as choosing it does.
#[cfg(any(test, feature = "qa"))]
pub(crate) fn activate_bridge_transport(
    transport: BridgeTransport,
) -> Result<Arc<LocalBridgeHandle>, String> {
    let handle = start_local_bridge(transport)?;
    publish_bridge(handle.clone())?;
    sync_active_tdlib_proxy(Some(&tdlib::types::AddedProxy {
        id: 0,
        comment: String::new(),
        last_used_date: 0,
        is_enabled: true,
        proxy: crate::proxy_manager::bridge_proxy(&handle),
    }));
    Ok(handle)
}

/// Makes a started bridge the running one and stops the one it replaces. Web traffic follows
/// once the account on screen uses it ([`sync_active_tdlib_proxy`]).
pub(crate) fn publish_bridge(handle: Arc<LocalBridgeHandle>) -> Result<(), String> {
    let old = global_state()
        .write()
        .map_err(|_| "Proxy state lock poisoned".to_string())?
        .active_bridge
        .replace(handle);
    if let Some(old_bridge) = old {
        old_bridge.stop();
    }
    Ok(())
}

/// The running loopback bridge, if any. One whose program (ssh, sing-box, tor) has ended does
/// not count.
pub(crate) fn active_bridge_handle() -> Option<Arc<LocalBridgeHandle>> {
    global_state()
        .read()
        .ok()
        .and_then(|g| g.active_bridge.clone())
        .filter(|bridge| !bridge.sidecar.has_exited())
}

/// Starts a bridge that will replace the running one. Messenger's own Tor
/// locks its data directory, so a running managed Tor is stopped first when
/// the new bridge is a managed Tor too; any other bridge keeps running until
/// the new one is published.
pub(crate) fn start_replacement_bridge(
    transport: BridgeTransport,
    tor_epoch: Option<u64>,
) -> Result<Arc<LocalBridgeHandle>, String> {
    if matches!(transport, BridgeTransport::TorManaged { .. })
        && active_bridge_handle().is_some_and(|b| b.managed_tor)
    {
        shutdown_active_bridge();
    }
    start_local_bridge_asked_at(transport, tor_epoch)
}

/// The proxy that carries the app's own (non-TDLib) traffic now, if any.
pub(crate) fn active_egress_proxy() -> Option<ActiveEgressProxy> {
    global_state().read().ok().and_then(|g| g.active_proxy.clone())
}

/// Whether Telegram's traffic goes through a proxy that carries only Telegram's own protocol
/// (MTProto or a web proxy), so nothing else can be routed through it.
pub(crate) fn telegram_only_proxy_active() -> bool {
    global_state().read().is_ok_and(|g| g.telegram_only_proxy.is_some())
}

/// Stops the running bridge. Web traffic stays on its closed port, and so fails, until
/// [`sync_active_tdlib_proxy`] gives it the next route.
pub(crate) fn shutdown_active_bridge() {
    let old = global_state()
        .write()
        .ok()
        .and_then(|mut guard| guard.active_bridge.take());
    if let Some(b) = old {
        b.stop();
    }
}

fn percent_encode_userinfo(s: &str) -> String {
    crate::utils::percent_encode(s)
}

/// An `http(s)://` URL as the web stack will read it: parsed by GLib's URI parser (the same
/// rules WebKit and libsoup apply), after rejecting what parsers disagree on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StrictHttpUrl {
    pub scheme: String,
    /// Lower-case host, IPv6 without brackets, no trailing dot.
    pub host: String,
    /// Explicit port, if any.
    pub port: Option<u16>,
}

impl StrictHttpUrl {
    /// `scheme://host[:port]`, the origin web content is held to.
    pub(crate) fn origin(&self) -> String {
        let host = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        // The scheme's default port is dropped: WebKit canonicalizes `https://h:443` to
        // `https://h`, so both spellings are one origin.
        let default_port = match self.scheme.as_str() {
            "https" => Some(443),
            "http" => Some(80),
            _ => None,
        };
        match self.port.filter(|p| Some(*p) != default_port) {
            Some(port) => format!("{}://{host}:{port}", self.scheme),
            None => format!("{}://{host}", self.scheme),
        }
    }
}

/// Parses `url` strictly. Control characters, whitespace and backslashes (which browsers
/// treat as `/`, so `https://evil.example\@localhost/` has a different host there) are
/// refused outright, as is any userinfo. Only `http` and `https` with a host qualify.
pub(crate) fn strict_http_url(url: &str) -> Option<StrictHttpUrl> {
    if url.is_empty()
        || url.len() > 8192
        || url
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
    {
        return None;
    }
    let uri = glib::Uri::parse(url, glib::UriFlags::NONE).ok()?;
    let scheme = uri.scheme().to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    if uri.userinfo().is_some_and(|u| !u.is_empty()) {
        return None;
    }
    let host = uri.host()?.to_ascii_lowercase();
    let host = host.trim_end_matches('.').to_string();
    if host.is_empty() {
        return None;
    }
    let port = u16::try_from(uri.port()).ok().filter(|p| *p != 0);
    Some(StrictHttpUrl { scheme, host, port })
}

/// `localhost`, `*.localhost`, the IPv4 loopback /8, `::1` (also as an IPv4-mapped address).
pub(crate) fn is_loopback_host(host: &str) -> bool {
    let h = host.trim_matches(['[', ']']).trim_end_matches('.').to_ascii_lowercase();
    if h == "localhost" || h.ends_with(".localhost") {
        return true;
    }
    match h.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(v4)) => v4.is_loopback(),
        Ok(std::net::IpAddr::V6(v6)) => {
            v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
        Err(_) => false,
    }
}

fn is_loopback_target_url(url: &str) -> bool {
    strict_http_url(url).is_some_and(|u| is_loopback_host(&u.host))
}

/// Hosts a proxied WebKit session reaches directly: loopback only.
const WEBKIT_IGNORE_HOSTS: &[&str] = &["127.0.0.1", "localhost", "::1"];

/// Decides how non-TDLib HTTP egress (Mini Apps, Custom GIF Repos) must route `target_url`.
pub(crate) fn egress_decision_for_url(target_url: &str, allow_loopback_bypass: bool) -> EgressDecision {
    if allow_loopback_bypass && is_loopback_target_url(target_url) {
        return EgressDecision::AllowDirect;
    }
    let (active, telegram_only) = match global_state().read() {
        Ok(g) if g.route_known => (g.active_proxy.clone(), g.telegram_only_proxy.clone()),
        _ => {
            return EgressDecision::BlockedByKillSwitch(
                "The connection of this account is not set up yet; try again in a moment".to_string(),
            )
        }
    };
    if let Some(active) = active {
        return EgressDecision::UseProxy(active.internal_proxy_uri);
    }
    if let Some(kind) = telegram_only {
        // MTProto and web proxies speak only Telegram's protocol; this traffic cannot
        // use them, and silently going direct would bypass the route the user chose.
        return EgressDecision::TelegramOnlyProxy(format!(
            "The active {kind} proxy can only carry Telegram traffic, not web content"
        ));
    }
    if is_kill_switch_enabled() {
        return EgressDecision::BlockedByKillSwitch(
            "Proxy Kill-Switch is active and no healthy proxy is connected (direct egress blocked)"
                .to_string(),
        );
    }
    EgressDecision::AllowDirect
}

/// Returns an optional `proxy = "..."` curl stdin config stanza enforcing active proxy + Kill-Switch.
/// Never passes credentials in `argv`.
pub(crate) fn curl_proxy_config_stanza(target_url: &str) -> Result<Option<String>, String> {
    match egress_decision_for_url(target_url, true) {
        EgressDecision::AllowDirect => Ok(None),
        // The empty `noproxy` overrides a NO_PROXY variable, which would send curl past the proxy.
        EgressDecision::UseProxy(uri) => Ok(Some(format!(
            "proxy = \"{}\"\nnoproxy = \"\"\n",
            utils::curl_config_escape(&uri)
        ))),
        EgressDecision::BlockedByKillSwitch(reason) | EgressDecision::TelegramOnlyProxy(reason) => {
            Err(reason)
        }
    }
}

/// Normalizes a proxy URI for WebKitGTK / libsoup3 / GLib GIO.
///
/// `curl` requires `socks5h://` to resolve DNS through the SOCKS5 proxy, while
/// GLib's `GSocks5Proxy` only registers the `"socks5"` protocol (and already
/// performs remote hostname resolution with `supports_hostname() == true`).
/// Passing `socks5h://` to `webkit6::NetworkProxySettings` fails with
/// `Proxy protocol 'socks5h' is not supported`.
pub(crate) fn webkit_proxy_uri(uri: &str) -> String {
    let trimmed = uri.trim();
    if let Some((scheme, rest)) = trimmed.split_once("://") {
        if scheme.eq_ignore_ascii_case("socks5h") {
            return format!("socks5://{rest}");
        }
    }
    trimmed.to_string()
}

/// Why a WebKit session got no route.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WebkitRouteRefusal {
    /// Never connect directly is on and no proxy carries web content, or the route is not
    /// known yet.
    KillSwitch(String),
    /// The route is an MTProto/web proxy; direct would need the user's explicit say-so.
    TelegramOnlyProxy(String),
}

impl WebkitRouteRefusal {
    pub(crate) fn message(&self) -> &str {
        match self {
            Self::KillSwitch(m) | Self::TelegramOnlyProxy(m) => m,
        }
    }
}

/// Applies the unified active proxy (or Kill-Switch blackhole) to a `webkit6::NetworkSession`.
pub(crate) fn apply_webkit_proxy_to_session(
    session: &webkit6::NetworkSession,
    target_url: &str,
) -> Result<String, WebkitRouteRefusal> {
    apply_webkit_proxy_to_session_with(session, target_url, false)
}

/// [`apply_webkit_proxy_to_session`]; `allow_direct_for_telegram_only` lets the user's
/// explicit choice send this session direct when the route is an MTProto/web proxy (never
/// while Never connect directly is on).
///
/// The session never switches to direct mode because `target_url` looks like loopback:
/// loopback is reachable only through the proxy's ignore-hosts list, so a later navigation
/// to any other host still follows the route (or the blackhole).
pub(crate) fn apply_webkit_proxy_to_session_with(
    session: &webkit6::NetworkSession,
    target_url: &str,
    allow_direct_for_telegram_only: bool,
) -> Result<String, WebkitRouteRefusal> {
    match egress_decision_for_url(target_url, false) {
        EgressDecision::AllowDirect => {
            session.set_proxy_settings(webkit6::NetworkProxyMode::Default, None);
            Ok("direct".to_string())
        }
        EgressDecision::UseProxy(uri) => {
            let webkit_uri = webkit_proxy_uri(&uri);
            let settings =
                webkit6::NetworkProxySettings::new(Some(&webkit_uri), WEBKIT_IGNORE_HOSTS);
            session.set_proxy_settings(webkit6::NetworkProxyMode::Custom, Some(&settings));
            Ok("proxied".to_string())
        }
        EgressDecision::TelegramOnlyProxy(reason) => {
            if allow_direct_for_telegram_only && !is_kill_switch_enabled() {
                session.set_proxy_settings(webkit6::NetworkProxyMode::NoProxy, None);
                return Ok("direct-by-choice".to_string());
            }
            blackhole_webkit_session(session);
            Err(WebkitRouteRefusal::TelegramOnlyProxy(reason))
        }
        EgressDecision::BlockedByKillSwitch(reason) => {
            // Defense in depth: even if a frame tries to navigate, force unreachable loopback proxy
            blackhole_webkit_session(session);
            if is_loopback_target_url(target_url) {
                // Local QA pages still load through the ignore list; nothing else does.
                return Ok("loopback-only".to_string());
            }
            Err(WebkitRouteRefusal::KillSwitch(reason))
        }
    }
}

fn blackhole_webkit_session(session: &webkit6::NetworkSession) {
    let blackhole =
        webkit6::NetworkProxySettings::new(Some("http://127.0.0.1:1"), WEBKIT_IGNORE_HOSTS);
    session.set_proxy_settings(webkit6::NetworkProxyMode::Custom, Some(&blackhole));
}

// Auto-Failover Proxy Pool & RTT Health Probe

#[derive(Clone, Debug)]
pub(crate) struct PoolCandidate {
    pub id: String,
    pub host: String,
    pub port: u16,
}

#[derive(Clone, Debug)]
pub(crate) struct PoolProbeResult {
    #[cfg_attr(not(feature = "qa"), allow(dead_code))] // read by the QA sandbox only
    pub id: String,
    pub rtt_ms: Option<u32>,
}

/// Probes candidates concurrently and returns them sorted by lowest RTT (healthy first).
pub(crate) fn probe_pool_candidates(
    candidates: &[PoolCandidate],
    timeout: Duration,
) -> Vec<PoolProbeResult> {
    let handles: Vec<_> = candidates
        .iter()
        .cloned()
        .map(|c| {
            thread::spawn(move || {
                let t0 = Instant::now();
                let rtt_ms = connect_host_port(&c.host, c.port, timeout)
                    .ok()
                    .map(|s| {
                        let _ = s.shutdown(Shutdown::Both);
                        t0.elapsed().as_millis().max(1) as u32
                    });
                PoolProbeResult { id: c.id, rtt_ms }
            })
        })
        .collect();
    let mut results: Vec<PoolProbeResult> = handles
        .into_iter()
        .filter_map(|h| h.join().ok())
        .collect();
    results.sort_by_key(|r| r.rtt_ms.unwrap_or(u32::MAX));
    results
}

/// A loopback port nothing listens on, for the failover checks. Binding port 1
/// needs root, so no other test can take it; a port that was bound and dropped
/// was now and then handed to a parallel test, which made the "dead" proxy answer.
#[cfg(any(test, feature = "qa"))]
const DEAD_TEST_PORT: u16 = 1;

/// Selects the lowest-latency healthy candidate, failing over automatically if `current_id` is down.
#[cfg(any(test, feature = "qa"))]
pub(crate) fn select_failover_candidate(
    candidates: &[PoolCandidate],
    current_id: Option<&str>,
    timeout: Duration,
) -> Option<PoolProbeResult> {
    let probed = probe_pool_candidates(candidates, timeout);
    if let Some(cur) = current_id {
        if let Some(c) = probed.iter().find(|r| r.id == cur && r.rtt_ms.is_some()) {
            return Some(c.clone());
        }
    }
    probed.into_iter().find(|r| r.rtt_ms.is_some())
}

// Optional Host Sidecar Probes (Tor, sing-box, Tailscale Exit-Node)

#[derive(Clone, Debug)]
#[cfg(any(test, feature = "qa"))]
pub(crate) struct SidecarStatus {
    pub tor_binary: bool,
    pub tor_socks_port: Option<u16>,
    /// Bridge transports whose client program is installed (`obfs4`, `snowflake`, …).
    pub tor_transports: Vec<&'static str>,
    pub sing_box_binary: bool,
    pub ssh_binary: bool,
    pub tailscale_binary: bool,
    pub tailscale_summary: String,
}

#[cfg(any(test, feature = "qa"))]
impl SidecarStatus {
    #[cfg(any(test, feature = "qa"))]
    pub(crate) fn summary_line(&self) -> String {
        let ssh = if self.ssh_binary { "ssh:OK" } else { "ssh:absent" };
        let tor = match (self.tor_binary, self.tor_socks_port) {
            (_, Some(p)) => format!("tor:127.0.0.1:{p}"),
            (true, None) if self.tor_transports.is_empty() => {
                "tor:installed (own instance on demand)".to_string()
            }
            (true, None) => format!(
                "tor:installed (own instance on demand; bridges: {})",
                self.tor_transports.join(", ")
            ),
            (false, None) => "tor:absent".to_string(),
        };
        let sb = if self.sing_box_binary { "sing-box:OK" } else { "sing-box:absent" };
        let ts = if self.tailscale_binary {
            format!("tailscale:{}", self.tailscale_summary)
        } else {
            "tailscale:absent".to_string()
        };
        format!("{ssh} | {tor} | {sb} | {ts}")
    }
}

#[cfg(any(test, feature = "qa"))]
fn binary_exists(name: &str) -> bool {
    crate::tor_sidecar::find_executable(name).is_some()
}

#[cfg(any(test, feature = "qa"))]
pub(crate) fn probe_optional_sidecars() -> SidecarStatus {
    let tor_binary = crate::tor_sidecar::find_tor_binary().is_some();
    let tor_transports = [
        crate::tor_sidecar::PluggableTransport::Obfs4,
        crate::tor_sidecar::PluggableTransport::Snowflake,
        crate::tor_sidecar::PluggableTransport::Webtunnel,
    ]
    .into_iter()
    .filter(|t| crate::tor_sidecar::find_plugin(*t).is_some())
    .map(crate::tor_sidecar::PluggableTransport::name)
    .collect::<Vec<_>>();
    let tor_socks_port = [9050u16, 9150u16].into_iter().find(|&p| {
        let addr = SocketAddr::from(([127, 0, 0, 1], p));
        TcpStream::connect_timeout(&addr, Duration::from_millis(120)).is_ok()
    });
    let sing_box_binary = binary_exists("sing-box");
    let ssh_binary = binary_exists("ssh");
    let tailscale_binary = binary_exists("tailscale");

    let tailscale_summary = if !tailscale_binary {
        "Not installed".to_string()
    } else {
        match Command::new("tailscale")
            .args(["status", "--json"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
        {
            Ok(out) if out.status.success() => {
                if let Ok(v) = serde_json::from_slice::<Value>(&out.stdout) {
                    let state = v
                        .get("BackendState")
                        .and_then(Value::as_str)
                        .unwrap_or("Unknown");
                    let exit_id = v
                        .get("ExitNodeStatus")
                        .and_then(|e| e.get("ID"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty());
                    if let Some(id) = exit_id {
                        format!("{state} · Exit Node active ({})", &id[..id.len().min(8)])
                    } else {
                        format!("{state} · No exit node selected")
                    }
                } else {
                    "Installed (status unavailable)".to_string()
                }
            }
            _ => "Installed (daemon idle)".to_string(),
        }
    };

    SidecarStatus {
        tor_binary,
        tor_socks_port,
        tor_transports,
        sing_box_binary,
        ssh_binary,
        tailscale_binary,
        tailscale_summary,
    }
}

// Persistent 0o600 Bridge Profile Store

fn bridge_profiles_path() -> PathBuf {
    glib::user_config_dir()
        .join("apsis-messenger")
        .join("proxy_bridges.json")
}

/// Serialises every read-modify-write of the profiles file.
static PROFILES_LOCK: Mutex<()> = Mutex::new(());

/// Parses the profiles file text. A document that is not a JSON array is an error (the
/// caller must not overwrite it); single malformed entries are skipped.
fn parse_bridge_profiles(raw: &str) -> Result<Vec<BridgeProfile>, String> {
    let Ok(Value::Array(arr)) = serde_json::from_str::<Value>(raw) else {
        return Err("not a JSON array".to_string());
    };
    Ok(arr
        .into_iter()
        .filter_map(|v| {
            let obj = v.as_object()?;
            let id = obj.get("id")?.as_str()?.trim().to_string();
            let name = obj.get("name")?.as_str()?.trim().to_string();
            let uri = obj.get("uri")?.as_str()?.trim().to_string();
            let enabled = obj.get("enabled").and_then(Value::as_bool).unwrap_or(true);
            if id.is_empty() || name.is_empty() || uri.is_empty() {
                return None;
            }
            Some(BridgeProfile {
                id,
                name,
                uri,
                enabled,
            })
        })
        .collect())
}

/// Loads the saved profiles. A missing file is an empty list; an unreadable or corrupt
/// file is an error, and a corrupt one is first copied to a `.bak-*` file so nothing the
/// user saved is lost to a later write.
fn load_bridge_profiles() -> Result<Vec<BridgeProfile>, String> {
    let path = bridge_profiles_path();
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("Saved bridge profiles could not be read: {e}")),
    };
    parse_bridge_profiles(&raw).map_err(|why| {
        let suffix = security::random_hex(4).unwrap_or_else(|_| "x".to_string());
        let mut backup = path.clone().into_os_string();
        backup.push(format!(".bak-{suffix}"));
        let kept = utils::write_private_file_atomic(&PathBuf::from(&backup), raw.as_bytes()).is_ok();
        log::warn!("Saved bridge profiles are corrupt ({why}); backup kept: {kept}");
        "Saved bridge profiles are unreadable; a backup copy was kept next to the file. Fix or remove the file to continue."
            .to_string()
    })
}

pub(crate) fn list_bridge_profiles() -> Vec<BridgeProfile> {
    let _guard = PROFILES_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    load_bridge_profiles().unwrap_or_else(|e| {
        log::warn!("{e}");
        Vec::new()
    })
}

fn save_bridge_profiles(profiles: &[BridgeProfile]) -> Result<(), String> {
    let arr: Vec<Value> = profiles
        .iter()
        .map(|p| {
            json!({
                "id": p.id,
                "name": p.name,
                "uri": p.uri,
                "enabled": p.enabled,
            })
        })
        .collect();
    let payload = serde_json::to_string_pretty(&Value::Array(arr)).unwrap_or_else(|_| "[]".into());
    utils::write_private_file_atomic(&bridge_profiles_path(), payload.as_bytes())
}

pub(crate) fn upsert_bridge_profile(
    mut profile: BridgeProfile,
) -> Result<Vec<BridgeProfile>, String> {
    profile.name = profile.name.trim().to_string();
    profile.uri = profile.uri.trim().to_string();
    if profile.name.is_empty() {
        return Err("Bridge profile name cannot be empty".to_string());
    }
    parse_bridge_uri(&profile.uri)?;
    if profile.id.trim().is_empty() {
        profile.id = format!("bridge-{}", security::random_hex(8)?);
    }
    let _guard = PROFILES_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mut profiles = load_bridge_profiles()?;
    if let Some(existing) = profiles.iter_mut().find(|p| p.id == profile.id) {
        *existing = profile;
    } else {
        profiles.push(profile);
    }
    save_bridge_profiles(&profiles)?;
    Ok(profiles)
}

pub(crate) fn delete_bridge_profile(id: &str) -> Result<Vec<BridgeProfile>, String> {
    let _guard = PROFILES_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mut profiles = load_bridge_profiles()?;
    profiles.retain(|p| p.id != id);
    save_bridge_profiles(&profiles)?;
    Ok(profiles)
}

// Live Loopback Self-Test Harness (TLS 1.3 SPKI-Pinned SOCKS5s + HTTPS-TLS +
// Shadowsocks AEAD + Failover + Kill-Switch + WebKit/GIF Proxy Enforcement)

#[derive(Clone, Debug)]
#[cfg(any(test, feature = "qa"))]
pub(crate) struct AdvancedProxyTestReport {
    pub socks5_tls_pinned_ok: bool,
    pub socks5_tls_pin_mismatch_rejected: bool,
    pub loopback_bad_auth_rejected: bool,
    pub https_connect_tls_pinned_ok: bool,
    pub shadowsocks_chacha20_ok: bool,
    pub shadowsocks_aes256gcm_ok: bool,
    pub shadowsocks_tamper_rejected: bool,
    pub failover_switched_ok: bool,
    pub kill_switch_blocked_direct: bool,
    pub curl_stanza_proxied_ok: bool,
    #[cfg_attr(not(feature = "qa"), allow(dead_code))] // read by the QA sandbox only
    pub tls_roundtrip_ms: f64,
    #[cfg_attr(not(feature = "qa"), allow(dead_code))] // read by the QA sandbox only
    pub ss_roundtrip_ms: f64,
}

#[cfg(any(test, feature = "qa"))]
impl AdvancedProxyTestReport {
    #[cfg(any(test, feature = "qa"))]
    pub(crate) fn all_passed(&self) -> bool {
        self.socks5_tls_pinned_ok
            && self.socks5_tls_pin_mismatch_rejected
            && self.loopback_bad_auth_rejected
            && self.https_connect_tls_pinned_ok
            && self.shadowsocks_chacha20_ok
            && self.shadowsocks_aes256gcm_ok
            && self.shadowsocks_tamper_rejected
            && self.failover_switched_ok
            && self.kill_switch_blocked_direct
            && self.curl_stanza_proxied_ok
    }
}

#[cfg(any(test, feature = "qa"))]
fn generate_ephemeral_tls_identity() -> Result<(Vec<u8>, Vec<u8>, [u8; 32]), String> {
    let tmp = utils::PrivateTempDir::with_prefix("pp-tls-qa")?;
    let cert_der_path = tmp.path().join("cert.der");
    let key_der_path = tmp.path().join("key.der");
    let cert_pem_path = tmp.path().join("cert.pem");
    let key_pem_path = tmp.path().join("key.pem");

    let st = Command::new("openssl")
        .args([
            "req",
            "-x509",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:prime256v1",
            "-nodes",
            "-days",
            "1",
            "-subj",
            "/CN=localhost",
            "-addext",
            "subjectAltName=DNS:localhost,IP:127.0.0.1",
            "-keyout",
        ])
        .arg(&key_pem_path)
        .arg("-out")
        .arg(&cert_pem_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("openssl req failed: {e}"))?;
    if !st.success() {
        return Err("openssl req exited with error".to_string());
    }
    let st_c = Command::new("openssl")
        .args(["x509", "-in"])
        .arg(&cert_pem_path)
        .args(["-outform", "DER", "-out"])
        .arg(&cert_der_path)
        .status()
        .map_err(|e| e.to_string())?;
    let st_k = Command::new("openssl")
        .args(["pkcs8", "-topk8", "-nocrypt", "-in"])
        .arg(&key_pem_path)
        .args(["-outform", "DER", "-out"])
        .arg(&key_der_path)
        .status()
        .map_err(|e| e.to_string())?;
    if !st_c.success() || !st_k.success() {
        return Err("openssl DER conversion failed".to_string());
    }
    let cert_der = std::fs::read(&cert_der_path).map_err(|e| e.to_string())?;
    let key_der = std::fs::read(&key_der_path).map_err(|e| e.to_string())?;
    let spki_pin =
        cert_spki_sha256(&cert_der).ok_or_else(|| "Failed extracting SPKI from cert".to_string())?;
    Ok((cert_der, key_der, spki_pin))
}

#[cfg(any(test, feature = "qa"))]
fn spawn_echo_server() -> Result<(SocketAddr, Arc<AtomicBool>), String> {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop_c = stop.clone();
    thread::spawn(move || {
        while !stop_c.load(Ordering::SeqCst) {
            let Ok((mut s, _)) = listener.accept() else {
                break;
            };
            if stop_c.load(Ordering::SeqCst) {
                break;
            }
            thread::spawn(move || {
                let mut buf = [0u8; 4096];
                while let Ok(n) = s.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    if s.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
            });
        }
    });
    Ok((addr, stop))
}

#[cfg(any(test, feature = "qa"))]
fn spawn_tls_upstream_proxy(
    cert_der: Vec<u8>,
    key_der: Vec<u8>,
    is_http_connect: bool,
) -> Result<(SocketAddr, Arc<AtomicBool>), String> {
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let server_cfg = Arc::new(
        rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| e.to_string())?
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from(cert_der)],
                rustls::pki_types::PrivateKeyDer::Pkcs8(
                    rustls::pki_types::PrivatePkcs8KeyDer::from(key_der),
                ),
            )
            .map_err(|e| e.to_string())?,
    );
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop_c = stop.clone();
    thread::spawn(move || {
        while !stop_c.load(Ordering::SeqCst) {
            let Ok((tcp, _)) = listener.accept() else {
                break;
            };
            if stop_c.load(Ordering::SeqCst) {
                break;
            }
            let cfg = server_cfg.clone();
            thread::spawn(move || {
                let Ok(conn) = rustls::ServerConnection::new(cfg) else {
                    return;
                };
                let mut tls = StreamOwned::new(conn, tcp);
                if is_http_connect {
                    let mut req = Vec::new();
                    let mut b = [0u8; 1];
                    while req.len() < 4096 && tls.read_exact(&mut b).is_ok() {
                        req.push(b[0]);
                        if req.ends_with(b"\r\n\r\n") {
                            break;
                        }
                    }
                    let text = String::from_utf8_lossy(&req);
                    let target = text
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("");
                    if let Ok(mut target_tcp) = TcpStream::connect(target) {
                        let _ = tls.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n");
                        let _ = tls.flush();
                        let _ = pump_tls_server(tls, &mut target_tcp);
                    }
                } else {
                    // Minimal RFC 1928/1929 SOCKS5 inside TLS expecting user="norvi" pass="tlssecret"
                    let mut hdr = [0u8; 2];
                    if tls.read_exact(&mut hdr).is_err() || hdr[0] != 0x05 {
                        return;
                    }
                    let mut methods = vec![0u8; usize::from(hdr[1])];
                    if tls.read_exact(&mut methods).is_err() {
                        return;
                    }
                    let _ = tls.write_all(&[0x05, 0x02]);
                    let mut ah = [0u8; 2];
                    if tls.read_exact(&mut ah).is_err() {
                        return;
                    }
                    let mut ub = vec![0u8; usize::from(ah[1])];
                    if tls.read_exact(&mut ub).is_err() {
                        return;
                    }
                    let mut pl = [0u8; 1];
                    if tls.read_exact(&mut pl).is_err() {
                        return;
                    }
                    let mut pb = vec![0u8; usize::from(pl[0])];
                    if tls.read_exact(&mut pb).is_err() {
                        return;
                    }
                    if ub != b"norvi" || pb != b"tlssecret" {
                        let _ = tls.write_all(&[0x01, 0x01]);
                        return;
                    }
                    let _ = tls.write_all(&[0x01, 0x00]);
                    let mut req = [0u8; 4];
                    if tls.read_exact(&mut req).is_err() || req[1] != 0x01 {
                        return;
                    }
                    let target_str = match req[3] {
                        0x01 => {
                            let mut b = [0u8; 6];
                            if tls.read_exact(&mut b).is_err() {
                                return;
                            }
                            format!(
                                "{}.{}.{}.{}:{}",
                                b[0],
                                b[1],
                                b[2],
                                b[3],
                                u16::from_be_bytes([b[4], b[5]])
                            )
                        }
                        0x03 => {
                            let mut l = [0u8; 1];
                            if tls.read_exact(&mut l).is_err() {
                                return;
                            }
                            let mut d = vec![0u8; usize::from(l[0])];
                            if tls.read_exact(&mut d).is_err() {
                                return;
                            }
                            let mut p = [0u8; 2];
                            if tls.read_exact(&mut p).is_err() {
                                return;
                            }
                            format!(
                                "{}:{}",
                                String::from_utf8_lossy(&d),
                                u16::from_be_bytes(p)
                            )
                        }
                        _ => return,
                    };
                    if let Ok(mut target_tcp) = TcpStream::connect(target_str) {
                        let _ = tls.write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0]);
                        let _ = tls.flush();
                        let _ = pump_tls_server(tls, &mut target_tcp);
                    }
                }
            });
        }
    });
    Ok((addr, stop))
}

#[cfg(any(test, feature = "qa"))]
fn pump_tls_server(
    mut tls: StreamOwned<rustls::ServerConnection, TcpStream>,
    target: &mut TcpStream,
) -> Result<(), String> {
    let _ = tls.sock.set_nonblocking(true);
    let _ = target.set_nonblocking(true);
    let mut b1 = [0u8; 4096];
    let mut b2 = [0u8; 4096];
    let mut idle = 0u32;
    loop {
        let mut prog = false;
        match tls.read(&mut b1) {
            Ok(0) => break,
            Ok(n) => {
                let _ = target.set_nonblocking(false);
                let ok = target.write_all(&b1[..n]).is_ok();
                let _ = target.set_nonblocking(true);
                if !ok {
                    break;
                }
                prog = true;
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(_) => break,
        }
        match target.read(&mut b2) {
            Ok(0) => break,
            Ok(n) => {
                let _ = tls.sock.set_nonblocking(false);
                let ok = tls.write_all(&b2[..n]).and_then(|_| tls.flush()).is_ok();
                let _ = tls.sock.set_nonblocking(true);
                if !ok {
                    break;
                }
                prog = true;
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(_) => break,
        }
        if prog {
            idle = 0;
        } else {
            idle += 1;
            if idle > 1500 {
                break;
            }
            thread::sleep(Duration::from_millis(2));
        }
    }
    Ok(())
}

#[cfg(any(test, feature = "qa"))]
fn spawn_shadowsocks_loopback_server(
    cipher: ShadowsocksCipher,
    password: &str,
) -> Result<(SocketAddr, Arc<AtomicBool>), String> {
    let listener = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let addr = listener.local_addr().map_err(|e| e.to_string())?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop_c = stop.clone();
    let master_key = evp_bytes_to_key_32(password.as_bytes());

    thread::spawn(move || {
        while !stop_c.load(Ordering::SeqCst) {
            let Ok((mut conn, _)) = listener.accept() else {
                break;
            };
            if stop_c.load(Ordering::SeqCst) {
                break;
            }
            thread::spawn(move || {
                let mut rx_salt = [0u8; 32];
                if conn.read_exact(&mut rx_salt).is_err() {
                    return;
                }
                let mut dec = SsAeadCipherState::new(cipher, &master_key, &rx_salt);
                let Ok(Some(hdr)) = dec.read_chunk(&mut conn) else {
                    return;
                };
                if hdr.is_empty() {
                    return;
                }
                let (target_str, extra) = match hdr[0] {
                    0x01 if hdr.len() >= 7 => (
                        format!(
                            "{}.{}.{}.{}:{}",
                            hdr[1],
                            hdr[2],
                            hdr[3],
                            hdr[4],
                            u16::from_be_bytes([hdr[5], hdr[6]])
                        ),
                        &hdr[7..],
                    ),
                    0x03 if hdr.len() >= 2 => {
                        let dl = usize::from(hdr[1]);
                        if hdr.len() < 2 + dl + 2 {
                            return;
                        }
                        let host = String::from_utf8_lossy(&hdr[2..2 + dl]);
                        let port = u16::from_be_bytes([hdr[2 + dl], hdr[3 + dl]]);
                        (format!("{host}:{port}"), &hdr[4 + dl..])
                    }
                    _ => return,
                };
                let Ok(mut target) = TcpStream::connect(target_str) else {
                    return;
                };
                if !extra.is_empty() && target.write_all(extra).is_err() {
                    return;
                }
                let mut tx_salt = [0u8; 32];
                if security::fill_random_bytes(&mut tx_salt).is_err() {
                    return;
                }
                if conn.write_all(&tx_salt).is_err() {
                    return;
                }
                let mut enc = SsAeadCipherState::new(cipher, &master_key, &tx_salt);
                let Ok(mut conn_wr) = conn.try_clone() else {
                    return;
                };
                let Ok(mut target_rd) = target.try_clone() else {
                    return;
                };
                let t = thread::spawn(move || {
                    let mut buf = [0u8; 4096];
                    while let Ok(n) = target_rd.read(&mut buf) {
                        if n == 0 {
                            break;
                        }
                        let Ok(chunk) = enc.seal_chunk(&buf[..n]) else {
                            break;
                        };
                        if conn_wr.write_all(&chunk).is_err() {
                            break;
                        }
                    }
                });
                while let Ok(Some(plain)) = dec.read_chunk(&mut conn) {
                    if target.write_all(&plain).is_err() {
                        break;
                    }
                }
                let _ = target.shutdown(Shutdown::Write);
                let _ = t.join();
            });
        }
    });

    Ok((addr, stop))
}

#[cfg(any(test, feature = "qa"))]
fn roundtrip_through_local_bridge(
    bridge: &LocalBridgeHandle,
    user: &str,
    pass: &str,
    echo_addr: SocketAddr,
    payload: &[u8],
) -> Result<f64, String> {
    let t0 = Instant::now();
    let mut s = TcpStream::connect_timeout(&bridge.listen_addr, Duration::from_secs(3))
        .map_err(|e| e.to_string())?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(5)));
    let target = match echo_addr {
        SocketAddr::V4(v4) => TargetAddr::Ipv4(*v4.ip(), v4.port()),
        SocketAddr::V6(v6) => TargetAddr::Ipv6(*v6.ip(), v6.port()),
    };
    socks5_client_handshake(&mut s, user, pass, &target)?;
    s.write_all(payload).map_err(|e| e.to_string())?;
    let mut resp = vec![0u8; payload.len()];
    s.read_exact(&mut resp).map_err(|e| e.to_string())?;
    if resp != payload {
        return Err("Echo payload mismatch across bridge".to_string());
    }
    Ok(t0.elapsed().as_secs_f64() * 1000.0)
}

/// Executes the full live loopback encrypted proxy verification suite (safe, zero external network).
#[cfg(any(test, feature = "qa"))]
pub(crate) fn run_advanced_proxy_self_test() -> Result<AdvancedProxyTestReport, String> {
    let (echo_addr, echo_stop) = spawn_echo_server()?;
    let (cert_der, key_der, spki_pin) = generate_ephemeral_tls_identity()?;
    let pin_str = format_spki_pin_b64(&spki_pin);

    // 1. SOCKS5-over-TLS with SPKI pin + bad pin rejection + bad local auth rejection
    let (s5tls_addr, s5tls_stop) = spawn_tls_upstream_proxy(cert_der.clone(), key_der.clone(), false)?;
    let s5_uri = format!(
        "socks5s://norvi:tlssecret@127.0.0.1:{}?sni=localhost&pin={pin_str}",
        s5tls_addr.port()
    );
    let s5_bridge = start_local_bridge(parse_bridge_uri(&s5_uri)?)?;
    let tls_roundtrip_ms = roundtrip_through_local_bridge(
        &s5_bridge,
        &s5_bridge.session_user,
        &s5_bridge.session_pass,
        echo_addr,
        b"norvi-socks5-tls-1.3-spki-ok",
    )?;
    let socks5_tls_pinned_ok = true;

    let loopback_bad_auth_rejected = roundtrip_through_local_bridge(
        &s5_bridge,
        "wronguser",
        "wrongpass",
        echo_addr,
        b"should-fail",
    )
    .is_err();
    s5_bridge.stop();

    // Wrong SPKI pin MUST be rejected
    let mut bad_pin = spki_pin;
    bad_pin[0] ^= 0xFF;
    let bad_s5_uri = format!(
        "socks5s://norvi:tlssecret@127.0.0.1:{}?sni=localhost&pin={}",
        s5tls_addr.port(),
        format_spki_pin_b64(&bad_pin)
    );
    let bad_pin_bridge = start_local_bridge(parse_bridge_uri(&bad_s5_uri)?)?;
    let socks5_tls_pin_mismatch_rejected = roundtrip_through_local_bridge(
        &bad_pin_bridge,
        &bad_pin_bridge.session_user,
        &bad_pin_bridge.session_pass,
        echo_addr,
        b"should-reject-pin",
    )
    .is_err();
    bad_pin_bridge.stop();

    // 2. HTTPS-CONNECT-over-TLS with SPKI pin
    let (htls_addr, htls_stop) = spawn_tls_upstream_proxy(cert_der, key_der, true)?;
    let https_uri = format!(
        "https-proxy://127.0.0.1:{}?sni=localhost&pin={pin_str}",
        htls_addr.port()
    );
    let https_bridge = start_local_bridge(parse_bridge_uri(&https_uri)?)?;
    let https_connect_tls_pinned_ok = roundtrip_through_local_bridge(
        &https_bridge,
        &https_bridge.session_user,
        &https_bridge.session_pass,
        echo_addr,
        b"norvi-https-connect-tls-ok",
    )
    .is_ok();
    https_bridge.stop();

    // 3. Shadowsocks AEAD (ChaCha20-IETF-Poly1305 & AES-256-GCM) + tamper rejection
    let (ss_cc_addr, ss_cc_stop) =
        spawn_shadowsocks_loopback_server(ShadowsocksCipher::ChaCha20IetfPoly1305, "norvi-ss-pass-1")?;
    let ss_cc_uri = format!(
        "ss://{}@127.0.0.1:{}",
        B64_STD.encode("chacha20-ietf-poly1305:norvi-ss-pass-1"),
        ss_cc_addr.port()
    );
    let ss_cc_bridge = start_local_bridge(parse_bridge_uri(&ss_cc_uri)?)?;
    let ss_roundtrip_ms = roundtrip_through_local_bridge(
        &ss_cc_bridge,
        &ss_cc_bridge.session_user,
        &ss_cc_bridge.session_pass,
        echo_addr,
        b"norvi-shadowsocks-chacha20-aead-ok",
    )?;
    let shadowsocks_chacha20_ok = true;
    ss_cc_bridge.stop();

    let (ss_aes_addr, ss_aes_stop) =
        spawn_shadowsocks_loopback_server(ShadowsocksCipher::Aes256Gcm, "norvi-ss-pass-2")?;
    let ss_aes_uri = format!(
        "ss://aes-256-gcm:norvi-ss-pass-2@127.0.0.1:{}",
        ss_aes_addr.port()
    );
    let ss_aes_bridge = start_local_bridge(parse_bridge_uri(&ss_aes_uri)?)?;
    let shadowsocks_aes256gcm_ok = roundtrip_through_local_bridge(
        &ss_aes_bridge,
        &ss_aes_bridge.session_user,
        &ss_aes_bridge.session_pass,
        echo_addr,
        b"norvi-shadowsocks-aes256gcm-aead-ok",
    )
    .is_ok();
    ss_aes_bridge.stop();

    // Tamper check on Shadowsocks AEAD chunk
    let mk = evp_bytes_to_key_32(b"tamper-key");
    let salt = [0x11u8; 32];
    let mut enc = SsAeadCipherState::new(ShadowsocksCipher::ChaCha20IetfPoly1305, &mk, &salt);
    let mut dec = SsAeadCipherState::new(ShadowsocksCipher::ChaCha20IetfPoly1305, &mk, &salt);
    let mut sealed = enc.seal_chunk(b"secret-payload")?;
    let last = sealed.len() - 1;
    sealed[last] ^= 0x01;
    let shadowsocks_tamper_rejected = dec.read_chunk(&mut sealed.as_slice()).is_err();

    // 4. Auto-failover pool: primary dead -> auto-switches to live secondary
    let dead_port = DEAD_TEST_PORT;
    let live_secondary = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let live_port = live_secondary.local_addr().map_err(|e| e.to_string())?.port();
    let pool = vec![
        PoolCandidate {
            id: "primary".into(),
            host: "127.0.0.1".into(),
            port: dead_port,
        },
        PoolCandidate {
            id: "secondary".into(),
            host: "127.0.0.1".into(),
            port: live_port,
        },
    ];
    let selected = select_failover_candidate(&pool, Some("primary"), Duration::from_millis(300));
    let failover_switched_ok = selected.as_ref().is_some_and(|s| s.id == "secondary");
    drop(live_secondary);

    // 5. Strict Kill-Switch & curl proxy stanza verification
    shutdown_active_bridge();
    sync_active_tdlib_proxy(None);
    set_kill_switch_override(Some(true));
    let kill_switch_blocked_direct = matches!(
        egress_decision_for_url("https://api.tenor.com/v2/search", true),
        EgressDecision::BlockedByKillSwitch(_)
    ) && curl_proxy_config_stanza("https://example.com/gifs.json").is_err();

    // Activate bridge and verify curl stanza routes via loopback bridge (stdin, not argv)
    let active_b = activate_bridge_transport(parse_bridge_uri(&ss_aes_uri)?)?;
    let stanza = curl_proxy_config_stanza("https://example.com/gifs.json")?;
    let curl_stanza_proxied_ok = stanza
        .as_deref()
        .is_some_and(|s| s.starts_with("proxy = \"socks5h://") && s.contains("127.0.0.1:"));
    active_b.stop();
    shutdown_active_bridge();
    sync_active_tdlib_proxy(None);
    set_kill_switch_override(None);

    // Cleanup all test servers
    echo_stop.store(true, Ordering::SeqCst);
    s5tls_stop.store(true, Ordering::SeqCst);
    htls_stop.store(true, Ordering::SeqCst);
    ss_cc_stop.store(true, Ordering::SeqCst);
    ss_aes_stop.store(true, Ordering::SeqCst);
    let _ = TcpStream::connect_timeout(&echo_addr, Duration::from_millis(50));
    let _ = TcpStream::connect_timeout(&s5tls_addr, Duration::from_millis(50));
    let _ = TcpStream::connect_timeout(&htls_addr, Duration::from_millis(50));
    let _ = TcpStream::connect_timeout(&ss_cc_addr, Duration::from_millis(50));
    let _ = TcpStream::connect_timeout(&ss_aes_addr, Duration::from_millis(50));

    Ok(AdvancedProxyTestReport {
        socks5_tls_pinned_ok,
        socks5_tls_pin_mismatch_rejected,
        loopback_bad_auth_rejected,
        https_connect_tls_pinned_ok,
        shadowsocks_chacha20_ok,
        shadowsocks_aes256gcm_ok,
        shadowsocks_tamper_rejected,
        failover_switched_ok,
        kill_switch_blocked_direct,
        curl_stanza_proxied_ok,
        tls_roundtrip_ms,
        ss_roundtrip_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tcp_pair() -> (TcpStream, TcpStream) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let writer = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (reader, _) = listener.accept().unwrap();
        (reader, writer)
    }

    #[test]
    fn read_exact_by_accepts_a_prompt_writer() {
        let (mut reader, mut writer) = tcp_pair();
        writer.write_all(&[1, 2, 3, 4]).unwrap();
        let mut buf = [0u8; 4];
        let deadline = Instant::now() + Duration::from_secs(2);
        read_exact_by(&mut reader, &mut buf, deadline).unwrap();
        assert_eq!(buf, [1, 2, 3, 4]);
    }

    #[test]
    fn read_exact_by_cuts_off_a_dripping_writer() {
        let (mut reader, mut writer) = tcp_pair();
        let drip = thread::spawn(move || {
            for _ in 0..8 {
                if writer.write_all(&[7]).is_err() {
                    break;
                }
                thread::sleep(Duration::from_millis(300));
            }
        });
        let started = Instant::now();
        let mut buf = [0u8; 8];
        let err = read_exact_by(&mut reader, &mut buf, started + Duration::from_millis(700))
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_millis(1500));
        drop(reader);
        let _ = drip.join();
    }

    #[test]
    fn read_exact_by_reports_eof() {
        let (mut reader, mut writer) = tcp_pair();
        writer.write_all(&[1]).unwrap();
        drop(writer);
        let mut buf = [0u8; 4];
        let err = read_exact_by(&mut reader, &mut buf, Instant::now() + Duration::from_secs(2))
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn multibyte_percent_input_never_panics() {
        // A '%' followed by multibyte characters must not be sliced mid-character.
        for input in ["%é", "%\u{1F600}ab", "a%ü%", "%é9", "é%", "%%%%é"] {
            let _ = percent_decode(input);
            let _ = parse_bridge_uri(&format!("socks5s://{input}@host:1080"));
            let _ = parse_bridge_uri(&format!("ssh://{input}@host"));
        }
        assert_eq!(percent_decode("a%20b%zz%é"), "a b%zz%é");
        assert_eq!(percent_decode("%e2%82%ac"), "\u{20AC}");
    }

    #[test]
    fn ssh_jump_hops_are_validated_one_by_one() {
        assert!(is_safe_ssh_jump("bastion"));
        assert!(is_safe_ssh_jump("me@bastion.example:2222,other@[::1]:22"));
        assert!(!is_safe_ssh_jump("ok,-oProxyCommand=id"));
        assert!(!is_safe_ssh_jump("-oProxyCommand=id"));
        assert!(!is_safe_ssh_jump("a,,b"));
        assert!(!is_safe_ssh_jump("host%h"));
        assert!(!is_safe_ssh_jump("us er@host"));
        assert!(parse_bridge_uri("ssh://u@h?jump=ok,-oProxyCommand=id").is_err());
        assert!(parse_bridge_uri("ssh://u@h?jump=bastion").is_ok());
        assert!(parse_bridge_uri("ssh://u%25@h").is_err());
        assert!(parse_bridge_uri("ssh://u@h%25").is_err());
        assert!(parse_bridge_uri("ssh://u@h?key=/srv/keys/%d").is_err());
        assert!(parse_bridge_uri("ssh://-oProxyCommand@h").is_err());
    }

    #[test]
    fn legacy_ss_base64_with_slash_is_not_split() {
        // base64("aes-256-gcm:pa??ss>>word@example.com:8388") contains '/' characters.
        let payload = "aes-256-gcm:pa??ss>>word@example.com:8388";
        let encoded = B64_STD.encode(payload);
        assert!(encoded.contains('/'), "test needs a '/' in the base64: {encoded}");
        for uri in [format!("ss://{encoded}"), format!("ss://{encoded}#tag")] {
            match parse_bridge_uri(&uri) {
                Ok(BridgeTransport::ShadowsocksAead { host, port, password, .. }) => {
                    assert_eq!(host, "example.com");
                    assert_eq!(port, 8388);
                    assert_eq!(password, "pa??ss>>word");
                }
                other => panic!("legacy ss:// did not parse: {other:?}"),
            }
        }
    }

    #[test]
    fn connect_status_must_be_exactly_200() {
        assert!(connect_status_is_ok("HTTP/1.1 200 Connection established"));
        assert!(connect_status_is_ok("HTTP/1.0 200 OK"));
        assert!(connect_status_is_ok("HTTP/1.1 200"));
        assert!(!connect_status_is_ok("HTTP/1.1 407 Proxy Authentication Required 200"));
        assert!(!connect_status_is_ok("HTTP/1.1 2000 nope"));
        assert!(!connect_status_is_ok("HTTP/1.1 403 Forbidden (try 200)"));
        assert!(!connect_status_is_ok("ICY 200 OK"));
        assert!(!connect_status_is_ok(""));
    }

    #[test]
    fn connect_handshake_rejects_oversized_response() {
        struct Junk;
        impl Read for Junk {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                buf.fill(b'x');
                Ok(buf.len())
            }
        }
        impl Write for Junk {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let target = TargetAddr::Domain("example.com".into(), 443);
        assert!(http_connect_client_handshake(&mut Junk, "", "", &target).is_err());
    }

    #[test]
    fn ssh_failures_are_explained() {
        assert!(ssh_failure_message("Host key verification failed.\n", "x").contains("host key"));
        assert!(ssh_failure_message("user@h: Permission denied (publickey).", "x")
            .contains("rejected the key"));
        assert!(ssh_failure_message("Enter passphrase for key '/k':", "x").contains("passphrase"));
        assert!(ssh_failure_message("", "exit status: 255").contains("exit status: 255"));
        assert!(ssh_failure_message("weird failure\nmore", "x").contains("weird failure"));
    }

    #[test]
    fn corrupt_profiles_file_is_an_error_not_an_empty_list() {
        assert!(parse_bridge_profiles("{ not json").is_err());
        assert!(parse_bridge_profiles("{\"a\":1}").is_err());
        assert_eq!(parse_bridge_profiles("[]").unwrap().len(), 0);
        let ok = parse_bridge_profiles(
            r#"[{"id":"a","name":"n","uri":"tor://","enabled":false},{"id":"","name":"x","uri":"y"}]"#,
        )
        .unwrap();
        assert_eq!(ok.len(), 1);
        assert!(!ok[0].enabled);
    }

    #[test]
    fn strict_url_rejects_ambiguous_hosts() {
        assert!(strict_http_url("https://evil.example\\@localhost/").is_none());
        assert!(strict_http_url(&format!("https://{}@example.com/", "user:pw")).is_none());
        assert!(strict_http_url("https://exa mple.com/").is_none());
        assert!(strict_http_url("https://example.com/\u{7}").is_none());
        assert!(strict_http_url("javascript:alert(1)").is_none());
        assert!(strict_http_url("file:///etc/passwd").is_none());
        assert!(strict_http_url("https://").is_none());
        let u = strict_http_url("HTTPS://Example.COM:8443/a?b#c").unwrap();
        assert_eq!(u.host, "example.com");
        assert_eq!(u.origin(), "https://example.com:8443");
        let v6 = strict_http_url("http://[::1]:8080/x").unwrap();
        assert_eq!(v6.host, "::1");
        assert_eq!(v6.origin(), "http://[::1]:8080");
        // Scheme-default ports are the same origin as no port at all.
        let a = strict_http_url("https://example.com:443/x").unwrap();
        let b = strict_http_url("https://example.com/x").unwrap();
        assert_eq!(a.origin(), b.origin());
        assert_eq!(a.origin(), "https://example.com");
        let c = strict_http_url("http://localhost:80/").unwrap();
        assert_eq!(c.origin(), strict_http_url("http://localhost/").unwrap().origin());
        // A default port of the other scheme is not a default.
        assert_eq!(
            strict_http_url("https://example.com:80/").unwrap().origin(),
            "https://example.com:80"
        );
        assert_ne!(
            strict_http_url("http://example.com:443/").unwrap().origin(),
            "http://example.com"
        );
    }

    #[test]
    fn loopback_hosts_are_recognised_exactly() {
        let loopback_high = std::net::Ipv4Addr::new(127, 9, 9, 9).to_string();
        for h in ["localhost", "LOCALHOST", "127.0.0.1", &loopback_high, "::1", "[::1]", "::ffff:127.0.0.1", "app.localhost"] {
            assert!(is_loopback_host(h), "{h}");
        }
        let private_v4 = std::net::Ipv4Addr::new(10, 0, 0, 1).to_string();
        for h in ["127.0.0.1.evil.example", "localhost.evil.example", "example.com", &private_v4, "::2", ""] {
            assert!(!is_loopback_host(h), "{h}");
        }
        assert!(is_loopback_target_url("http://[::1]:8080/a"));
        assert!(is_loopback_target_url("http://127.0.0.1:1/"));
        assert!(!is_loopback_target_url("https://evil.example\\@localhost/"));
        assert!(!is_loopback_target_url("https://localhost@evil.example/"));
        assert!(!is_loopback_target_url("http://127.0.0.1@evil.example/"));
    }

    #[test]
    fn connect_tries_every_resolved_address() {
        // "localhost" resolves to ::1 and 127.0.0.1 on most hosts; only 127.0.0.1 listens.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepted = thread::spawn(move || listener.accept().is_ok());
        let stream = connect_host_port("localhost", port, Duration::from_secs(2));
        assert!(stream.is_ok(), "{:?}", stream.err());
        drop(stream);
        let _ = accepted.join();
    }

    #[test]
    fn relay_clock_counts_both_directions_and_half_close() {
        let clock = RelayClock::new();
        clock.touch();
        assert!(!clock.expired());
        clock.note_close();
        assert!(!clock.expired());
    }

    #[test]
    fn relay_copies_both_ways_and_honours_stop() {
        let echo = TcpListener::bind("127.0.0.1:0").unwrap();
        let echo_addr = echo.local_addr().unwrap();
        thread::spawn(move || {
            if let Ok((mut c, _)) = echo.accept() {
                let mut buf = [0u8; 64];
                while let Ok(n) = c.read(&mut buf) {
                    if n == 0 || c.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
            }
        });
        let relay_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let relay_addr = relay_listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_relay = stop.clone();
        let (client_tx, client_rx) = std::sync::mpsc::channel();
        let relay = thread::spawn(move || {
            let (client, _) = relay_listener.accept().unwrap();
            client_tx.send(client.try_clone().unwrap()).unwrap();
            let upstream = TcpStream::connect(echo_addr).unwrap();
            relay_two_tcp(client, upstream, &stop_relay).unwrap();
        });
        let mut app = TcpStream::connect(relay_addr).unwrap();
        app.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        app.write_all(b"ping").unwrap();
        let mut got = [0u8; 4];
        app.read_exact(&mut got).unwrap();
        assert_eq!(&got, b"ping");
        // Idle but open: the relay must keep waiting, then end when the bridge stops
        // (as `ProxyBridge::stop` does: the flag, then the registered client socket).
        thread::sleep(Duration::from_millis(1200));
        stop.store(true, Ordering::SeqCst);
        let _ = client_rx.recv().unwrap().shutdown(Shutdown::Both);
        let t0 = Instant::now();
        relay.join().unwrap();
        assert!(t0.elapsed() < Duration::from_secs(4));
    }

    #[test]
    fn parses_all_advanced_bridge_schemes() {
        let pin = "sha256/".to_string() + &B64_STD.encode([0x42u8; 32]);
        let s5 = parse_bridge_uri(&format!(
            "socks5s://{}:{}@proxy.example.com:1080?sni=edge.example.com&alpn=h2,http/1.1&pin={pin}",
            "alice", "s3cr3t"
        ))
        .expect("socks5s");
        match s5 {
            BridgeTransport::Socks5Tls(p) => {
                assert_eq!(p.host, "proxy.example.com");
                assert_eq!(p.port, 1080);
                assert_eq!(p.sni.as_deref(), Some("edge.example.com"));
                assert_eq!(p.alpn, vec!["h2", "http/1.1"]);
                assert_eq!(p.spki_pin_sha256, Some([0x42u8; 32]));
            }
            _ => panic!("expected Socks5Tls"),
        }

        let hp = parse_bridge_uri(&format!(
            "https-proxy://{}:{}@edge.example.com:443?sni=edge.example.com",
            "u", "p"
        ))
        .expect("https-proxy");
        assert!(matches!(hp, BridgeTransport::HttpsConnectTls(_)));

        let ss_b64 = format!(
            "ss://{}@ss.example.com:8388#HomeSS",
            B64_STD.encode("chacha20-ietf-poly1305:my-pass-word")
        );
        let ss = parse_bridge_uri(&ss_b64).expect("ss SIP002");
        assert!(matches!(
            ss,
            BridgeTransport::ShadowsocksAead {
                cipher: ShadowsocksCipher::ChaCha20IetfPoly1305,
                port: 8388,
                ..
            }
        ));

        let ssh = parse_bridge_uri(&format!(
            "ssh://{}@bastion.example.com:2222?key=/home/user/.ssh/id_ed25519&jump=gw",
            "alice"
        ))
        .expect("ssh");
        assert!(matches!(ssh, BridgeTransport::SshDynamic { port: 2222, .. }));
        // Option injection must fail
        assert!(parse_bridge_uri("ssh://-oProxyCommand=evil@host:22").is_err());
        assert!(parse_bridge_uri("ssh://user@-evilhost:22").is_err());
    }

    #[test]
    fn shadowsocks_aead_roundtrip_and_tamper_check() {
        for cipher in [
            ShadowsocksCipher::ChaCha20IetfPoly1305,
            ShadowsocksCipher::Aes256Gcm,
        ] {
            let mk = evp_bytes_to_key_32(b"test-password");
            let salt = [0xABu8; 32];
            let mut enc = SsAeadCipherState::new(cipher, &mk, &salt);
            let mut dec = SsAeadCipherState::new(cipher, &mk, &salt);
            let c1 = enc.seal_chunk(b"hello shadowsocks aead").unwrap();
            let c2 = enc.seal_chunk(b"second chunk").unwrap();
            assert_eq!(
                dec.read_chunk(&mut c1.as_slice()).unwrap().unwrap(),
                b"hello shadowsocks aead"
            );
            assert_eq!(
                dec.read_chunk(&mut c2.as_slice()).unwrap().unwrap(),
                b"second chunk"
            );
            let mut bad = enc.seal_chunk(b"tamper me").unwrap();
            bad[5] ^= 0x80;
            assert!(dec.read_chunk(&mut bad.as_slice()).is_err());
        }
    }

    #[test]
    fn singbox_bridge_starts_authenticates_and_cleans_up_config() {
        if !crate::singbox_sidecar::is_installed() {
            return;
        }
        let uri = "vless://11111111-2222-3333-4444-555555555555@198.51.100.10:443?security=reality&sni=www.cloudflare.com&pbk=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA&sid=0123abcd&flow=xtls-rprx-vision";
        let transport = parse_bridge_uri(uri).expect("parse vless reality");
        assert_eq!(transport.kind_label(), "VLESS");
        assert_eq!(transport.display_endpoint(), "198.51.100.10:443 (Reality)");
        assert_eq!(
            transport.probe_target(),
            Some(("198.51.100.10".to_string(), 443))
        );
        let handle = start_local_bridge(transport).expect("start sing-box local bridge");
        let cfg_paths: Vec<PathBuf> = handle
            .sidecar
            .cleanup_paths
            .lock()
            .unwrap()
            .clone();
        assert_eq!(cfg_paths.len(), 1);
        assert!(cfg_paths[0].is_file());
        // Verify loopback bridge rejects wrong session credentials.
        let mut s = TcpStream::connect_timeout(&handle.listen_addr, Duration::from_secs(1)).unwrap();
        s.write_all(&[0x05, 0x01, 0x02]).unwrap();
        let mut choice = [0u8; 2];
        s.read_exact(&mut choice).unwrap();
        assert_eq!(choice, [0x05, 0x02]);
        s.write_all(&[0x01, 0x03, b'b', b'a', b'd', 0x03, b'b', b'a', b'd']).unwrap();
        let mut auth = [0u8; 2];
        s.read_exact(&mut auth).unwrap();
        assert_eq!(auth, [0x01, 0x01]);
        handle.stop();
        assert!(!cfg_paths[0].exists(), "sing-box config must be deleted on stop");
    }

    /// Tests that change the app-wide route take turns.
    static ROUTE: Mutex<()> = Mutex::new(());

    #[test]
    fn live_loopback_advanced_proxy_suite_passes() {
        let _turn = ROUTE.lock().unwrap_or_else(|p| p.into_inner());
        let rep = run_advanced_proxy_self_test().expect("advanced proxy self-test");
        assert!(rep.all_passed(), "report failed: {rep:?}");
    }

    #[test]
    fn parse_spki_pin_accepts_hex_b64_and_rejects_bad_lengths() {
        let digest = [0x7Au8; 32];
        let b64 = format_spki_pin_b64(&digest);
        assert_eq!(parse_spki_pin(&b64), Some(digest));
        let hex = security::hex_encode(&digest);
        assert_eq!(parse_spki_pin(&hex), Some(digest));
        assert_eq!(parse_spki_pin(&format!("sha256:{hex}")), Some(digest));
        assert_eq!(parse_spki_pin("sha256/short"), None);
        assert_eq!(parse_spki_pin("deadbeef"), None);
    }

    #[test]
    fn parse_bridge_uri_supports_ipv6_and_plain_ss_userinfo() {
        let s5 = parse_bridge_uri("socks5s://[::1]:1080?sni=localhost").expect("ipv6 socks5s");
        match s5 {
            BridgeTransport::Socks5Tls(p) => {
                assert_eq!(p.host, "::1");
                assert_eq!(p.port, 1080);
            }
            _ => panic!("expected Socks5Tls"),
        }
        let ss = parse_bridge_uri("ss://aes-256-gcm:secretpass@198.51.100.9:443").expect("plain ss");
        assert!(matches!(
            ss,
            BridgeTransport::ShadowsocksAead {
                cipher: ShadowsocksCipher::Aes256Gcm,
                port: 443,
                ..
            }
        ));
    }

    #[test]
    fn parse_bridge_uri_rejects_unknown_scheme_and_weak_ss_cipher() {
        assert!(parse_bridge_uri("ftp://example.com:21").is_err());
        assert!(parse_bridge_uri("ss://rc4-md5:weak@192.0.2.4:8388").is_err());
        assert!(parse_bridge_uri("socks5s://:1080").is_err());
        assert!(parse_bridge_uri("https-proxy://example.com:99999").is_err());
    }

    #[test]
    fn ssh_uri_rejects_option_injection_in_key_and_jump() {
        assert!(parse_bridge_uri("ssh://alice@host:22?key=-oProxyCommand=id").is_err());
        assert!(parse_bridge_uri("ssh://alice@host:22?jump=-Jevil").is_err());
        assert!(parse_bridge_uri("ssh://alice@host:22?key=/tmp/key;rm").is_err());
        assert!(parse_bridge_uri(&format!(
            "ssh://{}@bastion.example.com:2222?jump=gw.example.com",
            "alice"
        ))
        .is_ok());
    }

    #[test]
    fn is_loopback_target_url_classifies_strictly() {
        assert!(is_loopback_target_url("http://127.0.0.1:8080/test"));
        assert!(is_loopback_target_url("https://localhost:8443/api"));
        assert!(is_loopback_target_url("http://[::1]:9000/"));
        assert!(!is_loopback_target_url("https://api.telegram.org/"));
        assert!(!is_loopback_target_url("https://127.0.0.1.evil.com/"));
    }

    #[test]
    fn egress_decision_enforces_kill_switch_and_loopback_bypass() {
        let _turn = ROUTE.lock().unwrap_or_else(|p| p.into_inner());
        shutdown_active_bridge();
        sync_active_tdlib_proxy(None);
        set_kill_switch_override(Some(true));
        assert!(matches!(
            egress_decision_for_url("https://api.example.com/v1", true),
            EgressDecision::BlockedByKillSwitch(_)
        ));
        assert!(matches!(
            egress_decision_for_url("http://127.0.0.1:8080/local", true),
            EgressDecision::AllowDirect
        ));
        assert!(matches!(
            egress_decision_for_url("http://127.0.0.1:8080/local", false),
            EgressDecision::BlockedByKillSwitch(_)
        ));
        assert!(curl_proxy_config_stanza("https://api.example.com/v1").is_err());
        set_kill_switch_override(None);
    }

    #[test]
    fn no_web_request_before_the_route_is_known() {
        let _turn = ROUTE.lock().unwrap_or_else(|p| p.into_inner());
        set_kill_switch_override(Some(false));
        let decide = |url| egress_decision_for_url(url, true);
        forget_web_route();
        assert!(matches!(decide("https://webapp.example.com/"), EgressDecision::BlockedByKillSwitch(_)));
        assert_eq!(decide("http://127.0.0.1:8080/local"), EgressDecision::AllowDirect);
        sync_active_tdlib_proxy(None);
        assert_eq!(decide("https://webapp.example.com/"), EgressDecision::AllowDirect);
        set_kill_switch_override(None);
    }

    /// Mini Apps, maps and GIF sources never leave a bridge for a direct connection on their
    /// own: not after another account was on screen, and not while the bridge restarts.
    #[test]
    fn web_traffic_stays_on_the_bridge() {
        let _turn = ROUTE.lock().unwrap_or_else(|p| p.into_inner());
        set_kill_switch_override(Some(false));
        let decide = || egress_decision_for_url("https://webapp.example.com/", false);
        let uri = format!("ss://chacha20-ietf-poly1305:{}@192.0.2.1:8388", "pw");
        let bridge = activate_bridge_transport(parse_bridge_uri(&uri).unwrap()).unwrap();
        let entry = tdlib::types::AddedProxy {
            id: 1,
            comment: String::new(),
            last_used_date: 0,
            is_enabled: true,
            proxy: crate::proxy_manager::bridge_proxy(&bridge),
        };
        let through_bridge = decide();
        let port = format!("@127.0.0.1:{}", bridge.listen_addr.port());
        assert!(matches!(&through_bridge, EgressDecision::UseProxy(uri) if uri.ends_with(&port)));

        // Another account, connected directly, is shown and left again.
        sync_active_tdlib_proxy(None);
        assert_eq!(decide(), EgressDecision::AllowDirect);
        sync_active_tdlib_proxy(Some(&entry));
        assert_eq!(decide(), through_bridge);

        // Tor stops before its replacement is ready.
        shutdown_active_bridge();
        assert_eq!(decide(), through_bridge);

        sync_active_tdlib_proxy(None);
        set_kill_switch_override(None);
    }

    /// An ssh, sing-box or tor that ended must not count as the running bridge, or nothing
    /// would ever start it again.
    #[test]
    fn a_bridge_whose_program_ended_is_not_running() {
        let child = std::process::Command::new("true").spawn().unwrap();
        let shared: crate::tor_sidecar::SharedChild = Arc::new(Mutex::new(Some(child)));
        let sidecar = SidecarCleanup::new(Some(shared), Vec::new());
        let deadline = Instant::now() + Duration::from_secs(5);
        while !sidecar.has_exited() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(sidecar.has_exited());
        // A transport that needs no program is alive as long as it is published.
        assert!(!SidecarCleanup::new(None, Vec::new()).has_exited());
    }

    #[test]
    fn select_failover_candidate_switches_when_current_down() {
        let live_listener = TcpListener::bind("127.0.0.1:0").expect("bind live");
        let live_port = live_listener.local_addr().unwrap().port();
        let dead_port = DEAD_TEST_PORT;

        let candidates = vec![
            PoolCandidate { id: "dead".into(), host: "127.0.0.1".into(), port: dead_port },
            PoolCandidate { id: "live".into(), host: "127.0.0.1".into(), port: live_port },
        ];
        let chosen = select_failover_candidate(&candidates, Some("dead"), Duration::from_millis(250))
            .expect("failover to live");
        assert_eq!(chosen.id, "live");
        assert!(chosen.rtt_ms.is_some());
        drop(live_listener);
    }

    #[test]
    fn bridge_transport_display_redacts_secrets() {
        let t = parse_bridge_uri(&format!(
            "socks5s://{}:{}@edge.example.com:1080",
            "alice", "SUPER_SECRET_PASS"
        ))
        .unwrap();
        let summary = t.display_endpoint();
        assert!(summary.contains("edge.example.com:1080"));
        assert!(!summary.contains("SUPER_SECRET_PASS"));

        let ss = parse_bridge_uri(&format!(
            "ss://chacha20-ietf-poly1305:{}@ss.example.com:8388",
            "TOP_SECRET_SS"
        ))
        .unwrap();
        let ss_sum = ss.display_endpoint();
        assert!(ss_sum.contains("ss.example.com:8388"));
        assert!(!ss_sum.contains("TOP_SECRET_SS"));
    }

    #[test]
    fn evp_bytes_to_key_is_deterministic_and_32_bytes() {
        let k1 = evp_bytes_to_key_32(b"norvi-ss-password");
        let k2 = evp_bytes_to_key_32(b"norvi-ss-password");
        let k3 = evp_bytes_to_key_32(b"other-password");
        assert_eq!(k1, k2);
        assert_ne!(k1, k3);
    }

    #[test]
    fn sidecar_probe_completes_without_panic() {
        let status = probe_optional_sidecars();
        let summary = status.summary_line();
        assert!(!summary.is_empty());
    }

    #[test]
    fn tor_uris_pick_own_instance_external_listener_or_bridges() {
        assert_eq!(
            parse_bridge_uri("tor://").unwrap(),
            BridgeTransport::TorManaged { bridges: vec![] }
        );
        assert_eq!(
            parse_bridge_uri("tor://127.0.0.1:9150").unwrap(),
            BridgeTransport::TorSocks {
                host: "127.0.0.1".to_string(),
                port: 9150
            }
        );
        let BridgeTransport::TorManaged { bridges } =
            parse_bridge_uri("tor://?transport=snowflake").unwrap()
        else {
            panic!("snowflake transport not managed");
        };
        assert!(!bridges.is_empty() && bridges.iter().all(|b| b.starts_with("snowflake ")));
        let own = parse_bridge_uri(
            "tor://?bridge=obfs4%20192.0.2.4:443%20FP%20cert=a+b/c%20iat-mode=0&bridge=198.51.100.8:9001%20FP2",
        )
        .unwrap();
        assert_eq!(
            own,
            BridgeTransport::TorManaged {
                bridges: vec![
                    "obfs4 192.0.2.4:443 FP cert=a+b/c iat-mode=0".to_string(),
                    "198.51.100.8:9001 FP2".to_string(),
                ]
            }
        );
        // The display never shows bridge lines (their certs are semi-secret).
        assert_eq!(
            own.display_endpoint(),
            "Messenger's own Tor · 2 bridges (obfs4, relay)"
        );
        assert!(own.probe_target().is_none());
        // A percent-encoded newline must not reach the torrc.
        assert!(parse_bridge_uri("tor://?bridge=192.0.2.4:443%0AControlPort%209051").is_err());
        assert!(parse_bridge_uri("tor://?transport=meek-azure").is_err());
    }

    #[test]
    fn webkit_proxy_uri_translates_socks5h_to_socks5() {
        assert_eq!(
            webkit_proxy_uri("socks5h://u:p@127.0.0.1:33753"),
            "socks5://u:p@127.0.0.1:33753"
        );
        assert_eq!(
            webkit_proxy_uri("SOCKS5H://127.0.0.1:9050"),
            "socks5://127.0.0.1:9050"
        );
        assert_eq!(
            webkit_proxy_uri("socks5://127.0.0.1:1080"),
            "socks5://127.0.0.1:1080"
        );
        let auth = ["user", "pass"].join(":");
        let http_with_auth = format!("{}://{auth}@127.0.0.1:8080", "http");
        assert_eq!(webkit_proxy_uri(&http_with_auth), http_with_auth);
        assert!(
            gtk::gio::Proxy::default_for_protocol("socks5").is_some(),
            "GLib GIO must support socks5 for WebKitGTK Mini Apps"
        );
    }

    #[test]
    fn tls_provider_enables_post_quantum_x25519mlkem768_key_exchange() {
        let provider = rustls::crypto::aws_lc_rs::default_provider();
        assert_eq!(
            provider.kx_groups.first().map(|g| g.name()),
            Some(rustls::NamedGroup::X25519MLKEM768),
            "aws-lc-rs provider must prefer X25519MLKEM768 first for TLS 1.3"
        );
        let cfg = build_tls_client_config(&TlsTransportParams {
            host: "127.0.0.1".into(),
            port: 443,
            username: String::new(),
            password: String::new(),
            sni: Some("example.com".into()),
            alpn: vec![],
            spki_pin_sha256: None,
        })
        .expect("build TLS client config with aws-lc-rs");
        assert_eq!(
            cfg.crypto_provider().kx_groups.first().map(|g| g.name()),
            Some(rustls::NamedGroup::X25519MLKEM768),
            "ClientConfig must prefer X25519MLKEM768 key exchange"
        );
    }

    /// Live, run by hand: switching from one managed Tor to another (plain to
    /// Snowflake) must not trip over the first instance's data-directory lock.
    #[test]
    #[ignore = "needs tor and the network"]
    fn live_switch_between_managed_tor_profiles() {
        if std::env::var_os("MESSENGER_TOR_SWITCH_TEST").is_none() {
            return;
        }
        let first = activate_bridge_transport(parse_bridge_uri("tor://").unwrap()).unwrap();
        assert!(first.managed_tor);
        let second = start_replacement_bridge(
            parse_bridge_uri("tor://?transport=snowflake").unwrap(),
            None,
        )
        .unwrap();
        publish_bridge(second.clone()).unwrap();
        assert!(second.managed_tor);
        assert_eq!(
            active_bridge_handle().map(|b| b.listen_addr.port()),
            Some(second.listen_addr.port())
        );
        // The second Tor answers SOCKS5 through the bridge.
        let mut s = TcpStream::connect(second.listen_addr).unwrap();
        s.write_all(&[0x05, 0x01, 0x02]).unwrap();
        let mut reply = [0u8; 2];
        s.read_exact(&mut reply).unwrap();
        assert_eq!(reply, [0x05, 0x02]);
        shutdown_active_bridge();
    }

    /// Live proof, run by hand: starts Messenger's own Tor and the loopback
    /// bridge in front of it, writes the bridge's address and login to
    /// `MESSENGER_TOR_PROOF_OUT` and keeps both running for
    /// `MESSENGER_TOR_PROOF_HOLD_SECS` so TDLib can be pointed at it.
    /// `MESSENGER_TOR_PROOF_URI` picks the bridge (default `tor://`).
    #[test]
    #[ignore = "needs tor and the network"]
    fn live_managed_tor_bridge_for_tdlib() {
        let Ok(out) = std::env::var("MESSENGER_TOR_PROOF_OUT") else {
            return;
        };
        let uri = std::env::var("MESSENGER_TOR_PROOF_URI").unwrap_or_else(|_| "tor://".into());
        let hold: u64 = std::env::var("MESSENGER_TOR_PROOF_HOLD_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(60);
        let started = Instant::now();
        let handle = start_local_bridge(parse_bridge_uri(&uri).unwrap()).unwrap();
        let info = json!({
            "uri": uri,
            "port": handle.listen_addr.port(),
            "username": handle.session_user,
            "password": handle.session_pass,
            "label": handle.transport_label,
            "endpoint": handle.display_endpoint,
            "bootstrap_secs": started.elapsed().as_secs_f64(),
        });
        utils::write_private_file_atomic(std::path::Path::new(&out), info.to_string().as_bytes())
            .unwrap();
        thread::sleep(Duration::from_secs(hold));
        handle.stop();
    }
}
