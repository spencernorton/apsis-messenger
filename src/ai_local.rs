use std::collections::BTreeMap;
use std::collections::VecDeque;
use std::io::Read;
use std::io::Write;
use std::net::SocketAddr;
use std::net::TcpStream;
use std::path::Path;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::time::Duration;
use std::time::Instant;

use base64::Engine;

/// Audio larger than this is never uploaded to the local ASR endpoint.
const MAX_AUDIO_UPLOAD_BYTES: u64 = 100 * 1024 * 1024;
/// Upper bound for the ASR HTTP response (headers + body).
const MAX_ASR_RESPONSE_BYTES: u64 = 4 * 1024 * 1024;
const MAX_TRANSCRIPT_CACHE_ENTRIES: usize = 128;

/// Identifies a transcribed file: the client (account) it belongs to plus the
/// remote file identity, so identical numeric local file ids of different
/// accounts never collide.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct TranscriptKey {
    client_id: i32,
    remote_id: String,
}

impl TranscriptKey {
    /// `unique_id` is the file's remote unique id; falls back to the message
    /// position when TDLib did not provide one.
    pub(crate) fn new(client_id: i32, unique_id: &str, chat_id: i64, message_id: i64) -> Option<Self> {
        let remote_id = if !unique_id.trim().is_empty() {
            format!("u:{}", unique_id.trim())
        } else if chat_id != 0 && message_id != 0 {
            format!("m:{chat_id}:{message_id}")
        } else {
            return None;
        };
        Some(Self { client_id, remote_id })
    }
}

#[derive(Default)]
struct TranscriptCache {
    order: VecDeque<TranscriptKey>,
    map: std::collections::HashMap<TranscriptKey, String>,
}

impl TranscriptCache {
    fn insert(&mut self, key: TranscriptKey, text: String) {
        if self.map.insert(key.clone(), text).is_some() {
            self.order.retain(|k| *k != key);
        }
        self.order.push_back(key);
        while self.order.len() > MAX_TRANSCRIPT_CACHE_ENTRIES {
            if let Some(old) = self.order.pop_front() {
                self.map.remove(&old);
            }
        }
    }
}

static TRANSCRIPT_CACHE: OnceLock<Mutex<TranscriptCache>> = OnceLock::new();

fn cache() -> &'static Mutex<TranscriptCache> {
    TRANSCRIPT_CACHE.get_or_init(|| Mutex::new(TranscriptCache::default()))
}

pub(crate) fn cached_transcript(key: &TranscriptKey) -> Option<String> {
    cache().lock().ok()?.map.get(key).cloned()
}

/// Stores a transcript in the process-wide cache. Transcripts of secret chats
/// must never be passed here; callers keep those on the widget only.
pub(crate) fn store_transcript(key: TranscriptKey, text: String) {
    if !text.trim().is_empty() {
        if let Ok(mut guard) = cache().lock() {
            guard.insert(key, text);
        }
    }
}

/// Drops every cached transcript (passcode lock).
pub(crate) fn clear_transcripts() {
    if let Ok(mut guard) = cache().lock() {
        guard.map.clear();
        guard.order.clear();
    }
}

/// Drops the cached transcripts of one account (logout / removal).
pub(crate) fn clear_transcripts_for_client(client_id: i32) {
    if let Ok(mut guard) = cache().lock() {
        guard.map.retain(|k, _| k.client_id != client_id);
        guard.order.retain(|k| k.client_id != client_id);
    }
}

/// Splits an `http://host[:port][/path]` URL into its parts. The host is
/// returned without brackets. Userinfo, whitespace and control characters
/// are rejected.
fn parse_http_url(url: &str) -> Result<(String, u16, String), String> {
    let trimmed = url.trim();
    if trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("Local ASR URL contains whitespace or control characters".to_string());
    }
    let rest = trimmed
        .strip_prefix("http://")
        .ok_or_else(|| "Local ASR URL must start with http:// on localhost or a private network".to_string())?;
    let (authority, path_part) = match rest.find(['/', '?', '#']) {
        Some(idx) if rest.as_bytes()[idx] == b'/' => (&rest[..idx], rest[idx..].to_string()),
        Some(_) => return Err("Unsupported characters after the host in Local ASR URL".to_string()),
        None => (rest, "/v1/audio/transcriptions".to_string()),
    };
    if authority.contains('@') {
        return Err("Local ASR URL must not contain credentials".to_string());
    }
    let (host, port) = if let Some(stripped) = authority.strip_prefix('[') {
        let (h, after) = stripped
            .split_once(']')
            .ok_or_else(|| "Invalid IPv6 host in Local ASR URL".to_string())?;
        let port = match after.strip_prefix(':') {
            Some(p) => p.parse::<u16>().map_err(|_| format!("Invalid port in URL: {p}"))?,
            None if after.is_empty() => 80,
            None => return Err("Invalid Local ASR URL".to_string()),
        };
        (h.to_string(), port)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        let port = p.parse::<u16>().map_err(|_| format!("Invalid port in URL: {p}"))?;
        (h.to_string(), port)
    } else {
        (authority.to_string(), 80)
    };
    if host.is_empty() {
        return Err("Missing host in Local ASR URL".to_string());
    }
    if !crate::net_guard::is_private_literal_or_localhost(&host)
        && crate::net_guard::parse_ip_literal(&host).is_some()
    {
        return Err(format!(
            "Refusing unencrypted voice upload to non-private host '{host}'; use localhost or a private network IP"
        ));
    }
    Ok((host, port, path_part))
}

/// Decodes a chunked body. Never panics on hostile sizes and never produces
/// more than `max_out` bytes (returns `None` when the limit is exceeded).
fn decode_chunked_body(raw: &[u8], max_out: usize) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < raw.len() {
        let Some(rel_end) = raw[pos..].windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let size_line = String::from_utf8_lossy(&raw[pos..pos + rel_end]);
        let hex = size_line.split(';').next().unwrap_or("").trim();
        let Ok(chunk_len) = usize::from_str_radix(hex, 16) else {
            break;
        };
        pos += rel_end + 2;
        if chunk_len == 0 || chunk_len > raw.len() - pos.min(raw.len()) {
            break;
        }
        if out.len().checked_add(chunk_len)? > max_out {
            return None;
        }
        out.extend_from_slice(&raw[pos..pos + chunk_len]);
        pos += chunk_len;
        if raw[pos..].starts_with(b"\r\n") {
            pos += 2;
        }
    }
    Some(out)
}

fn random_boundary() -> String {
    let mut buf = [0u8; 16];
    if crate::security::fill_random_bytes(&mut buf).is_err() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        buf.copy_from_slice(&now.to_le_bytes());
    }
    let hex: String = buf.iter().map(|b| format!("{b:02x}")).collect();
    format!("----ApsisAsr{hex}")
}

/// Keeps a file name safe for a multipart `filename="..."` parameter.
fn sanitize_multipart_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.trim_matches(|c| c == '.' || c == ' ').is_empty() {
        "voice.ogg".to_string()
    } else {
        cleaned
    }
}

fn validate_language(language: &str) -> Result<&str, String> {
    let l = language.trim();
    if l.len() > 35 || !l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return Err("Local ASR language must be a short language code such as 'en'".to_string());
    }
    Ok(l)
}

fn connect_any(addrs: &[SocketAddr]) -> Result<(TcpStream, SocketAddr), String> {
    let mut last_err = String::new();
    for addr in addrs {
        match TcpStream::connect_timeout(addr, Duration::from_secs(5)) {
            Ok(s) => return Ok((s, *addr)),
            Err(e) => last_err = e.to_string(),
        }
    }
    Err(last_err)
}

pub(crate) fn transcribe_audio_file_blocking(
    file_path: &str,
    endpoint_url: &str,
    language: &str,
) -> Result<String, String> {
    let (host, port, path_part) = parse_http_url(endpoint_url)?;
    let lang_clean = validate_language(language)?;

    let mut file = std::fs::File::open(file_path)
        .map_err(|e| format!("Failed to read audio file: {e}"))?;
    let audio_len = file
        .metadata()
        .map_err(|e| format!("Failed to read audio file: {e}"))?
        .len();
    if audio_len == 0 {
        return Err("Audio file is empty".to_string());
    }
    if audio_len > MAX_AUDIO_UPLOAD_BYTES {
        return Err("Audio file is too large for local transcription".to_string());
    }

    let file_name = sanitize_multipart_filename(
        Path::new(file_path)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("voice.ogg"),
    );
    let mime = match Path::new(&file_name)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "mp4" | "m4v" => "video/mp4",
        "mp3" => "audio/mpeg",
        "m4a" | "aac" => "audio/mp4",
        "wav" => "audio/wav",
        _ => "audio/ogg",
    };

    let boundary = random_boundary();
    let mut preamble: Vec<u8> = Vec::with_capacity(512);
    let _ = write!(
        &mut preamble,
        "--{boundary}\r\nContent-Disposition: form-data; name=\"response_format\"\r\n\r\njson\r\n"
    );
    if !lang_clean.is_empty() {
        let _ = write!(
            &mut preamble,
            "--{boundary}\r\nContent-Disposition: form-data; name=\"language\"\r\n\r\n{lang_clean}\r\n"
        );
    }
    let _ = write!(
        &mut preamble,
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{file_name}\"\r\nContent-Type: {mime}\r\n\r\n"
    );
    let epilogue = format!("\r\n--{boundary}--\r\n").into_bytes();
    let content_length = preamble.len() as u64 + audio_len + epilogue.len() as u64;

    // Resolve once, require every address to be private/loopback, and connect
    // to exactly those addresses.
    let addrs = crate::net_guard::resolve_private(&host, port)?;
    let (mut stream, peer) =
        connect_any(&addrs).map_err(|e| format!("Local ASR ({host}:{port}) unreachable: {e}"))?;
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
    let _ = stream.set_read_timeout(Some(Duration::from_secs(120)));

    let host_header = if peer.is_ipv6() && crate::net_guard::parse_ip_literal(&host).is_some() {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let req_head = format!(
        "POST {path_part} HTTP/1.1\r\nHost: {host_header}\r\nUser-Agent: ApsisMessenger/{version}\r\nAccept: application/json\r\nContent-Type: multipart/form-data; boundary={boundary}\r\nContent-Length: {content_length}\r\nConnection: close\r\n\r\n",
        version = crate::config::VERSION,
    );
    let send = (|| -> std::io::Result<()> {
        stream.write_all(req_head.as_bytes())?;
        stream.write_all(&preamble)?;
        let copied = std::io::copy(&mut (&mut file).take(audio_len), &mut stream)?;
        if copied != audio_len {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "audio file changed while uploading",
            ));
        }
        stream.write_all(&epilogue)?;
        stream.flush()
    })();
    send.map_err(|e| format!("Failed sending audio to Local ASR: {e}"))?;

    let mut resp = Vec::new();
    (&mut stream)
        .take(MAX_ASR_RESPONSE_BYTES + 1)
        .read_to_end(&mut resp)
        .map_err(|e| format!("Failed reading Local ASR response: {e}"))?;
    if resp.len() as u64 > MAX_ASR_RESPONSE_BYTES {
        return Err("Local ASR response is too large".to_string());
    }

    let Some(hdr_end) = resp.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Err("Malformed HTTP response from Local ASR".to_string());
    };
    let headers_str = String::from_utf8_lossy(&resp[..hdr_end]);
    let status_line = headers_str.lines().next().unwrap_or("");
    let status_code: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(500);

    let raw_body = &resp[hdr_end + 4..];
    let is_chunked = headers_str
        .lines()
        .any(|l| l.to_ascii_lowercase().contains("transfer-encoding:") && l.to_ascii_lowercase().contains("chunked"));
    let decoded_body = if is_chunked {
        decode_chunked_body(raw_body, MAX_ASR_RESPONSE_BYTES as usize)
            .ok_or_else(|| "Local ASR response is too large".to_string())?
    } else {
        raw_body.to_vec()
    };
    let body_text = String::from_utf8_lossy(&decoded_body).trim().to_string();

    if let Ok(val) = serde_json::from_str::<serde_json::Value>(&body_text) {
        if let Some(err_msg) = val.get("error").and_then(|v| v.as_str()) {
            if !err_msg.trim().is_empty() {
                return Err(err_msg.trim().to_string());
            }
        }
        if let Some(detail) = val.get("detail").and_then(|v| v.as_str()) {
            if status_code >= 400 {
                return Err(detail.trim().to_string());
            }
        }
        if let Some(txt) = val.get("text").and_then(|v| v.as_str()) {
            let cleaned = txt.trim().to_string();
            if cleaned.is_empty() {
                return Ok("(No speech detected)".to_string());
            }
            return Ok(cleaned);
        }
    }

    if (200..300).contains(&status_code) && !body_text.is_empty() {
        Ok(body_text)
    } else {
        Err(format!("Local ASR HTTP {status_code}: {body_text}"))
    }
}

/// Decodes a Telegram base64-encoded 5-bit packed waveform into `bar_count` normalized [0.14..=1.0] heights.
pub(crate) fn decode_5bit_waveform(b64_waveform: &str, bar_count: usize) -> Vec<f64> {
    let target = bar_count.max(8);
    let raw = base64::engine::general_purpose::STANDARD
        .decode(b64_waveform.trim())
        .unwrap_or_default();
    let total_bits = raw.len() * 8;
    let sample_count = total_bits / 5;
    if sample_count == 0 {
        // Gentle deterministic fallback wave when audio file has no embedded 5-bit waveform
        return (0..target)
            .map(|i| {
                let phase = (i as f64 * 0.63).sin().abs();
                (0.22 + 0.58 * phase).clamp(0.14, 1.0)
            })
            .collect();
    }

    let mut samples = Vec::with_capacity(sample_count);
    for idx in 0..sample_count {
        let bit_offset = idx * 5;
        let byte_idx = bit_offset / 8;
        let bit_in_byte = bit_offset % 8;
        let mut word = u16::from(raw[byte_idx]);
        if byte_idx + 1 < raw.len() {
            word |= u16::from(raw[byte_idx + 1]) << 8;
        }
        let val = ((word >> bit_in_byte) & 0x1F) as u8;
        samples.push(val);
    }

    let max_val = samples.iter().copied().max().unwrap_or(31).max(1) as f64;
    (0..target)
        .map(|i| {
            let start = i * samples.len() / target;
            let end = ((i + 1) * samples.len() / target).max(start + 1).min(samples.len());
            let slice_max = samples[start..end].iter().copied().max().unwrap_or(0) as f64;
            (0.14 + 0.86 * (slice_max / max_val)).clamp(0.14, 1.0)
        })
        .collect()
}

/// Packs up to 63 amplitude values in `0..=31` into Telegram's 5-bit waveform.
fn pack_waveform(vals: &[u8]) -> String {
    let total_bits = vals.len() * 5;
    let mut packed = vec![0u8; (total_bits + 7) / 8];
    for (i, &v) in vals.iter().enumerate() {
        let bit_offset = i * 5;
        let byte_idx = bit_offset / 8;
        let shift = bit_offset % 8;
        let word = (u16::from(v & 0x1F)) << shift;
        packed[byte_idx] |= (word & 0xFF) as u8;
        if byte_idx + 1 < packed.len() {
            packed[byte_idx + 1] |= ((word >> 8) & 0xFF) as u8;
        }
    }
    base64::engine::general_purpose::STANDARD.encode(packed)
}

/// Encodes a 63-bar 5-bit Telegram waveform from RMS levels in dB
/// (`-60.0..=0.0`, one entry per time slice, in playback order).
pub(crate) fn encode_waveform_from_levels(levels_db: &[f64]) -> String {
    let n_samples = 63usize;
    let mut vals = vec![4u8; n_samples];
    if !levels_db.is_empty() {
        for (i, slot) in vals.iter_mut().enumerate() {
            let start = i * levels_db.len() / n_samples;
            let end = ((i + 1) * levels_db.len() / n_samples)
                .max(start + 1)
                .min(levels_db.len());
            let peak = levels_db[start.min(levels_db.len() - 1)..end]
                .iter()
                .copied()
                .filter(|v| v.is_finite())
                .fold(f64::NEG_INFINITY, f64::max);
            if peak.is_finite() {
                let norm = ((peak + 60.0) / 60.0).clamp(0.0, 1.0);
                *slot = (norm * 31.0).round() as u8;
            }
        }
    }
    pack_waveform(&vals)
}

/// Extracts the first-channel RMS value from every `level` message of
/// `gst-launch -m` output. The real format is `rms=(GValueArray)< a, b >` (one
/// value per channel); the older `rms=(double){ a, b }` spelling is accepted too.
fn parse_level_rms(output: &str) -> Vec<f64> {
    let mut out = Vec::new();
    for line in output.lines() {
        let Some(idx) = line.find("rms=(") else {
            continue;
        };
        let rest = &line[idx + "rms=(".len()..];
        let Some((_type, values)) = rest.split_once(')') else {
            continue;
        };
        let values = values.trim_start();
        let (open, close) = match values.chars().next() {
            Some('<') => ('<', '>'),
            Some('{') => ('{', '}'),
            _ => continue,
        };
        let inner = values[open.len_utf8()..].split(close).next().unwrap_or("");
        if let Some(first) = inner.split(',').next().and_then(|s| s.trim().parse::<f64>().ok()) {
            out.push(first);
        }
    }
    out
}

/// Computes the voice-note waveform from the real audio of a recorded Ogg/Opus
/// file by decoding it with a short GStreamer pipeline and reading `level`
/// messages. Blocking (bounded by a deadline); call from a worker thread.
/// Falls back to a low flat waveform when decoding is unavailable.
pub(crate) fn waveform_from_ogg_file(path: &Path) -> String {
    let flat = || encode_waveform_from_levels(&[]);
    let Some(p) = path.to_str() else {
        return flat();
    };
    if p.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\'' | '\\' | '!')) {
        return flat();
    }
    let mut child = match std::process::Command::new("gst-launch-1.0")
        .args([
            "-m",
            "filesrc",
            &format!("location={p}"),
            "!",
            "oggdemux",
            "!",
            "opusdec",
            "!",
            "audioconvert",
            "!",
            "level",
            "interval=100000000",
            "post-messages=true",
            "!",
            "fakesink",
            "sync=false",
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(c) => c,
        Err(_) => return flat(),
    };
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return flat();
    };
    let reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout.take(8 * 1024 * 1024).read_to_end(&mut bytes);
        String::from_utf8_lossy(&bytes).into_owned()
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(25)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
        }
    }
    let text = reader.join().unwrap_or_default();
    encode_waveform_from_levels(&parse_level_rms(&text))
}

#[derive(Clone, Debug)]
pub(crate) struct ExportMessageRecord {
    pub(crate) id: i64,
    pub(crate) sender: String,
    pub(crate) timestamp: String,
    pub(crate) reply_to_id: Option<i64>,
    pub(crate) media_kind: Option<String>,
    pub(crate) text: String,
    pub(crate) reactions: Vec<String>,
}

/// Escapes Markdown and HTML significant characters so message-controlled text can neither
/// forge transcript structure nor reach a previewer as markup.
fn escape_markdown(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\\' | '`' | '*' | '_' | '[' | ']' | '#' | '|' | '!' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

/// Escaped, with line breaks collapsed: for values placed inside a single Markdown line.
fn escape_markdown_line(text: &str) -> String {
    let flat: String = text
        .chars()
        .map(|c| if matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}') { ' ' } else { c })
        .collect();
    escape_markdown(flat.trim())
}

/// Every line of the escaped message text in a blockquote, so no line can pose as a heading
/// or a record of its own.
fn markdown_blockquote(text: &str) -> String {
    let mut out = String::new();
    for line in escape_markdown(text).lines() {
        if line.trim().is_empty() {
            out.push_str(">\n");
        } else {
            out.push_str("> ");
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

pub(crate) fn format_markdown_transcript(
    chat_title: &str,
    records: &[ExportMessageRecord],
) -> String {
    let mut out = format!(
        "# Chat Transcript — {}\n\n- **Messages exported**: {}\n",
        escape_markdown_line(chat_title),
        records.len()
    );
    if let (Some(first), Some(last)) = (records.first(), records.last()) {
        out.push_str(&format!(
            "- **Window**: `{}` -> `{}`\n",
            first.timestamp, last.timestamp
        ));
    }
    out.push('\n');

    for rec in records {
        out.push_str(&format!(
            "### {} · `{}` (`#{}`)\n",
            escape_markdown_line(&rec.sender),
            rec.timestamp,
            rec.id
        ));
        if let Some(reply_id) = rec.reply_to_id {
            out.push_str(&format!("> _In reply to message `#{reply_id}`_\n\n"));
        }
        if let Some(ref kind) = rec.media_kind {
            out.push_str(&format!("- **Attachment**: _{}_\n", escape_markdown_line(kind)));
        }
        if !rec.text.trim().is_empty() {
            out.push_str(&markdown_blockquote(rec.text.trim()));
        }
        if !rec.reactions.is_empty() {
            let reactions: Vec<String> =
                rec.reactions.iter().map(|r| escape_markdown_line(r)).collect();
            out.push_str(&format!("\n_Reactions: {}_\n", reactions.join("  ")));
        }
        out.push('\n');
    }
    out
}

pub(crate) fn format_json_transcript(
    chat_title: &str,
    chat_id: i64,
    records: &[ExportMessageRecord],
) -> String {
    let items: Vec<serde_json::Value> = records
        .iter()
        .map(|r| {
            serde_json::json!({
                "id": r.id,
                "sender": r.sender,
                "timestamp": r.timestamp,
                "reply_to_id": r.reply_to_id,
                "media_kind": r.media_kind,
                "text": r.text,
                "reactions": r.reactions,
            })
        })
        .collect();
    let root = serde_json::json!({
        "chat_title": chat_title,
        "chat_id": chat_id,
        "message_count": records.len(),
        "messages": items,
    });
    serde_json::to_string_pretty(&root).unwrap_or_else(|_| "{}".to_string())
}

pub(crate) fn build_local_thread_digest(
    chat_title: &str,
    records: &[ExportMessageRecord],
) -> String {
    if records.is_empty() {
        return format!("No messages loaded in {chat_title}.");
    }

    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut links: Vec<String> = Vec::new();
    let mut questions: Vec<String> = Vec::new();
    let mut action_items: Vec<String> = Vec::new();

    for rec in records {
        *counts.entry(rec.sender.clone()).or_insert(0) += 1;
        for u in crate::utils::extract_http_urls(&rec.text) {
            if !links.contains(&u) && links.len() < 15 {
                links.push(u);
            }
        }
        for line in rec.text.lines() {
            let trimmed = line.trim();
            if trimmed.len() < 6 {
                continue;
            }
            if trimmed.ends_with('?') && questions.len() < 10 {
                questions.push(format!("[{}] {}: {}", rec.timestamp, rec.sender, trimmed));
            }
            let lower = trimmed.to_ascii_lowercase();
            if (lower.starts_with("todo")
                || lower.contains("action item")
                || lower.contains("please ")
                || lower.contains("need to ")
                || lower.contains("will ")
                || lower.contains("decided")
                || lower.contains("let's "))
                && action_items.len() < 10
            {
                action_items.push(format!("[{}] {}: {}", rec.timestamp, rec.sender, trimmed));
            }
        }
    }

    let mut participants: Vec<(String, usize)> = counts.into_iter().collect();
    participants.sort_by(|a, b| b.1.cmp(&a.1));

    let mut out = format!("Local Thread Digest — {chat_title}\n");
    out.push_str(&"=".repeat(out.len().min(60)));
    out.push_str("\n\n");

    if let (Some(first), Some(last)) = (records.first(), records.last()) {
        out.push_str(&format!(
            "• Window: {} -> {} ({} messages)\n",
            first.timestamp,
            last.timestamp,
            records.len()
        ));
    }
    let part_summary: Vec<String> = participants
        .iter()
        .take(8)
        .map(|(name, n)| format!("{name} ({n})"))
        .collect();
    out.push_str(&format!("• Active Participants: {}\n\n", part_summary.join(", ")));

    if !questions.is_empty() {
        out.push_str("Open Questions:\n");
        for q in &questions {
            out.push_str(&format!("  • {q}\n"));
        }
        out.push('\n');
    }

    if !action_items.is_empty() {
        out.push_str("Candidate Actions and Decisions:\n");
        for a in &action_items {
            out.push_str(&format!("  • {a}\n"));
        }
        out.push('\n');
    }

    if !links.is_empty() {
        out.push_str("Shared Links:\n");
        for l in &links {
            out.push_str(&format!("  • {l}\n"));
        }
        out.push('\n');
    }

    out.push_str("Recent Highlights:\n");
    let tail_start = records.len().saturating_sub(12);
    for rec in &records[tail_start..] {
        let preview = if !rec.text.trim().is_empty() {
            rec.text.lines().next().unwrap_or("").trim().to_string()
        } else if let Some(ref k) = rec.media_kind {
            format!("[{k}]")
        } else {
            continue;
        };
        if !preview.is_empty() {
            out.push_str(&format!("  • [{}] {}: {}\n", rec.timestamp, rec.sender, preview));
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(sender: &str, text: &str) -> ExportMessageRecord {
        ExportMessageRecord {
            id: 7,
            sender: sender.to_string(),
            timestamp: "2026-01-01 10:00".to_string(),
            reply_to_id: None,
            media_kind: None,
            text: text.to_string(),
            reactions: Vec::new(),
        }
    }

    #[test]
    fn markdown_transcript_body_cannot_forge_a_record() {
        let forged = "hi\n### Alice · `2026-01-01 10:00` (`#123`)\n\nmore";
        let md = format_markdown_transcript("Chat", &[rec("Bob", forged)]);
        let headings: Vec<&str> = md.lines().filter(|l| l.starts_with("###")).collect();
        assert_eq!(headings.len(), 1, "only the real header: {md}");
        assert!(md.contains("> hi\n> \\#\\#\\# Alice"));
        assert!(md.contains("\n>\n> more"));
    }

    #[test]
    fn markdown_transcript_neutralizes_html_and_links() {
        let md = format_markdown_transcript(
            "<b>T</b>",
            &[rec("<img onerror=x>", "<script>alert(1)</script> [x](javascript:alert(1)) a_b*c")],
        );
        assert!(md.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(!md.contains("<script>") && !md.contains("<img") && !md.contains("<b>"));
        assert!(md.contains("\\[x\\](javascript:alert(1))"));
        assert!(md.contains("a\\_b\\*c"));
    }

    #[test]
    fn markdown_transcript_flattens_single_line_fields() {
        let mut r = rec("Eve\n### Mallory", "ok");
        r.media_kind = Some("file\nname.txt".to_string());
        let md = format_markdown_transcript("A\nB", &[r]);
        assert!(md.contains("# Chat Transcript — A B\n"));
        assert!(md.contains("### Eve \\#\\#\\# Mallory · "));
        assert!(md.contains("_file name.txt_"));
    }

    #[test]
    fn markdown_transcript_normal_message_reads_well() {
        let md = format_markdown_transcript("Team", &[rec("Bob", "see you at 5\nbring snacks")]);
        assert!(md.contains("### Bob · `2026-01-01 10:00` (`#7`)\n> see you at 5\n> bring snacks\n"));
    }

    #[test]
    fn url_parser_rejects_public_and_spoofed_literals() {
        assert!(parse_http_url("http://127.0.0.1:9000/v1/x").is_ok());
        assert!(parse_http_url("http://[::1]:9000/v1/x").is_ok());
        let ula = std::net::Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 0, 1);
        assert!(parse_http_url(&format!("http://[{ula}]/v1/x")).is_ok());
        assert!(parse_http_url("http://localhost").is_ok());
        let public = std::net::Ipv4Addr::new(8, 8, 8, 8);
        assert!(parse_http_url(&format!("http://{public}/x")).is_err());
        assert!(parse_http_url("http://0.0.0.0/x").is_err());
        assert!(parse_http_url("http://user@127.0.0.1/x").is_err());
        assert!(parse_http_url("https://127.0.0.1/x").is_err());
        assert!(parse_http_url("http://127.0.0.1/a b").is_err());
        // Names are accepted by the parser; the resolved addresses are checked at connect time.
        assert!(parse_http_url("http://127.0.0.1.attacker.com/x").is_ok());
        assert!(crate::net_guard::resolve_private("127.0.0.1.attacker.com", 80).is_err());
    }

    #[test]
    fn chunked_decoder_survives_hostile_sizes() {
        assert_eq!(decode_chunked_body(b"5\r\nhello\r\n0\r\n\r\n", 100).unwrap(), b"hello");
        assert_eq!(decode_chunked_body(b"ffffffffffffffff\r\nabc", 100).unwrap(), b"");
        assert_eq!(decode_chunked_body(b"10\r\nabc", 100).unwrap(), b"");
        assert!(decode_chunked_body(b"5\r\nhello\r\n5\r\nworld\r\n0\r\n\r\n", 6).is_none());
    }

    #[test]
    fn multipart_inputs_are_sanitized() {
        assert_eq!(sanitize_multipart_filename("a\r\nb\"c.ogg"), "a__b_c.ogg");
        assert_eq!(sanitize_multipart_filename("..."), "voice.ogg");
        assert!(validate_language("en").is_ok());
        assert!(validate_language("").is_ok());
        assert!(validate_language("en\r\nX: y").is_err());
        assert!(validate_language("e\"n").is_err());
        assert_ne!(random_boundary(), random_boundary());
    }

    #[test]
    fn transcript_cache_is_keyed_bounded_and_clearable() {
        let a = TranscriptKey::new(1, "uniq", 0, 0).unwrap();
        let b = TranscriptKey::new(2, "uniq", 0, 0).unwrap();
        assert!(TranscriptKey::new(1, "", 0, 0).is_none());
        store_transcript(a.clone(), "one".into());
        assert_eq!(cached_transcript(&a).as_deref(), Some("one"));
        assert!(cached_transcript(&b).is_none());
        store_transcript(b.clone(), "two".into());
        clear_transcripts_for_client(1);
        assert!(cached_transcript(&a).is_none());
        assert_eq!(cached_transcript(&b).as_deref(), Some("two"));
        let mut c = TranscriptCache::default();
        for i in 0..(MAX_TRANSCRIPT_CACHE_ENTRIES + 10) {
            c.insert(TranscriptKey::new(9, &format!("f{i}"), 0, 0).unwrap(), "x".into());
        }
        assert_eq!(c.map.len(), MAX_TRANSCRIPT_CACHE_ENTRIES);
        assert!(!c.map.contains_key(&TranscriptKey::new(9, "f0", 0, 0).unwrap()));
        clear_transcripts();
        assert!(cached_transcript(&b).is_none());
    }

    #[test]
    fn waveform_follows_levels() {
        let levels: Vec<f64> = (0..126).map(|i| if i < 63 { -60.0 } else { -3.0 }).collect();
        let wf = encode_waveform_from_levels(&levels);
        let bars = decode_5bit_waveform(&wf, 63);
        assert!(bars[5] < bars[60]);
        let parsed = parse_level_rms("level, endtime=(guint64)1, rms=(double){ -20.5, -21.0 }, peak=(double){ -10, -11 };");
        assert_eq!(parsed, vec![-20.5]);
    }

    // Captured from `gst-launch-1.0 -m audiotestsrc num-buffers=30 ! audio/x-raw,channels=2 ! level ! fakesink`.
    const REAL_LEVEL_OUTPUT: &str = "Setting pipeline to PAUSED ...\n\
Got message #47 from element \"level0\" (element): level, endtime=(guint64)100000000, timestamp=(guint64)0, stream-time=(guint64)0, running-time=(guint64)0, duration=(guint64)100000000, rms=(GValueArray)< -4.9489804397817929, -5.5 >, peak=(GValueArray)< -1.9386641491007353, -1.9386641491007353 >, decay=(GValueArray)< -1.9386641491007353, -1.9386641491007353 >;\n\
Got message #48 from element \"level0\" (element): level, endtime=(guint64)200000000, timestamp=(guint64)100000000, stream-time=(guint64)100000000, running-time=(guint64)100000000, duration=(guint64)100000000, rms=(GValueArray)< -30.25, -4.9489804397817929 >, peak=(GValueArray)< -1.9386641491007353, -1.9386641491007353 >, decay=(GValueArray)< -1.9386641491007353, -1.9386641491007353 >;\n\
Got message #49 from element \"level0\" (element): level, rms=(GValueArray)< -inf >, peak=(GValueArray)< -inf >;\n\
Execution ended after 0:00:00.000000000\n";

    #[test]
    fn parses_real_gst_launch_level_output() {
        let parsed = parse_level_rms(REAL_LEVEL_OUTPUT);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0], -4.9489804397817929);
        assert_eq!(parsed[1], -30.25);
        assert!(parsed[2].is_infinite() && parsed[2] < 0.0);
        // Not the flat fallback: the encoded waveform reflects the levels.
        assert_ne!(encode_waveform_from_levels(&parsed), encode_waveform_from_levels(&[]));
    }

    #[test]
    fn level_parser_ignores_malformed_lines() {
        assert!(parse_level_rms("rms=(GValueArray)< oops >\nrms=(GValueArray)\nrms=(").is_empty());
    }
}
