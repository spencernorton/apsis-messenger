// Custom GIF repository manager: persistent JSON config, multi-provider GIF
// search (Custom JSON / Tenor v2 / GIPHY v1 / Local Folder) and settings UI.
// API keys live only in gif_repos.json (0600) and are never exported, logged,
// or passed on a process command line (curl receives them via `--config -`).

use std::cell::Cell;
use std::cell::RefCell;
use std::fs::OpenOptions;
use std::io::Read;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Stdio;
use std::rc::Rc;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use adw::prelude::*;
use gettextrs::gettext;
use glib::clone;
use gtk::gio;
use gtk::glib;
use serde_json::json;
use serde_json::Value;

use crate::i18n::gettext_f;
use crate::utils;

static ID_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum GifRepoKind {
    CustomJson,
    TenorV2,
    GiphyV1,
    LocalFolder,
}

impl GifRepoKind {
    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            Self::CustomJson => "custom_json",
            Self::TenorV2 => "tenor_v2",
            Self::GiphyV1 => "giphy_v1",
            Self::LocalFolder => "local_folder",
        }
    }

    pub(crate) fn from_slug(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "custom_json" | "customjson" | "custom" => Some(Self::CustomJson),
            "tenor_v2" | "tenor" => Some(Self::TenorV2),
            "giphy_v1" | "giphy" => Some(Self::GiphyV1),
            "local_folder" | "local" | "folder" => Some(Self::LocalFolder),
            _ => None,
        }
    }

    pub(crate) fn badge(&self) -> &'static str {
        match self {
            Self::CustomJson => "Custom JSON",
            Self::LocalFolder => "Local Folder",
            Self::TenorV2 => "Tenor v2",
            Self::GiphyV1 => "GIPHY v1",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GifRepoConfig {
    pub id: String,
    pub name: String,
    pub kind: GifRepoKind,
    pub endpoint_or_path: String,
    pub api_key: String,
    pub enabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct GifItem {
    pub id: String,
    pub title: String,
    pub media_url: String,
    pub preview_url: String,
    pub local_path: Option<String>,
    pub width: i32,
    pub height: i32,
    pub repo_name: String,
}

fn repos_file_path() -> PathBuf {
    glib::user_config_dir()
        .join("apsis-messenger")
        .join("gif_repos.json")
}

fn gif_cache_dir() -> PathBuf {
    glib::user_cache_dir()
        .join("apsis-messenger")
        .join("gif-cache")
}

fn set_mode(path: &Path, mode: u32) {
    utils::set_file_mode(path, mode);
}

fn ensure_private_dir(dir: &Path) -> Result<(), String> {
    utils::ensure_private_dir(dir)
}

fn slugify(name: &str) -> String {
    let mut slug = String::new();
    for c in name.trim().chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
        if slug.len() >= 24 {
            break;
        }
    }
    let slug = slug.trim_matches('-').to_string();
    if slug.is_empty() {
        "gif-repo".to_string()
    } else {
        slug
    }
}

fn generate_repo_id(name: &str) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let seq = ID_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{}-{now}-{seq}", slugify(name))
}

pub(crate) fn parse_repos_json(raw: &str) -> Vec<GifRepoConfig> {
    let Ok(value) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    let items: Vec<Value> = match &value {
        Value::Array(arr) => arr.clone(),
        Value::Object(obj) => obj
            .get("repos")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
        _ => return Vec::new(),
    };

    let mut out = Vec::new();
    for (idx, item) in items.into_iter().enumerate() {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(name) = obj
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
        else {
            continue;
        };
        let Some(kind) = obj
            .get("kind")
            .and_then(Value::as_str)
            .and_then(GifRepoKind::from_slug)
        else {
            continue;
        };
        let endpoint_or_path = ["endpoint_or_path", "endpoint", "path"]
            .iter()
            .find_map(|k| obj.get(*k).and_then(Value::as_str))
            .unwrap_or("")
            .trim()
            .to_string();
        let api_key = obj
            .get("api_key")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let enabled = obj
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let id = obj
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("{}-{idx}", slugify(&name)));
        out.push(GifRepoConfig {
            id,
            name,
            kind,
            endpoint_or_path,
            api_key,
            enabled,
        });
    }
    out
}

fn serialize_repos(repos: &[GifRepoConfig], redacted: bool) -> String {
    let arr: Vec<Value> = repos
        .iter()
        .map(|r| {
            json!({
                "id": r.id,
                "name": r.name,
                "kind": r.kind.as_str(),
                "endpoint_or_path": r.endpoint_or_path,
                "api_key": if redacted { "" } else { r.api_key.as_str() },
                "enabled": r.enabled,
            })
        })
        .collect();
    serde_json::to_string_pretty(&Value::Array(arr)).unwrap_or_else(|_| "[]".to_string())
}

pub(crate) fn serialize_repos_json(repos: &[GifRepoConfig]) -> String {
    serialize_repos(repos, false)
}

pub(crate) fn serialize_repos_json_redacted(repos: &[GifRepoConfig]) -> String {
    serialize_repos(repos, true)
}

fn save_repos(repos: &[GifRepoConfig]) -> Result<(), String> {
    let payload = serialize_repos_json(repos);
    utils::write_private_file_atomic(&repos_file_path(), payload.as_bytes())
}

pub(crate) fn list_repos() -> Vec<GifRepoConfig> {
    match std::fs::read_to_string(repos_file_path()) {
        Ok(raw) => parse_repos_json(&raw),
        Err(_) => Vec::new(),
    }
}

pub(crate) fn upsert_repo(mut repo: GifRepoConfig) -> Result<Vec<GifRepoConfig>, String> {
    repo.name = repo.name.trim().to_string();
    if repo.name.is_empty() {
        return Err("Repository name cannot be empty".to_string());
    }
    repo.endpoint_or_path = repo.endpoint_or_path.trim().to_string();
    validate_repo_endpoint(&repo.kind, &repo.endpoint_or_path)?;
    if repo.id.trim().is_empty() {
        repo.id = generate_repo_id(&repo.name);
    }
    let mut repos = list_repos();
    if let Some(existing) = repos.iter_mut().find(|r| r.id == repo.id) {
        *existing = repo;
    } else {
        repos.push(repo);
    }
    save_repos(&repos)?;
    Ok(repos)
}

pub(crate) fn delete_repo(id: &str) -> Result<Vec<GifRepoConfig>, String> {
    let mut repos = list_repos();
    repos.retain(|r| r.id != id);
    save_repos(&repos)?;
    Ok(repos)
}

pub(crate) fn set_repo_enabled(id: &str, enabled: bool) -> Result<Vec<GifRepoConfig>, String> {
    let mut repos = list_repos();
    let Some(repo) = repos.iter_mut().find(|r| r.id == id) else {
        return Err("GIF repository not found".to_string());
    };
    repo.enabled = enabled;
    save_repos(&repos)?;
    Ok(repos)
}

pub(crate) fn export_repos_json_redacted() -> String {
    serialize_repos_json_redacted(&list_repos())
}

pub(crate) fn import_repos_json(raw: &str) -> Result<usize, String> {
    serde_json::from_str::<Value>(raw).map_err(|e| format!("Invalid JSON: {e}"))?;
    let incoming = parse_repos_json(raw);
    if incoming.is_empty() {
        return Err("No GIF repositories found in the imported JSON".to_string());
    }

    let mut repos = list_repos();
    let mut imported = 0usize;
    let mut first_error: Option<String> = None;
    for mut repo in incoming {
        repo.name = repo.name.trim().to_string();
        repo.endpoint_or_path = repo.endpoint_or_path.trim().to_string();
        if let Err(e) = validate_repo_endpoint(&repo.kind, &repo.endpoint_or_path) {
            if first_error.is_none() {
                first_error = Some(e);
            }
            continue;
        }
        if repo.id.trim().is_empty() {
            repo.id = generate_repo_id(&repo.name);
        }
        if let Some(existing) = repos.iter_mut().find(|r| r.id == repo.id) {
            keep_stored_key(&mut repo, existing);
            *existing = repo;
        } else {
            repos.push(repo);
        }
        imported += 1;
    }
    if imported == 0 {
        return Err(
            first_error.unwrap_or_else(|| "No valid GIF repositories to import".to_string())
        );
    }
    save_repos(&repos)?;
    Ok(imported)
}

/// Re-importing a redacted export must not wipe a stored key. The key goes only to the server
/// it was entered for: an edited export can name another one.
fn keep_stored_key(repo: &mut GifRepoConfig, stored: &GifRepoConfig) {
    if repo.api_key.is_empty()
        && repo.kind == stored.kind
        && repo.endpoint_or_path == stored.endpoint_or_path
    {
        repo.api_key = stored.api_key.clone();
    }
}

fn is_private_or_local_host(host: &str) -> bool {
    // Plain HTTP is acceptable only for `localhost` and literal loopback,
    // RFC1918, RFC6598 CGNAT, link-local and unique-local addresses. Names are
    // never trusted by their spelling (see src/net_guard.rs).
    crate::net_guard::is_private_literal_or_localhost(host)
}

fn url_host(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let hostport = authority.rsplit('@').next().unwrap_or("");
    if let Some(stripped) = hostport.strip_prefix('[') {
        return stripped.split(']').next().map(ToOwned::to_owned);
    }
    let host = hostport.split(':').next().unwrap_or("");
    if host.is_empty() {
        None
    } else {
        Some(host.to_string())
    }
}

/// Host and effective port of an absolute http(s) URL.
fn url_host_port(url: &str) -> Option<(String, u16)> {
    let host = url_host(url)?;
    let rest = url.split_once("://")?.1;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let hostport = authority.rsplit('@').next().unwrap_or("");
    let after_host = if hostport.starts_with('[') {
        hostport.split_once(']').map(|x| x.1).unwrap_or("")
    } else {
        hostport.split_once(':').map(|x| &hostport[x.0.len()..]).unwrap_or("")
    };
    let default = if url.to_ascii_lowercase().starts_with("https://") { 443 } else { 80 };
    let port = match after_host.strip_prefix(':') {
        Some(p) if !p.is_empty() => p.parse::<u16>().ok()?,
        _ => default,
    };
    Some((host, port))
}

fn validate_http_url(url: &str) -> Result<(), String> {
    if url.chars().any(|c| c.is_control() || c.is_whitespace() || c == '\\') {
        return Err("URL contains whitespace or control characters".to_string());
    }
    let Some(host) = url_host(url) else {
        return Err("URL is missing a host".to_string());
    };
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("https://") {
        return Ok(());
    }
    if lower.starts_with("http://") {
        if is_private_or_local_host(&host) {
            return Ok(());
        }
        return Err(format!(
            "Refusing insecure http:// URL for non-private host '{host}'; use https:// or a localhost/LAN/private-network address"
        ));
    }
    Err(
        "URL must start with https:// (http:// is allowed only for localhost, LAN, or private-network hosts)"
            .to_string(),
    )
}

pub(crate) fn validate_repo_endpoint(kind: &GifRepoKind, endpoint: &str) -> Result<(), String> {
    let trimmed = endpoint.trim();
    match kind {
        GifRepoKind::LocalFolder => {
            if trimmed.is_empty() {
                return Err("Local folder path cannot be empty".to_string());
            }
            if trimmed.contains('\0') {
                return Err("Local folder path is invalid".to_string());
            }
            Ok(())
        }
        // Tenor/GIPHY fall back to their well-known HTTPS API bases.
        GifRepoKind::TenorV2 | GifRepoKind::GiphyV1 if trimmed.is_empty() => Ok(()),
        _ => {
            if trimmed.is_empty() {
                return Err("Endpoint URL cannot be empty".to_string());
            }
            validate_http_url(trimmed)
        }
    }
}

fn percent_encode(raw: &str) -> String {
    crate::utils::percent_encode(raw)
}

fn endpoint_is_static_json(endpoint: &str) -> bool {
    let path = endpoint.split(['?', '#']).next().unwrap_or("");
    path.to_ascii_lowercase().ends_with(".json")
}

fn build_custom_json_url(endpoint: &str, query: &str) -> String {
    if endpoint.contains("{query}") {
        return endpoint.replace("{query}", &percent_encode(query.trim()));
    }
    let q = query.trim();
    if q.is_empty() || endpoint_is_static_json(endpoint) {
        return endpoint.to_string();
    }
    let sep = if endpoint.contains('?') { '&' } else { '?' };
    format!("{endpoint}{sep}q={}", percent_encode(q))
}

fn resolve_relative_url(endpoint: &str, maybe_relative: &str) -> String {
    let rel = maybe_relative.trim();
    if rel.is_empty()
        || rel.starts_with("http://")
        || rel.starts_with("https://")
        || rel.starts_with("data:")
    {
        return rel.to_string();
    }
    let Some((scheme, rest)) = endpoint.split_once("://") else {
        return rel.to_string();
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return rel.to_string();
    }
    if let Some(abs) = rel.strip_prefix("//") {
        return format!("{scheme}://{abs}");
    }
    if rel.starts_with('/') {
        return format!("{scheme}://{authority}{rel}");
    }
    let base_path = rest
        .get(authority.len()..)
        .unwrap_or("")
        .split(['?', '#'])
        .next()
        .unwrap_or("");
    let dir = base_path
        .rfind('/')
        .map(|i| &base_path[..=i])
        .unwrap_or("/");
    format!("{scheme}://{authority}{dir}{rel}")
}

fn fnv1a_hex(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

fn redact_secret(text: &str, secret: &str) -> String {
    if secret.is_empty() {
        text.to_string()
    } else {
        text.replace(secret, "***")
    }
}

/// Which hosts a fetch may reach.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FetchScope {
    /// The user-configured repository endpoint: any host the URL validator
    /// accepts, including LAN servers.
    Configured,
    /// URLs supplied by a remote response (media/preview) or reached by a
    /// redirect: only publicly routable hosts.
    PublicOnly,
}

const MAX_REDIRECTS: usize = 3;
const META_PREFIX: &str = "APSIS_META ";

struct CurlHop {
    status: u32,
    redirect_url: String,
    body: Vec<u8>,
}

/// One curl request without following redirects. The body is read through a
/// byte cap (curl's own `--max-filesize` does not cover unknown-length
/// responses); curl is killed as soon as the cap is exceeded.
fn curl_single_hop(
    url: &str,
    api_key: &str,
    use_bearer: bool,
    max_time_secs: u32,
    max_bytes: u64,
    scope: FetchScope,
) -> Result<CurlHop, String> {
    validate_http_url(url)?;
    let (host, port) = url_host_port(url).ok_or_else(|| "URL is missing a host".to_string())?;
    let loopback_name = crate::net_guard::parse_ip_literal(&host).is_none()
        && crate::proxy_bridge::is_loopback_host(&host);
    if scope == FetchScope::PublicOnly
        && (loopback_name || crate::net_guard::is_non_public_literal_or_localhost(&host))
    {
        return Err("Refusing to contact a local or private address".to_string());
    }
    let proxy_stanza = crate::proxy_bridge::curl_proxy_config_stanza(url)?;
    // Direct egress: resolve once here and pin curl to the checked addresses
    // so a second (rebinding) lookup cannot change the target. Through a proxy
    // the proxy resolves the name, so only literal addresses can be checked.
    let mut resolve_line = String::new();
    if proxy_stanza.is_none() && loopback_name {
        // `*.localhost` counts as loopback for routing, so pin it without a DNS query
        // (a resolver could answer it with a LAN or public address).
        resolve_line = format!(
            "resolve = \"{}:{port}:127.0.0.1\"\n",
            utils::curl_config_escape(&crate::net_guard::canonical_host(&host)),
        );
    } else if proxy_stanza.is_none() && crate::net_guard::parse_ip_literal(&host).is_none() && !crate::net_guard::is_localhost_name(&host) {
        let addrs = if scope == FetchScope::PublicOnly {
            crate::net_guard::resolve_public(&host, port)?
        } else {
            crate::net_guard::resolve_public(&host, port)
                .or_else(|_| crate::net_guard::resolve_private(&host, port))?
        };
        let list: Vec<String> = addrs
            .iter()
            .map(|a| match a.ip() {
                std::net::IpAddr::V4(v4) => v4.to_string(),
                std::net::IpAddr::V6(v6) => format!("[{v6}]"),
            })
            .collect();
        resolve_line = format!(
            "resolve = \"{}:{port}:{}\"\n",
            utils::curl_config_escape(&crate::net_guard::canonical_host(&host)),
            list.join(",")
        );
    }

    // Always pass URL, optional auth headers, and active proxy via `--config -` on stdin, never argv.
    let mut cmd = Command::new("curl");
    cmd.args([
        // First: the user's ~/.curlrc could change the route.
        "-q",
        "-fsS",
        // `[1-9]` and `{a,b}` in an address are part of it, not a list of addresses.
        "--globoff",
        "--max-time",
        &max_time_secs.to_string(),
        "--max-filesize",
        &max_bytes.to_string(),
        "--proto",
        "=http,https",
        "--proto-redir",
        "=https",
        "--max-redirs",
        "0",
        "-w",
        "%{stderr}APSIS_META %{http_code} %{redirect_url}\n",
        "--config",
        "-",
    ])
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed to run curl: {e}"))?;

    let mut config = format!("url = \"{}\"\n", utils::curl_config_escape(url));
    if use_bearer && !api_key.is_empty() {
        config.push_str(&format!(
            "header = \"Authorization: Bearer {}\"\n",
            utils::curl_config_escape(api_key)
        ));
    }
    config.push_str(&resolve_line);
    if let Some(proxy_line) = proxy_stanza {
        config.push_str(&proxy_line);
    } else if crate::proxy_bridge::is_loopback_host(&host) {
        // An `http_proxy` variable would send a request for this computer to that proxy.
        config.push_str("noproxy = \"*\"\n");
    }
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(config.as_bytes());
    }

    let stderr_reader = child.stderr.take().map(|mut e| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = (&mut e).take(64 * 1024).read_to_end(&mut buf);
            // Keep draining so curl never blocks on a full pipe.
            let _ = std::io::copy(&mut e, &mut std::io::sink());
            String::from_utf8_lossy(&buf).into_owned()
        })
    });
    let mut body = Vec::new();
    let mut exceeded = false;
    if let Some(mut stdout) = child.stdout.take() {
        let mut chunk = [0u8; 16 * 1024];
        loop {
            match stdout.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    if body.len() as u64 + n as u64 > max_bytes {
                        exceeded = true;
                        break;
                    }
                    body.extend_from_slice(&chunk[..n]);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
    }
    if exceeded {
        let _ = child.kill();
    }
    let status = child
        .wait()
        .map_err(|e| format!("Failed to run curl: {e}"))?;
    let stderr_text = stderr_reader
        .and_then(|h| h.join().ok())
        .unwrap_or_default();
    if exceeded {
        return Err("Response is larger than the allowed limit".to_string());
    }
    let mut http_status = 0u32;
    let mut redirect_url = String::new();
    let mut err_lines: Vec<&str> = Vec::new();
    for line in stderr_text.lines() {
        if let Some(meta) = line.strip_prefix(META_PREFIX) {
            let mut it = meta.splitn(2, ' ');
            http_status = it.next().and_then(|c| c.trim().parse().ok()).unwrap_or(0);
            redirect_url = it.next().unwrap_or("").trim().to_string();
        } else {
            err_lines.push(line);
        }
    }
    if !status.success() {
        return Err(format!(
            "Request failed ({}): {}",
            status,
            redact_secret(err_lines.join(" ").trim(), api_key)
        ));
    }
    Ok(CurlHop {
        status: http_status,
        redirect_url,
        body,
    })
}

/// Fetches `url`, following at most `MAX_REDIRECTS` redirects. Redirect
/// targets are validated like the first URL, must be https, and must be
/// publicly routable; nothing is followed when the origin is loopback/LAN.
/// The API key is only sent to the first URL.
fn curl_fetch_bytes_scoped(
    url: &str,
    api_key: &str,
    use_bearer: bool,
    max_time_secs: u32,
    max_bytes: u64,
    scope: FetchScope,
) -> Result<Vec<u8>, String> {
    if api_key.chars().any(|c| c.is_control()) {
        return Err("API key contains control characters".to_string());
    }
    let started = Instant::now();
    let mut current = url.to_string();
    let mut hop_scope = scope;
    for hop in 0..=MAX_REDIRECTS {
        let elapsed = started.elapsed().as_secs() as u32;
        let remaining = max_time_secs.saturating_sub(elapsed).max(1);
        let result = curl_single_hop(
            &current,
            if hop == 0 { api_key } else { "" },
            hop == 0 && use_bearer,
            remaining,
            max_bytes,
            hop_scope,
        )?;
        if (300..400).contains(&result.status) && !result.redirect_url.is_empty() {
            if hop == MAX_REDIRECTS {
                return Err("Too many redirects".to_string());
            }
            let origin_host = url_host(&current).unwrap_or_default();
            if crate::net_guard::is_non_public_literal_or_localhost(&origin_host) {
                return Err("Redirects from local or private servers are not followed".to_string());
            }
            let next = result.redirect_url;
            if !next.to_ascii_lowercase().starts_with("https://") {
                return Err("Refusing to follow a redirect to a non-https URL".to_string());
            }
            validate_http_url(&next)?;
            current = next;
            hop_scope = FetchScope::PublicOnly;
            continue;
        }
        return Ok(result.body);
    }
    Err("Too many redirects".to_string())
}

fn curl_fetch_bytes(
    url: &str,
    api_key: &str,
    use_bearer: bool,
    max_time_secs: u32,
    max_file_size: u64,
) -> Result<Vec<u8>, String> {
    curl_fetch_bytes_scoped(
        url,
        api_key,
        use_bearer,
        max_time_secs,
        max_file_size,
        FetchScope::Configured,
    )
}

fn curl_fetch_text(
    url: &str,
    api_key: &str,
    use_bearer: bool,
    max_time_secs: u32,
    max_file_size: u64,
) -> Result<String, String> {
    let bytes = curl_fetch_bytes(url, api_key, use_bearer, max_time_secs, max_file_size)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

const MAX_GIF_DOWNLOAD_BYTES: u64 = 50 * 1024 * 1024;
const MAX_GIF_PREVIEW_BYTES: u64 = 5 * 1024 * 1024;

/// Scope for a media/preview URL taken from a repository response: private
/// hosts are only reachable when they are the configured repository's own host.
fn scope_for_item_url(item: &GifItem, url: &str) -> FetchScope {
    let same_origin_as_repo = list_repos()
        .iter()
        .find(|r| r.name == item.repo_name)
        .is_some_and(|r| same_origin(&r.endpoint_or_path, url));
    if same_origin_as_repo {
        FetchScope::Configured
    } else {
        FetchScope::PublicOnly
    }
}

/// Scheme, host and effective port all match (a repo on one port must not vouch
/// for another service on the same private host).
fn same_origin(a: &str, b: &str) -> bool {
    let scheme = |u: &str| u.split_once("://").map(|(s, _)| s.to_ascii_lowercase());
    match (scheme(a), scheme(b), url_host_port(a), url_host_port(b)) {
        (Some(sa), Some(sb), Some((ha, pa)), Some((hb, pb))) => {
            sa == sb && pa == pb && ha.eq_ignore_ascii_case(&hb)
        }
        _ => false,
    }
}

fn curl_download_to_file(url: &str, dest: &Path, scope: FetchScope) -> Result<(), String> {
    let bytes = curl_fetch_bytes_scoped(url, "", false, 30, MAX_GIF_DOWNLOAD_BYTES, scope)
        // Never echo the media URL here: CDN links may be signed.
        .map_err(|e| format!("Download failed ({})", e.split(':').next().unwrap_or("error")))?;
    std::fs::write(dest, &bytes).map_err(|e| format!("Failed to store downloaded GIF: {e}"))?;
    utils::set_file_mode(dest, 0o600);
    Ok(())
}

/// Removes expired and surplus files from the GIF download cache.
fn prune_gif_cache(dir: &Path, max_age: std::time::Duration, max_total: u64) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    for entry in rd.flatten() {
        let Ok(meta) = entry.metadata() else { continue };
        if !meta.is_file() {
            continue;
        }
        let modified = meta.modified().unwrap_or(UNIX_EPOCH);
        let expired = now.duration_since(modified).map(|a| a > max_age).unwrap_or(false);
        if expired {
            let _ = std::fs::remove_file(entry.path());
        } else {
            files.push((modified, meta.len(), entry.path()));
        }
    }
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    files.sort_by_key(|f| f.0);
    for (_, len, path) in files {
        if total <= max_total {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
}

/// Evicts old GIF cache entries (14 days / 256 MiB). Safe to call repeatedly;
/// runs once per process.
pub(crate) fn prune_gif_cache_once() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        prune_gif_cache(
            &gif_cache_dir(),
            std::time::Duration::from_secs(14 * 24 * 3600),
            256 * 1024 * 1024,
        );
    });
}

fn effective_limit(limit: usize) -> usize {
    if limit == 0 {
        24
    } else {
        limit.min(50)
    }
}

fn value_as_string(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Object(o) => o.get("url").and_then(value_as_string),
        _ => None,
    }
}

fn value_as_i32(v: &Value) -> Option<i32> {
    match v {
        Value::Number(n) => n
            .as_i64()
            .map(|n| n as i32)
            .or_else(|| n.as_f64().map(|f| f as i32)),
        Value::String(s) => s.trim().parse::<f64>().ok().map(|f| f as i32),
        _ => None,
    }
}

fn str_field(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|k| obj.get(*k).and_then(value_as_string))
}

fn i32_field(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> i32 {
    keys.iter()
        .find_map(|k| obj.get(*k).and_then(value_as_i32))
        .unwrap_or(0)
}

fn tags_haystack(obj: &serde_json::Map<String, Value>) -> String {
    match obj.get("tags") {
        Some(Value::Array(arr)) => arr
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" "),
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    }
}

pub(crate) fn parse_custom_json_response(
    raw: &str,
    repo_name: &str,
    filter_query: Option<&str>,
    limit: usize,
) -> Result<Vec<GifItem>, String> {
    let value: Value =
        serde_json::from_str(raw).map_err(|e| format!("Invalid JSON from GIF repository: {e}"))?;
    let entries: Vec<Value> = match &value {
        Value::Array(arr) => arr.clone(),
        Value::Object(obj) => ["results", "gifs", "items", "data"]
            .iter()
            .find_map(|k| obj.get(*k).and_then(Value::as_array).cloned())
            .ok_or_else(|| "GIF repository JSON has no results array".to_string())?,
        _ => return Err("GIF repository JSON must be an array or object".to_string()),
    };

    let needle = filter_query
        .map(|q| q.trim().to_ascii_lowercase())
        .filter(|q| !q.is_empty());
    let limit = effective_limit(limit);
    let mut out = Vec::new();
    for (idx, entry) in entries.iter().enumerate() {
        if out.len() >= limit {
            break;
        }
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let Some(media_url) = str_field(obj, &["url", "media_url", "gif", "mp4"]) else {
            continue;
        };
        let title =
            str_field(obj, &["title", "name", "description"]).unwrap_or_else(|| "GIF".to_string());
        if let Some(n) = &needle {
            let hay = format!("{title} {}", tags_haystack(obj)).to_ascii_lowercase();
            if !hay.contains(n.as_str()) {
                continue;
            }
        }
        let preview_url = str_field(obj, &["preview_url", "preview", "thumb", "thumbnail"])
            .unwrap_or_else(|| media_url.clone());
        let id = str_field(obj, &["id"]).unwrap_or_else(|| format!("{media_url}#{idx}"));
        out.push(GifItem {
            id,
            title,
            media_url,
            preview_url,
            local_path: None,
            width: i32_field(obj, &["width"]),
            height: i32_field(obj, &["height"]),
            repo_name: repo_name.to_string(),
        });
    }
    Ok(out)
}

fn format_dims(obj: &serde_json::Map<String, Value>) -> (i32, i32) {
    if let Some(dims) = obj.get("dims").and_then(Value::as_array) {
        let w = dims.first().and_then(value_as_i32).unwrap_or(0);
        let h = dims.get(1).and_then(value_as_i32).unwrap_or(0);
        return (w, h);
    }
    (i32_field(obj, &["width"]), i32_field(obj, &["height"]))
}

pub(crate) fn parse_tenor_v2_response(
    raw: &str,
    repo_name: &str,
    limit: usize,
) -> Result<Vec<GifItem>, String> {
    let value: Value =
        serde_json::from_str(raw).map_err(|e| format!("Invalid Tenor response: {e}"))?;
    let results = value
        .get("results")
        .and_then(Value::as_array)
        .ok_or_else(|| "Tenor response has no results array".to_string())?;

    let mut out = Vec::new();
    for entry in results.iter() {
        if out.len() >= effective_limit(limit) {
            break;
        }
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let Some(formats) = obj.get("media_formats").and_then(Value::as_object) else {
            continue;
        };
        let pick = |k: &str| formats.get(k).and_then(Value::as_object);
        let chosen = pick("mp4").or_else(|| pick("gif")).or_else(|| pick("tinygif"));
        let Some(chosen) = chosen else {
            continue;
        };
        let Some(media_url) = chosen.get("url").and_then(value_as_string) else {
            continue;
        };
        let (mut width, mut height) = format_dims(chosen);
        if width <= 0 {
            if let Some(gif_fmt) = pick("gif") {
                let dims = format_dims(gif_fmt);
                width = dims.0;
                height = dims.1;
            }
        }
        let preview_url = pick("tinygif")
            .and_then(|f| f.get("url"))
            .and_then(value_as_string)
            .or_else(|| chosen.get("preview").and_then(value_as_string))
            .unwrap_or_else(|| media_url.clone());
        let title = str_field(obj, &["title", "content_description"])
            .unwrap_or_else(|| "GIF".to_string());
        let id = str_field(obj, &["id"]).unwrap_or_else(|| media_url.clone());
        out.push(GifItem {
            id,
            title,
            media_url,
            preview_url,
            local_path: None,
            width,
            height,
            repo_name: repo_name.to_string(),
        });
    }
    Ok(out)
}

pub(crate) fn parse_giphy_v1_response(
    raw: &str,
    repo_name: &str,
    limit: usize,
) -> Result<Vec<GifItem>, String> {
    let value: Value =
        serde_json::from_str(raw).map_err(|e| format!("Invalid GIPHY response: {e}"))?;
    let entries = value
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(|| "GIPHY response has no data array".to_string())?;

    let mut out = Vec::new();
    for entry in entries.iter() {
        if out.len() >= effective_limit(limit) {
            break;
        }
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let Some(images) = obj.get("images").and_then(Value::as_object) else {
            continue;
        };
        let pick = |k: &str| images.get(k).and_then(Value::as_object);
        let original_mp4 = pick("original_mp4");
        let original = pick("original");
        let media_url = original_mp4
            .and_then(|f| f.get("mp4"))
            .and_then(value_as_string)
            .or_else(|| original.and_then(|f| f.get("url")).and_then(value_as_string));
        let Some(media_url) = media_url else {
            continue;
        };
        let (width, height) = original_mp4
            .map(|f| (i32_field(f, &["width"]), i32_field(f, &["height"])))
            .filter(|(w, _)| *w > 0)
            .or_else(|| {
                original.map(|f| (i32_field(f, &["width"]), i32_field(f, &["height"])))
            })
            .unwrap_or((0, 0));
        let preview_url = pick("fixed_width_small_still")
            .and_then(|f| f.get("url"))
            .and_then(value_as_string)
            .or_else(|| original.and_then(|f| f.get("url")).and_then(value_as_string))
            .unwrap_or_else(|| media_url.clone());
        let title = str_field(obj, &["title"]).unwrap_or_else(|| "GIF".to_string());
        let id = str_field(obj, &["id"]).unwrap_or_else(|| media_url.clone());
        out.push(GifItem {
            id,
            title,
            media_url,
            preview_url,
            local_path: None,
            width,
            height,
            repo_name: repo_name.to_string(),
        });
    }
    Ok(out)
}

fn poster_cache_path(video_path: &Path) -> Option<PathBuf> {
    let meta = std::fs::metadata(video_path).ok()?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let key = format!("{}|{}|{mtime}", video_path.to_string_lossy(), meta.len());
    Some(
        gif_cache_dir()
            .join("posters")
            .join(format!("{}.jpg", fnv1a_hex(key.as_bytes()))),
    )
}

fn local_poster_for(video_path: &Path, probed_thumb: Option<String>) -> Option<String> {
    let dest = poster_cache_path(video_path)?;
    if dest.is_file() {
        return dest.to_str().map(ToOwned::to_owned);
    }
    let thumb = probed_thumb?;
    if let Some(parent) = dest.parent() {
        ensure_private_dir(parent).ok()?;
    }
    std::fs::copy(&thumb, &dest).ok()?;
    set_mode(&dest, 0o600);
    dest.to_str().map(ToOwned::to_owned)
}

fn extension_lowercase(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn search_local_folder(
    repo: &GifRepoConfig,
    query: &str,
    limit: usize,
) -> Result<Vec<GifItem>, String> {
    let root = Path::new(repo.endpoint_or_path.trim());
    if !root.is_dir() {
        return Err(format!("Local GIF folder not found: {}", root.display()));
    }

    let mut files: Vec<PathBuf> = Vec::new();
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if file_type.is_dir() {
                if depth < 2 {
                    stack.push((path, depth + 1));
                }
            } else if file_type.is_file()
                && matches!(
                    extension_lowercase(&path).as_str(),
                    "gif" | "mp4" | "webm"
                )
            {
                files.push(path);
            }
        }
    }
    files.sort();

    let needle = query.trim().to_ascii_lowercase();
    let mut matched: Vec<PathBuf> = files
        .into_iter()
        .filter(|p| {
            if needle.is_empty() {
                return true;
            }
            let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            let parent = p
                .parent()
                .and_then(|d| d.file_name())
                .and_then(|n| n.to_str())
                .unwrap_or("");
            format!("{name} {parent}")
                .to_ascii_lowercase()
                .contains(needle.as_str())
        })
        .collect();
    matched.truncate(limit);

    let mut out = Vec::new();
    for path in matched {
        let path_str = path.to_string_lossy().into_owned();
        let title = path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| "GIF".to_string());
        let (width, height, preview_url) = if extension_lowercase(&path) == "gif" {
            // The .gif itself is decoded directly by GDK for the preview.
            let (w, h) = image::image_dimensions(&path)
                .map(|(w, h)| (w as i32, h as i32))
                .unwrap_or((0, 0));
            (w, h, String::new())
        } else {
            let meta = crate::media_probe::probe_video_and_thumbnail(&path_str);
            let poster = local_poster_for(&path, meta.thumbnail_path.clone());
            (meta.width, meta.height, poster.unwrap_or_default())
        };
        out.push(GifItem {
            id: path_str.clone(),
            title,
            media_url: String::new(),
            preview_url,
            local_path: Some(path_str),
            width,
            height,
            repo_name: repo.name.clone(),
        });
    }
    Ok(out)
}

fn api_base(endpoint: &str, default: &str) -> String {
    let trimmed = endpoint.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        default.to_string()
    } else {
        trimmed.to_string()
    }
}

pub(crate) fn search_repo(
    repo: &GifRepoConfig,
    query: &str,
    limit: usize,
) -> Result<Vec<GifItem>, String> {
    validate_repo_endpoint(&repo.kind, &repo.endpoint_or_path)?;
    let limit = effective_limit(limit);
    let q = query.trim();

    match repo.kind {
        GifRepoKind::LocalFolder => search_local_folder(repo, query, limit),
        GifRepoKind::CustomJson => {
            let url = build_custom_json_url(&repo.endpoint_or_path, query);
            validate_http_url(&url)?;
            let raw = curl_fetch_text(&url, &repo.api_key, true, 10, 10_485_760)?;
            let filter = endpoint_is_static_json(&repo.endpoint_or_path).then_some(query);
            let mut items = parse_custom_json_response(&raw, &repo.name, filter, limit)?;
            for item in &mut items {
                item.media_url = resolve_relative_url(&repo.endpoint_or_path, &item.media_url);
                item.preview_url =
                    resolve_relative_url(&repo.endpoint_or_path, &item.preview_url);
            }
            Ok(items)
        }
        GifRepoKind::TenorV2 => {
            const DEFAULT_BASE: &str = "https://tenor.googleapis.com/v2";
            let base = api_base(&repo.endpoint_or_path, DEFAULT_BASE);
            let mut url = if q.is_empty() {
                format!("{base}/featured?limit={limit}&media_filter=gif,tinygif,mp4")
            } else {
                format!(
                    "{base}/search?q={}&limit={limit}&media_filter=gif,tinygif,mp4",
                    percent_encode(q)
                )
            };
            if !repo.api_key.is_empty() {
                url.push_str(&format!("&key={}", percent_encode(&repo.api_key)));
            } else if base == DEFAULT_BASE {
                return Err("Tenor v2 repository needs an API key".to_string());
            }
            validate_http_url(&url)?;
            let raw = curl_fetch_text(&url, &repo.api_key, false, 10, 10_485_760)?;
            parse_tenor_v2_response(&raw, &repo.name, limit)
        }
        GifRepoKind::GiphyV1 => {
            const DEFAULT_BASE: &str = "https://api.giphy.com/v1/gifs";
            let base = api_base(&repo.endpoint_or_path, DEFAULT_BASE);
            let mut url = if q.is_empty() {
                format!("{base}/trending?limit={limit}")
            } else {
                format!("{base}/search?q={}&limit={limit}", percent_encode(q))
            };
            if !repo.api_key.is_empty() {
                url.push_str(&format!("&api_key={}", percent_encode(&repo.api_key)));
            } else if base == DEFAULT_BASE {
                return Err("GIPHY v1 repository needs an API key".to_string());
            }
            validate_http_url(&url)?;
            let raw = curl_fetch_text(&url, &repo.api_key, false, 10, 10_485_760)?;
            parse_giphy_v1_response(&raw, &repo.name, limit)
        }
    }
}

/// `remote`: the file was downloaded from a repository, so ffmpeg is limited to
/// the demuxers such clips need.
fn probe_local_media(path: &Path, item: &GifItem, remote: bool) -> (i32, i32, i32, Option<String>) {
    if extension_lowercase(path) == "gif" {
        let (w, h) = image::image_dimensions(path)
            .map(|(w, h)| (w as i32, h as i32))
            .unwrap_or((item.width, item.height));
        return (w, h, 0, None);
    }
    let path_str = path.to_string_lossy().into_owned();
    let meta = if remote {
        crate::media_probe::probe_remote_video_and_thumbnail(&path_str)
    } else {
        crate::media_probe::probe_video_and_thumbnail(&path_str)
    };
    let width = if meta.width > 0 { meta.width } else { item.width };
    let height = if meta.height > 0 {
        meta.height
    } else {
        item.height
    };
    (width, height, meta.duration.max(0), meta.thumbnail_path)
}

fn url_extension(url: &str) -> &'static str {
    let path = url.split(['?', '#']).next().unwrap_or("");
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".gif") {
        "gif"
    } else if lower.ends_with(".webm") {
        "webm"
    } else {
        "mp4"
    }
}

pub(crate) fn download_gif_to_temp(
    item: &GifItem,
) -> Result<(PathBuf, i32, i32, i32, Option<String>), String> {
    if let Some(local) = &item.local_path {
        let path = PathBuf::from(local);
        if !path.is_file() {
            return Err(format!("Local GIF file not found: {local}"));
        }
        let (width, height, duration, thumb) = probe_local_media(&path, item, false);
        return Ok((path, width, height, duration, thumb));
    }

    let url = item.media_url.trim();
    if url.is_empty() {
        return Err("GIF has no download URL".to_string());
    }
    validate_http_url(url)?;

    let dir = gif_cache_dir();
    ensure_private_dir(&dir)?;
    prune_gif_cache_once();
    let scope = scope_for_item_url(item, url);
    let cache_key = format!("{}|{url}", item.id);
    let dest = dir.join(format!(
        "gif-{}.{}",
        fnv1a_hex(cache_key.as_bytes()),
        url_extension(url)
    ));
    let cached = dest.is_file()
        && std::fs::metadata(&dest).map(|m| m.len() > 0).unwrap_or(false);
    if !cached {
        let tmp_path = dir.join(format!(
            ".download-{}-{}.part",
            std::process::id(),
            ID_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp_path);
        if let Err(e) = curl_download_to_file(url, &tmp_path, scope) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(e);
        }
        set_mode(&tmp_path, 0o600);
        if std::fs::metadata(&tmp_path).map(|m| m.len()).unwrap_or(0) == 0 {
            let _ = std::fs::remove_file(&tmp_path);
            return Err("Downloaded GIF was empty".to_string());
        }
        std::fs::rename(&tmp_path, &dest)
            .map_err(|e| format!("Failed to store downloaded GIF: {e}"))?;
        set_mode(&dest, 0o600);
    }

    let (width, height, duration, thumb) = probe_local_media(&dest, item, true);
    Ok((dest, width, height, duration, thumb))
}

/// A picker thumbnail never needs more; each one decoded at this size is 64 MiB.
const MAX_PREVIEW_SIDE: u32 = 8192;
const MAX_PREVIEW_PIXELS: u64 = 16 * 1024 * 1024;

/// Reads the size an image declares in its header, without decoding, so a few-KB
/// file that claims 60000x60000 never reaches the decoder. GIF is parsed by hand
/// (logical screen descriptor); PNG/JPEG/WebP go through the `image` crate. Anything
/// else (an SVG, which GTK would rasterise at whatever size it declares) is refused:
/// previews are GIF, WebP, PNG or JPEG.
fn declared_size_within_limits(bytes: &[u8]) -> bool {
    let dims = if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        if bytes.len() < 10 {
            return false;
        }
        Some((
            u32::from(u16::from_le_bytes([bytes[6], bytes[7]])),
            u32::from(u16::from_le_bytes([bytes[8], bytes[9]])),
        ))
    } else {
        match image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format() {
            Ok(reader) if reader.format().is_some() => match reader.into_dimensions() {
                Ok(d) => Some(d),
                // A recognised format whose header will not parse is not worth decoding.
                Err(_) => return false,
            },
            _ => None,
        }
    };
    match dims {
        Some((w, h)) => {
            w <= MAX_PREVIEW_SIDE && h <= MAX_PREVIEW_SIDE && u64::from(w) * u64::from(h) <= MAX_PREVIEW_PIXELS
        }
        None => false,
    }
}

pub(crate) fn load_gif_preview_into_picture(picture: &gtk::Picture, item: &GifItem) {
    let is_remote_preview =
        item.preview_url.starts_with("http://") || item.preview_url.starts_with("https://");
    let local_preview: Option<String> = if !item.preview_url.is_empty() && !is_remote_preview {
        Some(item.preview_url.clone())
    } else {
        item.local_path.clone()
    };

    if let Some(path) = local_preview {
        if extension_lowercase(Path::new(&path)) == "gif" {
            utils::spawn(clone!(#[weak] picture, async move {
                let read_path = path.clone();
                let bytes = gio::spawn_blocking(move || std::fs::read(&read_path)).await;
                if let Ok(Ok(bytes)) = bytes {
                    if !bytes.is_empty()
                        && bytes.len() <= 20 * 1024 * 1024
                        && declared_size_within_limits(&bytes)
                    {
                        if let Ok(tex) =
                            gtk::gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes))
                        {
                            picture.set_paintable(Some(&tex));
                        }
                    }
                }
            }));
        } else {
            utils::spawn(clone!(#[weak] picture, async move {
                let decode_path = path.clone();
                if let Ok(Ok(tex)) =
                    gio::spawn_blocking(move || utils::decode_image_from_path(&decode_path)).await
                {
                    picture.set_paintable(Some(&tex));
                }
            }));
        }
        return;
    }

    let url = if !item.preview_url.is_empty() {
        item.preview_url.clone()
    } else {
        item.media_url.clone()
    };
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return;
    }
    if let Err(e) = validate_http_url(&url) {
        log::warn!("Skipping GIF preview: {e}");
        return;
    }
    let scope_item = item.clone();
    utils::spawn(clone!(#[weak] picture, async move {
        let fetch_url = url.clone();
        let fetched = gio::spawn_blocking(move || {
            let scope = scope_for_item_url(&scope_item, &fetch_url);
            curl_fetch_bytes_scoped(&fetch_url, "", false, 10, MAX_GIF_PREVIEW_BYTES, scope)
        })
        .await;
        if let Ok(Ok(bytes)) = fetched {
            if !declared_size_within_limits(&bytes) {
                log::warn!("Skipping GIF preview: declared image size is too large");
                return;
            }
            if let Ok(tex) = gtk::gdk::Texture::from_bytes(&glib::Bytes::from_owned(bytes)) {
                picture.set_paintable(Some(&tex));
            }
        }
    }));
}

fn repo_kind_from_combo_index(idx: u32) -> GifRepoKind {
    match idx {
        1 => GifRepoKind::LocalFolder,
        2 => GifRepoKind::TenorV2,
        3 => GifRepoKind::GiphyV1,
        _ => GifRepoKind::CustomJson,
    }
}

pub(crate) fn show_manage_gif_repos_dialog(
    parent: Option<&gtk::Window>,
    on_changed: impl Fn() + 'static,
) -> adw::Window {
    let on_changed: Rc<dyn Fn()> = Rc::new(on_changed);

    let mut builder = adw::Window::builder()
        .title(gettext("Manage Custom GIF Repositories"))
        .default_width(540)
        .default_height(620);
    if let Some(p) = parent {
        builder = builder.transient_for(p).modal(true);
    }
    let dialog = builder.build();

    let toast_overlay = adw::ToastOverlay::new();
    // This and `rebuild` hold the widgets weakly: handlers of those widgets own both.
    let show_toast: Rc<dyn Fn(String)> = Rc::new(clone!(#[weak] toast_overlay, move |msg: String| {
        toast_overlay.add_toast(utils::toast(&msg));
    }));

    let tv = adw::ToolbarView::new();
    tv.add_top_bar(&adw::HeaderBar::new());

    let vbox = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_top(14)
        .margin_bottom(14)
        .margin_start(16)
        .margin_end(16)
        .build();

    let repos_heading = gtk::Label::new(Some(&gettext("Repositories")));
    repos_heading.set_xalign(0.0);
    repos_heading.add_css_class("title-4");
    vbox.append(&repos_heading);

    let repos_list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .build();
    repos_list.add_css_class("boxed-list");
    vbox.append(&repos_list);

    let status_label = gtk::Label::new(None);
    status_label.set_xalign(0.0);
    status_label.set_wrap(true);
    status_label.add_css_class("dim-label");
    vbox.append(&status_label);

    let rebuild_holder: Rc<RefCell<std::rc::Weak<dyn Fn()>>> =
        Rc::new(RefCell::new(std::rc::Weak::<fn()>::new()));
    let rebuild: Rc<dyn Fn()> = {
        let holder = rebuild_holder.clone();
        let toast = show_toast.clone();
        let changed = on_changed.clone();
        Rc::new(clone!(#[weak(rename_to = list)] repos_list, #[weak(rename_to = status)] status_label, move || {
            while let Some(child) = list.first_child() {
                list.remove(&child);
            }
            let repos = list_repos();
            if repos.is_empty() {
                let row = adw::ActionRow::builder()
                    .title(gettext("No custom GIF repositories yet"))
                    .subtitle(gettext("Add a Custom JSON, Local Folder, Tenor, or GIPHY source below"))
                    .build();
                list.append(&row);
                return;
            }
            for repo in repos {
                let row = adw::ActionRow::builder()
                    .title(utils::escape(&repo.name))
                    .subtitle(utils::escape(&repo.endpoint_or_path))
                    .build();
                let badge = gtk::Label::new(Some(repo.kind.badge()));
                badge.add_css_class("caption");
                badge.add_css_class("accent");
                badge.set_valign(gtk::Align::Center);
                row.add_prefix(&badge);

                // Capture per-row values before any handler moves them.
                let repo_for_test = repo.clone();
                let repo_id_for_switch = repo.id.clone();
                let repo_id_for_delete = repo.id.clone();
                let repo_name_for_delete = repo.name.clone();

                let enable_switch = gtk::Switch::builder()
                    .active(repo.enabled)
                    .valign(gtk::Align::Center)
                    .tooltip_text(gettext("Enabled"))
                    .build();
                enable_switch.connect_active_notify(
                    clone!(#[strong] holder, #[strong] toast, #[strong] changed, move |sw| {
                        match set_repo_enabled(&repo_id_for_switch, sw.is_active()) {
                            Ok(_) => changed(),
                            Err(e) => {
                                toast(e);
                                if let Some(f) = holder.borrow().upgrade() {
                                    f();
                                }
                            }
                        }
                    }),
                );
                row.add_suffix(&enable_switch);

                let test_btn = gtk::Button::with_label(&gettext("Test"));
                test_btn.set_valign(gtk::Align::Center);
                test_btn.connect_clicked(
                    clone!(#[weak] status, #[strong] toast, move |btn| {
                        btn.set_sensitive(false);
                        status.set_label(&gettext_f(
                            "Testing {name}…",
                            &[("name", &repo_for_test.name)],
                        ));
                        let repo = repo_for_test.clone();
                        let btn_weak = btn.downgrade();
                        utils::spawn(clone!(#[weak] status, #[strong] toast, async move {
                            let started = Instant::now();
                            let result = gio::spawn_blocking(move || {
                                search_repo(&repo, "", 8)
                            })
                            .await;
                            let ms = started.elapsed().as_millis();
                            match result {
                                Ok(Ok(items)) => {
                                    let msg = format!("OK · {} GIFs ({ms} ms)", items.len());
                                    status.set_label(&msg);
                                    toast(msg);
                                }
                                Ok(Err(e)) => {
                                    status.set_label(&e);
                                    toast(e);
                                }
                                Err(_) => {
                                    let msg = gettext("GIF repository test failed");
                                    status.set_label(&msg);
                                    toast(msg);
                                }
                            }
                            if let Some(btn) = btn_weak.upgrade() {
                                btn.set_sensitive(true);
                            }
                        }));
                    }),
                );
                row.add_suffix(&test_btn);

                let delete_btn = gtk::Button::from_icon_name("user-trash-symbolic");
                delete_btn.add_css_class("flat");
                delete_btn.set_valign(gtk::Align::Center);
                delete_btn.set_tooltip_text(Some(&gettext("Delete Repository")));
                delete_btn.connect_clicked(
                    clone!(#[strong] holder, #[strong] toast, #[strong] changed, move |_| {
                        match delete_repo(&repo_id_for_delete) {
                            Ok(_) => {
                                toast(gettext_f(
                                    "Deleted {name}",
                                    &[("name", &repo_name_for_delete)],
                                ));
                                changed();
                                if let Some(f) = holder.borrow().upgrade() {
                                    f();
                                }
                            }
                            Err(e) => toast(e),
                        }
                    }),
                );
                row.add_suffix(&delete_btn);
                list.append(&row);
            }
        }))
    };
    *rebuild_holder.borrow_mut() = Rc::downgrade(&rebuild);

    let add_group = adw::PreferencesGroup::builder()
        .title(gettext("+ Add Custom GIF Repository"))
        .build();
    let name_row = adw::EntryRow::builder().title(gettext("Name")).build();
    let type_row = adw::ComboRow::builder()
        .title(gettext("Type"))
        .model(&gtk::StringList::new(&[
            &gettext("Custom JSON URL"),
            &gettext("Local Folder"),
            &gettext("Tenor v2 API"),
            &gettext("GIPHY v1 API"),
        ]))
        .build();
    let endpoint_row = adw::EntryRow::builder()
        .title(gettext("Endpoint URL"))
        .build();
    let browse_btn = gtk::Button::with_label(&gettext("Browse Folder…"));
    browse_btn.set_valign(gtk::Align::Center);
    browse_btn.set_visible(false);
    endpoint_row.add_suffix(&browse_btn);
    let api_key_row = adw::PasswordEntryRow::builder()
        .title(gettext("API Key (Optional)"))
        .build();
    add_group.add(&name_row);
    add_group.add(&type_row);
    add_group.add(&endpoint_row);
    add_group.add(&api_key_row);
    vbox.append(&add_group);

    type_row.connect_selected_notify(
        clone!(#[weak] endpoint_row, #[weak] browse_btn, move |row| {
            let is_local = row.selected() == 1;
            let title = if is_local {
                gettext("Folder Path")
            } else {
                gettext("Endpoint URL")
            };
            endpoint_row.set_title(&title);
            browse_btn.set_visible(is_local);
        }),
    );

    browse_btn.connect_clicked(clone!(#[weak] dialog, #[weak] endpoint_row, move |_| {
        utils::spawn(clone!(#[weak] dialog, #[weak] endpoint_row, async move {
            let file_dialog = gtk::FileDialog::builder()
                .title(gettext("Select GIF Folder"))
                .build();
            if let Ok(file) = file_dialog.select_folder_future(Some(&dialog)).await {
                // The chooser is a separate window the lock cannot close.
                if crate::ui::app_is_locked() {
                    return;
                }
                if let Some(path) = file.path() {
                    endpoint_row.set_text(&path.to_string_lossy());
                }
            }
        }));
    }));

    let save_btn = gtk::Button::with_label(&gettext("Save Repository"));
    save_btn.add_css_class("suggested-action");
    save_btn.add_css_class("pill");
    vbox.append(&save_btn);

    save_btn.connect_clicked(
        clone!(#[weak] name_row, #[weak] type_row, #[weak] endpoint_row, #[weak] api_key_row, #[strong] rebuild, #[strong] show_toast, #[strong] on_changed, move |_| {
            let config = GifRepoConfig {
                id: String::new(),
                name: name_row.text().to_string(),
                kind: repo_kind_from_combo_index(type_row.selected()),
                endpoint_or_path: endpoint_row.text().to_string(),
                api_key: api_key_row.text().to_string(),
                enabled: true,
            };
            match upsert_repo(config) {
                Ok(_) => {
                    name_row.set_text("");
                    endpoint_row.set_text("");
                    api_key_row.set_text("");
                    show_toast(gettext("GIF repository saved"));
                    rebuild();
                    on_changed();
                }
                Err(e) => show_toast(e),
            }
        }),
    );

    let io_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(6)
        .homogeneous(true)
        .build();
    let export_btn = gtk::Button::with_label(&gettext("Export JSON (Keys Redacted)"));
    let import_btn = gtk::Button::with_label(&gettext("Import JSON"));
    io_box.append(&export_btn);
    io_box.append(&import_btn);
    vbox.append(&io_box);

    export_btn.connect_clicked(clone!(#[weak] dialog, #[strong] show_toast, move |_| {
        utils::spawn(clone!(#[weak] dialog, #[strong] show_toast, async move {
            let file_dialog = gtk::FileDialog::builder()
                .title(gettext("Export GIF Repositories"))
                .initial_name("gif-repos.json")
                .build();
            let Ok(file) = file_dialog.save_future(Some(&dialog)).await else {
                return;
            };
            if crate::ui::app_is_locked() {
                return;
            }
            let Some(path) = file.path() else {
                show_toast(gettext("Export needs a local file"));
                return;
            };
            let payload = export_repos_json_redacted();
            let result =
                gio::spawn_blocking(move || utils::write_private_file(&path, payload.as_bytes())).await;
            match result {
                Ok(Ok(())) => show_toast(gettext("Exported GIF repositories (keys redacted)")),
                _ => show_toast(gettext("Export failed")),
            }
        }));
    }));

    import_btn.connect_clicked(clone!(#[weak] dialog, #[strong] rebuild, #[strong] show_toast, #[strong] on_changed, move |_| {
        utils::spawn(clone!(#[weak] dialog, #[strong] rebuild, #[strong] show_toast, #[strong] on_changed, async move {
            let file_dialog = gtk::FileDialog::builder()
                .title(gettext("Import GIF Repositories"))
                .build();
            let Ok(file) = file_dialog.open_future(Some(&dialog)).await else {
                return;
            };
            if crate::ui::app_is_locked() {
                return;
            }
            let Some(path) = file.path() else {
                show_toast(gettext("Import needs a local file"));
                return;
            };
            let result = gio::spawn_blocking(move || {
                let raw = std::fs::read_to_string(&path)
                    .map_err(|e| format!("Failed reading import file: {e}"))?;
                import_repos_json(&raw)
            })
            .await;
            match result {
                Ok(Ok(count)) => {
                    show_toast(gettext_f(
                        "Imported {count} GIF repositories",
                        &[("count", &count.to_string())],
                    ));
                    rebuild();
                    on_changed();
                }
                Ok(Err(e)) => show_toast(e),
                Err(_) => show_toast(gettext("Import failed")),
            }
        }));
    }));

    let sc = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&vbox)
        .build();
    tv.set_content(Some(&sc));
    toast_overlay.set_child(Some(&tv));
    dialog.set_content(Some(&toast_overlay));

    rebuild();
    dialog.present();
    dialog
}

// Wired into the QA sandbox during integration.
#[allow(dead_code)]
pub(crate) fn build_gif_browser_sandbox_window(
    parent: Option<&gtk::Window>,
    initial_query: &str,
) -> adw::Window {
    let mut builder = adw::Window::builder()
        .title(gettext("GIF Browser"))
        .default_width(440)
        .default_height(540);
    if let Some(p) = parent {
        builder = builder.transient_for(p);
    }
    let window = builder.build();

    let toast_overlay = adw::ToastOverlay::new();
    let tv = adw::ToolbarView::new();
    tv.add_top_bar(&adw::HeaderBar::new());

    let vbox = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .margin_top(10)
        .margin_bottom(10)
        .margin_start(10)
        .margin_end(10)
        .build();

    let toolbar = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(6)
        .build();
    let source_dropdown = gtk::DropDown::builder().hexpand(true).build();
    let manage_btn = gtk::Button::from_icon_name("emblem-system-symbolic");
    manage_btn.add_css_class("flat");
    manage_btn.add_css_class("circular");
    manage_btn.set_tooltip_text(Some(&gettext("Manage Custom GIF Repositories…")));
    toolbar.append(&source_dropdown);
    toolbar.append(&manage_btn);
    vbox.append(&toolbar);

    let search_entry = gtk::SearchEntry::builder()
        .placeholder_text(gettext("Search GIFs…"))
        .build();
    if !initial_query.is_empty() {
        search_entry.set_text(initial_query);
    }
    vbox.append(&search_entry);

    let status_label = gtk::Label::new(None);
    status_label.set_xalign(0.0);
    status_label.set_wrap(true);
    status_label.add_css_class("dim-label");
    vbox.append(&status_label);

    let flow = gtk::FlowBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .max_children_per_line(3)
        .min_children_per_line(3)
        .column_spacing(6)
        .row_spacing(6)
        .valign(gtk::Align::Start)
        .build();
    let sc = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&flow)
        .build();
    vbox.append(&sc);

    tv.set_content(Some(&vbox));
    toast_overlay.set_child(Some(&tv));
    window.set_content(Some(&toast_overlay));

    let sources: Rc<RefCell<Vec<GifRepoConfig>>> = Rc::new(RefCell::new(Vec::new()));
    let load_seq: Rc<Cell<u64>> = Rc::new(Cell::new(0));

    let load: Rc<dyn Fn()> = {
        let sources = sources.clone();
        let seq = load_seq.clone();
        let dropdown = source_dropdown.clone();
        let search = search_entry.clone();
        let flow = flow.clone();
        let status = status_label.clone();
        let overlay = toast_overlay.clone();
        Rc::new(move || {
            let my_seq = seq.get().wrapping_add(1);
            seq.set(my_seq);
            let selected = dropdown.selected() as usize;
            let repo = sources.borrow().get(selected).cloned();
            while let Some(child) = flow.first_child() {
                flow.remove(&child);
            }
            let Some(repo) = repo else {
                status.set_label(&gettext(
                    "No GIF repositories yet — use the gear button to add one",
                ));
                return;
            };
            let query = search.text().to_string();
            status.set_label(&gettext("Searching…"));
            utils::spawn(
                clone!(#[weak] flow, #[weak] status, #[weak] overlay, #[strong] seq, async move {
                    let repo_name = repo.name.clone();
                    let result = gio::spawn_blocking(move || search_repo(&repo, &query, 24)).await;
                    if seq.get() != my_seq {
                        return;
                    }
                    match result {
                        Ok(Ok(items)) => {
                            status.set_label(&gettext_f(
                                "{count} GIFs from {name}",
                                &[
                                    ("count", &items.len().to_string()),
                                    ("name", &repo_name),
                                ],
                            ));
                            for item in items {
                                let btn = gtk::Button::new();
                                btn.add_css_class("flat");
                                btn.add_css_class("card");
                                btn.set_overflow(gtk::Overflow::Hidden);
                                btn.set_tooltip_text(Some(&item.title));
                                let card_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
                                let pic = gtk::Picture::new();
                                pic.set_content_fit(gtk::ContentFit::Cover);
                                pic.set_can_shrink(true);
                                pic.set_size_request(156, 110);
                                load_gif_preview_into_picture(&pic, &item);
                                card_box.append(&pic);
                                let cap = gtk::Label::builder()
                                    .label(&item.title)
                                    .xalign(0.0)
                                    .ellipsize(gtk::pango::EllipsizeMode::End)
                                    .max_width_chars(20)
                                    .margin_top(6)
                                    .margin_bottom(6)
                                    .margin_start(8)
                                    .margin_end(8)
                                    .build();
                                cap.add_css_class("caption");
                                card_box.append(&cap);
                                btn.set_child(Some(&card_box));
                                let title = if item.repo_name.is_empty() {
                                    item.title.clone()
                                } else {
                                    format!("{} · {}", item.title, item.repo_name)
                                };
                                btn.connect_clicked(clone!(#[weak] overlay, move |_| {
                                    overlay.add_toast(utils::toast(&title));
                                }));
                                flow.insert(&btn, -1);
                            }
                        }
                        Ok(Err(e)) => status.set_label(&e),
                        Err(_) => {
                            status.set_label(&gettext("GIF search failed"));
                        }
                    }
                }),
            );
        })
    };

    let refresh_sources: Rc<dyn Fn()> = {
        let sources = sources.clone();
        let dropdown = source_dropdown.clone();
        let load = load.clone();
        Rc::new(move || {
            let enabled: Vec<GifRepoConfig> =
                list_repos().into_iter().filter(|r| r.enabled).collect();
            let labels: Vec<String> = if enabled.is_empty() {
                vec![gettext("No repositories")]
            } else {
                enabled.iter().map(|r| r.name.clone()).collect()
            };
            let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
            dropdown.set_model(Some(&gtk::StringList::new(&label_refs)));
            dropdown.set_sensitive(!enabled.is_empty());
            dropdown.set_selected(0);
            *sources.borrow_mut() = enabled;
            load();
        })
    };

    source_dropdown.connect_selected_notify(clone!(#[strong] load, move |_| {
        load();
    }));
    search_entry.connect_search_changed(clone!(#[strong] load, move |_| {
        load();
    }));
    manage_btn.connect_clicked(
        clone!(#[weak] window, #[strong] refresh_sources, move |_| {
            let refresh = refresh_sources.clone();
            let parent: &gtk::Window = window.upcast_ref();
            show_manage_gif_repos_dialog(Some(parent), move || refresh());
        }),
    );

    refresh_sources();
    window
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn item_scope_needs_the_same_origin() {
        let repo = "http://nas.example:8080/gifs.json";
        assert!(same_origin(repo, "http://nas.example:8080/a.gif"));
        assert!(same_origin(repo, "HTTP://NAS.example:8080/b/c.mp4?x=1"));
        assert!(!same_origin(repo, "http://nas.example:9090/a.gif"));
        assert!(!same_origin(repo, "http://nas.example/a.gif"));
        assert!(!same_origin(repo, "https://nas.example:8080/a.gif"));
        assert!(!same_origin(repo, "http://other.example:8080/a.gif"));
        assert!(same_origin("http://h.example/x", "http://h.example:80/y"));
        assert!(same_origin("https://h.example/x", "https://h.example:443/y"));
        assert!(!same_origin("https://h.example/x", "http://h.example/y"));
        assert!(!same_origin("/srv/gifs", "http://h.example/y"));
    }

    /// curl would read `[1-3]` and `{a,b}` as six addresses to fetch.
    #[test]
    fn an_address_from_a_repository_is_one_address() {
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/[1-3]{{a,b}}.gif", server.local_addr().unwrap());
        let request = std::thread::spawn(move || {
            let (mut stream, _) = server.accept().unwrap();
            let mut head = [0u8; 1024];
            let n = stream.read(&mut head).unwrap();
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .unwrap();
            String::from_utf8_lossy(&head[..n]).lines().next().unwrap().to_string()
        });
        let hop = curl_single_hop(&url, "", false, 5, 100, FetchScope::Configured).unwrap();
        assert_eq!(hop.body, b"ok");
        assert_eq!(request.join().unwrap(), "GET /[1-3]{a,b}.gif HTTP/1.1");
    }

    #[test]
    fn a_stored_key_stays_with_its_server() {
        let stored = GifRepoConfig {
            id: "a".into(),
            name: "Gifs".into(),
            kind: GifRepoKind::CustomJson,
            endpoint_or_path: "https://gifs.example/api".into(),
            api_key: "key".into(),
            enabled: true,
        };
        let mut same = GifRepoConfig { api_key: String::new(), name: "New name".into(), ..stored.clone() };
        keep_stored_key(&mut same, &stored);
        assert_eq!(same.api_key, "key");
        let mut other = GifRepoConfig {
            endpoint_or_path: "https://other.example/api".into(),
            api_key: String::new(),
            ..stored.clone()
        };
        keep_stored_key(&mut other, &stored);
        assert_eq!(other.api_key, "");
    }

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xffff_ffffu32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                crc = if crc & 1 != 0 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
            }
        }
        !crc
    }

    fn png_header(w: u32, h: u32) -> Vec<u8> {
        let mut ihdr = b"IHDR".to_vec();
        ihdr.extend_from_slice(&w.to_be_bytes());
        ihdr.extend_from_slice(&h.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        out.extend_from_slice(&13u32.to_be_bytes());
        out.extend_from_slice(&ihdr);
        out.extend_from_slice(&crc32(&ihdr).to_be_bytes());
        // The decoder reads header chunks up to the first IDAT.
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(b"IDAT");
        out.extend_from_slice(&crc32(b"IDAT").to_be_bytes());
        out
    }

    fn gif_header(w: u16, h: u16) -> Vec<u8> {
        let mut out = b"GIF89a".to_vec();
        out.extend_from_slice(&w.to_le_bytes());
        out.extend_from_slice(&h.to_le_bytes());
        out
    }

    #[test]
    fn declared_image_size_is_bounded() {
        assert!(declared_size_within_limits(&gif_header(480, 270)));
        assert!(declared_size_within_limits(&gif_header(4096, 4096)));
        assert!(!declared_size_within_limits(&gif_header(8192, 8192)));
        assert!(!declared_size_within_limits(&gif_header(8193, 2)));
        assert!(!declared_size_within_limits(&gif_header(60000, 60000)));
        assert!(!declared_size_within_limits(&gif_header(20000, 10)));
        assert!(!declared_size_within_limits(b"GIF89a\x01"));
        assert!(declared_size_within_limits(&png_header(640, 480)));
        assert!(!declared_size_within_limits(&png_header(60000, 60000)));
        assert!(!declared_size_within_limits(&png_header(16385, 1)));
        // Under the side limit but over 16 megapixels.
        assert!(!declared_size_within_limits(&png_header(8000, 4000)));
        // Anything else, an SVG included, is not a preview.
        assert!(!declared_size_within_limits(b"not an image at all"));
        assert!(!declared_size_within_limits(
            br#"<svg xmlns="http://www.w3.org/2000/svg" width="100000" height="100000"/>"#
        ));
    }

    fn sample_repos() -> Vec<GifRepoConfig> {
        let lan_ip = std::net::Ipv4Addr::new(192, 168, 1, 20);
        vec![
            GifRepoConfig {
                id: "lan-1".to_string(),
                name: "LAN GIFs".to_string(),
                kind: GifRepoKind::CustomJson,
                endpoint_or_path: format!("http://{lan_ip}:8080/gifs.json"),
                api_key: "super-secret-key".to_string(),
                enabled: true,
            },
            GifRepoConfig {
                id: "local-1".to_string(),
                name: "Memes Folder".to_string(),
                kind: GifRepoKind::LocalFolder,
                endpoint_or_path: "/tmp/memes".to_string(),
                api_key: String::new(),
                enabled: false,
            },
        ]
    }

    #[test]
    fn config_roundtrip_preserves_fields() {
        let repos = sample_repos();
        let raw = serialize_repos_json(&repos);
        let parsed = parse_repos_json(&raw);
        assert_eq!(parsed, repos);
    }

    #[test]
    fn redacted_export_strips_api_keys() {
        let repos = sample_repos();
        let exported = serialize_repos_json_redacted(&repos);
        assert!(!exported.contains("super-secret-key"));
        let parsed = parse_repos_json(&exported);
        assert_eq!(parsed.len(), 2);
        assert!(parsed.iter().all(|r| r.api_key.is_empty()));
        assert_eq!(parsed[0].name, "LAN GIFs");
        assert_eq!(parsed[1].kind, GifRepoKind::LocalFolder);
    }

    #[test]
    fn validate_endpoint_policy() {
        use GifRepoKind::*;
        assert!(validate_repo_endpoint(&CustomJson, "https://example.com/gifs").is_ok());
        assert!(validate_repo_endpoint(&CustomJson, "http://example.com/gifs").is_err());
        assert!(validate_repo_endpoint(&CustomJson, "http://localhost:9000/gifs").is_ok());
        assert!(validate_repo_endpoint(&CustomJson, "http://127.0.0.1/gifs").is_ok());
        assert!(validate_repo_endpoint(&CustomJson, "http://[::1]:8080/gifs").is_ok());
        let ip_lan = std::net::Ipv4Addr::new(192, 168, 1, 20);
        let ip_ten = std::net::Ipv4Addr::new(10, 0, 0, 5);
        let ip_172_priv = std::net::Ipv4Addr::new(172, 16, 0, 9);
        let ip_172_pub = std::net::Ipv4Addr::new(172, 32, 0, 9);
        let ip_cgnat = std::net::Ipv4Addr::new(100, 100, 1, 2);
        assert!(validate_repo_endpoint(&CustomJson, &format!("http://{ip_lan}/gifs")).is_ok());
        assert!(validate_repo_endpoint(&CustomJson, &format!("http://{ip_ten}/gifs")).is_ok());
        assert!(validate_repo_endpoint(&CustomJson, &format!("http://{ip_172_priv}/gifs")).is_ok());
        assert!(validate_repo_endpoint(&CustomJson, &format!("http://{ip_172_pub}/gifs")).is_err());
        assert!(validate_repo_endpoint(&CustomJson, &format!("http://{ip_cgnat}/gifs")).is_ok());
        assert!(validate_repo_endpoint(&CustomJson, "http://media.local/gifs").is_err());
        assert!(validate_repo_endpoint(&CustomJson, "http://127.0.0.1.attacker.com/gifs").is_err());
        let private_v4 = std::net::Ipv4Addr::new(10, 0, 0, 1);
        let ula = std::net::Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 0, 1);
        assert!(validate_repo_endpoint(&CustomJson, &format!("http://{private_v4}.evil.com/gifs")).is_err());
        assert!(validate_repo_endpoint(&CustomJson, &format!("http://[{ula}]/gifs")).is_ok());
        assert!(validate_repo_endpoint(&CustomJson, "http://0.0.0.0/gifs").is_err());
        assert!(validate_repo_endpoint(&CustomJson, "https://evil.example\\@localhost/gifs").is_err());
        assert!(validate_repo_endpoint(&CustomJson, "ftp://example.com/gifs").is_err());
        assert!(validate_repo_endpoint(&CustomJson, "").is_err());
        assert!(validate_repo_endpoint(&LocalFolder, "").is_err());
        assert!(validate_repo_endpoint(&LocalFolder, "/home/user/gifs").is_ok());
        assert!(validate_repo_endpoint(&TenorV2, "").is_ok());
        assert!(validate_repo_endpoint(&GiphyV1, "").is_ok());
    }

    #[test]
    fn custom_json_url_building() {
        assert_eq!(
            build_custom_json_url("https://example.com/search/{query}", "funny cats"),
            "https://example.com/search/funny%20cats"
        );
        assert_eq!(
            build_custom_json_url("https://example.com/gifs", "dogs"),
            "https://example.com/gifs?q=dogs"
        );
        assert_eq!(
            build_custom_json_url("https://example.com/gifs?sort=new", "dogs"),
            "https://example.com/gifs?sort=new&q=dogs"
        );
        assert_eq!(
            build_custom_json_url("https://example.com/catalog.json", "dogs"),
            "https://example.com/catalog.json"
        );
        assert_eq!(percent_encode("a b&c/d"), "a%20b%26c%2Fd");
    }

    #[test]
    fn parse_custom_json_array_and_aliases() {
        let raw = r#"[
            {"id": 7, "name": "Cat Dance", "gif": "https://cdn.example.com/cat.gif",
             "thumb": "https://cdn.example.com/cat.jpg", "width": "320", "height": 240,
             "tags": ["cat", "dance"]},
            {"description": "Doggo", "mp4": "https://cdn.example.com/dog.mp4"},
            {"title": "No media here"}
        ]"#;
        let items = parse_custom_json_response(raw, "Test", None, 24).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].id, "7");
        assert_eq!(items[0].title, "Cat Dance");
        assert_eq!(items[0].media_url, "https://cdn.example.com/cat.gif");
        assert_eq!(items[0].preview_url, "https://cdn.example.com/cat.jpg");
        assert_eq!(items[0].width, 320);
        assert_eq!(items[0].height, 240);
        assert_eq!(items[0].repo_name, "Test");
        assert_eq!(items[1].title, "Doggo");
        assert_eq!(items[1].preview_url, "https://cdn.example.com/dog.mp4");
    }

    #[test]
    fn parse_custom_json_object_and_static_filter() {
        let raw = r#"{"gifs": [
            {"id": "a", "title": "Happy Cat", "url": "https://x.example/a.gif", "tags": "cat happy"},
            {"id": "b", "title": "Sad Dog", "url": "https://x.example/b.gif", "tags": ["dog"]}
        ]}"#;
        let all = parse_custom_json_response(raw, "Test", None, 24).unwrap();
        assert_eq!(all.len(), 2);
        let cats = parse_custom_json_response(raw, "Test", Some("CAT"), 24).unwrap();
        assert_eq!(cats.len(), 1);
        assert_eq!(cats[0].id, "a");
    }

    #[test]
    fn parse_tenor_v2_formats() {
        let raw = r#"{"results": [{
            "id": "123", "title": "Excited Cat", "content_description": "cat",
            "media_formats": {
                "mp4": {"url": "https://tenor.example/cat.mp4", "dims": [480, 360]},
                "gif": {"url": "https://tenor.example/cat.gif", "dims": [480, 360]},
                "tinygif": {"url": "https://tenor.example/cat-tiny.gif", "dims": [220, 165]}
            }
        }]}"#;
        let items = parse_tenor_v2_response(raw, "Tenor", 24).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].media_url, "https://tenor.example/cat.mp4");
        assert_eq!(items[0].preview_url, "https://tenor.example/cat-tiny.gif");
        assert_eq!(items[0].width, 480);
        assert_eq!(items[0].height, 360);
        assert_eq!(items[0].title, "Excited Cat");
    }

    #[test]
    fn parse_giphy_v1_images() {
        let raw = r#"{"data": [{
            "id": "abc", "title": "Party Parrot",
            "images": {
                "original_mp4": {"mp4": "https://giphy.example/p.mp4", "width": "400", "height": "300"},
                "original": {"url": "https://giphy.example/p.gif", "width": "400", "height": "300"},
                "fixed_width_small_still": {"url": "https://giphy.example/p-still.gif"}
            }
        }]}"#;
        let items = parse_giphy_v1_response(raw, "GIPHY", 24).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].media_url, "https://giphy.example/p.mp4");
        assert_eq!(items[0].preview_url, "https://giphy.example/p-still.gif");
        assert_eq!(items[0].width, 400);
        assert_eq!(items[0].height, 300);
    }

    #[test]
    fn local_folder_scan_and_filter() {
        let base = std::env::temp_dir().join(format!(
            "apsis-messenger-gif-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let cats = base.join("cats");
        let deep = base.join("dogs").join("pups");
        let too_deep = deep.join("tiny");
        std::fs::create_dir_all(&cats).unwrap();
        std::fs::create_dir_all(&too_deep).unwrap();
        std::fs::write(cats.join("Whiskers.GIF"), b"GIF89a").unwrap();
        std::fs::write(base.join("doggo.mp4"), b"not-a-real-video").unwrap();
        std::fs::write(deep.join("bird.webm"), b"not-a-real-video").unwrap();
        std::fs::write(too_deep.join("hidden.gif"), b"GIF89a").unwrap();
        std::fs::write(base.join("notes.txt"), b"ignored").unwrap();

        let repo = GifRepoConfig {
            id: "local-test".to_string(),
            name: "Local Test".to_string(),
            kind: GifRepoKind::LocalFolder,
            endpoint_or_path: base.to_string_lossy().into_owned(),
            api_key: String::new(),
            enabled: true,
        };

        let all = search_local_folder(&repo, "", 24).unwrap();
        let titles: Vec<String> = all.iter().map(|i| i.title.clone()).collect();
        assert_eq!(all.len(), 3, "depth-3 and .txt files must be excluded: {titles:?}");
        assert!(all.iter().all(|i| i.local_path.is_some()));
        assert!(titles.iter().any(|t| t == "Whiskers"));

        let by_name = search_local_folder(&repo, "whisk", 24).unwrap();
        assert_eq!(by_name.len(), 1);

        let by_parent = search_local_folder(&repo, "PUPS", 24).unwrap();
        assert_eq!(by_parent.len(), 1);
        assert_eq!(by_parent[0].title, "bird");

        let limited = search_local_folder(&repo, "", 1).unwrap();
        assert_eq!(limited.len(), 1);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn relative_urls_resolve_against_endpoint() {
        assert_eq!(
            resolve_relative_url("http://192.0.2.20:8080/gifs/catalog.json", "cat.gif"),
            "http://192.0.2.20:8080/gifs/cat.gif"
        );
        assert_eq!(
            resolve_relative_url("https://example.com/api", "/media/cat.gif"),
            "https://example.com/media/cat.gif"
        );
        assert_eq!(
            resolve_relative_url("https://example.com/api", "https://cdn.example.com/cat.gif"),
            "https://cdn.example.com/cat.gif"
        );
    }

    #[test]
    fn endpoint_is_static_json_detects_query_and_case() {
        assert!(endpoint_is_static_json("https://host/catalog.JSON?v=2"));
        assert!(endpoint_is_static_json("http://127.0.0.1/gifs.json#top"));
        assert!(!endpoint_is_static_json("https://tenor.googleapis.com/v2/search?q=cat"));
    }

    #[test]
    fn gif_repo_kind_slugs_and_badges_roundtrip() {
        for kind in [
            GifRepoKind::CustomJson,
            GifRepoKind::TenorV2,
            GifRepoKind::GiphyV1,
            GifRepoKind::LocalFolder,
        ] {
            assert_eq!(GifRepoKind::from_slug(kind.as_str()), Some(kind.clone()));
            assert!(!kind.badge().is_empty());
        }
        assert!(GifRepoKind::from_slug("unknown_xyz").is_none());
    }

    #[test]
    fn percent_encode_in_gif_repos_encodes_spaces_and_ampersands() {
        assert_eq!(percent_encode("cat & dog!"), "cat%20%26%20dog%21");
    }

}

#[cfg(test)]
mod fetch_policy_tests {
    use super::*;

    #[test]
    fn host_and_port_extraction() {
        assert_eq!(url_host_port("https://example.com/a"), Some(("example.com".into(), 443)));
        assert_eq!(url_host_port("http://127.0.0.1:8080/a"), Some(("127.0.0.1".into(), 8080)));
        assert_eq!(url_host_port("http://[::1]:9000/a"), Some(("::1".into(), 9000)));
        let ula = std::net::Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 0, 1).to_string();
        assert_eq!(url_host_port(&format!("http://[{ula}]/a")), Some((ula.clone(), 80)));
        let with_userinfo = format!("https://{}@example.com:444/a", "u:p");
        assert_eq!(url_host_port(&with_userinfo), Some(("example.com".into(), 444)));
    }

    #[test]
    fn public_scope_refuses_local_literals_before_any_request() {
        let private_v4 = std::net::Ipv4Addr::new(10, 1, 2, 3);
        let metadata = std::net::Ipv4Addr::new(169, 254, 169, 254);
        for url in [
            "http://127.0.0.1/x.gif".to_string(),
            format!("http://{private_v4}/x.gif"),
            "http://[::1]/x.gif".to_string(),
            format!("https://{metadata}/x"),
            "https://0.0.0.0/x".to_string(),
        ] {
            let err = curl_single_hop(&url, "", false, 2, 1024, FetchScope::PublicOnly);
            assert!(err.is_err(), "{url} must be refused");
        }
        assert!(validate_http_url("http://evil.example\\@localhost/x").is_err());
    }

    #[test]
    fn cache_pruning_removes_surplus_files() {
        let dir = std::env::temp_dir().join(format!("apsis-gif-prune-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..4 {
            std::fs::write(dir.join(format!("f{i}")), vec![0u8; 100]).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        prune_gif_cache(&dir, std::time::Duration::from_secs(3600), 250);
        let left = std::fs::read_dir(&dir).unwrap().count();
        assert_eq!(left, 2);
        prune_gif_cache(&dir, std::time::Duration::from_secs(0), u64::MAX);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
