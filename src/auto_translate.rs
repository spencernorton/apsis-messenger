use std::collections::HashMap;
use std::collections::HashSet;
use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::OnceLock;

use gtk::glib;
use serde_json::json;
use serde_json::Value;

const MAX_CACHE_ENTRIES: usize = 500;

struct AutoTranslateStore {
    enabled_chats: HashSet<i64>,
    loaded: bool,
    cache: HashMap<(i64, i64, String), String>,
    cache_order: VecDeque<(i64, i64, String)>,
    inflight: HashSet<(i64, i64, String)>,
}

impl Default for AutoTranslateStore {
    fn default() -> Self {
        Self {
            enabled_chats: HashSet::new(),
            loaded: false,
            cache: HashMap::new(),
            cache_order: VecDeque::new(),
            inflight: HashSet::new(),
        }
    }
}

fn store() -> &'static Mutex<AutoTranslateStore> {
    static STORE: OnceLock<Mutex<AutoTranslateStore>> = OnceLock::new();
    STORE.get_or_init(|| Mutex::new(AutoTranslateStore::default()))
}

fn config_path() -> PathBuf {
    glib::user_config_dir()
        .join("apsis-messenger")
        .join("auto_translate.json")
}

pub(crate) fn parse_enabled_chats_json(raw: &str) -> HashSet<i64> {
    let mut set = HashSet::new();
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return set;
    };
    if let Some(arr) = val.get("enabled_chats").and_then(Value::as_array) {
        for item in arr {
            if let Some(id) = item.as_i64() {
                set.insert(id);
            }
        }
    }
    set
}

pub(crate) fn serialize_enabled_chats_json(chats: &HashSet<i64>) -> String {
    let mut ids: Vec<i64> = chats.iter().copied().collect();
    ids.sort_unstable();
    serde_json::to_string_pretty(&json!({ "enabled_chats": ids }))
        .unwrap_or_else(|_| "{\"enabled_chats\":[]}".to_string())
}

fn ensure_loaded(guard: &mut AutoTranslateStore) {
    if guard.loaded {
        return;
    }
    guard.loaded = true;
    if let Ok(raw) = std::fs::read_to_string(config_path()) {
        guard.enabled_chats = parse_enabled_chats_json(&raw);
    }
}

fn persist_enabled(chats: &HashSet<i64>) {
    let path = config_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent);
    }
    let payload = serialize_enabled_chats_json(chats);
    if let Ok(mut file) = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(&path)
    {
        let _ = file.write_all(payload.as_bytes());
    }
}

pub(crate) fn is_chat_auto_translate_enabled(chat_id: i64) -> bool {
    let mut guard = store().lock().unwrap_or_else(|p| p.into_inner());
    ensure_loaded(&mut guard);
    guard.enabled_chats.contains(&chat_id)
}

pub(crate) fn toggle_chat_auto_translate(chat_id: i64) -> bool {
    let mut guard = store().lock().unwrap_or_else(|p| p.into_inner());
    ensure_loaded(&mut guard);
    let enabled = if guard.enabled_chats.remove(&chat_id) {
        false
    } else {
        guard.enabled_chats.insert(chat_id);
        true
    };
    persist_enabled(&guard.enabled_chats);
    enabled
}

pub(crate) fn cached_translation(chat_id: i64, message_id: i64, target_lang: &str) -> Option<String> {
    let guard = store().lock().unwrap_or_else(|p| p.into_inner());
    guard
        .cache
        .get(&(chat_id, message_id, target_lang.to_ascii_lowercase()))
        .cloned()
}

pub(crate) fn begin_inflight(chat_id: i64, message_id: i64, target_lang: &str) -> bool {
    let mut guard = store().lock().unwrap_or_else(|p| p.into_inner());
    guard
        .inflight
        .insert((chat_id, message_id, target_lang.to_ascii_lowercase()))
}

pub(crate) fn finish_inflight(chat_id: i64, message_id: i64, target_lang: &str) {
    let mut guard = store().lock().unwrap_or_else(|p| p.into_inner());
    guard
        .inflight
        .remove(&(chat_id, message_id, target_lang.to_ascii_lowercase()));
}

pub(crate) fn store_translation(
    chat_id: i64,
    message_id: i64,
    target_lang: &str,
    translated: String,
) {
    let mut guard = store().lock().unwrap_or_else(|p| p.into_inner());
    let key = (chat_id, message_id, target_lang.to_ascii_lowercase());
    guard.inflight.remove(&key);
    if !guard.cache.contains_key(&key) {
        guard.cache_order.push_back(key.clone());
    }
    guard.cache.insert(key, translated);
    while guard.cache_order.len() > MAX_CACHE_ENTRIES {
        if let Some(old_key) = guard.cache_order.pop_front() {
            guard.cache.remove(&old_key);
        }
    }
}

pub(crate) fn should_skip_translation(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return true;
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        if !trimmed.contains(char::is_whitespace) {
            return true;
        }
    }
    let alpha_count = trimmed.chars().filter(|c| c.is_alphabetic()).count();
    alpha_count < 3
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skip_heuristic_skips_short_urls_and_emoji() {
        assert!(should_skip_translation(""));
        assert!(should_skip_translation("ok"));
        assert!(should_skip_translation("123456"));
        assert!(should_skip_translation("😂😂😂"));
        assert!(should_skip_translation("https://t.me/example"));
        assert!(!should_skip_translation("Bonjour tout le monde"));
        assert!(!should_skip_translation("こんにちは世界"));
    }

    #[test]
    fn enabled_chats_json_roundtrip() {
        let mut set = HashSet::new();
        set.insert(-1001234567890);
        set.insert(42);
        let raw = serialize_enabled_chats_json(&set);
        let parsed = parse_enabled_chats_json(&raw);
        assert_eq!(parsed, set);
    }

    #[test]
    fn translation_cache_stores_and_evicts() {
        for i in 0..(MAX_CACHE_ENTRIES as i64 + 10) {
            store_translation(999, i, "en", format!("translated {i}"));
        }
        assert!(cached_translation(999, 0, "en").is_none());
        assert_eq!(
            cached_translation(999, MAX_CACHE_ENTRIES as i64 + 5, "en"),
            Some(format!("translated {}", MAX_CACHE_ENTRIES as i64 + 5))
        );
    }

    #[test]
    fn should_skip_translation_skips_urls_numbers_and_emojis() {
        assert!(should_skip_translation("https://example.com/messenger"));
        assert!(should_skip_translation("1234567890"));
        assert!(should_skip_translation("🔥🚀👍"));
        assert!(should_skip_translation("   "));
    }

    #[test]
    fn parse_enabled_chats_json_handles_malformed_input() {
        assert!(parse_enabled_chats_json("not-json").is_empty());
        assert!(parse_enabled_chats_json("[]").is_empty());
    }

}
