use std::collections::HashMap;
use std::collections::HashSet;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::OnceLock;

use gtk::glib;
use serde_json::json;
use serde_json::Value;

const MAX_CACHE_ENTRIES: usize = 500;
/// Translation requests allowed to run at the same time.
const MAX_CONCURRENT_TRANSLATIONS: usize = 3;

/// (chat id, message id, target language, hash of the source text). The text
/// hash keeps an edited message from showing the translation of its old text.
type CacheKey = (i64, i64, String, u64);

fn text_hash(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in text.trim().as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn cache_key(chat_id: i64, message_id: i64, target_lang: &str, text: &str) -> CacheKey {
    (chat_id, message_id, target_lang.to_ascii_lowercase(), text_hash(text))
}

struct AutoTranslateStore {
    enabled_chats: HashSet<i64>,
    loaded: bool,
    cache: HashMap<CacheKey, String>,
    cache_order: VecDeque<CacheKey>,
    inflight: HashSet<CacheKey>,
    running: usize,
    waiters: Vec<std::task::Waker>,
}

impl Default for AutoTranslateStore {
    fn default() -> Self {
        Self {
            enabled_chats: HashSet::new(),
            loaded: false,
            cache: HashMap::new(),
            cache_order: VecDeque::new(),
            inflight: HashSet::new(),
            running: 0,
            waiters: Vec::new(),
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
    let payload = serialize_enabled_chats_json(chats);
    if let Err(e) = crate::utils::write_private_file_atomic(&config_path(), payload.as_bytes()) {
        log::warn!("Failed to save auto-translate settings: {e}");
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

pub(crate) fn cached_translation(
    chat_id: i64,
    message_id: i64,
    target_lang: &str,
    source_text: &str,
) -> Option<String> {
    let guard = store().lock().unwrap_or_else(|p| p.into_inner());
    guard
        .cache
        .get(&cache_key(chat_id, message_id, target_lang, source_text))
        .cloned()
}

/// Marks one translation request as pending (queued or running). Dropped when
/// the request ends or its row goes away, so a failed or abandoned request never
/// blocks a later attempt. [`InflightGuard::slot`] waits for a free running slot.
pub(crate) struct InflightGuard {
    key: CacheKey,
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        let mut guard = store().lock().unwrap_or_else(|p| p.into_inner());
        guard.inflight.remove(&self.key);
    }
}

/// One of the [`MAX_CONCURRENT_TRANSLATIONS`] running slots. Releasing it
/// starts the queued requests that can now run.
pub(crate) struct RunSlot;

impl Drop for RunSlot {
    fn drop(&mut self) {
        let wakers = {
            let mut guard = store().lock().unwrap_or_else(|p| p.into_inner());
            guard.running = guard.running.saturating_sub(1);
            std::mem::take(&mut guard.waiters)
        };
        for waker in wakers {
            waker.wake();
        }
    }
}

struct SlotFuture;

impl std::future::Future for SlotFuture {
    type Output = RunSlot;

    fn poll(self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<RunSlot> {
        let mut guard = store().lock().unwrap_or_else(|p| p.into_inner());
        if guard.running < MAX_CONCURRENT_TRANSLATIONS {
            guard.running += 1;
            std::task::Poll::Ready(RunSlot)
        } else {
            guard.waiters.push(cx.waker().clone());
            std::task::Poll::Pending
        }
    }
}

impl InflightGuard {
    /// Waits until fewer than [`MAX_CONCURRENT_TRANSLATIONS`] requests are
    /// running. Excess requests queue here and start as slots free.
    pub(crate) async fn slot(&self) -> RunSlot {
        SlotFuture.await
    }
}

/// Claims the right to translate this text. `None` when the same request is
/// already pending.
pub(crate) fn begin_inflight(
    chat_id: i64,
    message_id: i64,
    target_lang: &str,
    source_text: &str,
) -> Option<InflightGuard> {
    let mut guard = store().lock().unwrap_or_else(|p| p.into_inner());
    let key = cache_key(chat_id, message_id, target_lang, source_text);
    if guard.inflight.insert(key.clone()) {
        Some(InflightGuard { key })
    } else {
        None
    }
}

/// What a translation request was made for. The result may only be shown while
/// the row still displays exactly this.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TranslationTarget {
    pub(crate) client_id: i32,
    pub(crate) chat_id: i64,
    pub(crate) message_id: i64,
    pub(crate) source_text: String,
    pub(crate) target_lang: String,
}

impl TranslationTarget {
    /// Whether a result requested for `self` still applies to what is shown now:
    /// same account, chat, message, (edited?) source text and target language.
    pub(crate) fn still_applies_to(&self, current: &TranslationTarget) -> bool {
        self.client_id == current.client_id
            && self.chat_id == current.chat_id
            && self.message_id == current.message_id
            && self.source_text.trim() == current.source_text.trim()
            && self.target_lang.eq_ignore_ascii_case(&current.target_lang)
    }
}

pub(crate) fn store_translation(
    chat_id: i64,
    message_id: i64,
    target_lang: &str,
    source_text: &str,
    translated: String,
) {
    let mut guard = store().lock().unwrap_or_else(|p| p.into_inner());
    let key = cache_key(chat_id, message_id, target_lang, source_text);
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
            store_translation(999, i, "en", "bonjour", format!("translated {i}"));
        }
        assert!(cached_translation(999, 0, "en", "bonjour").is_none());
        assert_eq!(
            cached_translation(999, MAX_CACHE_ENTRIES as i64 + 5, "en", "bonjour"),
            Some(format!("translated {}", MAX_CACHE_ENTRIES as i64 + 5))
        );
    }

    #[test]
    fn edited_text_does_not_reuse_old_translation() {
        store_translation(998, 1, "en", "hola", "hello".to_string());
        assert_eq!(cached_translation(998, 1, "EN", "hola").as_deref(), Some("hello"));
        assert!(cached_translation(998, 1, "en", "hola amigo").is_none());
    }

    #[test]
    fn inflight_guard_dedupes_and_releases_on_drop() {
        let a = begin_inflight(997, 1, "en", "uno").expect("first");
        assert!(begin_inflight(997, 1, "en", "uno").is_none());
        drop(a);
        assert!(begin_inflight(997, 1, "en", "uno").is_some());
    }

    #[test]
    fn excess_requests_queue_and_start_when_slots_free() {
        use std::future::Future;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use std::task::{Context, Poll, Wake, Waker};

        struct Counter(AtomicUsize);
        impl Wake for Counter {
            fn wake(self: Arc<Self>) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
        let wakes = Arc::new(Counter(AtomicUsize::new(0)));
        let waker = Waker::from(wakes.clone());
        let mut cx = Context::from_waker(&waker);

        let mut slots = Vec::new();
        for _ in 0..MAX_CONCURRENT_TRANSLATIONS {
            let mut f = Box::pin(SlotFuture);
            match f.as_mut().poll(&mut cx) {
                Poll::Ready(slot) => slots.push(slot),
                Poll::Pending => panic!("slot should be free"),
            }
        }
        let mut queued = Box::pin(SlotFuture);
        assert!(queued.as_mut().poll(&mut cx).is_pending(), "over the limit queues");
        slots.pop();
        assert!(wakes.0.load(Ordering::SeqCst) >= 1, "releasing a slot wakes the queue");
        assert!(queued.as_mut().poll(&mut cx).is_ready(), "queued request starts");
    }

    #[test]
    fn stale_translation_is_rejected() {
        let req = TranslationTarget {
            client_id: 1,
            chat_id: 10,
            message_id: 5,
            source_text: "hola".into(),
            target_lang: "en".into(),
        };
        assert!(req.still_applies_to(&req.clone()));
        assert!(req.still_applies_to(&TranslationTarget { target_lang: "EN".into(), ..req.clone() }));
        for other in [
            TranslationTarget { client_id: 2, ..req.clone() },
            TranslationTarget { chat_id: 11, ..req.clone() },
            TranslationTarget { message_id: 6, ..req.clone() },
            TranslationTarget { source_text: "hola amigo".into(), ..req.clone() },
            TranslationTarget { target_lang: "de".into(), ..req.clone() },
        ] {
            assert!(!req.still_applies_to(&other));
        }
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
