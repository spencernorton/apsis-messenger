//! Proxy management: environment/URL parsing, the Add/Edit proxy editor,
//! a quick-import dialog, and a pure-Rust loopback proxy self-test harness.
//!
//! Passwords and MTProto secrets are never logged here.

#[cfg(any(test, feature = "qa"))]
use std::io::Read;
#[cfg(any(test, feature = "qa"))]
use std::io::Write;
#[cfg(any(test, feature = "qa"))]
use std::net::Shutdown;
#[cfg(any(test, feature = "qa"))]
use std::net::SocketAddr;
#[cfg(any(test, feature = "qa"))]
use std::net::TcpListener;
#[cfg(any(test, feature = "qa"))]
use std::net::TcpStream;
#[cfg(any(test, feature = "qa"))]
use std::net::ToSocketAddrs;
#[cfg(any(test, feature = "qa"))]
use std::sync::atomic::AtomicBool;
#[cfg(any(test, feature = "qa"))]
use std::sync::atomic::Ordering;
#[cfg(any(test, feature = "qa"))]
use std::sync::Arc;
#[cfg(any(test, feature = "qa"))]
use std::time::Duration;

#[cfg(any(test, feature = "qa"))]
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use base64::engine::general_purpose::URL_SAFE as BASE64_URL_SAFE;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as BASE64_URL_SAFE_NO_PAD;
use base64::Engine;
use gettextrs::gettext;

use crate::proxy_links::parse_proxy_uri;
use crate::proxy_links::ParsedProxyLink;

// ---------------------------------------------------------------------------
// Proxy spec parsing (Telegram links + standard proxy URLs + environment)
// ---------------------------------------------------------------------------

/// Parse any user-supplied proxy specification.
///
/// First tries Telegram deep links (`tg://proxy`, `tg://socks`,
/// `https://t.me/proxy`, `https://t.me/socks`) via
/// [`crate::proxy_links::parse_proxy_uri`], then standard proxy URLs:
/// `socks5://`, `socks5h://`, `http://` with optional
/// percent-encoded `user[:password]@` userinfo and IPv6 literal hosts.
pub(crate) fn parse_proxy_spec(input: &str) -> Option<ParsedProxyLink> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(link) = parse_proxy_uri(trimmed) {
        return Some(link);
    }
    parse_standard_proxy_url(trimmed)
}

fn parse_standard_proxy_url(input: &str) -> Option<ParsedProxyLink> {
    let (scheme, rest) = input.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    let (is_socks, default_port) = match scheme.as_str() {
        "socks5" | "socks5h" => (true, 1080),
        "http" => (false, 8080),
        // `https://` would be a TLS-wrapped proxy, which TDLib's HTTP proxy is not; treating
        // it as cleartext HTTP would send credentials unencrypted. Use the encrypted bridge
        // (`https-proxy://`) for that.
        _ => return None,
    };

    // Authority ends at the first path/query/fragment delimiter.
    let authority = rest
        .split(['/', '?', '#'])
        .next()
        .filter(|authority| !authority.is_empty())?;

    // The last '@' separates userinfo from host so passwords containing a
    // literal '@' (or percent-encoded as %40) still parse.
    let (userinfo, host_port) = match authority.rfind('@') {
        Some(at) => (&authority[..at], &authority[at + 1..]),
        None => ("", authority),
    };
    if host_port.is_empty() {
        return None;
    }
    let (raw_user, raw_password) = match userinfo.split_once(':') {
        Some((user, password)) => (user, password),
        None => (userinfo, ""),
    };
    let username = percent_decode_strict(raw_user);
    let decoded_pass = percent_decode_strict(raw_password);

    let (server, port) = parse_host_port(host_port, default_port)?;
    if server.is_empty() || !(1..=65535).contains(&port) {
        return None;
    }

    let (proxy_type, kind_label) = if is_socks {
        (
            tdlib::enums::ProxyType::Socks5(tdlib::types::ProxyTypeSocks5 {
                username,
                password: decoded_pass,
            }),
            "SOCKS5".to_string(),
        )
    } else {
        (
            tdlib::enums::ProxyType::Http(tdlib::types::ProxyTypeHttp {
                username,
                password: decoded_pass,
                http_only: false,
            }),
            "HTTP".to_string(),
        )
    };

    Some(ParsedProxyLink {
        server,
        port,
        proxy_type,
        kind_label,
    })
}

fn parse_host_port(host_port: &str, default_port: i32) -> Option<(String, i32)> {
    if let Some(after_bracket) = host_port.strip_prefix('[') {
        // IPv6 literal: [::1]:1080 or [::1]
        let (host, suffix) = after_bracket.split_once(']')?;
        if host.is_empty() {
            return None;
        }
        let port = match suffix {
            "" => default_port,
            _ => suffix.strip_prefix(':')?.parse().ok()?,
        };
        return Some((host.to_string(), port));
    }
    match host_port.rsplit_once(':') {
        Some((host, port)) if !host.contains(':') => {
            Some((percent_decode_strict(host), port.parse().ok()?))
        }
        Some(_) => None,
        None => Some((percent_decode_strict(host_port), default_port)),
    }
}

/// Percent-decode without treating '+' as a space (correct for URL
/// userinfo and host parts, unlike query-string decoding).
fn percent_decode_strict(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut decoded: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = hex_value(bytes[i + 1]);
            let lo = hex_value(bytes[i + 2]);
            if let (Some(hi), Some(lo)) = (hi, lo) {
                decoded.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        decoded.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Environment variables inspected by [`detect_system_env_proxy`], in order.
#[cfg(any(test, feature = "qa"))]
const ENV_PROXY_VARS: &[&str] = &[
    "ALL_PROXY",
    "all_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
];

/// Detect a proxy configured through the conventional environment variables.
///
/// Returns the variable name together with the parsed proxy. The raw value
/// (which may embed a password) is never logged.
#[cfg(any(test, feature = "qa"))]
pub(crate) fn detect_system_env_proxy() -> Option<(String, ParsedProxyLink)> {
    for name in ENV_PROXY_VARS {
        let Ok(value) = std::env::var(name) else {
            continue;
        };
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        if let Some(parsed) = parse_proxy_spec(value) {
            log::debug!(
                "Detected {} proxy from environment variable {name}: {}:{}",
                parsed.kind_label,
                parsed.server,
                parsed.port
            );
            return Some(((*name).to_string(), parsed));
        }
    }
    None
}

// ---------------------------------------------------------------------------
// MTProto secret validation
// ---------------------------------------------------------------------------

/// Validate an MTProto proxy secret.
///
/// Accepted forms: 32 hex characters (standard), `dd` + 32 hex characters
/// (random padding), `ee` + hex (fake-TLS, even length of at least 36 hex
/// characters), or a URL-safe base64 fake-TLS secret decoding to at least
/// 17 bytes whose first byte is `0xee`.
pub(crate) fn validate_mtproto_secret(secret: &str) -> Result<(), String> {
    let trimmed = secret.trim();
    if trimmed.is_empty() {
        return Err(gettext(
            "MTProto secret is empty. Paste the hex or base64 secret from your proxy provider.",
        ));
    }
    let hint = || {
        gettext(
            "Invalid MTProto secret. Use 32 hex characters, dd + 32 hex characters, \
             ee + hex for fake-TLS, or a base64 fake-TLS secret.",
        )
    };

    if trimmed.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        let lower = trimmed.to_ascii_lowercase();
        let len = trimmed.len();
        if len == 32 {
            return Ok(());
        }
        if len == 34 && lower.starts_with("dd") {
            return Ok(());
        }
        if len >= 36 && len % 2 == 0 && lower.starts_with("ee") {
            return Ok(());
        }
        // Fall through: an all-hex string could still be a (degenerate)
        // base64 fake-TLS secret, so try that before rejecting it.
    }

    let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    for engine in [&BASE64_URL_SAFE_NO_PAD, &BASE64_URL_SAFE] {
        if let Ok(bytes) = engine.decode(&compact) {
            if bytes.len() >= 17 && bytes.first() == Some(&0xee) {
                return Ok(());
            }
        }
    }

    Err(hint())
}

// ---------------------------------------------------------------------------
// Adding a proxy
// ---------------------------------------------------------------------------

/// Adds a proxy without a comment to TDLib's list, enabling it when `enable`.
pub(crate) async fn add_proxy(
    server: String,
    port: i32,
    enable: bool,
    r#type: tdlib::enums::ProxyType,
    client_id: i32,
) -> Result<tdlib::enums::AddedProxy, tdlib::types::Error> {
    let proxy = tdlib::types::Proxy {
        server,
        port,
        r#type,
    };
    if enable {
        note_proxy_selection();
    }
    let result = tdlib::functions::add_proxy(proxy, enable, String::new(), client_id).await;
    if enable && result.is_ok() {
        // The proxy is the route now; a bridge that was the route stops.
        crate::proxy_bridge::clear_active_proxy();
        crate::connection::reconcile(client_id).await;
    }
    result
}

// ---------------------------------------------------------------------------
// Embedded live loopback proxy verification harness
// ---------------------------------------------------------------------------

#[cfg(any(test, feature = "qa"))]
const SELF_TEST_USER: &str = "qa_user";
#[cfg(any(test, feature = "qa"))]
const SELF_TEST_PASS: &str = "qa_pass";
#[cfg(any(test, feature = "qa"))]
const SELF_TEST_PAYLOAD: &[u8] = b"messenger-proxy-self-test-payload";
#[cfg(any(test, feature = "qa"))]
const SELF_TEST_TIMEOUT: Duration = Duration::from_secs(2);

/// Run a live, fully loopback proxy protocol verification.
///
/// Spins up an ephemeral TCP echo target plus real RFC 1928/1929 SOCKS5 and
/// HTTP CONNECT proxy servers on `127.0.0.1:0`, then drives real client
/// handshakes through them. Also exercises the env/URL proxy parser and the
/// MTProto secret validator. Every server thread is shut down and joined
/// before this returns.
#[cfg(any(test, feature = "qa"))]
pub(crate) fn run_local_proxy_self_test() -> serde_json::Value {
    let env_proxy_parser_ok = self_test_env_parser_ok();
    let mtproto_validator_ok = self_test_mtproto_validator_ok();

    let mut socks5_noauth_ok = false;
    let mut socks5_auth_ok = false;
    let mut socks5_bad_auth_rejected = false;
    let mut http_connect_ok = false;
    let mut http_bad_auth_407_ok = false;

    if let Some((echo_addr, echo_stop, echo_handle)) = spawn_loopback_server(handle_echo_conn) {
        if let Some((socks_addr, socks_stop, socks_handle)) =
            spawn_loopback_server(handle_socks5_conn)
        {
            socks5_noauth_ok =
                socks5_roundtrip(socks_addr, echo_addr, None) == Ok(true);
            socks5_auth_ok = socks5_roundtrip(
                socks_addr,
                echo_addr,
                Some((SELF_TEST_USER, SELF_TEST_PASS)),
            ) == Ok(true);
            socks5_bad_auth_rejected = matches!(
                socks5_connect(
                    socks_addr,
                    echo_addr,
                    Some((SELF_TEST_USER, "wrong-password")),
                ),
                Err(ref message) if message.contains("auth status 1")
            );
            socks_stop.store(true, Ordering::SeqCst);
            let _ = socks_handle.join();
        }

        if let Some((http_addr, http_stop, http_handle)) =
            spawn_loopback_server(handle_http_conn)
        {
            http_connect_ok = http_roundtrip(
                http_addr,
                echo_addr,
                Some((SELF_TEST_USER, SELF_TEST_PASS)),
            ) == Ok(true);
            http_bad_auth_407_ok = matches!(
                http_connect(http_addr, echo_addr, None),
                Err(ref message) if message.contains("407")
            ) && matches!(
                http_connect(http_addr, echo_addr, Some((SELF_TEST_USER, "wrong"))),
                Err(ref message) if message.contains("407")
            );
            http_stop.store(true, Ordering::SeqCst);
            let _ = http_handle.join();
        }

        echo_stop.store(true, Ordering::SeqCst);
        let _ = echo_handle.join();
    }

    let passed = socks5_noauth_ok
        && socks5_auth_ok
        && socks5_bad_auth_rejected
        && http_connect_ok
        && http_bad_auth_407_ok
        && env_proxy_parser_ok
        && mtproto_validator_ok;

    serde_json::json!({
        "passed": passed,
        "socks5_noauth_ok": socks5_noauth_ok,
        "socks5_auth_ok": socks5_auth_ok,
        "socks5_bad_auth_rejected": socks5_bad_auth_rejected,
        "http_connect_ok": http_connect_ok,
        "http_bad_auth_407_ok": http_bad_auth_407_ok,
        "env_proxy_parser_ok": env_proxy_parser_ok,
        "mtproto_validator_ok": mtproto_validator_ok,
    })
}

#[cfg(any(test, feature = "qa"))]
fn self_test_env_parser_ok() -> bool {
    // Never mutate the real process environment here (cargo tests run in
    // parallel); validate the parser detect_system_env_proxy feeds on.
    let socks_auth = parse_proxy_spec("socks5://qa_user:qa_pass@127.0.0.1:1080");
    let socks_auth_ok = matches!(
        &socks_auth,
        Some(link)
            if link.server == "127.0.0.1"
                && link.port == 1080
                && link.kind_label == "SOCKS5"
                && matches!(
                    &link.proxy_type,
                    tdlib::enums::ProxyType::Socks5(data)
                        if data.username == SELF_TEST_USER && data.password == SELF_TEST_PASS
                )
    );
    let http_ok = matches!(
        parse_proxy_spec("http://127.0.0.1:8080"),
        Some(ref link) if link.kind_label == "HTTP" && link.port == 8080
    );
    let ipv6_ok = matches!(
        parse_proxy_spec("socks5://[::1]:1080"),
        Some(ref link) if link.server == "::1" && link.port == 1080
    );
    let percent_uri = format!(
        "socks5://{}:{}@proxy.example:1080",
        "user%40corp", "p%40ss%3Aword"
    );
    let percent_ok = matches!(
        parse_proxy_spec(&percent_uri),
        Some(ref link) if matches!(
            &link.proxy_type,
            tdlib::enums::ProxyType::Socks5(data)
                if data.username == "user@corp" && data.password == "p@ss:word"
        )
    );
    let telegram_ok =
        parse_proxy_spec("tg://socks?server=127.0.0.1&port=1080&user=u&pass=p").is_some();
    // Must not panic regardless of the ambient environment.
    let _ = detect_system_env_proxy();

    socks_auth_ok && http_ok && ipv6_ok && percent_ok && telegram_ok
}

#[cfg(any(test, feature = "qa"))]
fn self_test_mtproto_validator_ok() -> bool {
    let hex32 = "0123456789abcdef".repeat(2);
    let dd = format!("dd{hex32}");
    let ee = format!("ee{}abcd", "0123456789abcdef".repeat(2));
    let mut tls_bytes = vec![0xee_u8];
    tls_bytes.extend(0_u8..16);
    tls_bytes.extend_from_slice(b"example.com");
    let base64_tls = BASE64_URL_SAFE_NO_PAD.encode(&tls_bytes);

    validate_mtproto_secret(&hex32).is_ok()
        && validate_mtproto_secret(&dd).is_ok()
        && validate_mtproto_secret(&ee).is_ok()
        && validate_mtproto_secret(&base64_tls).is_ok()
        && validate_mtproto_secret("").is_err()
        && validate_mtproto_secret("not-a-secret").is_err()
        && validate_mtproto_secret(&"ab".repeat(17)).is_err()
}

#[cfg(any(test, feature = "qa"))]
type LoopbackServer = (
    SocketAddr,
    Arc<AtomicBool>,
    std::thread::JoinHandle<()>,
);

/// Bind an ephemeral loopback listener and serve connections sequentially
/// on a background thread until `stop` is set (polled every few ms).
#[cfg(any(test, feature = "qa"))]
fn spawn_loopback_server(
    handler: fn(TcpStream),
) -> Option<LoopbackServer> {
    let listener = TcpListener::bind("127.0.0.1:0").ok()?;
    let addr = listener.local_addr().ok()?;
    listener.set_nonblocking(true).ok()?;
    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = stop.clone();
    let handle = std::thread::spawn(move || {
        while !stop_flag.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((stream, _)) => handler(stream),
                Err(ref error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
    });
    Some((addr, stop, handle))
}

#[cfg(any(test, feature = "qa"))]
fn configure_self_test_stream(stream: &TcpStream) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(SELF_TEST_TIMEOUT));
    let _ = stream.set_write_timeout(Some(SELF_TEST_TIMEOUT));
    let _ = stream.set_nodelay(true);
}

#[cfg(any(test, feature = "qa"))]
fn connect_self_test_target(host: &str, port: u16) -> Option<TcpStream> {
    let addr = (host, port).to_socket_addrs().ok()?.next()?;
    let stream = TcpStream::connect_timeout(&addr, SELF_TEST_TIMEOUT).ok()?;
    configure_self_test_stream(&stream);
    Some(stream)
}

/// Relay in request/response steps (enough for the echo roundtrips and
/// deadlock-free for the small fixed payload used here).
#[cfg(any(test, feature = "qa"))]
fn relay_self_test_streams(client: &mut TcpStream, target: &mut TcpStream, initial: &[u8]) {
    if !initial.is_empty() && target.write_all(initial).is_err() {
        return;
    }
    let mut buffer = [0_u8; 4096];
    loop {
        match client.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                if target.write_all(&buffer[..read]).is_err() {
                    break;
                }
            }
        }
        match target.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                if client.write_all(&buffer[..read]).is_err() {
                    break;
                }
            }
        }
    }
    let _ = client.shutdown(Shutdown::Both);
    let _ = target.shutdown(Shutdown::Both);
}

#[cfg(any(test, feature = "qa"))]
fn handle_echo_conn(mut stream: TcpStream) {
    configure_self_test_stream(&stream);
    let mut buffer = [0_u8; 4096];
    loop {
        match stream.read(&mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                if stream.write_all(&buffer[..read]).is_err() {
                    break;
                }
            }
        }
    }
    let _ = stream.shutdown(Shutdown::Both);
}

/// Minimal but real RFC 1928 SOCKS5 + RFC 1929 username/password server.
/// Username/password is preferred when offered; No-Auth is honored when it
/// is the only method offered. CONNECT relays to the requested target.
#[cfg(any(test, feature = "qa"))]
fn handle_socks5_conn(mut stream: TcpStream) {
    configure_self_test_stream(&stream);

    let mut greeting = [0_u8; 2];
    if stream.read_exact(&mut greeting).is_err() || greeting[0] != 0x05 {
        return;
    }
    let mut methods = vec![0_u8; greeting[1] as usize];
    if stream.read_exact(&mut methods).is_err() {
        return;
    }
    let method = if methods.contains(&0x02) {
        0x02
    } else if methods.contains(&0x00) {
        0x00
    } else {
        0xff
    };
    if stream.write_all(&[0x05, method]).is_err() || method == 0xff {
        return;
    }

    if method == 0x02 {
        let mut auth_header = [0_u8; 2];
        if stream.read_exact(&mut auth_header).is_err() || auth_header[0] != 0x01 {
            return;
        }
        let mut username = vec![0_u8; auth_header[1] as usize];
        if stream.read_exact(&mut username).is_err() {
            return;
        }
        let mut password_len = [0_u8; 1];
        if stream.read_exact(&mut password_len).is_err() {
            return;
        }
        let mut password = vec![0_u8; password_len[0] as usize];
        if stream.read_exact(&mut password).is_err() {
            return;
        }
        let authenticated =
            username == SELF_TEST_USER.as_bytes() && password == SELF_TEST_PASS.as_bytes();
        // RFC 1929: status 0x00 = success, any other value = failure.
        let _ = stream.write_all(&[0x01, if authenticated { 0x00 } else { 0x01 }]);
        if !authenticated {
            return;
        }
    }

    let mut request = [0_u8; 4];
    if stream.read_exact(&mut request).is_err() || request[0] != 0x05 {
        return;
    }
    if request[1] != 0x01 {
        let _ = stream.write_all(&[0x05, 0x07, 0x00, 0x01, 0, 0, 0, 0, 0, 0]);
        return;
    }
    let host = match request[3] {
        0x01 => {
            let mut ip = [0_u8; 4];
            if stream.read_exact(&mut ip).is_err() {
                return;
            }
            std::net::Ipv4Addr::from(ip).to_string()
        }
        0x03 => {
            let mut len = [0_u8; 1];
            if stream.read_exact(&mut len).is_err() {
                return;
            }
            let mut domain = vec![0_u8; len[0] as usize];
            if stream.read_exact(&mut domain).is_err() {
                return;
            }
            String::from_utf8_lossy(&domain).into_owned()
        }
        0x04 => {
            let mut ip = [0_u8; 16];
            if stream.read_exact(&mut ip).is_err() {
                return;
            }
            std::net::Ipv6Addr::from(ip).to_string()
        }
        _ => {
            let _ = stream.write_all(&[0x05, 0x08, 0x00, 0x01, 0, 0, 0, 0, 0, 0]);
            return;
        }
    };
    let mut port_bytes = [0_u8; 2];
    if stream.read_exact(&mut port_bytes).is_err() {
        return;
    }
    let port = u16::from_be_bytes(port_bytes);

    match connect_self_test_target(&host, port) {
        Some(mut target) => {
            if stream
                .write_all(&[0x05, 0x00, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                .is_ok()
            {
                relay_self_test_streams(&mut stream, &mut target, &[]);
            }
        }
        None => {
            let _ = stream.write_all(&[0x05, 0x05, 0x00, 0x01, 0, 0, 0, 0, 0, 0]);
        }
    }
}

#[cfg(any(test, feature = "qa"))]
fn socks5_connect(
    proxy: SocketAddr,
    target: SocketAddr,
    auth: Option<(&str, &str)>,
) -> Result<TcpStream, String> {
    let mut stream = TcpStream::connect_timeout(&proxy, SELF_TEST_TIMEOUT)
        .map_err(|error| format!("connect to SOCKS5 proxy failed: {error}"))?;
    configure_self_test_stream(&stream);

    let greeting: &[u8] = if auth.is_some() {
        &[0x05, 0x01, 0x02]
    } else {
        &[0x05, 0x01, 0x00]
    };
    stream
        .write_all(greeting)
        .map_err(|error| format!("SOCKS5 greeting failed: {error}"))?;
    let mut selection = [0_u8; 2];
    stream
        .read_exact(&mut selection)
        .map_err(|error| format!("SOCKS5 method selection failed: {error}"))?;
    if selection[0] != 0x05 {
        return Err(format!("bad SOCKS5 version {}", selection[0]));
    }

    match (selection[1], auth) {
        (0x00, None) => {}
        (0x02, Some((username, password))) => {
            let mut credentials = vec![0x01, username.len() as u8];
            credentials.extend_from_slice(username.as_bytes());
            credentials.push(password.len() as u8);
            credentials.extend_from_slice(password.as_bytes());
            stream
                .write_all(&credentials)
                .map_err(|error| format!("SOCKS5 auth failed: {error}"))?;
            let mut auth_reply = [0_u8; 2];
            stream
                .read_exact(&mut auth_reply)
                .map_err(|error| format!("SOCKS5 auth reply failed: {error}"))?;
            if auth_reply[1] != 0x00 {
                return Err(format!("SOCKS5 auth status {}", auth_reply[1]));
            }
        }
        (method, _) => return Err(format!("unexpected SOCKS5 method {method}")),
    }

    let SocketAddr::V4(target_v4) = target else {
        return Err("self-test target must be IPv4".to_string());
    };
    let mut request = vec![0x05, 0x01, 0x00, 0x01];
    request.extend_from_slice(&target_v4.ip().octets());
    request.extend_from_slice(&target_v4.port().to_be_bytes());
    stream
        .write_all(&request)
        .map_err(|error| format!("SOCKS5 CONNECT failed: {error}"))?;

    let mut reply = [0_u8; 4];
    stream
        .read_exact(&mut reply)
        .map_err(|error| format!("SOCKS5 CONNECT reply failed: {error}"))?;
    if reply[1] != 0x00 {
        return Err(format!("SOCKS5 CONNECT rejected with code {}", reply[1]));
    }
    // Consume the bound address + port from the reply.
    let rest_len = match reply[3] {
        0x01 => 4 + 2,
        0x03 => {
            let mut len = [0_u8; 1];
            stream
                .read_exact(&mut len)
                .map_err(|error| format!("SOCKS5 reply address failed: {error}"))?;
            len[0] as usize + 2
        }
        0x04 => 16 + 2,
        atyp => return Err(format!("unexpected SOCKS5 reply address type {atyp}")),
    };
    let mut rest = vec![0_u8; rest_len];
    stream
        .read_exact(&mut rest)
        .map_err(|error| format!("SOCKS5 reply tail failed: {error}"))?;

    Ok(stream)
}

#[cfg(any(test, feature = "qa"))]
fn socks5_roundtrip(
    proxy: SocketAddr,
    target: SocketAddr,
    auth: Option<(&str, &str)>,
) -> Result<bool, String> {
    let mut stream = socks5_connect(proxy, target, auth)?;
    stream
        .write_all(SELF_TEST_PAYLOAD)
        .map_err(|error| format!("SOCKS5 payload write failed: {error}"))?;
    let mut echoed = vec![0_u8; SELF_TEST_PAYLOAD.len()];
    stream
        .read_exact(&mut echoed)
        .map_err(|error| format!("SOCKS5 payload read failed: {error}"))?;
    let _ = stream.shutdown(Shutdown::Both);
    Ok(echoed == SELF_TEST_PAYLOAD)
}

#[cfg(any(test, feature = "qa"))]
fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Minimal but real HTTP CONNECT proxy with Basic proxy authentication.
#[cfg(any(test, feature = "qa"))]
fn handle_http_conn(mut stream: TcpStream) {
    configure_self_test_stream(&stream);

    let mut received: Vec<u8> = Vec::new();
    let mut chunk = [0_u8; 1024];
    let header_end = loop {
        if let Some(pos) = find_subslice(&received, b"\r\n\r\n") {
            break pos + 4;
        }
        if received.len() > 16 * 1024 {
            return;
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(read) => received.extend_from_slice(&chunk[..read]),
        }
    };

    let head = String::from_utf8_lossy(&received[..header_end]).into_owned();
    let mut request_line = head.lines().next().unwrap_or("").split_whitespace();
    let method = request_line.next().unwrap_or("");
    let destination = request_line.next().unwrap_or("").to_string();
    if method != "CONNECT" || destination.is_empty() {
        let _ = stream.write_all(
            b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\n\r\n",
        );
        return;
    }

    let expected_credentials = format!(
        "Basic {}",
        BASE64_STANDARD.encode(format!("{SELF_TEST_USER}:{SELF_TEST_PASS}"))
    );
    let authenticated = head.lines().skip(1).any(|line| {
        let Some((name, value)) = line.split_once(':') else {
            return false;
        };
        name.trim().eq_ignore_ascii_case("Proxy-Authorization")
            && value.trim() == expected_credentials
    });
    if !authenticated {
        let _ = stream.write_all(
            b"HTTP/1.1 407 Proxy Authentication Required\r\n\
              Proxy-Authenticate: Basic realm=\"messenger-proxy-self-test\"\r\n\
              Content-Length: 0\r\n\r\n",
        );
        return;
    }

    let Some((host, port)) = parse_connect_destination(&destination) else {
        let _ = stream
            .write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n");
        return;
    };
    let Some(mut target) = connect_self_test_target(&host, port) else {
        let _ = stream
            .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\n\r\n");
        return;
    };
    if stream
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .is_err()
    {
        return;
    }
    let initial = received[header_end..].to_vec();
    relay_self_test_streams(&mut stream, &mut target, &initial);
}

#[cfg(any(test, feature = "qa"))]
fn parse_connect_destination(destination: &str) -> Option<(String, u16)> {
    if let Some(after_bracket) = destination.strip_prefix('[') {
        let (host, suffix) = after_bracket.split_once(']')?;
        let port = suffix.strip_prefix(':')?.parse().ok()?;
        return Some((host.to_string(), port));
    }
    let (host, port) = destination.rsplit_once(':')?;
    Some((host.to_string(), port.parse().ok()?))
}

#[cfg(any(test, feature = "qa"))]
fn http_connect(
    proxy: SocketAddr,
    target: SocketAddr,
    auth: Option<(&str, &str)>,
) -> Result<TcpStream, String> {
    let mut stream = TcpStream::connect_timeout(&proxy, SELF_TEST_TIMEOUT)
        .map_err(|error| format!("connect to HTTP proxy failed: {error}"))?;
    configure_self_test_stream(&stream);

    let auth_header = match auth {
        Some((username, password)) => format!(
            "Proxy-Authorization: Basic {}\r\n",
            BASE64_STANDARD.encode(format!("{username}:{password}"))
        ),
        None => String::new(),
    };
    let request = format!(
        "CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n{auth_header}\r\n"
    );
    stream
        .write_all(request.as_bytes())
        .map_err(|error| format!("HTTP CONNECT write failed: {error}"))?;

    let mut received: Vec<u8> = Vec::new();
    let mut chunk = [0_u8; 1024];
    loop {
        if find_subslice(&received, b"\r\n\r\n").is_some() {
            break;
        }
        if received.len() > 16 * 1024 {
            return Err("HTTP CONNECT response headers too large".to_string());
        }
        match stream.read(&mut chunk) {
            Ok(0) => return Err("HTTP proxy closed the connection".to_string()),
            Ok(read) => received.extend_from_slice(&chunk[..read]),
            Err(error) => {
                return Err(format!("HTTP CONNECT read failed: {error}"));
            }
        }
    }
    let status_line = String::from_utf8_lossy(&received)
        .lines()
        .next()
        .unwrap_or("")
        .to_string();
    if !status_line.contains(" 200 ") {
        return Err(format!("HTTP CONNECT failed: {status_line}"));
    }
    Ok(stream)
}

#[cfg(any(test, feature = "qa"))]
fn http_roundtrip(
    proxy: SocketAddr,
    target: SocketAddr,
    auth: Option<(&str, &str)>,
) -> Result<bool, String> {
    let mut stream = http_connect(proxy, target, auth)?;
    stream
        .write_all(SELF_TEST_PAYLOAD)
        .map_err(|error| format!("HTTP payload write failed: {error}"))?;
    let mut echoed = vec![0_u8; SELF_TEST_PAYLOAD.len()];
    stream
        .read_exact(&mut echoed)
        .map_err(|error| format!("HTTP payload read failed: {error}"))?;
    let _ = stream.shutdown(Shutdown::Both);
    Ok(echoed == SELF_TEST_PAYLOAD)
}


// ---------------------------------------------------------------------------
// Encrypted Transport Bridge Activation & Add Bridge Dialog (v0.9.0)
// ---------------------------------------------------------------------------

/// TDLib comment on the proxy entry that points at Messenger's loopback
/// bridge: `messenger-bridge` or `messenger-bridge:<profile id>`. It tells the
/// entry apart from a proxy the user added and names the bridge to bring back
/// after a restart (the bridge's port and login change on every start).
pub(crate) const BRIDGE_COMMENT_PREFIX: &str = "messenger-bridge";

pub(crate) fn bridge_comment(profile_id: Option<&str>) -> String {
    match profile_id {
        Some(id) if !id.is_empty() => format!("{BRIDGE_COMMENT_PREFIX}:{id}"),
        _ => BRIDGE_COMMENT_PREFIX.to_string(),
    }
}

/// `Some(profile id)` (possibly empty) when `comment` marks a bridge entry.
pub(crate) fn bridge_profile_from_comment(comment: &str) -> Option<&str> {
    if comment == BRIDGE_COMMENT_PREFIX {
        return Some("");
    }
    comment
        .strip_prefix(BRIDGE_COMMENT_PREFIX)
        .and_then(|rest| rest.strip_prefix(':'))
}

fn is_lower_hex(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// `Some(profile id)` only for an entry Messenger wrote for its bridge: the
/// marker comment *and* a loopback SOCKS5 proxy with the bridge's generated
/// login. A marked entry the user edited into anything else is theirs.
pub(crate) fn bridge_entry_profile(proxy: &tdlib::types::AddedProxy) -> Option<&str> {
    let profile = bridge_profile_from_comment(&proxy.comment)?;
    if proxy.proxy.server != "127.0.0.1" {
        return None;
    }
    match &proxy.proxy.r#type {
        tdlib::enums::ProxyType::Socks5(auth)
            if is_lower_hex(&auth.username, 16) && is_lower_hex(&auth.password, 32) =>
        {
            Some(profile)
        }
        _ => None,
    }
}

/// Bumped by every proxy choice the user makes (a bridge, an ordinary proxy,
/// a direct connection, an edit or a removal). Bridge work that started
/// before the latest choice is dropped instead of committed.
static SELECTION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Records a user proxy choice; call it before sending the choice to TDLib.
/// A managed Tor still bootstrapping for an older choice is stopped.
pub(crate) fn note_proxy_selection() -> u64 {
    let gen = SELECTION.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    crate::tor_sidecar::abort_bootstrapping();
    gen
}

fn selection() -> u64 {
    SELECTION.load(std::sync::atomic::Ordering::SeqCst)
}

/// Profile of the published bridge, with the port it listens on.
static RUNNING_BRIDGE_PROFILE: std::sync::Mutex<Option<(u16, String)>> =
    std::sync::Mutex::new(None);

fn running_bridge_profile() -> Option<(
    std::sync::Arc<crate::proxy_bridge::LocalBridgeHandle>,
    String,
)> {
    let handle = crate::proxy_bridge::active_bridge_handle()?;
    let guard = RUNNING_BRIDGE_PROFILE
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    match guard.as_ref() {
        Some((port, id)) if *port == handle.listen_addr.port() => Some((handle, id.clone())),
        _ => None,
    }
}

fn is_published(handle: &std::sync::Arc<crate::proxy_bridge::LocalBridgeHandle>) -> bool {
    crate::proxy_bridge::active_bridge_handle().is_some_and(|b| std::sync::Arc::ptr_eq(&b, handle))
}

fn publish(
    handle: &std::sync::Arc<crate::proxy_bridge::LocalBridgeHandle>,
    profile_id: Option<&str>,
) -> Result<(), String> {
    crate::proxy_bridge::publish_bridge(handle.clone())?;
    *RUNNING_BRIDGE_PROFILE
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = Some((
        handle.listen_addr.port(),
        profile_id.unwrap_or_default().to_string(),
    ));
    Ok(())
}

/// Stops `handle` if it is still the published bridge (after its commit was
/// superseded), so it does not linger as the egress proxy.
fn withdraw(handle: &std::sync::Arc<crate::proxy_bridge::LocalBridgeHandle>) {
    if is_published(handle) {
        crate::proxy_bridge::clear_active_proxy();
    } else {
        handle.stop();
    }
}

/// Every bridge start and its commit (user choices and restores) runs in
/// this lane, one at a time; a user choice first stops a Tor that is still
/// bootstrapping in it (see [`note_proxy_selection`]), so it never waits
/// for an obsolete start.
fn bridge_lane() -> &'static (async_channel::Sender<()>, async_channel::Receiver<()>) {
    static LANE: std::sync::OnceLock<(async_channel::Sender<()>, async_channel::Receiver<()>)> =
        std::sync::OnceLock::new();
    LANE.get_or_init(|| async_channel::bounded(1))
}

struct BridgeLaneTurn;

impl Drop for BridgeLaneTurn {
    fn drop(&mut self) {
        let _ = bridge_lane().1.try_recv();
    }
}

async fn enter_bridge_lane() -> Result<BridgeLaneTurn, String> {
    bridge_lane()
        .0
        .send(())
        .await
        .map_err(|_| "The bridge queue is closed".to_string())?;
    Ok(BridgeLaneTurn)
}

/// Starts (but does not publish) the bridge for `uri` on a worker thread: Tor
/// can take minutes to connect and SSH waits for its listener. Refuses to
/// start (and so to replace a running Tor) once a newer choice than `gen`
/// was made.
async fn start_bridge_off_main_thread(
    uri: String,
    gen: u64,
) -> Result<std::sync::Arc<crate::proxy_bridge::LocalBridgeHandle>, String> {
    gtk::gio::spawn_blocking(
        move || -> Result<std::sync::Arc<crate::proxy_bridge::LocalBridgeHandle>, String> {
            let transport = crate::proxy_bridge::parse_bridge_uri(&uri)?;
            // Epoch before generation: a choice bumps the generation first,
            // so one that slips past this check still moves the epoch.
            let tor_epoch = crate::tor_sidecar::epoch();
            if selection() != gen {
                return Err(SUPERSEDED.to_string());
            }
            crate::proxy_bridge::start_replacement_bridge(transport, Some(tor_epoch))
        },
    )
    .await
    .map_err(|_| "Starting the bridge was interrupted".to_string())?
}

pub(crate) fn bridge_proxy(handle: &crate::proxy_bridge::LocalBridgeHandle) -> tdlib::types::Proxy {
    tdlib::types::Proxy {
        server: "127.0.0.1".to_string(),
        port: i32::from(handle.listen_addr.port()),
        r#type: tdlib::enums::ProxyType::Socks5(tdlib::types::ProxyTypeSocks5 {
            username: handle.session_user.clone(),
            password: handle.session_pass.clone(),
        }),
    }
}

const SUPERSEDED: &str = "The proxy choice changed meanwhile; left it as chosen";

/// Points this account's TDLib at `handle`: edits Messenger's bridge entry
/// (or adds one) and removes other stale bridge entries from earlier runs.
///
/// Commits only if no proxy choice was made since `gen`, `handle` is still
/// the published bridge and, when given, the entry still equals `expect`
/// exactly. The check and the TDLib request are sent without yielding to
/// the main loop in between, so a later choice always lands after it.
async fn point_tdlib_at_bridge(
    handle: &std::sync::Arc<crate::proxy_bridge::LocalBridgeHandle>,
    profile_id: Option<&str>,
    client_id: i32,
    gen: u64,
    expect: Option<&tdlib::types::AddedProxy>,
    remove_stale: bool,
) -> Result<(), String> {
    let comment = bridge_comment(profile_id);
    let current = match tdlib::functions::get_proxies(client_id).await {
        Ok(tdlib::enums::AddedProxies::AddedProxies(list)) => list.proxies,
        Err(e) => {
            return Err(format!(
                "Could not read this account's proxies: {}",
                e.message
            ))
        }
    };
    if selection() != gen || !is_published(handle) {
        return Err(SUPERSEDED.to_string());
    }
    if let Some(expect) = expect {
        if !current.iter().any(|p| p == expect) {
            return Err(SUPERSEDED.to_string());
        }
    }
    let ours: Vec<tdlib::types::AddedProxy> = current
        .iter()
        .filter(|p| bridge_entry_profile(p).is_some())
        .cloned()
        .collect();
    let target = expect.map(|e| e.id).or_else(|| ours.first().map(|p| p.id));
    match target {
        Some(id) => {
            tdlib::functions::edit_proxy(id, bridge_proxy(handle), true, comment, client_id)
                .await
                .map_err(|e| format!("TDLib rejected the bridge: {}", e.message))?;
        }
        None => {
            tdlib::functions::add_proxy(bridge_proxy(handle), true, comment, client_id)
                .await
                .map_err(|e| format!("TDLib rejected the bridge: {}", e.message))?;
        }
    }
    if !remove_stale {
        return Ok(());
    }
    // Older bridge entries from earlier runs: each is removed only if, right
    // before the request, nothing was chosen since `gen` and it is still the
    // same untouched bridge entry (the user may have edited or picked it).
    for stale in ours.iter().filter(|p| Some(p.id) != target) {
        let now = match tdlib::functions::get_proxies(client_id).await {
            Ok(tdlib::enums::AddedProxies::AddedProxies(list)) => list.proxies,
            Err(_) => break,
        };
        if selection() != gen || !is_published(handle) {
            break;
        }
        if !now.iter().any(|p| p == stale) {
            continue;
        }
        if let Err(e) = tdlib::functions::remove_proxy(stale.id, client_id).await {
            log::warn!(
                "Could not remove stale bridge entry {}: {}",
                stale.id,
                e.message
            );
        }
    }
    Ok(())
}

/// Whether `message` is the error of a bridge start that a newer proxy
/// choice replaced (not a failure to report).
pub(crate) fn is_superseded(message: &str) -> bool {
    message == SUPERSEDED || message == crate::tor_sidecar::STOPPED_FOR_NEWER
}

/// A bridge start or restore holds the lane (Tor may be connecting).
pub(crate) fn bridge_work_in_progress() -> bool {
    !bridge_lane().1.is_empty()
}

/// Starts the bridge for `uri` and points TDLib at it, marking TDLib's entry
/// with `profile_id` so the bridge comes back after a restart.
pub(crate) async fn activate_bridge_for_tdlib(
    uri: &str,
    profile_id: Option<&str>,
    client_id: i32,
) -> Result<String, String> {
    let gen = note_proxy_selection();
    let profile_id: Option<String> = profile_id.map(ToOwned::to_owned);
    let _turn = enter_bridge_lane().await?;
    if selection() != gen {
        return Err(SUPERSEDED.to_string());
    }
    let handle = start_bridge_off_main_thread(uri.to_string(), gen).await?;
    if selection() != gen {
        handle.stop();
        return Err(SUPERSEDED.to_string());
    }
    publish(&handle, profile_id.as_deref())?;
    match point_tdlib_at_bridge(&handle, profile_id.as_deref(), client_id, gen, None, true).await {
        Ok(()) => Ok(format!(
            "{} active via 127.0.0.1:{} ({})",
            handle.transport_label,
            handle.listen_addr.port(),
            handle.display_endpoint
        )),
        Err(e) => {
            withdraw(&handle);
            Err(e)
        }
    }
}

/// Accounts whose bridge entry was already dealt with in this run.
static BRIDGE_RESTORE_DONE: std::sync::Mutex<Vec<i32>> = std::sync::Mutex::new(Vec::new());

fn restore_done(client_id: i32) -> bool {
    BRIDGE_RESTORE_DONE
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .contains(&client_id)
}

fn mark_restore_done(client_id: i32) {
    let mut done = BRIDGE_RESTORE_DONE
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    if !done.contains(&client_id) {
        done.push(client_id);
    }
}

/// After a restart an account's enabled proxy may still be Messenger's bridge
/// entry, whose port and login died with the previous run. Starts that
/// bridge again (once per account and run) and re-points the entry, so a Tor
/// or other bridge setting survives a restart instead of leaving Telegram
/// offline. When the same bridge already runs (another account, or chosen
/// in this run), the entry is pointed at it without a second start.
///
/// Nothing is committed when the user made any proxy choice meanwhile or
/// the entry changed in any way (see [`point_tdlib_at_bridge`]).
///
/// Returns `None` when there is nothing to restore.
pub(crate) async fn restore_bridge_after_restart(
    proxies: &[tdlib::types::AddedProxy],
    client_id: i32,
) -> Option<Result<String, String>> {
    if restore_done(client_id)
        || !proxies
            .iter()
            .any(|p| p.is_enabled && bridge_entry_profile(p).is_some())
    {
        return None;
    }
    // Taken before queueing: any choice made while this waits wins.
    let gen = selection();
    let _turn = enter_bridge_lane().await.ok()?;
    if restore_done(client_id) {
        return None;
    }
    if selection() != gen {
        mark_restore_done(client_id);
        return Some(Err(SUPERSEDED.to_string()));
    }
    // Fresh read inside the lane: the snapshot every commit is checked against.
    let entry = match tdlib::functions::get_proxies(client_id).await {
        Ok(tdlib::enums::AddedProxies::AddedProxies(list)) => list
            .proxies
            .into_iter()
            .find(|p| p.is_enabled && bridge_entry_profile(p).is_some()),
        Err(e) => {
            return Some(Err(format!(
                "Could not read this account's proxies: {}",
                e.message
            )))
        }
    };
    let Some(entry) = entry else {
        mark_restore_done(client_id);
        return None;
    };
    let profile_id = bridge_entry_profile(&entry).unwrap_or_default().to_string();

    if let Some((handle, running_id)) = running_bridge_profile() {
        if entry.proxy.port == i32::from(handle.listen_addr.port()) {
            mark_restore_done(client_id);
            return None;
        }
        if running_id == profile_id && !profile_id.is_empty() {
            let result = point_tdlib_at_bridge(
                &handle,
                Some(&profile_id),
                client_id,
                gen,
                Some(&entry),
                false,
            )
            .await
            .map(|()| format!("Bridge {profile_id} shared with this account"));
            mark_restore_done(client_id);
            return Some(result);
        }
        mark_restore_done(client_id);
        return Some(Err(
            "Another bridge is running; Messenger runs one bridge at a time, so this account keeps its old bridge entry"
                .to_string(),
        ));
    }

    mark_restore_done(client_id);
    let Some(profile) = crate::proxy_bridge::list_bridge_profiles()
        .into_iter()
        .find(|p| !profile_id.is_empty() && p.id == profile_id)
    else {
        return Some(Err(format!(
            "The bridge this proxy used ({}) is no longer saved; choose another proxy or a direct connection",
            if profile_id.is_empty() { "unnamed" } else { &profile_id }
        )));
    };
    let handle = match start_bridge_off_main_thread(profile.uri.clone(), gen).await {
        Ok(handle) => handle,
        Err(e) => return Some(Err(e)),
    };
    if selection() != gen || crate::proxy_bridge::active_bridge_handle().is_some() {
        handle.stop();
        return Some(Err(SUPERSEDED.to_string()));
    }
    if let Err(e) = publish(&handle, Some(&profile.id)) {
        handle.stop();
        return Some(Err(e));
    }
    Some(
        match point_tdlib_at_bridge(
            &handle,
            Some(&profile.id),
            client_id,
            gen,
            Some(&entry),
            false,
        )
        .await
        {
            Ok(()) => Ok(format!(
                "{} reconnected ({})",
                profile.name, handle.display_endpoint
            )),
            Err(e) => {
                withdraw(&handle);
                Err(e)
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn added(server: &str, user: &str, pass: &str, comment: &str) -> tdlib::types::AddedProxy {
        tdlib::types::AddedProxy {
            id: 7,
            last_used_date: 0,
            is_enabled: true,
            comment: comment.to_string(),
            proxy: tdlib::types::Proxy {
                server: server.to_string(),
                port: 40000,
                r#type: tdlib::enums::ProxyType::Socks5(tdlib::types::ProxyTypeSocks5 {
                    username: user.to_string(),
                    password: pass.to_string(),
                }),
            },
        }
    }

    #[test]
    fn only_messengers_own_bridge_entries_count_as_bridges() {
        let user = "0123456789abcdef";
        let pass = "0123456789abcdef0123456789abcdef";
        let ours = added("127.0.0.1", user, pass, "messenger-bridge:bridge-7-1");
        assert_eq!(bridge_entry_profile(&ours), Some("bridge-7-1"));
        // The marker alone is not enough: an entry the user edited into their
        // own proxy (other host, other login, other type) is left alone.
        assert_eq!(
            bridge_entry_profile(&added("192.0.2.2", user, pass, "messenger-bridge")),
            None
        );
        assert_eq!(
            bridge_entry_profile(&added("127.0.0.1", "me", "secret", "messenger-bridge")),
            None
        );
        let mut http = ours.clone();
        http.proxy.r#type = tdlib::enums::ProxyType::Http(tdlib::types::ProxyTypeHttp {
            username: user.to_string(),
            password: pass.to_string(),
            http_only: false,
        });
        assert_eq!(bridge_entry_profile(&http), None);
        // A loopback proxy without the marker is the user's (for example a local Tor).
        assert_eq!(
            bridge_entry_profile(&added("127.0.0.1", user, pass, "")),
            None
        );
    }

    #[test]
    fn bridge_entries_are_told_apart_by_comment() {
        assert_eq!(bridge_comment(None), "messenger-bridge");
        assert_eq!(bridge_comment(Some("")), "messenger-bridge");
        assert_eq!(
            bridge_comment(Some("bridge-7-1")),
            "messenger-bridge:bridge-7-1"
        );
        assert_eq!(bridge_profile_from_comment("messenger-bridge"), Some(""));
        assert_eq!(
            bridge_profile_from_comment("messenger-bridge:bridge-7-1"),
            Some("bridge-7-1")
        );
        // A proxy the user added, with or without their own comment, is left alone.
        assert_eq!(bridge_profile_from_comment(""), None);
        assert_eq!(bridge_profile_from_comment("work proxy"), None);
        assert_eq!(bridge_profile_from_comment("messenger-bridgeX"), None);
    }

    fn socks5_credentials(link: &ParsedProxyLink) -> (&str, &str) {
        match &link.proxy_type {
            tdlib::enums::ProxyType::Socks5(data) => (&data.username, &data.password),
            other => panic!("expected SOCKS5 proxy, got {other:?}"),
        }
    }

    #[test]
    fn parses_socks5_url_without_auth() {
        let link = parse_proxy_spec("socks5://127.0.0.1:1080").expect("socks5 url");
        assert_eq!(link.server, "127.0.0.1");
        assert_eq!(link.port, 1080);
        assert_eq!(link.kind_label, "SOCKS5");
        assert_eq!(socks5_credentials(&link), ("", ""));
    }

    #[test]
    fn parses_socks5h_url_with_auth() {
        let uri = format!("socks5h://{}:{}@proxy.example.org:9050", "alice", "s3cret");
        let link = parse_proxy_spec(&uri).expect("socks5h url");
        assert_eq!(link.server, "proxy.example.org");
        assert_eq!(link.port, 9050);
        assert_eq!(socks5_credentials(&link), ("alice", "s3cret"));
    }

    #[test]
    fn parses_http_proxy_urls() {
        let host = "192.0.2.2";
        for scheme in ["http"] {
            let uri = format!("{scheme}://{}:{}@{host}:8080", "bob", "hunter2");
            let link = parse_proxy_spec(&uri).expect("http proxy url");
            assert_eq!(link.server, host, "{uri}");
            assert_eq!(link.port, 8080, "{uri}");
            assert_eq!(link.kind_label, "HTTP", "{uri}");
            match &link.proxy_type {
                tdlib::enums::ProxyType::Http(data) => {
                    assert_eq!(data.username, "bob");
                    assert_eq!(data.password, "hunter2");
                    assert!(!data.http_only);
                }
                other => panic!("expected HTTP proxy, got {other:?}"),
            }
        }
    }

    #[test]
    fn parses_ipv6_proxy_url() {
        let link = parse_proxy_spec("socks5://[::1]:1080").expect("ipv6 socks5 url");
        assert_eq!(link.server, "::1");
        assert_eq!(link.port, 1080);
    }

    #[test]
    fn https_proxy_urls_are_not_taken_as_cleartext_http() {
        let userinfo = "user:pw";
        assert!(parse_proxy_spec(&format!("https://{userinfo}@proxy.example:8443")).is_none());
        assert!(parse_proxy_spec(&format!("http://{userinfo}@proxy.example:8080")).is_some());
    }

    #[test]
    fn percent_decodes_proxy_credentials() {
        let uri = format!(
            "socks5://{}:{}@proxy.example:1080",
            "user%40corp", "p%40ss%3Aword"
        );
        let link = parse_proxy_spec(&uri).expect("percent-encoded credentials");
        assert_eq!(link.server, "proxy.example");
        assert_eq!(socks5_credentials(&link), ("user@corp", "p@ss:word"));
    }

    #[test]
    fn parses_telegram_proxy_links() {
        let mtproto = parse_proxy_spec(
            "tg://proxy?server=mtproto.example.net&port=443&secret=dd00112233aabbccdd",
        )
        .expect("tg mtproto link");
        assert_eq!(mtproto.kind_label, "MTProto");
        assert_eq!(mtproto.port, 443);

        let socks = parse_proxy_spec(
            "https://t.me/socks?server=127.0.0.1&port=1080&user=u&pass=p",
        )
        .expect("t.me socks link");
        assert_eq!(socks.kind_label, "SOCKS5");
        assert_eq!(socks5_credentials(&socks), ("u", "p"));
    }

    #[test]
    fn rejects_invalid_proxy_specs() {
        for spec in [
            "",
            "not a proxy",
            "ftp://127.0.0.1:21",
            "socks5://",
            "socks5://127.0.0.1:99999",
            "socks5://127.0.0.1:0",
            "socks5://127.0.0.1:notaport",
        ] {
            assert!(parse_proxy_spec(spec).is_none(), "spec: {spec:?}");
        }
    }

    #[test]
    fn validates_standard_hex_secret() {
        assert!(validate_mtproto_secret(&"0123456789abcdef".repeat(2)).is_ok());
        // Uppercase hex is still hex.
        assert!(validate_mtproto_secret(&"0123456789ABCDEF".repeat(2)).is_ok());
    }

    #[test]
    fn validates_dd_random_padding_secret() {
        assert!(validate_mtproto_secret(&format!("dd{}", "0123456789abcdef".repeat(2))).is_ok());
        assert!(validate_mtproto_secret(&format!("DD{}", "0123456789abcdef".repeat(2))).is_ok());
    }

    #[test]
    fn validates_ee_fake_tls_hex_secret() {
        // ee + 16-byte secret + at least one hostname byte, hex encoded.
        let secret = format!("ee{}abcd", "0123456789abcdef".repeat(2));
        assert_eq!(secret.len(), 38);
        assert!(validate_mtproto_secret(&secret).is_ok());
        let longer = format!("ee{}{}", "0123456789abcdef".repeat(2), "0011223344556677");
        assert!(validate_mtproto_secret(&longer).is_ok());
    }

    #[test]
    fn validates_base64_fake_tls_secret() {
        let mut tls_bytes = vec![0xee_u8];
        tls_bytes.extend(0_u8..16);
        tls_bytes.extend_from_slice(b"example.com");
        let no_pad = BASE64_URL_SAFE_NO_PAD.encode(&tls_bytes);
        assert!(validate_mtproto_secret(&no_pad).is_ok(), "{no_pad}");
        let padded = BASE64_URL_SAFE.encode(&tls_bytes);
        assert!(validate_mtproto_secret(&padded).is_ok(), "{padded}");
    }

    #[test]
    fn rejects_invalid_mtproto_secrets() {
        // 34 hex chars not starting with dd.
        assert!(validate_mtproto_secret(&"ab".repeat(17)).is_err());
        // ee-prefixed but shorter than 36 hex chars (34 here).
        assert!(validate_mtproto_secret(&format!("ee{}", "ab".repeat(16))).is_err());
        // Odd-length ee hex.
        assert!(validate_mtproto_secret(&format!("ee{}abc", "0123456789abcdef".repeat(2))).is_err());
        // Base64 decoding to something not starting with 0xee.
        let not_tls = BASE64_URL_SAFE_NO_PAD.encode([0x42_u8; 20]);
        assert!(validate_mtproto_secret(&not_tls).is_err());
        for secret in ["", "   ", "xyz", "00112233", "not-a-secret-at-all"] {
            let error = validate_mtproto_secret(secret).expect_err("must reject");
            assert!(!error.is_empty(), "secret: {secret:?}");
        }
    }

    #[test]
    fn local_proxy_self_test_passes() {
        let result = run_local_proxy_self_test();
        for key in [
            "passed",
            "socks5_noauth_ok",
            "socks5_auth_ok",
            "socks5_bad_auth_rejected",
            "http_connect_ok",
            "http_bad_auth_407_ok",
            "env_proxy_parser_ok",
            "mtproto_validator_ok",
        ] {
            assert_eq!(
                result.get(key).and_then(|value| value.as_bool()),
                Some(true),
                "{key} in {result}"
            );
        }
    }
}
