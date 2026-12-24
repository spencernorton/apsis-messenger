use std::cell::Cell;
use std::cell::RefCell;
use std::fs::OpenOptions;
use std::future::Future;
use std::io::Write;
use std::ops::Deref;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::sync::Mutex;
use std::sync::OnceLock;

use gettextrs::gettext;
use gstreamer as gst;
use gstreamer::prelude::*;
use gtk::gdk;
use gtk::gio;
use gtk::glib;
use gtk::glib::translate::IntoGlib;
use gtk::glib::translate::ToGlibPtrMut;
use adw::prelude::*;
use image::ImageReader;
use thiserror::Error;

use crate::config;
use crate::i18n::gettext_f;
use crate::APPLICATION_OPTS;
use crate::TEMP_DIR;

static ATOMIC_FILE_SEQ: AtomicU64 = AtomicU64::new(1);
/// Headless Xvfb QA has no window manager so `gtk::Window::is_active()` stays false;
/// only `qa_sandbox` enables this flag. In production it is always `false`.
static QA_IGNORE_WINDOW_FOCUS: AtomicBool = AtomicBool::new(false);

pub(crate) fn qa_ignore_window_focus() -> bool {
    QA_IGNORE_WINDOW_FOCUS.load(Ordering::Relaxed)
}

#[cfg(feature = "qa")]
pub(crate) fn set_qa_ignore_window_focus(ignore: bool) {
    QA_IGNORE_WINDOW_FOCUS.store(ignore, Ordering::Relaxed);
}

/// RAII private temporary directory (`0o700`) removed deterministically on `Drop`.
pub(crate) struct PrivateTempDir {
    path: PathBuf,
}

impl PrivateTempDir {
    pub(crate) fn with_prefix(prefix: &str) -> Result<Self, String> {
        let base = std::env::temp_dir();
        let pid = std::process::id();
        for attempt in 0u32..32 {
            let suffix = crate::security::random_hex(8)
                .unwrap_or_else(|_| format!("{pid}-{attempt}-{}", ATOMIC_FILE_SEQ.fetch_add(1, Ordering::Relaxed)));
            let candidate = base.join(format!("{prefix}-{pid}-{suffix}"));
            match std::fs::DirBuilder::new().mode(0o700).create(&candidate) {
                Ok(()) => {
                    set_file_mode(&candidate, 0o700);
                    return Ok(Self { path: candidate });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(format!("Failed creating private temp directory: {e}")),
            }
        }
        Err("Exhausted attempts creating private temp directory".to_string())
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for PrivateTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// Whether the app runs from its Snap. The name matters: a terminal inside another Snap passes that
/// Snap's variables on.
pub(crate) fn in_snap() -> bool {
    std::env::var_os("SNAP_NAME").is_some_and(|name| name == "apsis-messenger")
}

pub(crate) fn set_file_mode(path: &Path, mode: u32) {
    if let Ok(meta) = std::fs::metadata(path) {
        let mut perms = meta.permissions();
        perms.set_mode(mode);
        let _ = std::fs::set_permissions(path, perms);
    }
}

pub(crate) fn ensure_private_dir(dir: &Path) -> Result<(), String> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|e| format!("Failed creating private directory: {e}"))?;
    set_file_mode(dir, 0o700);
    Ok(())
}

/// Atomically writes `bytes` to `path` with `0o600` permissions (via `0o600` temp + fsync + rename).
pub(crate) fn write_private_file_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "Invalid file path (missing parent directory)".to_string())?;
    ensure_private_dir(parent)?;
    write_private_file_replace(path, parent, bytes)
}

/// Temp file + fsync + rename in `parent`, which is left as it is (no chmod).
fn write_private_file_replace(path: &Path, parent: &Path, bytes: &[u8]) -> Result<(), String> {
    let seq = ATOMIC_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file");
    let tmp_path = parent.join(format!(".{file_name}.tmp-{}-{seq}", std::process::id()));
    let write_res = (|| -> Result<(), String> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp_path)
            .map_err(|e| format!("Failed opening temp file: {e}"))?;
        file.write_all(bytes)
            .map_err(|e| format!("Failed writing temp file: {e}"))?;
        file.sync_all()
            .map_err(|e| format!("Failed syncing temp file: {e}"))?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }
    if let Err(err) = std::fs::rename(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(format!("Failed renaming temp file: {err}"));
    }
    set_file_mode(path, 0o600);
    Ok(())
}

/// Writes `bytes` to `path` with `0o600` permissions (suitable for user-chosen export destinations).
/// The data goes to a fresh file that is renamed over the destination: an existing file's inode
/// and permissions (another user's open handle, group-readable mode, a symlink) are never reused.
pub(crate) fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            let _ = std::fs::create_dir_all(parent);
        }
    }
    // A bare file name has an empty parent; the temp file still needs a real directory.
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    // The user's chosen folder keeps its own permissions, unlike our private directories.
    write_private_file_replace(path, parent, bytes)
}

pub(crate) fn curl_config_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_control() {
            continue;
        }
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            _ => out.push(ch),
        }
    }
    out
}

/// Truncates `text` to at most `max_chars` Unicode scalar values, appending `suffix` if truncated.
pub(crate) fn truncate_with_ellipsis(text: &str, max_chars: usize, suffix: &str) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let prefix: String = text.chars().take(max_chars).collect();
    format!("{prefix}{suffix}")
}

/// Returns `true` when `text` begins with an ASCII scheme prefix (`[A-Za-z0-9_]+://`).
pub(crate) fn has_uri_scheme(text: &str) -> bool {
    let Some((scheme, _)) = text.split_once("://") else {
        return false;
    };
    !scheme.is_empty()
        && scheme
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Extracts `http://` and `https://` URLs from free-form text without regex overhead.
pub(crate) fn extract_http_urls(text: &str) -> Vec<String> {
    let mut urls = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let rem = &text[i..];
        let matched = if rem.starts_with("https://") {
            Some(8)
        } else if rem.starts_with("http://") {
            Some(7)
        } else {
            None
        };
        if let Some(prefix_len) = matched {
            let mut end = i + prefix_len;
            while end < bytes.len() {
                let b = bytes[end];
                if b.is_ascii_whitespace() || matches!(b, b'<' | b'>' | b')' | b']') {
                    break;
                }
                end += 1;
            }
            if end > i + prefix_len {
                let trimmed = text[i..end].trim_end_matches(|c: char| ",.;:".contains(c));
                if trimmed.len() > prefix_len {
                    urls.push(trimmed.to_string());
                }
            }
            i = end;
        } else {
            // Advance by one UTF-8 character safely
            if let Some(ch) = rem.chars().next() {
                i += ch.len_utf8();
            } else {
                break;
            }
        }
    }
    urls
}

/// Parses a `lat, lon` (or `;` / `/` separated) decimal coordinate pair from pasted text or map URLs.
pub(crate) fn parse_lat_lon_pair(raw: &str) -> Option<(f64, f64)> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let bytes = s.as_bytes();
    let mut idx = 0usize;
    while idx < bytes.len() {
        let prev_is_num = idx > 0
            && (bytes[idx - 1].is_ascii_digit() || bytes[idx - 1] == b'.' || bytes[idx - 1] == b'-');
        if !prev_is_num && (bytes[idx] == b'-' || bytes[idx].is_ascii_digit()) {
            if let Some((lat, after_lat)) = parse_decimal_number(s, idx, 2) {
                let mut sep_idx = after_lat;
                while sep_idx < bytes.len() && bytes[sep_idx].is_ascii_whitespace() {
                    sep_idx += 1;
                }
                if sep_idx < bytes.len() && matches!(bytes[sep_idx], b',' | b';' | b'/') {
                    sep_idx += 1;
                    while sep_idx < bytes.len() && bytes[sep_idx].is_ascii_whitespace() {
                        sep_idx += 1;
                    }
                    if let Some((lon, _)) = parse_decimal_number(s, sep_idx, 3) {
                        if (-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon) {
                            return Some((lat, lon));
                        }
                    }
                }
            }
        }
        idx += 1;
    }
    None
}

fn parse_decimal_number(s: &str, start: usize, max_int_digits: usize) -> Option<(f64, usize)> {
    let bytes = s.as_bytes();
    let mut i = start;
    if i < bytes.len() && bytes[i] == b'-' {
        i += 1;
    }
    let int_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    let int_len = i - int_start;
    if int_len == 0 || int_len > max_int_digits {
        return None;
    }
    if i >= bytes.len() || bytes[i] != b'.' {
        return None;
    }
    i += 1;
    let frac_start = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i == frac_start {
        return None;
    }
    let val = s[start..i].parse::<f64>().ok()?;
    Some((val, i))
}

#[derive(Debug)]
pub(crate) struct ApsisSettings(gio::Settings);

impl Default for ApsisSettings {
    fn default() -> Self {
        Self(gio::Settings::new(config::APP_ID))
    }
}

impl Deref for ApsisSettings {
    type Target = gio::Settings;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// RFC 3986 percent-encoding for URI query/userinfo components (unreserved bytes pass through).
pub(crate) fn percent_encode(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(*byte, b'-' | b'_' | b'.' | b'~') {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

pub(crate) fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('\'', "&apos;")
        .replace('"', "&quot;")
}

/// Replace variables in the given string with the given dictionary.
pub(crate) fn freplace(s: String, args: &[(&str, &str)]) -> String {
    let mut s = s;
    for (k, v) in args {
        s = s.replace(&format!("{{{k}}}"), v);
    }
    s
}

const PRIVATE_GTK_LIB_DIRS: &[&str] = &[
    "/usr/lib/x86_64-linux-gnu/apsis-messenger",
    "/opt/messenger/lib/x86_64-linux-gnu",
];

pub(crate) fn linkify(text: &str) -> String {
    let trimmed = text.trim();
    if !has_uri_scheme(trimmed) {
        format!("https://{trimmed}")
    } else {
        trimmed.to_string()
    }
}

/// Removes Apsis Messenger's private GTK library prefixes from `LD_LIBRARY_PATH`
/// so external desktop apps (browsers, mail/tel handlers) never inherit them.
pub(crate) fn clean_external_ld_library_path(raw: &str) -> Option<String> {
    let kept: Vec<&str> = raw
        .split(':')
        .filter(|entry| !entry.is_empty() && !PRIVATE_GTK_LIB_DIRS.contains(entry))
        .collect();
    if kept.is_empty() {
        None
    } else {
        Some(kept.join(":"))
    }
}

/// Normalizes a clicked hyperlink before opening it internally or in the OS browser.
/// Accepts `https://`, `http://`, `mailto:`, `tel:`, `tg://`, and bare domain names.
/// Invisible formatting characters (bidirectional overrides and isolates, direction marks,
/// zero-width characters, the byte-order mark) that can make an address read as another one.
pub(crate) fn is_invisible_format_char(c: char) -> bool {
    matches!(
        c,
        '\u{061C}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

pub(crate) fn normalize_external_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || is_invisible_format_char(c))
    {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("mailto:")
        || lower.starts_with("tel:")
        || lower.starts_with("tg://")
        || lower.starts_with("tg:")
    {
        return Some(trimmed.to_string());
    }
    if has_uri_scheme(trimmed) {
        return None;
    }
    if trimmed.contains('.') {
        return Some(format!("https://{trimmed}"));
    }
    None
}

// Link analysis and in-app link actions

/// Reverses [`escape`].
fn unescape(text: &str) -> String {
    text.replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&gt;", ">")
        .replace("&lt;", "<")
        .replace("&amp;", "&")
}

/// Decodes `%XX` sequences byte-wise (never slices a `str`, so multibyte input is safe).
pub(crate) fn percent_decode(raw: &str) -> String {
    fn hex(b: u8) -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            b'A'..=b'F' => Some(b - b'A' + 10),
            _ => None,
        }
    }
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn punycode_digit(d: u32) -> char {
    if d < 26 {
        (b'a' + d as u8) as char
    } else {
        (b'0' + (d - 26) as u8) as char
    }
}

fn punycode_adapt(mut delta: u32, num_points: u32, first: bool) -> u32 {
    delta = if first { delta / 700 } else { delta / 2 };
    delta += delta / num_points;
    let mut k = 0;
    while delta > ((36 - 1) * 26) / 2 {
        delta /= 36 - 1;
        k += 36;
    }
    k + (36 * delta) / (delta + 38)
}

/// RFC 3492 encoding of one label (without the `xn--` prefix).
fn punycode_encode(label: &str) -> Option<String> {
    let input: Vec<u32> = label.chars().map(|c| c as u32).collect();
    let mut out: String = label.chars().filter(|c| c.is_ascii()).collect();
    let basic = out.len() as u32;
    let mut handled = basic;
    if basic > 0 {
        out.push('-');
    }
    let (mut n, mut delta, mut bias) = (128u32, 0u32, 72u32);
    while (handled as usize) < input.len() {
        let m = input.iter().copied().filter(|&c| c >= n).min()?;
        delta = delta.checked_add((m - n).checked_mul(handled + 1)?)?;
        n = m;
        for &c in &input {
            if c < n {
                delta = delta.checked_add(1)?;
            }
            if c == n {
                let mut q = delta;
                let mut k = 36;
                loop {
                    let t = if k <= bias {
                        1
                    } else if k >= bias + 26 {
                        26
                    } else {
                        k - bias
                    };
                    if q < t {
                        break;
                    }
                    out.push(punycode_digit(t + (q - t) % (36 - t)));
                    q = (q - t) / (36 - t);
                    k += 36;
                }
                out.push(punycode_digit(q));
                bias = punycode_adapt(delta, handled + 1, handled == basic);
                delta = 0;
                handled += 1;
            }
        }
        delta += 1;
        n += 1;
    }
    Some(out)
}

/// The ASCII (punycode) form of a host name, label by label. Non-ASCII labels
/// become `xn--...`, which is what the browser will really connect to.
pub(crate) fn host_to_ascii(host: &str) -> String {
    host.to_lowercase()
        .split('.')
        .map(|label| {
            if label.is_ascii() {
                label.to_string()
            } else {
                punycode_encode(label)
                    .map(|p| format!("xn--{p}"))
                    .unwrap_or_else(|| label.to_string())
            }
        })
        .collect::<Vec<_>>()
        .join(".")
}

/// Host of an absolute URL (no userinfo, no port), lowercased and punycoded.
pub(crate) fn url_host_ascii(url: &str) -> Option<String> {
    let rest = url.trim().split_once("://")?.1;
    let authority = rest.split(['/', '?', '#', '\\']).next().unwrap_or("");
    let hostport = authority.rsplit('@').next().unwrap_or("");
    let host = if let Some(stripped) = hostport.strip_prefix('[') {
        stripped.split(']').next().unwrap_or("")
    } else {
        hostport.split(':').next().unwrap_or("")
    };
    let host = host.trim_end_matches('.');
    (!host.is_empty()).then(|| host_to_ascii(host))
}

/// Host a link's visible text claims, when the text itself looks like an
/// address (`example.com/path`, `https://example.com`).
fn visible_text_host(visible: &str) -> Option<String> {
    let v = visible.trim();
    if v.is_empty() || v.chars().any(char::is_whitespace) || !v.contains('.') {
        return None;
    }
    let with_scheme = if has_uri_scheme(v) { v.to_string() } else { format!("https://{v}") };
    url_host_ascii(&with_scheme)
}

/// True when a hidden link (`TextUrl`) should be confirmed before opening:
/// the shown text is not the address it leads to.
pub(crate) fn text_url_needs_confirmation(visible: &str, target: &str) -> bool {
    let lower = target.trim().to_ascii_lowercase();
    if lower.starts_with("mailto:") {
        // A hidden mail link picks the recipients: confirmed unless its text shows the whole
        // target. Parameters (`cc`, `bcc`, `subject`) add what the text does not show.
        let shown = visible.trim().to_ascii_lowercase();
        let address = &lower["mailto:".len()..];
        if address.contains('?') {
            return shown != lower && shown != address;
        }
        return shown != address && shown != lower;
    }
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return false;
    }
    let strip = |s: &str| {
        let s = s.trim().to_ascii_lowercase();
        let s = s.strip_prefix("https://").or_else(|| s.strip_prefix("http://")).unwrap_or(&s).to_string();
        s.trim_end_matches('/').to_string()
    };
    if strip(visible) == strip(target) {
        return false;
    }
    match (visible_text_host(visible), url_host_ascii(target)) {
        (Some(shown), Some(real)) => shown != real,
        _ => true,
    }
}

/// Keeps only harmless `mailto:` parameters; `body`, `attach` and friends could
/// pre-fill a message or attach local files in some mail clients.
pub(crate) fn sanitize_mailto(uri: &str) -> String {
    let Some((head, query)) = uri.split_once('?') else {
        return uri.to_string();
    };
    let kept: Vec<&str> = query
        .split('&')
        .filter(|pair| {
            let key = pair.split('=').next().unwrap_or("").to_ascii_lowercase();
            matches!(key.as_str(), "subject" | "cc" | "bcc")
        })
        .collect();
    if kept.is_empty() {
        head.to_string()
    } else {
        format!("{head}?{}", kept.join("&"))
    }
}

/// A `tel:` target as digits and dialing characters only.
pub(crate) fn sanitize_tel(uri: &str) -> Option<String> {
    let number = uri.trim().get(4..)?.split(['?', ';', '#']).next()?.trim();
    let number = percent_decode(number);
    (!number.is_empty()
        && number.len() <= 32
        && number.chars().all(|c| c.is_ascii_digit() || matches!(c, '+' | '-' | '.' | '(' | ')' | ' ' | '*' | '#')))
    .then_some(number)
}

fn internal_link_key() -> &'static str {
    static KEY: OnceLock<String> = OnceLock::new();
    KEY.get_or_init(|| {
        crate::security::random_hex(8).unwrap_or_else(|_| {
            format!(
                "{:x}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(1)
            )
        })
    })
}

/// A link that stays inside the app. It carries a per-process key, so text
/// from a message cannot forge one (a hidden link is never given the key).
pub(crate) fn internal_link(action: &str, value: &str) -> String {
    format!("tg://apsis-{action}?k={}&v={}", internal_link_key(), percent_encode(value))
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum InternalLink {
    /// Global search (hashtag, cashtag).
    Search(String),
    /// Bot command to insert into the composer.
    Command(String),
    /// Text to copy (bank card number).
    Copy(String),
    /// Seek the message's media to this many seconds.
    Seek(i32),
    /// Hidden link target awaiting confirmation.
    Confirm(String),
}

pub(crate) fn parse_internal_link(uri: &str) -> Option<InternalLink> {
    let rest = uri.trim().strip_prefix("tg://apsis-")?;
    let (action, query) = rest.split_once('?')?;
    let mut key_ok = false;
    let mut value = None;
    for pair in query.split('&') {
        match pair.split_once('=') {
            Some(("k", k)) => key_ok = k == internal_link_key(),
            Some(("v", v)) => value = Some(percent_decode(v)),
            _ => {}
        }
    }
    let value = value.filter(|_| key_ok)?;
    match action {
        "search" => Some(InternalLink::Search(value)),
        "command" => Some(InternalLink::Command(value)),
        "copy" => Some(InternalLink::Copy(value)),
        "seek" => value.parse::<i32>().ok().filter(|s| *s >= 0).map(InternalLink::Seek),
        "confirm" => Some(InternalLink::Confirm(value)),
        _ => None,
    }
}

fn find_descendant<T: IsA<gtk::Widget>>(root: &gtk::Widget) -> Option<T> {
    let mut child = root.first_child();
    while let Some(c) = child {
        if let Ok(found) = c.clone().downcast::<T>() {
            return Some(found);
        }
        if let Some(found) = find_descendant::<T>(&c) {
            return Some(found);
        }
        child = c.next_sibling();
    }
    None
}

fn handle_internal_link(widget: &impl IsA<gtk::Widget>, link: InternalLink) {
    let session = widget
        .ancestor(crate::ui::Session::static_type())
        .and_downcast::<crate::ui::Session>();
    match link {
        InternalLink::Search(query) => match session {
            Some(session) => session.begin_chats_search_for(&query),
            None => show_toast(widget, gettext("Unsupported or invalid link")),
        },
        InternalLink::Command(command) => match session {
            Some(session) => session.insert_composer_text(&command),
            None => show_toast(widget, gettext("Unsupported or invalid link")),
        },
        InternalLink::Copy(text) => {
            // A bank card number in a message is message text: it stays in the app when the
            // chat restricts saving content.
            let protected = widget
                .ancestor(crate::ui::MessageRow::static_type())
                .and_downcast::<crate::ui::MessageRow>()
                .and_then(|row| row.lead_message())
                .is_some_and(|message| !message_text_may_leave_app(&message));
            if protected {
                show_toast(widget, gettext("This chat does not allow copying its messages"));
                return;
            }
            widget.as_ref().clipboard().set_text(&text);
            show_toast(widget, gettext("Copied to clipboard"));
        }
        InternalLink::Seek(seconds) => {
            let audio = widget
                .ancestor(crate::ui::MessageRow::static_type())
                .and_then(|row| find_descendant::<crate::ui::MessageAudio>(&row));
            match audio {
                Some(audio) => {
                    if !audio.seek_to_secs(seconds) {
                        show_toast(widget, gettext("Play the media first to jump to a time"));
                    }
                }
                // No media in this message: nothing to seek.
                None => {}
            }
        }
        InternalLink::Confirm(target) => {
            let Some(target) = normalize_external_url(&target) else {
                show_toast(widget, gettext("Unsupported or invalid link"));
                return;
            };
            let body = match url_host_ascii(&target).filter(|host| !host.is_empty()) {
                Some(host) => gettext_f(
                    "The text of this link does not show where it leads.\n\nIt opens {host}:\n{url}",
                    &[("host", &host), ("url", &target)],
                ),
                None => gettext_f(
                    "The text of this link does not show where it leads.\n\nIt opens:\n{url}",
                    &[("url", &target)],
                ),
            };
            let parent = widget.root().and_downcast::<gtk::Window>();
            let weak = widget.as_ref().downgrade();
            crate::ui::helpers::show_confirm_dialog(
                parent.as_ref(),
                &gettext("Open this link?"),
                &body,
                &gettext("_Open"),
                false,
                move || {
                    if let Some(w) = weak.upgrade() {
                        open_checked_uri(&w, &target);
                    }
                },
            );
        }
    }
}

/// Opens a link a bot button leads to. A button's label can say anything, so a web address
/// outside Telegram is shown and confirmed first, as Telegram's own apps do; Telegram links
/// open in the app, where their actions have their own confirmations.
pub(crate) fn open_button_link(widget: &impl IsA<gtk::Widget>, raw_uri: &str) {
    let Some(uri) = normalize_external_url(raw_uri) else {
        show_toast(widget, gettext("Unsupported or invalid link"));
        return;
    };
    let lower = uri.to_ascii_lowercase();
    let is_web = lower.starts_with("https://") || lower.starts_with("http://");
    if !is_web || is_telegram_uri(&uri) {
        open_external_uri(widget, &uri);
        return;
    }
    let host = url_host_ascii(&uri).unwrap_or_default();
    let body = gettext_f(
        "This button opens {host}:\n{url}",
        &[("host", &host), ("url", &uri)],
    );
    let parent = widget.root().and_downcast::<gtk::Window>();
    let weak = widget.as_ref().downgrade();
    crate::ui::helpers::show_confirm_dialog(
        parent.as_ref(),
        &gettext("Open this link?"),
        &body,
        &gettext("_Open"),
        false,
        move || {
            if let Some(w) = weak.upgrade() {
                open_checked_uri(&w, &uri);
            }
        },
    );
}

/// Why a photo, video or animation is not shown in the clear in the history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MediaConcealment {
    /// Hidden by the sender; a tap reveals it in the chat.
    Spoiler,
    /// View-once, timed or secret media: shown only in the viewer, on an explicit open, which
    /// is also what starts its self-destruct timer.
    SelfDestruct,
}

/// `(has_spoiler, is_secret)` of photo-like content.
fn media_content_flags(content: &tdlib::enums::MessageContent) -> (bool, bool) {
    use tdlib::enums::MessageContent::*;
    match content {
        MessagePhoto(d) => (d.has_spoiler, d.is_secret),
        MessageVideo(d) => (d.has_spoiler, d.is_secret),
        MessageAnimation(d) => (d.has_spoiler, d.is_secret),
        MessageVideoNote(d) => (false, d.is_secret),
        _ => (false, false),
    }
}

fn concealment_for(
    (has_spoiler, is_secret): (bool, bool),
    timed_self_destruct: bool,
) -> Option<MediaConcealment> {
    if is_secret || timed_self_destruct {
        Some(MediaConcealment::SelfDestruct)
    } else if has_spoiler {
        Some(MediaConcealment::Spoiler)
    } else {
        None
    }
}

/// How the media of a message's content (on its own, e.g. a reply from another chat) is
/// concealed.
pub(crate) fn content_concealment(content: &tdlib::enums::MessageContent) -> Option<MediaConcealment> {
    concealment_for(media_content_flags(content), false)
}

pub(crate) fn media_concealment(message: &crate::model::Message) -> Option<MediaConcealment> {
    concealment_for(
        media_content_flags(&message.content().0),
        message.has_timed_self_destruct(),
    )
}

/// Whether the media of `message` may be saved, copied or opened in another app: not when the
/// chat protects its content and not for view-once or timed self-destructing media.
pub(crate) fn media_may_leave_app(message: &crate::model::Message) -> bool {
    export_allowed(
        message.can_be_saved() && !message.chat_().has_protected_content(),
        media_concealment(message),
    )
}

/// Whether the text of `message` may be copied, selected for copying, exported or
/// transcribed: not in a chat that restricts saving content (TDLib's `can_be_saved` covers
/// "saved locally or copied") and not when the message destroys itself.
pub(crate) fn message_text_may_leave_app(message: &crate::model::Message) -> bool {
    text_export_allowed(
        message.can_be_saved(),
        message.chat_().has_protected_content(),
        message.has_timed_self_destruct(),
    )
}

fn text_export_allowed(can_be_saved: bool, chat_protected: bool, self_destructs: bool) -> bool {
    can_be_saved && !chat_protected && !self_destructs
}

fn export_allowed(can_be_saved: bool, concealment: Option<MediaConcealment>) -> bool {
    can_be_saved && concealment != Some(MediaConcealment::SelfDestruct)
}

/// Like `media_may_leave_app`, but asks TDLib for the current permissions first: content
/// protection can be switched on after the message was loaded. Denies when the answer is
/// unavailable. Use it right before any export (save, copy out, open in another app).
pub(crate) async fn media_may_leave_app_now(message: &crate::model::Message) -> bool {
    let chat = message.chat_();
    let client_id = chat.session_().client_().id();
    // Keeps the row actions in step with the same answer.
    message.refresh_properties();
    match tdlib::functions::get_message_properties(chat.id(), message.id(), client_id).await {
        Ok(tdlib::enums::MessageProperties::MessageProperties(properties)) => {
            export_allowed(properties.can_be_saved, media_concealment(message))
        }
        Err(e) => {
            log::warn!("Could not check whether media may be exported: {}", e.message);
            false
        }
    }
}

/// Tells TDLib that the user opened self-destructing content, which starts its timer. Call this
/// only from an explicit user action (opening the viewer, pressing play), never from binding a
/// row or from scrolling.
pub(crate) fn report_content_opened(message: &crate::model::Message) {
    if media_concealment(message) != Some(MediaConcealment::SelfDestruct)
        && !message.has_timed_self_destruct()
    {
        return;
    }
    let chat = message.chat_();
    let (chat_id, message_id) = (chat.id(), message.id());
    let client_id = chat.session_().client_().id();
    spawn(async move {
        let _ = tdlib::functions::open_message_content(chat_id, message_id, client_id).await;
    });
}

/// A launch context that hands external apps a clean environment, without the app's private
/// `LD_LIBRARY_PATH`. Every external launch of a link or downloaded file goes through this.
pub(crate) fn clean_launch_context() -> gio::AppLaunchContext {
    let launch_ctx = gio::AppLaunchContext::new();
    if let Ok(ld) = std::env::var("LD_LIBRARY_PATH") {
        match clean_external_ld_library_path(&ld) {
            Some(cleaned) => launch_ctx.setenv("LD_LIBRARY_PATH", &cleaned),
            None => launch_ctx.unsetenv("LD_LIBRARY_PATH"),
        }
    }
    launch_ctx
}

fn is_invisible_name_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{202A}'..='\u{202E}'
                | '\u{2066}'..='\u{2069}'
                | '\u{200B}'..='\u{200F}'
                | '\u{061C}'
                | '\u{2060}'..='\u{2064}'
                | '\u{FEFF}'
        )
}

/// Removes bidi overrides, invisible format characters and control characters from a
/// sender-supplied file name so it cannot be shown spoofed (`invoice\u{202E}fdp.exe`).
pub(crate) fn sanitize_file_name_for_display(name: &str) -> String {
    name.chars().filter(|c| !is_invisible_name_char(*c)).collect()
}

/// A sender-supplied file name made safe to offer as a save name: no invisible characters, no
/// path separators, not hidden or option-like, no trailing dots or spaces, never empty.
pub(crate) fn sanitize_file_name_for_save(name: &str) -> String {
    let display = sanitize_file_name_for_display(name);
    let replaced: String = display
        .chars()
        .map(|c| if c == '/' { '_' } else { c })
        .collect();
    let trimmed = replaced
        .trim_start_matches(|c: char| c == '.' || c == '-')
        .trim_end_matches(|c: char| c == '.' || c == ' ');
    if trimmed.is_empty() {
        "file".to_string()
    } else {
        trimmed.to_string()
    }
}

/// File types that run code (or scripts, when opened in a browser) once the default app opens
/// them. They are never opened without a confirmation.
pub(crate) fn is_risky_file_name(name: &str) -> bool {
    const RISKY: &[&str] = &[
        "desktop", "sh", "bash", "run", "appimage", "jar", "py", "pl", "rb", "exe", "msi", "bat",
        "cmd", "ps1", "deb", "rpm", "apk", "html", "htm", "xhtml", "xht", "shtml", "svg", "svgz",
        "js", "mjs", "hta", "wsf", "vbs", "mht", "mhtml", "flatpakref", "flatpakrepo", "flatpak",
        "snap", "jnlp", "ovpn", "directory", "zsh", "ksh", "csh", "fish", "php", "pyw", "pyz",
        "lua", "tcl", "awk", "xsl", "xslt", "swf", "lnk", "scr", "com", "reg", "url", "pif", "jse",
        "vbe", "wsh", "wsc", "ps1xml", "psm1", "psd1", "vb", "cpl", "msp", "mst", "application",
        "appref-ms", "gadget", "docm", "dotm", "xlsm", "xltm", "xlam", "pptm", "potm", "ppam",
        "sldm", "bin", "elf", "out", "command", "action", "workflow",
    ];
    // Trailing dots and spaces are ignored by some file managers: `x.exe ` is still an exe.
    let lower = name
        .trim_end_matches(|c: char| c == ' ' || c == '.')
        .to_ascii_lowercase();
    let ext = lower.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
    RISKY.contains(&ext)
}

/// Whether a MIME type is a document or program that runs code once the default app opens it
/// (web documents with scripts, SVG, shell and other scripts, desktop entries, executables).
pub(crate) fn is_risky_content_type(content_type: &str) -> bool {
    const RISKY: &[&str] = &[
        "text/html",
        "application/xhtml+xml",
        "image/svg+xml",
        "application/x-shellscript",
        "application/x-desktop",
        "application/x-executable",
        "application/x-pie-executable",
        "application/x-sharedlib",
        "application/x-ms-dos-executable",
        "application/vnd.microsoft.portable-executable",
        "application/x-msdownload",
        "application/x-msi",
        "application/x-java-archive",
        "application/vnd.appimage",
        "application/x-iso9660-appimage",
        "application/javascript",
        "text/javascript",
        "application/x-perl",
        "application/x-ruby",
        "application/x-php",
        "text/x-python",
        "text/x-script.python",
        "application/x-python-code",
        "application/x-powershell",
        "application/x-bat",
        "application/x-msdos-program",
        "application/x-mimearchive",
        "application/x-deb",
        "application/vnd.debian.binary-package",
        "application/x-rpm",
        "application/vnd.android.package-archive",
        "application/vnd.flatpak.ref",
        "application/vnd.flatpak.repo",
        "application/vnd.flatpak",
        "application/vnd.snap",
        "application/x-java-jnlp-file",
        "application/x-ms-shortcut",
        "application/x-mswinurl",
        "application/x-shockwave-flash",
        "text/x-tcl",
        "text/x-lua",
        "application/x-awk",
        "text/x-php",
        "application/vnd.ms-word.document.macroenabled.12",
        "application/vnd.ms-excel.sheet.macroenabled.12",
        "application/vnd.ms-powerpoint.presentation.macroenabled.12",
        "application/x-openvpn-profile",
    ];
    let ct = content_type.trim();
    !ct.is_empty() && RISKY.iter().any(|r| gio::content_type_is_a(ct, r))
}

fn launch_local_file(widget: &gtk::Widget, uri: &str) {
    let weak = widget.downgrade();
    gio::AppInfo::launch_default_for_uri_async(
        uri,
        Some(&clean_launch_context()),
        gio::Cancellable::NONE,
        move |res| {
            if let Err(err) = res {
                log::warn!("Failed to open a file: {err}");
                if let Some(w) = weak.upgrade() {
                    show_toast(&w, gettext("Could not open the file"));
                }
            }
        },
    );
}

/// Opens a downloaded file with the default app. Executable and script types first ask for
/// confirmation and offer to show the containing folder instead.
pub(crate) fn open_local_file(widget: &impl IsA<gtk::Widget>, path: &str) {
    let widget: gtk::Widget = widget.clone().upcast();
    let file = gio::File::for_path(path);
    let name = file
        .basename()
        .map(|b| b.to_string_lossy().into_owned())
        .unwrap_or_default();
    let by_name = is_risky_file_name(&name);
    // The file's real content type (sniffed by GIO) decides as well: the name can lie.
    glib::spawn_future_local(async move {
        let by_type = match file
            .query_info_future(
                "standard::content-type,standard::fast-content-type",
                gio::FileQueryInfoFlags::NONE,
                glib::Priority::DEFAULT,
            )
            .await
        {
            Ok(info) => [info.content_type(), info.attribute_string("standard::fast-content-type")]
                .into_iter()
                .flatten()
                .any(|ct| is_risky_content_type(&ct)),
            // Fail closed: a file whose type cannot be read is confirmed like a risky one.
            Err(_) => true,
        };
        if by_name || by_type {
            confirm_open_local_file(&widget, &file, &name);
        } else {
            launch_local_file(&widget, &file.uri());
        }
    });
}

fn confirm_open_local_file(widget: &gtk::Widget, file: &gio::File, name: &str) {
    let widget = widget.clone();
    let file_uri = file.uri().to_string();
    let name = name.to_string();
    let folder_uri = file.parent().map(|p| p.uri().to_string());
    let parent = widget.root().and_downcast::<gtk::Window>();
    let dialog = adw::MessageDialog::new(
        parent.as_ref(),
        Some(&gettext("Open This File?")),
        Some(&gettext_f(
            "“{name}” can run programs or scripts when opened. Only open it if you trust the sender.",
            &[("name", &name)],
        )),
    );
    dialog.add_response("cancel", &gettext("Cancel"));
    dialog.add_response("folder", &gettext("Open Folder"));
    dialog.add_response("open", &gettext("Open Anyway"));
    dialog.set_response_appearance("open", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("folder"));
    dialog.set_close_response("cancel");
    dialog.connect_response(None, move |_, response| match response {
        "open" => launch_local_file(&widget, &file_uri),
        "folder" => {
            if let Some(uri) = &folder_uri {
                launch_local_file(&widget, uri);
            }
        }
        _ => {}
    });
    dialog.present();
}

/// Opens a hyperlink cleanly: routes Telegram URIs inside Messenger and opens
/// external web/mail/tel links in the default desktop app without leaking
/// Messenger's private `/opt/messenger` `LD_LIBRARY_PATH`.
pub(crate) fn open_external_uri(widget: &impl IsA<gtk::Widget>, raw_uri: &str) {
    let Some(uri) = normalize_external_url(raw_uri) else {
        show_toast(widget, gettext("Unsupported or invalid link"));
        return;
    };
    if let Some(link) = parse_internal_link(&uri) {
        handle_internal_link(widget, link);
        return;
    }
    open_checked_uri(widget, &uri);
}

/// Opens an already normalized link: Telegram links inside the app, `mailto:`
/// without attachment/body parameters, `tel:` after a confirmation, everything
/// else in the default desktop app.
fn open_checked_uri(widget: &impl IsA<gtk::Widget>, uri: &str) {
    let uri = uri.to_string();
    if is_telegram_uri(&uri) {
        if let Some(session) = widget
            .ancestor(crate::ui::Session::static_type())
            .and_downcast::<crate::ui::Session>()
        {
            session.open_message_uri(&uri);
            return;
        }
        if let Some(window) = widget
            .root()
            .and_downcast::<gtk::Window>()
            .and_downcast::<crate::ui::Window>()
        {
            window.open_uri(&uri);
            return;
        }
    }
    let lower = uri.to_ascii_lowercase();
    if lower.starts_with("mailto:") {
        launch_external_uri(widget, sanitize_mailto(&uri));
        return;
    }
    if lower.starts_with("tel:") {
        let Some(number) = sanitize_tel(&uri) else {
            show_toast(widget, gettext("Unsupported or invalid link"));
            return;
        };
        let parent = widget.root().and_downcast::<gtk::Window>();
        let weak = widget.as_ref().downgrade();
        crate::ui::helpers::show_confirm_dialog(
            parent.as_ref(),
            &gettext_f("Call {number}?", &[("number", &number)]),
            &gettext("This opens your phone or calling app with this number."),
            &gettext("_Call"),
            false,
            move || {
                if let Some(w) = weak.upgrade() {
                    launch_external_uri(&w, format!("tel:{}", percent_encode(&number)));
                }
            },
        );
        return;
    }
    launch_external_uri(widget, uri);
}

fn launch_external_uri(widget: &impl IsA<gtk::Widget>, uri: String) {
    let launch_ctx = clean_launch_context();
    let weak_widget = widget.as_ref().downgrade();
    let uri_for_fallback = uri.clone();
    gio::AppInfo::launch_default_for_uri_async(
        &uri,
        Some(&launch_ctx),
        gio::Cancellable::NONE,
        move |res| {
            if let Err(err) = res {
                log::warn!("AppInfo launch failed for {uri_for_fallback}: {err}; trying UriLauncher");
                let Some(w) = weak_widget.upgrade() else {
                    return;
                };
                let win = w.root().and_downcast::<gtk::Window>();
                let w_err = w.downgrade();
                gtk::UriLauncher::new(&uri_for_fallback).launch(
                    win.as_ref(),
                    gio::Cancellable::NONE,
                    move |fallback_res| {
                        if let Err(e2) = fallback_res {
                            log::warn!("UriLauncher fallback failed: {e2}");
                            if let Some(w) = w_err.upgrade() {
                                show_toast(&w, gettext("Could not open link in default browser"));
                            }
                        }
                    },
                );
            }
        },
    );
}

pub(crate) fn is_telegram_uri(uri: &str) -> bool {
    let lower = uri.trim().to_ascii_lowercase();
    lower.starts_with("tg://")
        || lower.starts_with("tg:")
        || lower.starts_with("https://t.me/")
        || lower.starts_with("http://t.me/")
        || lower.starts_with("https://telegram.me/")
        || lower.starts_with("http://telegram.me/")
        || lower.starts_with("https://telegram.dog/")
        || lower.starts_with("http://telegram.dog/")
}

/// Present in the markup of every custom emoji span and nowhere else.
pub(crate) const CUSTOM_EMOJI_MARKUP_HINT: &str = "strikethrough_color='#";
const CUSTOM_EMOJI_MARK: u16 = 0xCE01;

/// Span attributes that carry a custom emoji's id to `MessageLabel`: the underline colour
/// holds bits 0..48, the strikethrough colour bits 48..64, `seq` and a marker. `seq` makes
/// two equal neighbours differ, so their ranges are never merged into one.
/// Colours because they cost nothing to lay out. A language tag per emoji made Pango
/// build a font set for each new tag: 1.3 ms per emoji on the UI thread, measured.
fn custom_emoji_attrs(seq: usize, id: i64) -> String {
    let id = id as u64;
    format!(
        "underline_color='#{:012x}' strikethrough_color='#{:04x}{:04x}{:04x}'",
        id & 0xFFFF_FFFF_FFFF,
        id >> 48,
        seq as u16,
        CUSTOM_EMOJI_MARK
    )
}

/// The id from the two colours of a custom emoji span, each as (red, green, blue).
pub(crate) fn custom_emoji_id_from_colors(
    underline: (u16, u16, u16),
    strikethrough: (u16, u16, u16),
) -> Option<i64> {
    (strikethrough.2 == CUSTOM_EMOJI_MARK).then(|| {
        let low = (u64::from(underline.0) << 32) | (u64::from(underline.1) << 16) | u64::from(underline.2);
        ((u64::from(strikethrough.0) << 48) | low) as i64
    })
}

/// `text` is the entity's content as markup (it may hold nested entities); `plain` is
/// the same content as escaped plain text, which is what a link address is built from.
pub(crate) fn convert_to_markup(
    text: String,
    plain: &str,
    entity: &tdlib::enums::TextEntityType,
    seq: usize,
) -> String {
    use tdlib::enums::TextEntityType::*;

    match entity {
        // Only links the app itself would open become links: a label without our handler
        // would otherwise pass `smb:`, `file:` or any other scheme to the desktop.
        Url if normalize_external_url(&unescape(plain)).is_none() => text,
        Url => format!("<a href='{}'>{}</a>", linkify(plain), text),
        EmailAddress => format!("<a href='mailto:{plain}'>{text}</a>"),
        PhoneNumber => format!("<a href='tel:{plain}'>{text}</a>"),
        Mention => {
            let username = unescape(plain);
            let username = username.trim_start_matches('@');
            format!("<a href='tg://resolve?domain={}'>{text}</a>", percent_encode(username))
        }
        Hashtag | Cashtag => format!(
            "<a href='{}'>{text}</a>",
            escape(&internal_link("search", &unescape(plain)))
        ),
        BotCommand => format!(
            "<a href='{}'>{text}</a>",
            escape(&internal_link("command", &unescape(plain)))
        ),
        BankCardNumber => format!(
            "<a href='{}'>{text}</a>",
            escape(&internal_link("copy", &unescape(plain)))
        ),
        MediaTimestamp(data) => format!(
            "<a href='{}'>{text}</a>",
            escape(&internal_link("seek", &data.media_timestamp.max(0).to_string()))
        ),
        MentionName(data) => format!("<a href='tg://user?id={}'>{text}</a>", data.user_id),
        Bold => format!("<b>{text}</b>"),
        Italic => format!("<i>{text}</i>"),
        Underline => format!("<u>{text}</u>"),
        Strikethrough => format!("<s>{text}</s>"),
        Code | Pre | PreCode(_) => format!("<tt>{text}</tt>"),
        Spoiler => format!("<span background='#4a5060' foreground='#cfd6e6' alpha='85%'>▒▒ {text} ▒▒</span>"),
        // The text stays the fallback emoji; MessageLabel finds the span by its colours.
        CustomEmoji(data) => format!(
            "<span rise='512' {}>{text}</span>",
            custom_emoji_attrs(seq, data.custom_emoji_id)
        ),
        TextUrl(data) if normalize_external_url(&linkify(&data.url)).is_none() => text,
        TextUrl(data) => {
            let target = linkify(&data.url);
            // A hidden link whose text shows another address is confirmed first.
            let href = if text_url_needs_confirmation(&unescape(plain), &target) {
                internal_link("confirm", &target)
            } else {
                target
            };
            format!("<a href='{}'>{}</a>", escape(&href), text)
        }
        _ => text,
    }
}

/// Synthesizes `TextEntityType::Url` entities for plain `http://`/`https://` URLs
/// that aren't already covered by an existing entity (such as in Secret Chats or
/// optimistic local echoes before server entity parsing).
fn augment_plain_url_entities(formatted_text: &mut tdlib::types::FormattedText) {
    let text = &formatted_text.text;
    if !text.contains("http://") && !text.contains("https://") {
        return;
    }
    let existing: Vec<(i32, i32)> = formatted_text
        .entities
        .iter()
        .map(|e| (e.offset, e.offset + e.length))
        .collect();
    let mut added = Vec::new();
    let mut byte_cursor = 0usize;
    let mut utf16_cursor = 0i32;

    while byte_cursor < text.len() {
        let rest = &text[byte_cursor..];
        let next_pos = match (rest.find("https://"), rest.find("http://")) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };
        let Some(rel) = next_pos else {
            break;
        };
        let start_byte = byte_cursor + rel;
        utf16_cursor += text[byte_cursor..start_byte]
            .chars()
            .map(|c| c.len_utf16() as i32)
            .sum::<i32>();

        let token = rest[rel..]
            .split(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\''))
            .next()
            .unwrap_or("");
        let clean = token.trim_end_matches(|c: char| {
            matches!(c, '.' | ',' | ';' | ':' | '!' | '?' | ')' | ']' | '}')
        });
        let end_byte = start_byte + clean.len();
        let len_utf16: i32 = clean.chars().map(|c| c.len_utf16() as i32).sum();
        let overlaps = existing
            .iter()
            .any(|&(s, e)| utf16_cursor < e && (utf16_cursor + len_utf16) > s);
        if len_utf16 > 8 && !overlaps {
            added.push(tdlib::types::TextEntity {
                offset: utf16_cursor,
                length: len_utf16,
                r#type: tdlib::enums::TextEntityType::Url,
            });
        }
        let advance_end = end_byte.max(start_byte + 1);
        utf16_cursor += text[start_byte..advance_end]
            .chars()
            .map(|c| c.len_utf16() as i32)
            .sum::<i32>();
        byte_cursor = advance_end;
    }

    if !added.is_empty() {
        formatted_text.entities.extend(added);
        formatted_text.entities.sort_by_key(|e| (e.offset, -e.length));
    }
}

pub(crate) fn parse_formatted_text(mut formatted_text: tdlib::types::FormattedText) -> String {
    augment_plain_url_entities(&mut formatted_text);
    let chars: Vec<char> = formatted_text.text.chars().collect();
    let entities: Vec<_> = formatted_text.entities.iter().collect();
    render_entities(&chars, 0, &entities, &mut 0, true)
}

/// Renders `chars` (starting at UTF-16 offset `base`) with `entities` (sorted by offset)
/// nested properly: an entity wraps every later entity that starts inside it, and is
/// clipped to its parent. Malformed (empty or out of range) entities are skipped.
/// When `scale_emoji` is true, standard color emoji clusters outside code/custom-emoji
/// entities are wrapped in `<span size='125%'>...</span>` to match inline custom emoji.
fn render_entities(
    chars: &[char],
    base: usize,
    entities: &[&tdlib::types::TextEntity],
    seq: &mut usize,
    scale_emoji: bool,
) -> String {
    use tdlib::enums::TextEntityType::*;
    // offsets[k] is the UTF-16 offset of chars[k]; offsets[len] is the end.
    let mut offsets = Vec::with_capacity(chars.len() + 1);
    let mut at = base;
    for c in chars {
        offsets.push(at);
        at += c.len_utf16();
    }
    offsets.push(at);

    let emit_plain = |slice: &[char], out: &mut String| {
        if scale_emoji {
            out.push_str(&escape_with_inline_emoji(slice));
        } else {
            out.push_str(&escape(&slice.iter().collect::<String>()));
        }
    };

    let (mut output, mut pos, mut i) = (String::new(), 0, 0);
    while i < entities.len() {
        let entity = entities[i];
        let end_offset = (entity.offset + entity.length) as usize;
        let start = (pos..chars.len()).find(|&k| offsets[k] >= entity.offset as usize);
        let end = start
            .and_then(|s| (s + 1..=chars.len()).find(|&k| offsets[k] >= end_offset))
            .unwrap_or(chars.len());
        i += 1;
        let Some(start) = start.filter(|&s| s < end) else {
            continue;
        };

        let children_start = i;
        while i < entities.len() && (entities[i].offset as usize) < end_offset {
            i += 1;
        }
        emit_plain(&chars[pos..start], &mut output);
        let child_scale = scale_emoji
            && !matches!(
                entity.r#type,
                Code | Pre | PreCode(_) | CustomEmoji(_)
            );
        let inner = render_entities(
            &chars[start..end],
            offsets[start],
            &entities[children_start..i],
            seq,
            child_scale,
        );
        let plain = escape(&chars[start..end].iter().collect::<String>());
        output.push_str(&convert_to_markup(inner, &plain, &entity.r#type, *seq));
        *seq += 1;
        pos = end;
    }
    emit_plain(&chars[pos..], &mut output);
    output
}

pub(crate) fn human_friendly_duration(mut seconds: i32) -> String {
    let hours = seconds / (60 * 60);
    if hours > 0 {
        seconds %= 60 * 60;
        let minutes = seconds / 60;
        if minutes > 0 {
            seconds %= 60;
            gettext_f(
                "{hours} h {minutes} min {seconds} s",
                &[
                    ("hours", &hours.to_string()),
                    ("minutes", &minutes.to_string()),
                    ("seconds", &seconds.to_string()),
                ],
            )
        } else {
            gettext_f(
                "{hours} h {seconds} s",
                &[("hours", &hours.to_string()), ("seconds", &seconds.to_string())],
            )
        }
    } else {
        let minutes = seconds / 60;
        if minutes > 0 {
            seconds %= 60;
            if seconds > 0 {
                gettext_f(
                    "{minutes} min {seconds} s",
                    &[
                        ("minutes", &minutes.to_string()),
                        ("seconds", &seconds.to_string()),
                    ],
                )
            } else {
                gettext_f("{minutes} min", &[("minutes", &minutes.to_string())])
            }
        } else {
            gettext_f("{seconds} s", &[("seconds", &seconds.to_string())])
        }
    }
}

/// Returns the Apsis Messenger data directory (e.g. /home/bob/.local/share/apsis-messenger).
pub(crate) fn data_dir() -> &'static PathBuf {
    &APPLICATION_OPTS.get().expect("APPLICATION_OPTS not initialized").data_dir
}

/// Returns the Apsis Messenger private temp directory (`0o700`).
pub(crate) fn temp_dir() -> Option<&'static PathBuf> {
    TEMP_DIR.get()
}

/// Creates an empty `0o600` file with an unpredictable name in the private temp directory and
/// returns its path. `None` when there is no private temp directory: callers must not fall back
/// to a shared location such as `/tmp`.
pub(crate) fn create_private_temp_file(prefix: &str, extension: &str) -> Option<PathBuf> {
    let base = temp_dir()?;
    for _ in 0..8 {
        let path = base.join(format!("{prefix}_{}.{extension}", glib::uuid_string_random()));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(_) => return Some(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                log::warn!("Failed creating private temp file: {e}");
                return None;
            }
        }
    }
    None
}

/// Spawn a future on the default `MainContext`
pub(crate) fn spawn<F: Future<Output = ()> + 'static>(fut: F) {
    let ctx = glib::MainContext::default();
    ctx.spawn_local(fut);
}

/// Run a future on the default `MainContext` and block until finished
pub(crate) fn block_on<F: Future>(fut: F) -> F::Output {
    let ctx = glib::MainContext::default();
    ctx.block_on(fut)
}

/// The forum topic a message is sent to; `0` means the chat itself.
pub(crate) fn forum_topic(forum_topic_id: i64) -> Option<tdlib::enums::MessageTopic> {
    (forum_topic_id != 0).then(|| {
        tdlib::enums::MessageTopic::Forum(tdlib::types::MessageTopicForum {
            forum_topic_id: forum_topic_id as i32,
        })
    })
}

/// The topic a message is sent to: none for a reply, which TDLib then sends to the replied
/// message's topic (given a topic, it drops a reply to a message of another topic).
pub(crate) fn send_topic(
    forum_topic_id: i64,
    reply_to: &Option<tdlib::enums::InputMessageReplyTo>,
) -> Option<tdlib::enums::MessageTopic> {
    if reply_to.is_some() {
        None
    } else {
        forum_topic(forum_topic_id)
    }
}

/// The message thread (comments or replies of a non-forum chat) a message is sent to; `0` = none.
pub(crate) fn message_thread(message_thread_id: i64) -> Option<tdlib::enums::MessageTopic> {
    (message_thread_id != 0).then(|| {
        tdlib::enums::MessageTopic::Thread(tdlib::types::MessageTopicThread { message_thread_id })
    })
}

/// The forum topic id of a message's topic, `0` when it is in no forum topic.
pub(crate) fn forum_topic_id(topic: &Option<tdlib::enums::MessageTopic>) -> i64 {
    match topic {
        Some(tdlib::enums::MessageTopic::Forum(topic)) => topic.forum_topic_id as i64,
        _ => 0,
    }
}

/// The login item (`~/.config/autostart/<app id>.desktop`) that starts the app hidden.
pub(crate) fn autostart_desktop_entry() -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=Apsis Messenger\nComment=Native GTK4 Telegram client\nExec=apsis-messenger --background\nIcon={app_id}\nTerminal=false\nStartupNotify=false\nStartupWMClass={app_id}\nX-GNOME-Autostart-enabled=true\n",
        app_id = config::APP_ID
    )
}

/// A reply to a message of the same chat; `0` means no reply.
pub(crate) fn reply_to_message(message_id: i64) -> Option<tdlib::enums::InputMessageReplyTo> {
    (message_id != 0).then(|| {
        tdlib::enums::InputMessageReplyTo::Message(tdlib::types::InputMessageReplyToMessage {
            message_id,
            ..Default::default()
        })
    })
}

#[derive(Error, Debug)]
pub(crate) enum DecodeError {
    #[error("I/O error: {0:?}")]
    IoError(std::io::Error),
    #[error("Image decoding error: {0:?}")]
    ImageError(image::error::ImageError),
}

/// Largest edge and allocation accepted when decoding an image received from the network.
const DECODE_MAX_DIMENSION: u32 = 16_384;
const DECODE_MAX_ALLOC: u64 = 256 * 1024 * 1024;

pub(crate) fn decode_limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(DECODE_MAX_DIMENSION);
    limits.max_image_height = Some(DECODE_MAX_DIMENSION);
    limits.max_alloc = Some(DECODE_MAX_ALLOC);
    limits
}

pub(crate) fn decode_image_from_path(path: &str) -> Result<gdk::MemoryTexture, DecodeError> {
    use image::DynamicImage::*;

    let mut reader = ImageReader::open(path).map_err(DecodeError::IoError)?;
    reader.limits(decode_limits());
    let dynamic_image = reader.decode().map_err(DecodeError::ImageError)?;
    let (memory_format, layout, data) = match dynamic_image {
        ImageLuma8(_) => {
            let buffer = dynamic_image.to_rgb8();
            (
                gdk::MemoryFormat::R8g8b8,
                buffer.sample_layout(),
                buffer.into_raw(),
            )
        }
        ImageLumaA8(_) => {
            let buffer = dynamic_image.to_rgba8();
            (
                gdk::MemoryFormat::R8g8b8a8,
                buffer.sample_layout(),
                buffer.into_raw(),
            )
        }
        ImageRgb8(buffer) => (
            gdk::MemoryFormat::R8g8b8,
            buffer.sample_layout(),
            buffer.into_raw(),
        ),
        ImageRgba8(buffer) => (
            gdk::MemoryFormat::R8g8b8a8,
            buffer.sample_layout(),
            buffer.into_raw(),
        ),
        // 16-bit and float images: convert to 8 bits per channel instead of failing.
        other => {
            let buffer = other.to_rgba8();
            (
                gdk::MemoryFormat::R8g8b8a8,
                buffer.sample_layout(),
                buffer.into_raw(),
            )
        }
    };

    let bytes = glib::Bytes::from_owned(data);
    let texture = gdk::MemoryTexture::new(
        layout.width as i32,
        layout.height as i32,
        memory_format,
        &bytes,
        layout.height_stride,
    );

    Ok(texture)
}

/// How a shared image was decoded: the same file decoded two ways is kept apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum SharedDecoder {
    /// `decode_image_from_path` (the `image` crate).
    Image,
    /// `gdk::Texture::from_filename` (GTK's sandboxed loaders).
    Gdk,
}

/// Decoded images shared by file path. One sender's photo sits beside each of their
/// messages and in the chat list, and a sticker can be sent many times; without sharing,
/// every widget decodes its own copy and GTK uploads each copy to the GPU. Entries are weak:
/// a texture lives only while something shows it, so nothing is kept for images that left
/// the screen. Usable from decode threads (textures are immutable).
struct SharedImages {
    map: std::collections::HashMap<(SharedDecoder, String), (FileStamp, glib::WeakRef<gdk::Texture>)>,
    /// Size at which dead entries are swept next.
    sweep_at: usize,
}

/// What a path held when it was decoded. A path can be rewritten: a picture sent from the
/// user's own folder, overwritten and sent again, must not show the first picture. The
/// change time is part of it because a rewrite can restore the modification time; the
/// change time cannot be set back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FileStamp {
    dev: u64,
    ino: u64,
    len: u64,
    mtime_ns: i128,
    ctime_ns: i128,
}

fn file_stamp(path: &str) -> Option<FileStamp> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path).ok()?;
    Some(FileStamp {
        dev: meta.dev(),
        ino: meta.ino(),
        len: meta.len(),
        mtime_ns: i128::from(meta.mtime()) * 1_000_000_000 + i128::from(meta.mtime_nsec()),
        ctime_ns: i128::from(meta.ctime()) * 1_000_000_000 + i128::from(meta.ctime_nsec()),
    })
}

const SHARED_IMAGES_SWEEP_MIN: usize = 256;

fn shared_images() -> &'static Mutex<SharedImages> {
    static SHARED: OnceLock<Mutex<SharedImages>> = OnceLock::new();
    SHARED.get_or_init(|| {
        Mutex::new(SharedImages {
            map: std::collections::HashMap::new(),
            sweep_at: SHARED_IMAGES_SWEEP_MIN,
        })
    })
}

fn shared_image(decoder: SharedDecoder, path: &str, stamp: FileStamp) -> Option<gdk::Texture> {
    let images = shared_images().lock().unwrap_or_else(|p| p.into_inner());
    let (shared_stamp, weak) = images.map.get(&(decoder, path.to_owned()))?;
    (*shared_stamp == stamp).then(|| weak.upgrade()).flatten()
}

fn remember_shared_image(decoder: SharedDecoder, path: &str, stamp: FileStamp, texture: &gdk::Texture) {
    let mut images = shared_images().lock().unwrap_or_else(|p| p.into_inner());
    if images.map.len() >= images.sweep_at {
        images.map.retain(|_, (_, weak)| weak.upgrade().is_some());
        images.sweep_at = (images.map.len() * 2).max(SHARED_IMAGES_SWEEP_MIN);
    }
    images.map.insert((decoder, path.to_owned()), (stamp, texture.downgrade()));
}

/// `decode_image_from_path`, shared with every other widget showing the same file as long
/// as the file is unchanged.
pub(crate) fn decode_image_shared(path: &str) -> Result<gdk::Texture, DecodeError> {
    // Taken before decoding: a file rewritten meanwhile is decoded again next time.
    let stamp = file_stamp(path);
    if let Some(texture) = stamp.and_then(|stamp| shared_image(SharedDecoder::Image, path, stamp)) {
        return Ok(texture);
    }
    let texture: gdk::Texture = decode_image_from_path(path)?.upcast();
    if let Some(stamp) = stamp {
        remember_shared_image(SharedDecoder::Image, path, stamp, &texture);
    }
    Ok(texture)
}

/// Largest pixel count GTK's (unlimited) loader may be handed.
const GDK_MAX_PIXELS: u64 = 64 * 1024 * 1024;

/// Whether declared image dimensions stay within the decode limits.
fn image_dimensions_allowed(width: u32, height: u32) -> bool {
    width <= DECODE_MAX_DIMENSION
        && height <= DECODE_MAX_DIMENSION
        && u64::from(width) * u64::from(height) <= GDK_MAX_PIXELS
}

/// Rejects images whose header declares dimensions beyond the limits before GTK decodes them.
/// Formats unknown to the image crate are left to GTK.
fn check_image_header_limits(path: &str) -> Result<(), glib::Error> {
    match image::image_dimensions(path) {
        Ok((w, h)) if !image_dimensions_allowed(w, h) => Err(glib::Error::new(
            gio::IOErrorEnum::InvalidData,
            &format!("Image too large ({w}x{h})"),
        )),
        _ => Ok(()),
    }
}

/// `gdk::Texture::from_filename`, shared with every other widget showing the same file as
/// long as the file is unchanged.
pub(crate) fn texture_from_filename_shared(path: &str) -> Result<gdk::Texture, glib::Error> {
    let stamp = file_stamp(path);
    if let Some(texture) = stamp.and_then(|stamp| shared_image(SharedDecoder::Gdk, path, stamp)) {
        return Ok(texture);
    }
    check_image_header_limits(path)?;
    let texture = gdk::Texture::from_filename(path)?;
    if let Some(stamp) = stamp {
        remember_shared_image(SharedDecoder::Gdk, path, stamp, &texture);
    }
    Ok(texture)
}

/// A toast that shows `title` as it is. By default the title is markup: a name with an `&`
/// leaves it empty, and a bot's answer can put a link in it that skips the link checks.
pub(crate) fn toast(title: &str) -> adw::Toast {
    adw::Toast::builder().use_markup(false).title(title).build()
}

pub(crate) fn main_window() -> Option<crate::ui::Window> {
    gio::Application::default()
        .and_downcast::<gtk::Application>()?
        .windows()
        .into_iter()
        .find_map(|window| window.downcast().ok())
}

/// Shows `title` over `widget`, or in the main window when nothing above `widget` can show it: it
/// is a window itself, or its view was replaced meanwhile. A page of the sign-in that was left says
/// nothing: what it asked for was given up with it.
pub(crate) fn show_toast<W: IsA<gtk::Widget>>(widget: &W, title: impl AsRef<str>) {
    let over = |widget: &gtk::Widget| widget.ancestor(adw::ToastOverlay::static_type());
    if let Some(overlay) = over(widget.upcast_ref())
        // Not the overlay of the window as a whole, which the lock page has too.
        .or_else(|| {
            let left_sign_in = widget.type_().name().starts_with("ApsisLogin");
            let window = main_window().filter(|_| !left_sign_in)?;
            over(window.client_manager_view().upcast_ref())
        })
        .and_downcast::<adw::ToastOverlay>()
    {
        let toast = toast(title.as_ref());
        toast.set_timeout(3);
        toast.set_priority(adw::ToastPriority::High);
        overlay.add_toast(toast);
    }
}

pub(crate) fn ancestor<W: IsA<gtk::Widget>, T: IsA<gtk::Widget>>(widget: &W) -> T {
    widget
        .ancestor(T::static_type())
        .and_downcast::<T>()
        .expect("Expected ancestor widget in hierarchy")
}

pub(crate) fn unparent_children<W: IsA<gtk::Widget>>(widget: &W) {
    let mut child = widget.first_child();
    while let Some(child_) = child {
        child = child_.next_sibling();
        child_.unparent();
    }
}

pub(crate) struct ChildIter(Option<gtk::Widget>);
impl From<&gtk::Widget> for ChildIter {
    fn from(widget: &gtk::Widget) -> Self {
        Self(widget.first_child())
    }
}
impl Iterator for ChildIter {
    type Item = gtk::Widget;

    fn next(&mut self) -> Option<Self::Item> {
        let r = self.0.take();
        self.0 = r.as_ref().and_then(|widget| widget.next_sibling());
        r
    }
}

/// GstPlayFlags bit 1 (`GST_PLAY_FLAG_AUDIO`): decode and route audio streams.
const GST_PLAY_FLAG_AUDIO: u32 = 1 << 1;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum MediaCreateMode {
    #[default]
    None,
    Silent,
    Audible,
}

#[derive(Default)]
struct MediaCreateState {
    stack: Vec<(MediaCreateMode, Option<glib::WeakRef<gst::Element>>)>,
    last_captured: Option<glib::WeakRef<gst::Element>>,
}

static MEDIA_CREATE_STATE: Mutex<MediaCreateState> = Mutex::new(MediaCreateState {
    stack: Vec::new(),
    last_captured: None,
});

fn clear_audio_flag(flags: u32) -> u32 {
    flags & !GST_PLAY_FLAG_AUDIO
}

fn strip_playbin_audio_flag(bin: &gst::Element) {
    let flags_val = bin.property_value("flags");
    let flags_type = flags_val.type_();
    if flags_type.is_a(glib::Type::FLAGS) {
        // SAFETY: `flags_val` and `updated` are valid GValues of GFlags type `flags_type`.
        let old_flags = unsafe { glib::gobject_ffi::g_value_get_flags(flags_val.as_ptr()) };
        let new_flags = clear_audio_flag(old_flags);
        if new_flags != old_flags {
            let mut updated = glib::Value::from_type(flags_type);
            unsafe {
                glib::gobject_ffi::g_value_set_flags(updated.to_glib_none_mut().0, new_flags);
            }
            bin.set_property_from_value("flags", &updated);
        }
    }
}

/// Nesting-safe RAII scope for `media_playbin_element_added_hook`.
///
/// Must be process-wide (not thread-local): `gtk_gst_media_file_open` calls `gst_play_new`,
/// which constructs `playbin3` and adds `playsink` synchronously on GstPlay's dedicated
/// `gst_play_main` thread before `gst_play_new` returns to the GTK main thread.
struct MediaCreateGuard;

impl MediaCreateGuard {
    fn enter(mode: MediaCreateMode) -> Self {
        if let Ok(mut state) = MEDIA_CREATE_STATE.lock() {
            state.stack.push((mode, None));
        }
        Self
    }

    fn take_captured(&self) -> Option<glib::WeakRef<gst::Element>> {
        MEDIA_CREATE_STATE
            .lock()
            .ok()
            .and_then(|mut state| state.stack.last_mut().and_then(|frame| frame.1.take()))
    }
}

impl Drop for MediaCreateGuard {
    fn drop(&mut self) {
        if let Ok(mut state) = MEDIA_CREATE_STATE.lock() {
            state.stack.pop();
        }
    }
}

/// Emission hook on `GstBin::element-added`. Active only while a `MediaCreateGuard`
/// frame is on `MEDIA_CREATE_STATE` (while `gtk::MediaFile::for_filename` runs).
///
/// Matches `bin` = `playbin`/`playbin3` and `child` = `playsink` (waiting until `playsink`
/// is added avoids reading `playbin3`'s `flags` before `playsink` exists; WebRTC call
/// pipelines do not use `playbin`/`playbin3`).
unsafe extern "C" fn media_playbin_element_added_hook(
    _hint: *mut glib::gobject_ffi::GSignalInvocationHint,
    n_values: u32,
    values: *const glib::gobject_ffi::GValue,
    _data: glib::ffi::gpointer,
) -> glib::ffi::gboolean {
    let mode = MEDIA_CREATE_STATE
        .lock()
        .ok()
        .and_then(|s| s.stack.last().map(|(m, _)| *m))
        .unwrap_or(MediaCreateMode::None);
    if mode == MediaCreateMode::None || n_values < 2 {
        return glib::ffi::GTRUE;
    }
    let bin_val = &*(values as *const glib::Value);
    let child_val = &*(values.add(1) as *const glib::Value);
    let (Ok(bin), Ok(child)) = (
        bin_val.get::<gst::Element>(),
        child_val.get::<gst::Element>(),
    ) else {
        return glib::ffi::GTRUE;
    };
    let bin_kind = bin.factory().map(|f| f.name());
    let child_kind = child.factory().map(|f| f.name());
    let is_playbin = matches!(bin_kind.as_deref(), Some("playbin" | "playbin3"));
    if !is_playbin || child_kind.as_deref() != Some("playsink") {
        return glib::ffi::GTRUE;
    }

    if mode == MediaCreateMode::Silent {
        strip_playbin_audio_flag(&bin);
        if let Ok(fakesink) = gst::ElementFactory::make("fakesink").build() {
            bin.set_property("audio-sink", &fakesink);
        }
    }
    let weak = bin.downgrade();
    if let Ok(mut state) = MEDIA_CREATE_STATE.lock() {
        if let Some(frame) = state.stack.last_mut() {
            frame.1 = Some(weak.clone());
        }
        state.last_captured = Some(weak);
    }
    glib::ffi::GTRUE
}

fn ensure_media_playbin_hook() -> bool {
    static INSTALLED: OnceLock<bool> = OnceLock::new();
    *INSTALLED.get_or_init(|| {
        if let Err(err) = gst::init() {
            log::warn!("GStreamer init failed before media hook: {err}");
            return false;
        }
        // Ensure GstBin's class and signals are registered before lookup.
        drop(gst::Bin::new());
        let Some(signal) =
            glib::subclass::SignalId::lookup("element-added", gst::Bin::static_type())
        else {
            log::warn!("GstBin::element-added signal not found; media audio isolation inactive");
            return false;
        };
        // SAFETY: `media_playbin_element_added_hook` only inspects valid GValues on the
        // calling thread and lives for the process lifetime.
        let hook_id = unsafe {
            glib::gobject_ffi::g_signal_add_emission_hook(
                signal.into_glib(),
                0,
                Some(media_playbin_element_added_hook),
                std::ptr::null_mut(),
                None,
            )
        };
        if hook_id == 0 {
            log::warn!("Failed to install GstBin::element-added emission hook");
            return false;
        }
        true
    })
}

fn sync_audible_playbin(media: &gtk::MediaFile, playbin: &glib::WeakRef<gst::Element>) {
    if media.is_muted() {
        return;
    }
    if let Some(pb) = playbin.upgrade() {
        let vol = media.volume().clamp(0.0, 1.0);
        // Match GTK's cubic volume curve (`gtk_gst_media_file_update_audio`).
        pb.set_property("mute", false);
        pb.set_property("volume", vol * vol * vol);
    }
}

/// Creates a video-only [`gtk::MediaFile`] for muted inline autoplay videos, GIFs, WebM
/// stickers, and probes. Disables `GST_PLAY_FLAG_AUDIO` and routes `audio-sink` to
/// `fakesink` so `playbin3` never opens a PipeWire/PulseAudio sink-input (which would
/// persist `mute=true` in WirePlumber for the entire Messenger application).
pub(crate) fn new_silent_media_file(path: impl AsRef<Path>) -> gtk::MediaFile {
    crate::hw_accel::ensure_applied();
    ensure_media_playbin_hook();
    let (media, playbin) = {
        let guard = MediaCreateGuard::enter(MediaCreateMode::Silent);
        let media = gtk::MediaFile::for_filename(path);
        let pb = guard.take_captured();
        (media, pb)
    };
    // GstPlay writes its default playbin3 flags after `playsink` is added, so strip
    // `GST_PLAY_FLAG_AUDIO` again once `for_filename` finishes constructing GstPlay.
    if let Some(pb) = playbin.and_then(|w| w.upgrade()) {
        strip_playbin_audio_flag(&pb);
    }
    media.set_muted(true);
    media
}

thread_local! {
    /// The player with sound that started last.
    static AUDIBLE_PLAYER: glib::WeakRef<gtk::MediaFile> = glib::WeakRef::new();
}

/// Pauses the voice note, video or story that plays with sound.
pub(crate) fn pause_audible() {
    if let Some(media) = AUDIBLE_PLAYER.with(|player| player.upgrade()) {
        media.pause();
    }
}

/// One player with sound at a time, and none while the app is locked.
fn track_audible(media: &gtk::MediaFile) {
    media.connect_playing_notify(|media| {
        if !media.is_playing() {
            return;
        }
        if crate::ui::app_is_locked() {
            media.pause();
            return;
        }
        if AUDIBLE_PLAYER.with(|player| player.upgrade()).as_ref() != Some(media) {
            pause_audible();
            AUDIBLE_PLAYER.with(|player| player.set(Some(media)));
        }
    });
}

/// Creates an audible [`gtk::MediaFile`] for full-screen videos, audio/voice notes,
/// stories, and send-media video previews. Explicitly re-asserts unmuted audio and volume
/// on the underlying `playbin` once prepared and on initial play so any stale WirePlumber
/// app-level mute rule (`mute: true`) is cleared instead of silencing playback.
pub(crate) fn new_audible_media_file(path: impl AsRef<Path>) -> gtk::MediaFile {
    crate::hw_accel::ensure_applied();
    ensure_media_playbin_hook();
    let (media, playbin) = {
        let guard = MediaCreateGuard::enter(MediaCreateMode::Audible);
        let media = gtk::MediaFile::for_filename(path);
        let pb = guard.take_captured();
        (media, pb)
    };
    media.set_muted(false);
    track_audible(&media);
    if let Some(playbin) = playbin {
        let synced_prepared = Cell::new(false);
        let pb_prepared = playbin.clone();
        media.connect_prepared_notify(move |media| {
            if media.is_prepared() && !synced_prepared.replace(true) {
                sync_audible_playbin(media, &pb_prepared);
            }
        });
        let synced_playing = Cell::new(false);
        let pb_playing = playbin.clone();
        media.connect_playing_notify(move |media| {
            if media.is_playing() && !synced_playing.replace(true) {
                sync_audible_playbin(media, &pb_playing);
                // Re-assert once after stream setup settles in case PipeWire/WirePlumber
                // applied a persisted stream-restore mute asynchronously; still respects
                // any explicit user mute via `media.is_muted()`.
                let weak_media = media.downgrade();
                let pb_late = pb_playing.clone();
                glib::timeout_add_local_once(std::time::Duration::from_millis(150), move || {
                    if let Some(m) = weak_media.upgrade() {
                        if m.is_playing() && !m.is_muted() {
                            sync_audible_playbin(&m, &pb_late);
                        }
                    }
                });
            }
        });
        if media.is_prepared() {
            sync_audible_playbin(&media, &playbin);
        }
    }
    media
}

/// QA seam: returns the `playbin` captured by the most recent `new_silent_media_file`
/// or `new_audible_media_file` call.
#[cfg(feature = "qa")]
pub(crate) fn qa_last_media_playbin() -> Option<gst::Element> {
    MEDIA_CREATE_STATE
        .lock()
        .ok()
        .and_then(|state| state.last_captured.as_ref().and_then(glib::WeakRef::upgrade))
}

/// Makes `media` start over when it ends. Not `set_loop`: GTK 4.22.4 with GStreamer 1.28.2
/// seeks back at the end and never plays again, so the video would stop on its last frame.
pub(crate) fn loop_media(media: &gtk::MediaFile) {
    media.connect_ended_notify(|media| {
        // A file of one frame would restart without pause and keep a core busy.
        if media.is_ended() && media.duration().max(media.timestamp()) >= 100_000 {
            media.seek(0);
            media.play();
        }
    });
}

/// Hands `media` to `free` once its pipeline has settled (prepared or failed), at once or
/// later from the main loop: GStreamer 1.28's GstPlay can crash in a streaming thread when it
/// is freed while the pipeline still negotiates. Until then the player is kept and played.
pub(crate) fn release_player(media: gtk::MediaFile, free: impl FnOnce(gtk::MediaFile) + 'static) {
    if media.is_prepared() || media.error().is_some() {
        free(media);
        return;
    }
    let held = RefCell::new(Some((media.clone(), free)));
    let handler = Rc::new(Cell::new(None));
    let id = media.connect_notify_local(None, {
        let handler = handler.clone();
        move |media, _| {
            if media.is_prepared() || media.error().is_some() {
                if let Some((media, free)) = held.take() {
                    let handler = handler.take();
                    // Not inside this notify: GTK goes on using the file in the callback that
                    // sent it (`gtk_media_stream_update` after a position tick), and this may be
                    // its last ref.
                    glib::idle_add_local_once(move || {
                        // A player that others still show lives on, without this handler.
                        if let Some(id) = handler {
                            media.disconnect(id);
                        }
                        release_player(media, free);
                    });
                }
            }
        }
    });
    handler.set(Some(id));
    // Played until then: a file with no duration by preroll, such as an MP4 whose movie header
    // says 0, is prepared only by its first position tick.
    media.play();
}

pub(crate) fn has_setting_key(settings: &gio::Settings, key: &str) -> bool {
    settings
        .settings_schema()
        .is_some_and(|schema| schema.has_key(key))
}

thread_local! {
    /// One settings object per thread for the `setting_*` readers. Some of them run per
    /// scroll step or per bound row, and creating a `GSettings` costs a schema lookup and a
    /// backend subscription each time. Reads go to the backend, so values stay current.
    static APP_SETTINGS: ApsisSettings = ApsisSettings::default();
}

pub(crate) fn setting_bool(key: &str, default: bool) -> bool {
    APP_SETTINGS.with(|settings| {
        if has_setting_key(settings, key) {
            settings.boolean(key)
        } else {
            default
        }
    })
}

pub(crate) fn setting_string(key: &str, default: &str) -> String {
    APP_SETTINGS.with(|settings| {
        if has_setting_key(settings, key) {
            settings.string(key).to_string()
        } else {
            default.to_string()
        }
    })
}

pub(crate) fn setting_int(key: &str, default: i32) -> i32 {
    APP_SETTINGS.with(|settings| {
        if has_setting_key(settings, key) {
            settings.int(key)
        } else {
            default
        }
    })
}

pub(crate) fn should_auto_download_photo(size_bytes: i64) -> bool {
    if !setting_bool("auto-download-enabled", true) {
        return false;
    }
    let limit_mb = i64::from(setting_int("auto-download-max-photo-mb", 10).max(1));
    size_bytes <= 0 || size_bytes <= limit_mb * 1024 * 1024
}

pub(crate) fn should_auto_download_video_or_gif(size_bytes: i64) -> bool {
    if !setting_bool("auto-download-enabled", true) {
        return false;
    }
    let limit_mb = i64::from(setting_int("auto-download-max-video-mb", 50).max(1));
    size_bytes <= 0 || size_bytes <= limit_mb * 1024 * 1024
}

/// Sorted inclusive ranges with the Unicode property Emoji=Yes, generated from
/// emoji-data.txt (Emoji 16.0, 2024-05-01) of UTS #51.
#[rustfmt::skip]
const EMOJI_RANGES: &[(u32, u32)] = &[
    (0x23, 0x23), (0x2A, 0x2A), (0x30, 0x39), (0xA9, 0xA9),
    (0xAE, 0xAE), (0x203C, 0x203C), (0x2049, 0x2049), (0x2122, 0x2122),
    (0x2139, 0x2139), (0x2194, 0x2199), (0x21A9, 0x21AA), (0x231A, 0x231B),
    (0x2328, 0x2328), (0x23CF, 0x23CF), (0x23E9, 0x23F3), (0x23F8, 0x23FA),
    (0x24C2, 0x24C2), (0x25AA, 0x25AB), (0x25B6, 0x25B6), (0x25C0, 0x25C0),
    (0x25FB, 0x25FE), (0x2600, 0x2604), (0x260E, 0x260E), (0x2611, 0x2611),
    (0x2614, 0x2615), (0x2618, 0x2618), (0x261D, 0x261D), (0x2620, 0x2620),
    (0x2622, 0x2623), (0x2626, 0x2626), (0x262A, 0x262A), (0x262E, 0x262F),
    (0x2638, 0x263A), (0x2640, 0x2640), (0x2642, 0x2642), (0x2648, 0x2653),
    (0x265F, 0x2660), (0x2663, 0x2663), (0x2665, 0x2666), (0x2668, 0x2668),
    (0x267B, 0x267B), (0x267E, 0x267F), (0x2692, 0x2697), (0x2699, 0x2699),
    (0x269B, 0x269C), (0x26A0, 0x26A1), (0x26A7, 0x26A7), (0x26AA, 0x26AB),
    (0x26B0, 0x26B1), (0x26BD, 0x26BE), (0x26C4, 0x26C5), (0x26C8, 0x26C8),
    (0x26CE, 0x26CF), (0x26D1, 0x26D1), (0x26D3, 0x26D4), (0x26E9, 0x26EA),
    (0x26F0, 0x26F5), (0x26F7, 0x26FA), (0x26FD, 0x26FD), (0x2702, 0x2702),
    (0x2705, 0x2705), (0x2708, 0x270D), (0x270F, 0x270F), (0x2712, 0x2712),
    (0x2714, 0x2714), (0x2716, 0x2716), (0x271D, 0x271D), (0x2721, 0x2721),
    (0x2728, 0x2728), (0x2733, 0x2734), (0x2744, 0x2744), (0x2747, 0x2747),
    (0x274C, 0x274C), (0x274E, 0x274E), (0x2753, 0x2755), (0x2757, 0x2757),
    (0x2763, 0x2764), (0x2795, 0x2797), (0x27A1, 0x27A1), (0x27B0, 0x27B0),
    (0x27BF, 0x27BF), (0x2934, 0x2935), (0x2B05, 0x2B07), (0x2B1B, 0x2B1C),
    (0x2B50, 0x2B50), (0x2B55, 0x2B55), (0x3030, 0x3030), (0x303D, 0x303D),
    (0x3297, 0x3297), (0x3299, 0x3299), (0x1F004, 0x1F004), (0x1F0CF, 0x1F0CF),
    (0x1F170, 0x1F171), (0x1F17E, 0x1F17F), (0x1F18E, 0x1F18E), (0x1F191, 0x1F19A),
    (0x1F1E6, 0x1F1FF), (0x1F201, 0x1F202), (0x1F21A, 0x1F21A), (0x1F22F, 0x1F22F),
    (0x1F232, 0x1F23A), (0x1F250, 0x1F251), (0x1F300, 0x1F321), (0x1F324, 0x1F393),
    (0x1F396, 0x1F397), (0x1F399, 0x1F39B), (0x1F39E, 0x1F3F0), (0x1F3F3, 0x1F3F5),
    (0x1F3F7, 0x1F4FD), (0x1F4FF, 0x1F53D), (0x1F549, 0x1F54E), (0x1F550, 0x1F567),
    (0x1F56F, 0x1F570), (0x1F573, 0x1F57A), (0x1F587, 0x1F587), (0x1F58A, 0x1F58D),
    (0x1F590, 0x1F590), (0x1F595, 0x1F596), (0x1F5A4, 0x1F5A5), (0x1F5A8, 0x1F5A8),
    (0x1F5B1, 0x1F5B2), (0x1F5BC, 0x1F5BC), (0x1F5C2, 0x1F5C4), (0x1F5D1, 0x1F5D3),
    (0x1F5DC, 0x1F5DE), (0x1F5E1, 0x1F5E1), (0x1F5E3, 0x1F5E3), (0x1F5E8, 0x1F5E8),
    (0x1F5EF, 0x1F5EF), (0x1F5F3, 0x1F5F3), (0x1F5FA, 0x1F64F), (0x1F680, 0x1F6C5),
    (0x1F6CB, 0x1F6D2), (0x1F6D5, 0x1F6D7), (0x1F6DC, 0x1F6E5), (0x1F6E9, 0x1F6E9),
    (0x1F6EB, 0x1F6EC), (0x1F6F0, 0x1F6F0), (0x1F6F3, 0x1F6FC), (0x1F7E0, 0x1F7EB),
    (0x1F7F0, 0x1F7F0), (0x1F90C, 0x1F93A), (0x1F93C, 0x1F945), (0x1F947, 0x1F9FF),
    (0x1FA70, 0x1FA7C), (0x1FA80, 0x1FA89), (0x1FA8F, 0x1FAC6), (0x1FACE, 0x1FADC),
    (0x1FADF, 0x1FAE9), (0x1FAF0, 0x1FAF8),
];

/// Code points the same data keeps free for future emoji (Extended_Pictographic and
/// unassigned in 16.0) in the blocks new emoji are added to. Without them an emoji
/// newer than the table, Emoji 17.0's U+1FAEA for one, would stop being shown large.
#[rustfmt::skip]
const EMOJI_RESERVED_RANGES: &[(u32, u32)] = &[
    (0x1F6D8, 0x1F6DB), (0x1F6ED, 0x1F6EF), (0x1F6FD, 0x1F6FF), (0x1F7EC, 0x1F7EF),
    (0x1F7F1, 0x1F7FF), (0x1FA7D, 0x1FA7F), (0x1FA8A, 0x1FA8E), (0x1FAC7, 0x1FACD),
    (0x1FADD, 0x1FADE), (0x1FAEA, 0x1FAEF), (0x1FAF9, 0x1FAFF),
];

fn has_emoji_property(c: char) -> bool {
    in_ranges(EMOJI_RANGES, c) || in_ranges(EMOJI_RESERVED_RANGES, c)
}

fn in_ranges(ranges: &[(u32, u32)], c: char) -> bool {
    let c = c as u32;
    ranges
        .binary_search_by(|&(lo, hi)| {
            if hi < c {
                std::cmp::Ordering::Less
            } else if lo > c {
                std::cmp::Ordering::Greater
            } else {
                std::cmp::Ordering::Equal
            }
        })
        .is_ok()
}

/// Sorted inclusive ranges in the BMP (< U+1F000) that default to emoji presentation
/// (`Emoji_Presentation=Yes` in UTS #51 Emoji 16.0). Symbols like `©`, `®`, `™`, `ℹ`, `↔`
/// default to text presentation and are only scaled in prose when followed by VS16.
#[rustfmt::skip]
const BMP_EMOJI_PRESENTATION_RANGES: &[(u32, u32)] = &[
    (0x231A, 0x231B), (0x23E9, 0x23EC), (0x23F0, 0x23F0), (0x23F3, 0x23F3),
    (0x25FD, 0x25FE), (0x2614, 0x2615), (0x2648, 0x2653), (0x267F, 0x267F),
    (0x2693, 0x2693), (0x26A1, 0x26A1), (0x26AA, 0x26AB), (0x26BD, 0x26BE),
    (0x26C4, 0x26C5), (0x26CE, 0x26CE), (0x26D4, 0x26D4), (0x26EA, 0x26EA),
    (0x26F2, 0x26F3), (0x26F5, 0x26F5), (0x26FA, 0x26FA), (0x26FD, 0x26FD),
    (0x2705, 0x2705), (0x270A, 0x270B), (0x2728, 0x2728), (0x274C, 0x274C),
    (0x274E, 0x274E), (0x2753, 0x2755), (0x2757, 0x2757), (0x2795, 0x2797),
    (0x27B0, 0x27B0), (0x27BF, 0x27BF), (0x2B1B, 0x2B1C), (0x2B50, 0x2B50),
    (0x2B55, 0x2B55),
];

/// Length in chars of the emoji cluster at the start of `c`, or 0 if there is none.
fn emoji_cluster_len(c: &[char]) -> usize {
    // Digits, '#' and '*' are Emoji=Yes but only count as keycaps (handled below);
    // skin tone modifiers only count after a base; regional indicators only in pairs.
    fn is_base(ch: char) -> bool {
        has_emoji_property(ch) && !ch.is_ascii() && !matches!(ch, '\u{1F3FB}'..='\u{1F3FF}')
    }
    fn is_ri(ch: char) -> bool {
        matches!(ch, '\u{1F1E6}'..='\u{1F1FF}')
    }
    if c.len() >= 2 && is_ri(c[0]) && is_ri(c[1]) {
        return 2;
    }
    if matches!(c.first(), Some('0'..='9' | '#' | '*')) {
        let n = if c.get(1) == Some(&'\u{FE0F}') { 2 } else { 1 };
        return if c.get(n) == Some(&'\u{20E3}') { n + 1 } else { 0 };
    }
    let mut n = 0;
    loop {
        if !c.get(n).is_some_and(|&ch| is_base(ch) && !is_ri(ch)) {
            return 0;
        }
        n += 1;
        // VS15/VS16, skin tone modifiers and tag characters (subdivision flags).
        while c.get(n).is_some_and(|ch| {
            matches!(
                ch,
                '\u{FE0E}' | '\u{FE0F}' | '\u{1F3FB}'..='\u{1F3FF}' | '\u{E0020}'..='\u{E007F}'
            )
        }) {
            n += 1;
        }
        if c.get(n) == Some(&'\u{200D}') {
            n += 1;
        } else {
            return n;
        }
    }
}

/// Whether a matched emoji cluster has color-emoji presentation (UTS #51).
/// Explicit text presentation (U+FE0E) always wins and stays at prose size.
fn should_scale_inline_emoji(cluster: &[char]) -> bool {
    let Some(&first) = cluster.first() else {
        return false;
    };
    if cluster.contains(&'\u{FE0E}') {
        return false;
    }
    (first as u32) >= 0x1F000
        || cluster.contains(&'\u{FE0F}')
        || cluster.contains(&'\u{20E3}')
        || in_ranges(BMP_EMOJI_PRESENTATION_RANGES, first)
}

/// Escapes `chars` for Pango markup, wrapping runs of color-emoji clusters in
/// `<span size='125%'>...</span>` so inline standard emoji match inline custom emoji.
fn escape_with_inline_emoji(chars: &[char]) -> String {
    let mut out = String::new();
    let mut i = 0;
    let mut plain_start = 0;
    while i < chars.len() {
        let len = emoji_cluster_len(&chars[i..]);
        if len > 0 && should_scale_inline_emoji(&chars[i..i + len]) {
            if plain_start < i {
                out.push_str(&escape(&chars[plain_start..i].iter().collect::<String>()));
            }
            let emoji_start = i;
            i += len;
            // Coalesce immediately adjacent scaled emoji clusters into one span.
            while i < chars.len() {
                let next_len = emoji_cluster_len(&chars[i..]);
                if next_len > 0 && should_scale_inline_emoji(&chars[i..i + next_len]) {
                    i += next_len;
                } else {
                    break;
                }
            }
            out.push_str("<span size='125%'>");
            out.push_str(&escape(&chars[emoji_start..i].iter().collect::<String>()));
            out.push_str("</span>");
            plain_start = i;
        } else {
            // Keep unscaled clusters (e.g. U+231A + U+FE0E) intact without splitting.
            i += len.max(1);
        }
    }
    if plain_start < chars.len() {
        out.push_str(&escape(&chars[plain_start..].iter().collect::<String>()));
    }
    out
}

/// Number of emoji if `text` consists only of emoji (ZWJ sequences, skin tones,
/// flags and keycaps count as one each), otherwise 0.
pub(crate) fn emoji_only_count(text: &str) -> usize {
    let chars: Vec<char> = text.chars().collect();
    let (mut i, mut count) = (0, 0);
    while i < chars.len() {
        match emoji_cluster_len(&chars[i..]) {
            0 => return 0,
            n => {
                if !should_scale_inline_emoji(&chars[i..i + n]) {
                    return 0;
                }
                i += n;
                count += 1;
            }
        }
    }
    count
}

/// Telegram Desktop "large emoji": Pango markup for 1-3 emoji and nothing else.
/// Markup for a message of one to three emoji and nothing else, drawn large
/// and without a bubble (the bubble gets `emoji-only`): the fewer emoji, the
/// larger, as in Telegram.
pub(crate) fn jumbo_emoji_markup(text: &str) -> Option<String> {
    let size = match emoji_only_count(text) {
        1 => "450%",
        2 => "400%",
        3 => "350%",
        _ => return None,
    };
    Some(format!("<span size=\"{size}\">{}</span>", escape(text)))
}

/// Whether a message's content is drawn as jumbo emoji (see
/// [`jumbo_emoji_markup`]): plain text of one to three emoji, or an animated
/// emoji whose sticker TDLib did not send.
pub(crate) fn is_emoji_only_content(content: &tdlib::enums::MessageContent) -> bool {
    match content {
        tdlib::enums::MessageContent::MessageText(text) => {
            is_emoji_only_text(&text.text.text, !text.text.entities.is_empty())
        }
        tdlib::enums::MessageContent::MessageAnimatedEmoji(animated) => {
            is_emoji_only_text(&animated.emoji, false)
        }
        _ => false,
    }
}

/// One to three emoji and nothing else, with no formatting or custom emoji.
pub(crate) fn is_emoji_only_text(text: &str, has_entities: bool) -> bool {
    !has_entities && (1..=3).contains(&emoji_only_count(text))
}

#[cfg(test)]
mod tests {
    #[test]
    fn concealment_rules() {
        use super::{concealment_for, MediaConcealment::*};
        assert_eq!(concealment_for((false, false), false), None);
        assert_eq!(concealment_for((true, false), false), Some(Spoiler));
        assert_eq!(concealment_for((false, true), false), Some(SelfDestruct));
        assert_eq!(concealment_for((true, false), true), Some(SelfDestruct));
        assert_eq!(concealment_for((false, false), true), Some(SelfDestruct));
    }

    #[test]
    fn risky_file_names_need_confirmation() {
        use super::is_risky_file_name as risky;
        for name in [
            "run.sh", "SETUP.EXE", "App.AppImage", "x.desktop", "a.html", "b.HTM", "c.svg", "d.jar",
            "e.py", "f.deb", "g.rpm", "h.apk", "i.ps1", "j.bat", "k.cmd", "l.msi", "m.run", "n.pl",
            "o.rb", "p.bash", "evil.exe ", "evil.sh.", "q.xhtml", "r.XHT", "a.flatpakref", "b.jnlp",
            "c.lnk", "d.docm", "e.scr", "f.ps1xml", "g.url", "h.ovpn", "i.command", "j.php",
        ] {
            assert!(risky(name), "{name} should need confirmation");
        }
        for name in ["photo.jpg", "notes.txt", "report.html.txt", "archive.tar.gz", "README", "", "a.pdf"] {
            assert!(!risky(name), "{name} should open directly");
        }
    }

    #[test]
    fn risky_content_types_need_confirmation() {
        use super::is_risky_content_type as risky;
        for ct in [
            "application/xhtml+xml",
            "text/html",
            "image/svg+xml",
            "application/x-shellscript",
            "application/x-desktop",
            "application/x-executable",
            "application/x-sharedlib",
            "application/vnd.microsoft.portable-executable",
            "text/javascript",
            "application/x-java-archive",
            "application/vnd.flatpak.ref",
            "application/x-java-jnlp-file",
            "application/x-ms-shortcut",
            "application/x-mswinurl",
            "application/x-openvpn-profile",
            "application/vnd.ms-word.document.macroenabled.12",
        ] {
            assert!(risky(ct), "{ct} should need confirmation");
        }
        for ct in ["image/jpeg", "text/plain", "application/pdf", "application/zip", ""] {
            assert!(!risky(ct), "{ct:?} should open directly");
        }
    }

    use super::*;

    #[test]
    fn a_reply_is_sent_without_a_topic() {
        assert_eq!(send_topic(5, &reply_to_message(7)), None);
        assert_eq!(send_topic(5, &None), forum_topic(5));
        assert_eq!(send_topic(0, &None), None);
    }

    #[test]
    fn custom_emoji_markup_carries_id() {
        // The colours of a span, as MessageLabel reads them back from Pango.
        fn colors(markup: &str, key: &str) -> (u16, u16, u16) {
            let at = markup.find(key).unwrap() + key.len();
            let part = |i: usize| u16::from_str_radix(&markup[at + i..at + i + 4], 16).unwrap();
            (part(0), part(4), part(8))
        }
        for id in [-5368324170671202286, 42, 0, -1, i64::MAX, i64::MIN] {
            let markup = convert_to_markup("😀".into(), "😀", &emoji(id), 3);
            assert!(markup.contains(CUSTOM_EMOJI_MARKUP_HINT));
            let underline = colors(&markup, "underline_color='#");
            let strikethrough = colors(&markup, "strikethrough_color='#");
            assert_eq!(custom_emoji_id_from_colors(underline, strikethrough), Some(id));
            assert_eq!(strikethrough.1, 3);
        }
        assert_eq!(custom_emoji_id_from_colors((0, 0, 7), (0, 0, 0)), None);
    }

    fn entity(offset: i32, length: i32, r#type: tdlib::enums::TextEntityType) -> tdlib::types::TextEntity {
        tdlib::types::TextEntity { offset, length, r#type }
    }

    fn emoji(id: i64) -> tdlib::enums::TextEntityType {
        tdlib::enums::TextEntityType::CustomEmoji(tdlib::types::TextEntityTypeCustomEmoji {
            custom_emoji_id: id,
        })
    }

    fn format(text: &str, entities: Vec<tdlib::types::TextEntity>) -> String {
        parse_formatted_text(tdlib::types::FormattedText { text: text.into(), entities })
    }

    #[test]
    fn same_offset_inner_entity_stays_inside_its_own_range() {
        use tdlib::enums::TextEntityType::Bold;
        let markup = format("🔥 Breaking news today", vec![entity(0, 16, Bold), entity(0, 2, emoji(7))]);
        assert_eq!(markup, "<b><span rise='512' underline_color='#000000000007' strikethrough_color='#00000000ce01'>🔥</span> Breaking news</b> today");
    }

    #[test]
    fn inner_entity_is_applied_inside_the_outer_one() {
        use tdlib::enums::TextEntityType::Bold;
        let markup = format("Hello 😀 brave!", vec![entity(0, 14, Bold), entity(6, 2, emoji(7))]);
        assert_eq!(markup, "<b>Hello <span rise='512' underline_color='#000000000007' strikethrough_color='#00000000ce01'>😀</span> brave</b>!");
    }

    #[test]
    fn link_address_ignores_formatting_inside_the_link() {
        use tdlib::enums::TextEntityType::{Bold, Mention, Url};
        let markup = format("example.com/a&b", vec![entity(0, 15, Url), entity(0, 7, Bold)]);
        assert_eq!(markup, "<a href='https://example.com/a&amp;b'><b>example</b>.com/a&amp;b</a>");
        let markup = format("@norvi", vec![entity(0, 6, Mention), entity(1, 2, Bold)]);
        assert_eq!(markup, "<a href='tg://resolve?domain=norvi'>@<b>no</b>rvi</a>");
    }

    #[test]
    fn adjacent_same_id_emoji_stay_distinct() {
        use tdlib::enums::TextEntityType::Url;
        let markup = format("a.b 🔥🔥", vec![entity(0, 3, Url), entity(4, 2, emoji(7)), entity(6, 2, emoji(7))]);
        // Same id, different sequence number.
        assert!(markup.contains("strikethrough_color='#00000001ce01'>🔥</span><span rise='512' underline_color='#000000000007' strikethrough_color='#00000002ce01'>🔥"));
    }

    #[test]
    fn jumbo_emoji_is_larger_the_fewer_there_are() {
        assert_eq!(
            jumbo_emoji_markup("😀").as_deref(),
            Some("<span size=\"450%\">😀</span>")
        );
        assert_eq!(
            jumbo_emoji_markup("😀😀").as_deref(),
            Some("<span size=\"400%\">😀😀</span>")
        );
        assert_eq!(jumbo_emoji_markup("🤣 🫡"), None); // a space is not emoji-only
        assert_eq!(jumbo_emoji_markup("😀😀😀😀"), None);
        assert_eq!(jumbo_emoji_markup("hi 😀"), None);
    }

    #[test]
    fn inline_emoji_scaled_to_125_percent_outside_code_and_custom_emoji() {
        use tdlib::enums::TextEntityType::{Bold, Code, Italic, Pre, PreCode, Spoiler, TextUrl};
        assert_eq!(format("hi 😀!", vec![]), "hi <span size='125%'>😀</span>!");
        assert_eq!(
            format("ok 👍🏽🇺🇸 ✨ ❤️ 1️⃣", vec![]),
            "ok <span size='125%'>👍🏽🇺🇸</span> <span size='125%'>✨</span> <span size='125%'>❤️</span> <span size='125%'>1️⃣</span>"
        );
        // Text-presentation symbols without VS16 stay normal prose size; VS16 scales them.
        assert_eq!(format("© 2026 ® ™ ↔", vec![]), "© 2026 ® ™ ↔");
        assert_eq!(
            format("©️ ®️ ™️ ↔️", vec![]),
            "<span size='125%'>©️</span> <span size='125%'>®️</span> <span size='125%'>™️</span> <span size='125%'>↔️</span>"
        );
        // Explicit FE0E text presentation stays unscaled and is NOT separated from its base.
        assert_eq!(format("\u{231A}\u{FE0E} \u{1F600}\u{FE0E}", vec![]), "\u{231A}\u{FE0E} \u{1F600}\u{FE0E}");
        assert_eq!(emoji_only_count("\u{231A}\u{FE0E}"), 0);
        assert_eq!(emoji_only_count("\u{1F600}\u{FE0E}"), 0);
        // Code / Pre / PreCode blocks never scale emoji.
        assert_eq!(format("😀", vec![entity(0, 2, Code)]), "<tt>😀</tt>");
        assert_eq!(format("a 😀 b", vec![entity(0, 6, Pre)]), "<tt>a 😀 b</tt>");
        assert_eq!(
            format("a 😀 b", vec![entity(0, 6, PreCode(tdlib::types::TextEntityTypePreCode { language: "rust".into() }))]),
            "<tt>a 😀 b</tt>"
        );
        // Bold text still scales standard emoji inside it.
        assert_eq!(
            format("Go 🚀!", vec![entity(0, 5, Bold)]),
            "<b>Go <span size='125%'>🚀</span></b>!"
        );
        // Real Pango parser must accept complex escaped markup with nested entities,
        // spoilers, PreCode, custom emoji, and an entity boundary splitting 👍 from 🏽.
        // UTF-16 indices in "A < B > & 😀👍🏽 code 🔥 secret":
        //  0..10: "A < B > & " (10)
        // 10..12: "😀" (2)
        // 12..14: "👍" (2), 14..16: "🏽" (2)
        // 16..21: " code" -> 17..21 is "code"
        // 21..22: " ", 22..24: "🔥" (2), 24..25: " ", 25..31: "secret" (6)
        let complex = "A < B > & 😀👍🏽 code 🔥 secret";
        let entities = vec![
            entity(0, 16, Bold),
            entity(12, 2, Italic), // splits base 👍 (12..14) from skin-tone modifier 🏽 (14..16)
            entity(
                17,
                4,
                PreCode(tdlib::types::TextEntityTypePreCode { language: "rust".into() }),
            ),
            entity(22, 2, emoji(99)),
            entity(25, 6, Spoiler),
        ];
        let parsed = format(complex, entities);
        let (_, plain, _) = gtk::pango::parse_markup(&parsed, '\0')
            .unwrap_or_else(|e| panic!("Pango rejected generated markup ({e}): {parsed}"));
        assert_eq!(plain, "A < B > & 😀👍🏽 code 🔥 ▒▒ secret ▒▒");

        // GtkLabel hyperlink extension (<a>) also properly escapes href and scales emoji inside.
        let linked = format(
            "Visit 🚀 now",
            vec![entity(
                0,
                12,
                TextUrl(tdlib::types::TextEntityTypeTextUrl {
                    url: "https://example.com/?a=1&b=2".into(),
                }),
            )],
        );
        // The text does not show where the link goes, so it is routed through the confirmation.
        assert!(linked.starts_with("<a href='tg://apsis-confirm?k="), "{linked}");
        assert!(linked.ends_with("'>Visit <span size='125%'>🚀</span> now</a>"), "{linked}");
        assert!(linked.contains("v=https%3A%2F%2Fexample.com%2F%3Fa%3D1%26b%3D2"), "{linked}");
    }

    #[test]
    fn emoji_only_text_needs_one_to_three_emoji_and_no_entities() {
        assert!(is_emoji_only_text("🔥🔥", false));
        assert!(!is_emoji_only_text("🔥🔥", true)); // bold, a link or a custom emoji
        assert!(!is_emoji_only_text("🔥 fire", false));
        assert!(!is_emoji_only_text("🔥🔥🔥🔥", false));
    }

    #[test]
    fn clear_audio_flag_only_strips_audio_bit() {
        assert_eq!(clear_audio_flag(0x0000_0017), 0x0000_0015);
        assert_eq!(clear_audio_flag(GST_PLAY_FLAG_AUDIO), 0);
        assert_eq!(clear_audio_flag(0x0000_0001), 0x0000_0001);
    }

    #[test]
    fn emoji_only_count_cases() {
        assert_eq!(emoji_only_count("😀"), 1);
        assert_eq!(emoji_only_count("😀😀😀"), 3);
        assert_eq!(emoji_only_count("😀😀😀😀"), 4);
        assert_eq!(emoji_only_count("👨‍👩‍👧‍👦"), 1); // family ZWJ
        assert_eq!(emoji_only_count("👩‍⚕️👨‍🚀"), 2); // professions
        assert_eq!(emoji_only_count("👍🏽"), 1); // skin tone
        assert_eq!(emoji_only_count("🇺🇸🇯🇵"), 2); // flags
        assert_eq!(emoji_only_count("1️⃣"), 1); // keycap with VS16
        assert_eq!(emoji_only_count("#\u{20E3}"), 1); // keycap without VS16
        assert_eq!(emoji_only_count("❤️"), 1); // VS16
        assert_eq!(emoji_only_count("❤"), 0); // bare U+2764 defaults to text presentation (UTS #51)
        assert_eq!(emoji_only_count("❤\u{FE0E}"), 0); // explicit text presentation
        assert_eq!(emoji_only_count("hi 😀"), 0);
        assert_eq!(emoji_only_count("😀 "), 0);
        assert_eq!(emoji_only_count("1"), 0);
        assert_eq!(emoji_only_count("a"), 0);
        assert_eq!(emoji_only_count("🇺"), 0); // lone regional indicator
        assert_eq!(emoji_only_count(""), 0);
        assert_eq!(emoji_only_count("\u{2605}"), 0); // star, not Emoji=Yes
        assert_eq!(emoji_only_count("\u{2713}"), 0); // check mark
        assert_eq!(emoji_only_count("\u{2190}"), 0); // arrow
        assert_eq!(emoji_only_count("\u{1F3FD}"), 0); // lone skin tone
        assert_eq!(emoji_only_count("\u{2B50}"), 1);
        assert_eq!(emoji_only_count("\u{2714}\u{FE0F}"), 1);
        assert_eq!(emoji_only_count("\u{A9}"), 0); // copyright defaults to text presentation
        assert_eq!(emoji_only_count("\u{A9}\u{FE0F}"), 1); // explicit emoji presentation
        assert_eq!(emoji_only_count("\u{AE}"), 0);
        assert_eq!(emoji_only_count("\u{2122}"), 0);
        assert_eq!(emoji_only_count("\u{1F000}"), 0); // mahjong, not Emoji=Yes
        assert_eq!(emoji_only_count("\u{1F004}"), 1);
        assert_eq!(emoji_only_count("\u{1F0C0}"), 0); // unassigned
        assert_eq!(emoji_only_count("\u{1FAEA}"), 1); // Emoji 17.0, newer than the table
    }

    #[test]
    fn emoji_table_spot_check() {
        // Looked up in emoji-data.txt (Emoji 16.0).
        for c in [0xA9, 0x263A, 0x2714, 0x2764, 0x2B50, 0x3030, 0x1F004, 0x1F600, 0x1F680, 0x1FAE8] {
            assert!(in_ranges(EMOJI_RANGES, char::from_u32(c).unwrap()), "{c:X}");
        }
        for c in [0x41, 0xA8, 0x2605, 0x2713, 0x2190, 0x1F000, 0x1F0A0, 0x1F100, 0x1F7DF, 0x1FAFF] {
            assert!(!in_ranges(EMOJI_RANGES, char::from_u32(c).unwrap()), "{c:X}");
        }
    }

    #[test]
    fn uri_scheme_and_linkify() {
        assert!(has_uri_scheme("https://example.com"));
        assert!(has_uri_scheme("tg://resolve?domain=bot"));
        assert!(!has_uri_scheme("example.com/path"));
        assert!(!has_uri_scheme("://broken"));
        assert_eq!(linkify("example.com"), "https://example.com");
        assert_eq!(linkify("https://example.com"), "https://example.com");
        assert_eq!(
            normalize_external_url("  github.com/rust-lang  ").as_deref(),
            Some("https://github.com/rust-lang")
        );
        assert_eq!(
            normalize_external_url("https://example.com/a?b=1&c=2").as_deref(),
            Some("https://example.com/a?b=1&c=2")
        );
        assert_eq!(normalize_external_url("file:///etc/passwd"), None);
        assert_eq!(normalize_external_url("javascript:alert(1)"), None);
        assert_eq!(
            clean_external_ld_library_path("/opt/messenger/lib/x86_64-linux-gnu"),
            None
        );
        assert_eq!(
            clean_external_ld_library_path("/opt/messenger/lib/x86_64-linux-gnu:/usr/local/lib"),
            Some("/usr/local/lib".to_string())
        );
        // Plain URLs without TDLib entities (e.g. Secret Chats / optimistic sends) still linkify.
        let markup = parse_formatted_text(tdlib::types::FormattedText {
            text: "Read https://example.com/docs now.".into(),
            entities: vec![],
        });
        assert!(markup.contains("<a href='https://example.com/docs'>https://example.com/docs</a>"));
    }

    #[test]
    fn truncate_with_ellipsis_handles_utf8() {
        assert_eq!(truncate_with_ellipsis("hello", 10, "…"), "hello");
        assert_eq!(truncate_with_ellipsis("hello world", 5, "…"), "hello…");
        assert_eq!(truncate_with_ellipsis("🔒SecretChat", 7, "…"), "🔒Secret…");
    }

    #[test]
    fn extract_http_urls_parses_cleanly() {
        let urls = extract_http_urls("Check https://example.com/docs, and http://localhost:8080/a).");
        assert_eq!(
            urls,
            vec!["https://example.com/docs", "http://localhost:8080/a"]
        );
    }

    #[test]
    fn parse_lat_lon_pair_handles_maps_and_plain() {
        assert_eq!(parse_lat_lon_pair("21.3069, -157.8583"), Some((21.3069, -157.8583)));
        assert_eq!(
            parse_lat_lon_pair("https://maps.google.com/?q=37.7749,-122.4194"),
            Some((37.7749, -122.4194))
        );
        assert_eq!(parse_lat_lon_pair("95.0, 10.0"), None);
        assert_eq!(parse_lat_lon_pair("no coords here"), None);
    }

    #[test]
    fn write_private_file_replaces_existing_file_with_a_fresh_0600_inode() {
        use std::os::unix::fs::MetadataExt;
        let tmp = PrivateTempDir::with_prefix("pp-wpf").expect("tmp");
        let f = tmp.path().join("export.txt");
        std::fs::write(&f, b"old").unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o644)).unwrap();
        let old_ino = std::fs::metadata(&f).unwrap().ino();
        write_private_file(&f, b"new secret").expect("write");
        let meta = std::fs::metadata(&f).unwrap();
        assert_ne!(meta.ino(), old_ino);
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::read(&f).unwrap(), b"new secret");
        let leftovers = std::fs::read_dir(tmp.path()).unwrap().count();
        assert_eq!(leftovers, 1, "no temp file left behind");
    }

    #[test]
    fn write_private_file_replaces_a_symlink_without_touching_its_target() {
        let tmp = PrivateTempDir::with_prefix("pp-wpf").expect("tmp");
        let target = tmp.path().join("target.txt");
        std::fs::write(&target, b"untouched").unwrap();
        let link = tmp.path().join("link.txt");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        write_private_file(&link, b"export").expect("write");
        assert!(!std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read(&link).unwrap(), b"export");
        assert_eq!(std::fs::read(&target).unwrap(), b"untouched");
    }

    #[test]
    fn write_private_file_keeps_the_destination_directory_mode() {
        let tmp = PrivateTempDir::with_prefix("pp-wpf").expect("tmp");
        let dir = tmp.path().join("shared");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        write_private_file(&dir.join("a.txt"), b"x").expect("write");
        assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o755);
    }

    #[test]
    fn file_names_lose_bidi_and_invisible_characters() {
        assert_eq!(
            sanitize_file_name_for_display("invoice\u{202E}fdp.exe"),
            "invoicefdp.exe"
        );
        assert_eq!(
            sanitize_file_name_for_display("a\u{200B}b\u{FEFF}c\u{2066}d\u{061C}e\u{0007}f\u{0085}g"),
            "abcdefg"
        );
        assert_eq!(sanitize_file_name_for_display("Résumé 文書.pdf"), "Résumé 文書.pdf");
    }

    #[test]
    fn save_names_cannot_be_hidden_or_escape_the_folder() {
        assert_eq!(sanitize_file_name_for_save("a/b\0c.txt"), "a_bc.txt");
        assert_eq!(sanitize_file_name_for_save("..hidden"), "hidden");
        assert_eq!(sanitize_file_name_for_save("--rf"), "rf");
        assert_eq!(sanitize_file_name_for_save("name. . "), "name");
        assert_eq!(sanitize_file_name_for_save("\u{202E}.."), "file");
        assert_eq!(sanitize_file_name_for_save(""), "file");
        assert_eq!(sanitize_file_name_for_save("photo.jpg"), "photo.jpg");
    }

    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &byte in data {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
            }
        }
        !crc
    }

    /// A PNG signature plus a valid IHDR chunk declaring the given size, and nothing else.
    fn tiny_png_header(w: u32, h: u32) -> Vec<u8> {
        let mut ihdr = b"IHDR".to_vec();
        ihdr.extend_from_slice(&w.to_be_bytes());
        ihdr.extend_from_slice(&h.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        let mut v = b"\x89PNG\r\n\x1a\n".to_vec();
        v.extend_from_slice(&13u32.to_be_bytes());
        v.extend_from_slice(&ihdr);
        v.extend_from_slice(&crc32(&ihdr).to_be_bytes());
        // The decoder reads on to the first IDAT before it reports the header.
        v.extend_from_slice(&0u32.to_be_bytes());
        v.extend_from_slice(b"IDAT");
        v.extend_from_slice(&crc32(b"IDAT").to_be_bytes());
        v
    }

    #[test]
    fn gdk_path_rejects_huge_declared_dimensions() {
        let tmp = PrivateTempDir::with_prefix("pp-img").expect("tmp");
        let huge = tmp.path().join("huge.png");
        std::fs::write(&huge, tiny_png_header(40_000, 10)).unwrap();
        let res = check_image_header_limits(huge.to_str().unwrap());
        assert!(res.is_err(), "{:?}", image::image_dimensions(&huge));
        let many = tmp.path().join("many.png");
        std::fs::write(&many, tiny_png_header(16_000, 16_000)).unwrap();
        assert!(check_image_header_limits(many.to_str().unwrap()).is_err());
        let ok = tmp.path().join("ok.png");
        std::fs::write(&ok, tiny_png_header(800, 600)).unwrap();
        assert!(check_image_header_limits(ok.to_str().unwrap()).is_ok());
        let unknown = tmp.path().join("unknown.bin");
        std::fs::write(&unknown, b"not an image").unwrap();
        assert!(check_image_header_limits(unknown.to_str().unwrap()).is_ok());
        assert!(image_dimensions_allowed(8_000, 8_000));
        assert!(!image_dimensions_allowed(16_385, 1));
    }

    #[test]
    fn private_temp_dir_enforces_0700_and_cleans_up() {
        let path;
        {
            let tmp = PrivateTempDir::with_prefix("pp-test").expect("create temp");
            path = tmp.path().to_path_buf();
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700);
            let f = path.join("secret.dat");
            write_private_file_atomic(&f, b"hello").expect("write atomic");
            let fmode = std::fs::metadata(&f).unwrap().permissions().mode() & 0o777;
            assert_eq!(fmode, 0o600);
        }
        assert!(!path.exists());
    }

    #[test]
    fn punycode_matches_known_vectors() {
        assert_eq!(host_to_ascii("bücher.example"), "xn--bcher-kva.example");
        assert_eq!(host_to_ascii("München.de"), "xn--mnchen-3ya.de");
        assert_eq!(host_to_ascii("EXAMPLE.com"), "example.com");
        // Cyrillic look-alike of "apple" must not pass as the ASCII name.
        assert_ne!(host_to_ascii("\u{0430}pple.com"), "apple.com");
        assert!(host_to_ascii("\u{0430}pple.com").starts_with("xn--"));
    }

    #[test]
    fn hidden_links_are_confirmed_unless_text_names_the_same_host() {
        assert!(!text_url_needs_confirmation("https://example.com/a", "https://example.com/a"));
        assert!(!text_url_needs_confirmation("example.com", "https://example.com/page"));
        assert!(!text_url_needs_confirmation("EXAMPLE.com/x", "https://example.com/other"));
        assert!(text_url_needs_confirmation("example.com", "https://example.org/"));
        assert!(text_url_needs_confirmation("click here", "https://example.com/"));
        assert!(text_url_needs_confirmation("google.com", "https://google.com@evil.example/"));
        assert!(text_url_needs_confirmation("google.com", "https://xn--ggle-0nda.com/"));
        // Telegram links have their own handling.
        assert!(!text_url_needs_confirmation("write me", "tg://resolve?domain=x"));
        // A hidden mail link picks its recipients: confirmed unless it shows the address.
        assert!(text_url_needs_confirmation("write me", "mailto:a@example.com"));
        assert!(text_url_needs_confirmation("Support", "mailto:a@evil.example?cc=b@evil.example"));
        assert!(!text_url_needs_confirmation("a@example.com", "mailto:a@example.com"));
        // Hidden recipients or a subject the text does not show are confirmed.
        assert!(text_url_needs_confirmation("a@example.com", "mailto:a@example.com?bcc=x@evil.example"));
        assert!(text_url_needs_confirmation(&"a@example.com".to_ascii_uppercase(), "mailto:a@example.com?subject=hi"));
    }

    #[test]
    fn addresses_with_invisible_formatting_are_refused() {
        assert!(normalize_external_url("https://example.com/\u{202E}fdp.exe").is_none());
        assert!(normalize_external_url("https://exa\u{200B}mple.com/").is_none());
        assert!(normalize_external_url("https://example.com/\u{2066}x").is_none());
        assert!(normalize_external_url("\u{FEFF}https://example.com/").is_none());
        assert!(normalize_external_url("https://example.com/caf\u{00E9}").is_some());
    }

    #[test]
    fn mailto_and_tel_are_sanitized() {
        assert_eq!(
            sanitize_mailto("mailto:a@example.com?subject=Hi&body=secret&attach=/etc/passwd&cc=b@example.com"),
            "mailto:a@example.com?subject=Hi&cc=b@example.com"
        );
        assert_eq!(sanitize_mailto("mailto:a@example.com?attach=/x"), "mailto:a@example.com");
        assert_eq!(sanitize_mailto("mailto:a@example.com"), "mailto:a@example.com");
        assert_eq!(sanitize_tel("tel:+1 (555) 123-4567").as_deref(), Some("+1 (555) 123-4567"));
        assert_eq!(sanitize_tel("tel:+15551234567;phone-context=x").as_deref(), Some("+15551234567"));
        assert!(sanitize_tel("tel:abc").is_none());
        assert!(sanitize_tel("tel:").is_none());
    }

    #[test]
    fn internal_links_need_the_process_key() {
        let link = internal_link("search", "#rust lang");
        assert_eq!(parse_internal_link(&link), Some(InternalLink::Search("#rust lang".into())));
        assert_eq!(
            parse_internal_link(&internal_link("seek", "90")),
            Some(InternalLink::Seek(90))
        );
        assert_eq!(parse_internal_link("tg://apsis-search?k=bad&v=x"), None);
        assert_eq!(parse_internal_link("tg://apsis-search?v=x"), None);
        assert_eq!(parse_internal_link("tg://resolve?domain=x"), None);
        assert_eq!(parse_internal_link(&internal_link("seek", "-3")), None);
    }

    #[test]
    fn percent_decode_is_multibyte_safe() {
        assert_eq!(percent_decode("a%20b%C3%A9"), "a bé");
        assert_eq!(percent_decode("%"), "%");
        assert_eq!(percent_decode("%é9"), "%é9");
        assert_eq!(percent_decode("%4"), "%4");
    }

    #[test]
    fn entities_become_actionable_links() {
        use tdlib::enums::TextEntityType as T;
        let m = convert_to_markup("#rust".into(), "#rust", &T::Hashtag, 0);
        assert!(m.contains("tg://apsis-search?k="), "{m}");
        let m = convert_to_markup("/start".into(), "/start", &T::BotCommand, 0);
        assert!(m.contains("tg://apsis-command?"), "{m}");
        let m = convert_to_markup("4111 1111".into(), "4111 1111", &T::BankCardNumber, 0);
        assert!(m.contains("tg://apsis-copy?"), "{m}");
        let m = convert_to_markup(
            "1:30".into(),
            "1:30",
            &T::MediaTimestamp(tdlib::types::TextEntityTypeMediaTimestamp { media_timestamp: 90 }),
            0,
        );
        assert!(m.contains("tg://apsis-seek?"), "{m}");
        let m = convert_to_markup("@user".into(), "@user", &T::Mention, 0);
        assert!(m.contains("tg://resolve?domain=user"), "{m}");
        let hidden = convert_to_markup(
            "click".into(),
            "click",
            &T::TextUrl(tdlib::types::TextEntityTypeTextUrl { url: "https://example.com".into() }),
            0,
        );
        assert!(hidden.contains("tg://apsis-confirm?"), "{hidden}");
        let same = convert_to_markup(
            "example.com".into(),
            "example.com",
            &T::TextUrl(tdlib::types::TextEntityTypeTextUrl { url: "https://example.com".into() }),
            0,
        );
        assert!(same.contains("href='https://example.com'"), "{same}");
    }

    #[test]
    fn percent_encode_preserves_unreserved_and_encodes_reserved() {
        assert_eq!(percent_encode("abc-123_456.789~"), "abc-123_456.789~");
        assert_eq!(percent_encode("a b/c?d&e=f@g:h"), "a%20b%2Fc%3Fd%26e%3Df%40g%3Ah");
        assert_eq!(percent_encode(""), "");
    }

    #[test]
    fn curl_config_escape_strips_control_and_escapes_quotes() {
        assert_eq!(curl_config_escape("simple"), "simple");
        assert_eq!(curl_config_escape("a\"b\\c\nd\re"), "a\\\"b\\\\cde");
    }

    #[test]
    fn is_telegram_uri_matches_all_official_hosts() {
        assert!(is_telegram_uri("tg://resolve?domain=norvi"));
        assert!(is_telegram_uri("https://t.me/norvi"));
        assert!(is_telegram_uri("HTTP://TELEGRAM.ME/norvi"));
        assert!(is_telegram_uri("https://telegram.dog/addstickers/pack"));
        assert!(!is_telegram_uri("https://evil.example.com/t.me/norvi"));
    }

    #[test]
    fn escape_and_freplace_work_safely() {
        assert_eq!(escape("<a&b\"c'd>"), "&lt;a&amp;b&quot;c&apos;d&gt;");
        assert_eq!(
            freplace("Hi {user}, {count} msgs".to_string(), &[("user", "Riley"), ("count", "3")]),
            "Hi Riley, 3 msgs"
        );
    }

    #[test]
    fn human_friendly_duration_formats_seconds_minutes_hours() {
        assert_eq!(human_friendly_duration(0), "0 s");
        assert_eq!(human_friendly_duration(65), "1 min 5 s");
        assert_eq!(human_friendly_duration(3661), "1 h 1 min 1 s");
    }

    #[test]
    fn parse_lat_lon_pair_rejects_out_of_range_and_accepts_negatives() {
        assert_eq!(parse_lat_lon_pair("-33.8688, 151.2093"), Some((-33.8688, 151.2093)));
        assert_eq!(parse_lat_lon_pair("geo:48.8566;2.3522"), Some((48.8566, 2.3522)));
        assert_eq!(parse_lat_lon_pair("91.0001, 0.0"), None);
        assert_eq!(parse_lat_lon_pair("10.0, 181.5"), None);
        assert_eq!(parse_lat_lon_pair("-90.0001, -10.0"), None);
    }

    #[test]
    fn extract_http_urls_ignores_non_http_and_strips_trailing_punct() {
        let urls = extract_http_urls("ftp://ignore.me https://a.test/x?q=1; and https://b.test/y]");
        assert_eq!(urls, vec!["https://a.test/x?q=1", "https://b.test/y"]);
    }

    #[test]
    fn truncate_with_ellipsis_handles_empty_and_zero_limit() {
        assert_eq!(truncate_with_ellipsis("", 5, "..."), "");
        assert_eq!(truncate_with_ellipsis("abcdef", 0, "..."), "...");
        assert_eq!(truncate_with_ellipsis("abcdef", 6, "..."), "abcdef");
    }
}

#[cfg(test)]
mod export_tests {
    use super::*;

    #[test]
    fn export_needs_saveable_and_not_self_destructing() {
        assert!(export_allowed(true, None));
        assert!(!export_allowed(false, None));
        assert!(!export_allowed(true, Some(MediaConcealment::SelfDestruct)));
        assert!(!export_allowed(false, Some(MediaConcealment::SelfDestruct)));
    }

    #[test]
    fn text_stays_in_the_app_when_protected_or_self_destructing() {
        assert!(text_export_allowed(true, false, false));
        assert!(!text_export_allowed(false, false, false));
        // The chat's flag counts even when a cached message still says it can be saved.
        assert!(!text_export_allowed(true, true, false));
        assert!(!text_export_allowed(true, false, true));
    }
}

#[cfg(test)]
mod shared_image_tests {
    use super::*;

    fn write_png(dir: &Path, name: &str, rgb: [u8; 3]) -> String {
        let path = dir.join(name);
        image::RgbImage::from_pixel(4, 3, image::Rgb(rgb))
            .save(&path)
            .expect("write png");
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn widgets_showing_one_file_share_one_texture() {
        let tmp = PrivateTempDir::with_prefix("shared-image-test").expect("create temp");
        let path = write_png(tmp.path(), "a.png", [10, 20, 30]);
        let first = decode_image_shared(&path).expect("decode");
        let second = decode_image_shared(&path).expect("decode");
        assert_eq!(first, second);
        assert_eq!((first.width(), first.height()), (4, 3));
        let other = write_png(tmp.path(), "b.png", [1, 2, 3]);
        assert_ne!(decode_image_shared(&other).expect("decode"), first);
    }

    #[test]
    fn a_rewritten_file_is_decoded_again() {
        let tmp = PrivateTempDir::with_prefix("shared-image-test").expect("create temp");
        let path = tmp.path().join("sent.png");
        image::RgbImage::from_pixel(4, 3, image::Rgb([9, 9, 9])).save(&path).expect("write png");
        let path = path.to_string_lossy().into_owned();
        // The first picture stays on screen while the file is overwritten.
        let first = decode_image_shared(&path).expect("decode");
        image::RgbImage::from_pixel(5, 2, image::Rgb([7, 7, 7])).save(&path).expect("rewrite png");
        let second = decode_image_shared(&path).expect("decode rewritten");
        assert_ne!(first, second);
        assert_eq!((second.width(), second.height()), (5, 2));
        assert_eq!(decode_image_shared(&path).expect("decode"), second);
    }

    #[test]
    fn a_rewrite_that_restores_size_and_mtime_still_changes_the_stamp() {
        let tmp = PrivateTempDir::with_prefix("shared-image-test").expect("create temp");
        let path = tmp.path().join("same-size.bin");
        std::fs::write(&path, b"AAAAAAAA").expect("write");
        let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).expect("mtime");
        let path_str = path.to_string_lossy().into_owned();
        let before = file_stamp(&path_str).expect("stamp");
        // Coarse kernel timestamps tick every few milliseconds.
        std::thread::sleep(std::time::Duration::from_millis(30));
        std::fs::write(&path, b"BBBBBBBB").expect("rewrite in place");
        std::fs::File::options()
            .write(true)
            .open(&path)
            .and_then(|f| f.set_modified(mtime))
            .expect("restore mtime");
        let after = file_stamp(&path_str).expect("stamp");
        assert_eq!((before.ino, before.len, before.mtime_ns), (after.ino, after.len, after.mtime_ns));
        assert_ne!(before, after, "the change time must tell the rewrite apart");
    }

    #[test]
    fn a_texture_nothing_shows_is_not_kept() {
        let tmp = PrivateTempDir::with_prefix("shared-image-test").expect("create temp");
        let path = write_png(tmp.path(), "c.png", [200, 100, 50]);
        let weak = decode_image_shared(&path).expect("decode").downgrade();
        assert!(weak.upgrade().is_none(), "the cache must not keep a texture alive");
        assert_eq!(decode_image_shared(&path).expect("decode again").width(), 4);
    }

    #[test]
    fn dead_entries_are_swept() {
        let tmp = PrivateTempDir::with_prefix("shared-image-test").expect("create temp");
        for i in 0..(SHARED_IMAGES_SWEEP_MIN + 64) {
            let path = write_png(tmp.path(), &format!("{i}.png"), [i as u8, 0, 0]);
            drop(decode_image_shared(&path).expect("decode"));
        }
        let entries = shared_images().lock().unwrap_or_else(|p| p.into_inner()).map.len();
        // Other tests may hold a few textures at the same time.
        assert!(entries <= SHARED_IMAGES_SWEEP_MIN + 16, "{entries} entries kept");
    }
}
