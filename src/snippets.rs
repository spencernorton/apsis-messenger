use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

use gtk::glib;
use serde_json::json;
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Snippet {
    pub trigger: String,
    pub title: String,
    pub body: String,
}

pub(crate) fn normalize_trigger(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_start_matches('/').to_ascii_lowercase();
    if trimmed.is_empty() || trimmed.len() > 32 {
        return None;
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
    {
        return None;
    }
    Some(trimmed)
}

fn snippets_file_path() -> PathBuf {
    glib::user_config_dir()
        .join("apsis-messenger")
        .join("snippets.json")
}

pub(crate) fn parse_snippets_json(raw: &str) -> Vec<Snippet> {
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(trigger) = obj
            .get("trigger")
            .and_then(Value::as_str)
            .and_then(normalize_trigger)
        else {
            continue;
        };
        let body = obj
            .get("body")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if body.trim().is_empty() {
            continue;
        }
        let title = obj
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("/{trigger}"));
        out.push(Snippet {
            trigger,
            title,
            body,
        });
    }
    out
}

pub(crate) fn serialize_snippets_json(snippets: &[Snippet]) -> String {
    let arr: Vec<Value> = snippets
        .iter()
        .map(|s| {
            json!({
                "trigger": s.trigger,
                "title": s.title,
                "body": s.body,
            })
        })
        .collect();
    serde_json::to_string_pretty(&Value::Array(arr)).unwrap_or_else(|_| "[]".to_string())
}

pub(crate) fn load_snippets() -> Vec<Snippet> {
    let path = snippets_file_path();
    match std::fs::read_to_string(path) {
        Ok(raw) => parse_snippets_json(&raw),
        Err(_) => Vec::new(),
    }
}

pub(crate) fn save_snippets(snippets: &[Snippet]) -> Result<(), String> {
    let path = snippets_file_path();
    if let Some(parent) = path.parent() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)
            .map_err(|e| format!("Failed creating config dir: {e}"))?;
    }
    let payload = serialize_snippets_json(snippets);
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(&path)
        .map_err(|e| format!("Failed opening snippets file: {e}"))?;
    file.write_all(payload.as_bytes())
        .map_err(|e| format!("Failed writing snippets file: {e}"))
}

pub(crate) fn upsert_snippet(trigger: &str, title: &str, body: &str) -> Result<Vec<Snippet>, String> {
    let trigger = normalize_trigger(trigger)
        .ok_or_else(|| "Trigger must use 1–32 letters, numbers, '_' or '-'".to_string())?;
    let body_trimmed = body.trim();
    if body_trimmed.is_empty() {
        return Err("Snippet message text cannot be empty".to_string());
    }
    let title_clean = title.trim();
    let final_title = if title_clean.is_empty() {
        format!("/{trigger}")
    } else {
        title_clean.to_string()
    };
    let mut items = load_snippets();
    if let Some(existing) = items.iter_mut().find(|s| s.trigger == trigger) {
        existing.title = final_title;
        existing.body = body_trimmed.to_string();
    } else {
        items.push(Snippet {
            trigger,
            title: final_title,
            body: body_trimmed.to_string(),
        });
        items.sort_by(|a, b| a.trigger.cmp(&b.trigger));
    }
    save_snippets(&items)?;
    Ok(items)
}

pub(crate) fn delete_snippet(trigger: &str) -> Result<Vec<Snippet>, String> {
    let Some(norm) = normalize_trigger(trigger) else {
        return Ok(load_snippets());
    };
    let mut items = load_snippets();
    items.retain(|s| s.trigger != norm);
    save_snippets(&items)?;
    Ok(items)
}

pub(crate) fn expand_slash_trigger(text: &str, snippets: &[Snippet]) -> Option<String> {
    let trimmed = text.trim();
    if !trimmed.starts_with('/') {
        return None;
    }
    let rest = &trimmed[1..];
    let (cmd, tail) = match rest.split_once(char::is_whitespace) {
        Some((c, t)) => (c, Some(t.trim_start())),
        None => (rest, None),
    };
    let norm = normalize_trigger(cmd)?;
    let found = snippets.iter().find(|s| s.trigger == norm)?;
    match tail {
        Some(extra) if !extra.is_empty() => Some(format!("{} {extra}", found.body)),
        _ => Some(found.body.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trigger_normalization_and_validation() {
        assert_eq!(normalize_trigger("/BRB"), Some("brb".to_string()));
        assert_eq!(normalize_trigger("  my_sig-2 "), Some("my_sig-2".to_string()));
        assert_eq!(normalize_trigger("bad space"), None);
        assert_eq!(normalize_trigger(""), None);
    }

    #[test]
    fn snippets_json_roundtrip_and_slash_expansion() {
        let items = vec![
            Snippet {
                trigger: "brb".into(),
                title: "Be right back".into(),
                body: "Stepping away for a moment, will reply soon!".into(),
            },
            Snippet {
                trigger: "addr".into(),
                title: "Office".into(),
                body: "100 Main St".into(),
            },
        ];
        let json = serialize_snippets_json(&items);
        let parsed = parse_snippets_json(&json);
        assert_eq!(parsed, items);
        assert_eq!(
            expand_slash_trigger("/brb", &parsed),
            Some("Stepping away for a moment, will reply soon!".to_string())
        );
        assert_eq!(
            expand_slash_trigger("/addr Suite 400", &parsed),
            Some("100 Main St Suite 400".to_string())
        );
        assert_eq!(expand_slash_trigger("hello /brb", &parsed), None);
    }
}
