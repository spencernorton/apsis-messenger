use std::collections::BTreeMap;
use std::collections::HashMap;
use std::io::Read;
use std::io::Write;
use std::net::TcpStream;
use std::net::ToSocketAddrs;
use std::path::Path;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::time::Duration;

use base64::Engine;

static TRANSCRIPT_CACHE: OnceLock<Mutex<HashMap<i32, String>>> = OnceLock::new();

fn cache() -> &'static Mutex<HashMap<i32, String>> {
    TRANSCRIPT_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn cached_transcript(file_id: i32) -> Option<String> {
    if file_id == 0 {
        return None;
    }
    cache().lock().ok()?.get(&file_id).cloned()
}

pub(crate) fn store_transcript(file_id: i32, text: String) {
    if file_id != 0 && !text.trim().is_empty() {
        if let Ok(mut guard) = cache().lock() {
            guard.insert(file_id, text);
        }
    }
}

fn is_private_or_local_host(host: &str) -> bool {
    let h = host.trim().trim_matches(|c| c == '[' || c == ']').to_ascii_lowercase();
    if h == "localhost" || h == "::1" || h.ends_with(".local") {
        return true;
    }
    let parts: Vec<u8> = h.split('.').filter_map(|p| p.parse::<u8>().ok()).collect();
    if parts.len() == 4 {
        return match (parts[0], parts[1]) {
            (127, _) | (10, _) | (192, 168) => true,
            (172, b) if (16..=31).contains(&b) => true,
            (100, b) if (64..=127).contains(&b) => true, // RFC 6598 CGNAT / private overlay VPN
            _ => false,
        };
    }
    false
}

fn parse_http_url(url: &str) -> Result<(String, u16, String), String> {
    let trimmed = url.trim();
    let rest = trimmed
        .strip_prefix("http://")
        .ok_or_else(|| "Local ASR URL must start with http:// on localhost or a private network".to_string())?;
    let (authority, path_part) = match rest.split_once('/') {
        Some((a, p)) => (a, format!("/{p}")),
        None => (rest, "/v1/audio/transcriptions".to_string()),
    };
    let (host, port) = if let Some((h, p)) = authority.rsplit_once(':') {
        let port = p.parse::<u16>().map_err(|_| format!("Invalid port in URL: {p}"))?;
        (h.to_string(), port)
    } else {
        (authority.to_string(), 80)
    };
    if host.is_empty() {
        return Err("Missing host in Local ASR URL".to_string());
    }
    if !is_private_or_local_host(&host) {
        return Err(format!(
            "Refusing unencrypted voice upload to non-private host '{host}'; use localhost or a private network IP"
        ));
    }
    Ok((host, port, path_part))
}

fn decode_chunked_body(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut pos = 0;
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
        if chunk_len == 0 || pos + chunk_len > raw.len() {
            break;
        }
        out.extend_from_slice(&raw[pos..pos + chunk_len]);
        pos += chunk_len;
        if raw[pos..].starts_with(b"\r\n") {
            pos += 2;
        }
    }
    out
}

pub(crate) fn transcribe_audio_file_blocking(
    file_path: &str,
    endpoint_url: &str,
    language: &str,
) -> Result<String, String> {
    let (host, port, path_part) = parse_http_url(endpoint_url)?;
    let audio_bytes = std::fs::read(file_path)
        .map_err(|e| format!("Failed to read audio file: {e}"))?;
    if audio_bytes.is_empty() {
        return Err("Audio file is empty".to_string());
    }

    let file_name = Path::new(file_path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("voice.ogg")
        .replace('"', "_");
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

    let boundary = format!("----ApsisMessengerAsrBoundary{}", audio_bytes.len() ^ 0x5A3C91);
    let mut body = Vec::with_capacity(audio_bytes.len() + 512);

    write!(
        &mut body,
        "--{boundary}\r\nContent-Disposition: form-data; name=\"response_format\"\r\n\r\njson\r\n"
    )
    .unwrap();

    let lang_clean = language.trim();
    if !lang_clean.is_empty() {
        write!(
            &mut body,
            "--{boundary}\r\nContent-Disposition: form-data; name=\"language\"\r\n\r\n{lang_clean}\r\n"
        )
        .unwrap();
    }

    write!(
        &mut body,
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{file_name}\"\r\nContent-Type: {mime}\r\n\r\n"
    )
    .unwrap();
    body.extend_from_slice(&audio_bytes);
    write!(&mut body, "\r\n--{boundary}--\r\n").unwrap();

    let addr = (host.as_str(), port)
        .to_socket_addrs()
        .map_err(|e| format!("Cannot resolve {host}:{port}: {e}"))?
        .next()
        .ok_or_else(|| format!("No address found for {host}:{port}"))?;

    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5))
        .map_err(|e| format!("Local ASR ({host}:{port}) unreachable: {e}"))?;
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
    let _ = stream.set_read_timeout(Some(Duration::from_secs(120)));

    let req_head = format!(
        "POST {path_part} HTTP/1.1\r\nHost: {host}:{port}\r\nUser-Agent: ApsisMessenger/0.22\r\nAccept: application/json\r\nContent-Type: multipart/form-data; boundary={boundary}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream
        .write_all(req_head.as_bytes())
        .and_then(|_| stream.write_all(&body))
        .and_then(|_| stream.flush())
        .map_err(|e| format!("Failed sending audio to Local ASR: {e}"))?;

    let mut resp = Vec::new();
    stream
        .read_to_end(&mut resp)
        .map_err(|e| format!("Failed reading Local ASR response: {e}"))?;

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
        decode_chunked_body(raw_body)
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

/// Encodes a 63-bar 5-bit Telegram waveform from recorded Ogg Opus packet byte entropy.
pub(crate) fn encode_waveform_from_ogg_bytes(data: &[u8]) -> String {
    let n_samples = 63usize;
    let mut vals = vec![8u8; n_samples];
    if data.len() > 256 {
        let payload = &data[128..];
        let chunk = (payload.len() / n_samples).max(1);
        for (i, slot) in vals.iter_mut().enumerate() {
            let start = (i * chunk).min(payload.len());
            let end = (start + chunk).min(payload.len());
            if start < end {
                let mut acc: u64 = 0;
                for &b in &payload[start..end] {
                    acc += u64::from((b as i16 - 128).unsigned_abs());
                }
                let avg = (acc / (end - start) as u64) as u8;
                *slot = ((u16::from(avg) * 31) / 96).min(31) as u8;
            }
        }
    }
    let total_bits = n_samples * 5;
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

pub(crate) fn format_markdown_transcript(
    chat_title: &str,
    records: &[ExportMessageRecord],
) -> String {
    let mut out = format!(
        "# Chat Transcript — {chat_title}\n\n- **Messages exported**: {}\n",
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
        out.push_str(&format!("### {} · `{}` (`#{}`)\n", rec.sender, rec.timestamp, rec.id));
        if let Some(reply_id) = rec.reply_to_id {
            out.push_str(&format!("> _In reply to message `#{reply_id}`_\n\n"));
        }
        if let Some(ref kind) = rec.media_kind {
            out.push_str(&format!("- **Attachment**: _{kind}_\n"));
        }
        if !rec.text.trim().is_empty() {
            out.push_str(rec.text.trim());
            out.push('\n');
        }
        if !rec.reactions.is_empty() {
            out.push_str(&format!("\n_Reactions: {}_\n", rec.reactions.join("  ")));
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
