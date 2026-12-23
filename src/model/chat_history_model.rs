use std::cell::Cell;
use std::cell::RefCell;
use std::collections::HashMap;
use std::collections::HashSet;
use std::collections::VecDeque;
use std::sync::OnceLock;

use gio::prelude::*;
use gio::subclass::prelude::*;
use glib::clone;
use gtk::gio;
use gtk::glib;
use thiserror::Error;

use crate::model;

const MAX_CACHED_HISTORY_MESSAGES: usize = 450;
/// While the user reads away from the newest message, arriving messages are not allowed to
/// push the rows they read out of the window until the window has grown this large.
const MAX_CACHED_HISTORY_MESSAGES_READING_BACK: usize = MAX_CACHED_HISTORY_MESSAGES * 2;
/// Consecutive older pages that brought nothing older before the top counts as reached
/// (TDLib may answer a first request with only the message asked from while it fetches more).
const EMPTY_PAGES_FOR_START: u8 = 2;

/// TDLib's `forum_topic_id` of a forum's General topic.
pub(crate) const GENERAL_FORUM_TOPIC_ID: i64 = 1;
/// Thread filter while a forum's topics are still being fetched: it matches nothing.
pub(crate) const PENDING_TOPIC: i64 = -1;

fn in_thread(filter: i64, forum_topic_id: i64) -> bool {
    filter == 0 || forum_topic_id == filter
}

/// Whether a message is shown under the topic filter (0 = whole chat). TDLib gives every
/// message of a forum its topic: General's own, and a topic's opening message that topic.
pub(crate) fn message_in_thread(filter: i64, m: &model::Message) -> bool {
    in_thread(filter, m.forum_topic_id())
}

#[derive(Error, Debug)]
pub(crate) enum ChatHistoryError {
    #[error("The chat history is already loading messages")]
    AlreadyLoading,
    #[error("TDLib error: {0:?}")]
    Tdlib(tdlib::types::Error),
}

/// `children[parent]` = ids of the loaded messages replying directly to `parent`, and every
/// loaded message's position in `raw_messages` (newest first).
#[derive(Debug, Default)]
pub(crate) struct ReplyIndex {
    children: HashMap<i64, Vec<i64>>,
    position: HashMap<i64, usize>,
}

fn is_album_eligible(msg: &model::Message) -> bool {
    msg.media_album_id() != 0
        && matches!(
            msg.content().0,
            tdlib::enums::MessageContent::MessagePhoto(_)
                | tdlib::enums::MessageContent::MessageVideo(_)
        )
}

mod imp {
    use super::*;

    #[derive(Debug, Default)]
    pub(crate) struct ChatHistoryModel {
        pub(super) chat: glib::WeakRef<model::Chat>,
        pub(super) is_loading: Cell<bool>,
        /// True when viewing a historical slice detached from the live newest message (#445)
        pub(super) has_unloaded_newer: Cell<bool>,
        /// Newest-first raw messages before album coalescing / thread filtering / day dividers
        pub(super) raw_messages: RefCell<Vec<model::Message>>,
        /// Cached single-message ChatHistoryItem wrappers to preserve GObject identity across rebuilds
        pub(super) single_item_cache: RefCell<HashMap<i64, model::ChatHistoryItem>>,
        /// Cached album ChatHistoryItem wrappers keyed by (media_album_id, ids_signature)
        pub(super) album_item_cache: RefCell<HashMap<(i64, Vec<i64>), model::ChatHistoryItem>>,
        /// Cached day dividers keyed by (year, month, day)
        pub(super) divider_cache: RefCell<HashMap<(i32, i32, i32), model::ChatHistoryItem>>,
        /// Active forum topic thread filter (0 = show all messages)
        pub(super) thread_filter: Cell<i64>,
        /// Newly arrived live message IDs awaiting one-shot entrance animation.
        pub(super) pending_animate_ids: RefCell<HashSet<i64>>,
        pub(super) list: RefCell<VecDeque<model::ChatHistoryItem>>,
        /// `chat` signal handlers, disconnected on dispose.
        pub(super) handlers: RefCell<Vec<glib::SignalHandlerId>>,
        /// Bumped whenever a load in flight stops owning the loading state.
        pub(super) load_generation: Cell<u64>,
        /// Thread filters (0 = whole chat) whose oldest message is loaded.
        pub(super) reached_start: RefCell<HashSet<i64>>,
        pub(super) no_older_streak: Cell<u8>,
        pub(super) no_newer_streak: Cell<u8>,
        /// The view is scrolled away from the newest message.
        pub(super) reading_back: Cell<bool>,
        /// Reply children index of `raw_messages`, built on demand.
        pub(super) reply_index: RefCell<Option<ReplyIndex>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ChatHistoryModel {
        const NAME: &'static str = "ChatHistoryModel";
        type Type = super::ChatHistoryModel;
        type Interfaces = (gio::ListModel,);
    }

    impl ObjectImpl for ChatHistoryModel {
        fn properties() -> &'static [glib::ParamSpec] {
            static PROPERTIES: OnceLock<Vec<glib::ParamSpec>> = OnceLock::new();
            PROPERTIES.get_or_init(|| {
                vec![glib::ParamSpecObject::builder::<model::Chat>("chat")
                    .read_only()
                    .build()]
            })
        }

        fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            match pspec.name() {
                "chat" => self.chat.upgrade().to_value(),
                _ => unimplemented!(),
            }
        }

        fn dispose(&self) {
            if let Some(chat) = self.chat.upgrade() {
                for handler_id in self.handlers.borrow_mut().drain(..) {
                    chat.disconnect(handler_id);
                }
            }
        }
    }

    impl ListModelImpl for ChatHistoryModel {
        fn item_type(&self) -> glib::Type {
            model::ChatHistoryItem::static_type()
        }

        fn n_items(&self) -> u32 {
            self.list.borrow().len() as u32
        }

        fn item(&self, position: u32) -> Option<glib::Object> {
            self.list
                .borrow()
                .get(position as usize)
                .map(glib::object::Cast::upcast_ref::<glib::Object>)
                .cloned()
        }
    }
}

glib::wrapper! {
    pub(crate) struct ChatHistoryModel(ObjectSubclass<imp::ChatHistoryModel>)
        @implements gio::ListModel;
}

/// History pages requested since start (QA and diagnostics: a loop shows as a count
/// that keeps rising while nothing scrolls).
pub(crate) static HISTORY_PAGE_REQUESTS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

impl ChatHistoryModel {
    pub(crate) fn new(chat: &model::Chat) -> Self {
        let obj: ChatHistoryModel = glib::Object::new();

        obj.imp().chat.set(Some(chat));

        let new_handler = chat.connect_new_message(clone!(#[weak] obj, move |chat, message| {
            let replacing = chat.replacing_message_id();
            if replacing != 0 && obj.replace_message(replacing, message.clone()) {
                return;
            }
            // Do not create a timeline discontinuity if detached on an old slice (#445).
            // Messages of other topics would push the open topic's own out of the window.
            if !obj.has_unloaded_newer() && message_in_thread(obj.thread_filter(), &message) {
                obj.push_front(message);
            }
        }));
        let deleted_handler = chat.connect_deleted_message(clone!(#[weak] obj, move |chat, message| {
            // A pending message being confirmed is swapped by `replace_message`.
            if chat.replacing_message_id() == message.id() && obj.contains_raw(message.id()) {
                return;
            }
            obj.remove(message);
        }));
        obj.imp()
            .handlers
            .replace(vec![new_handler, deleted_handler]);

        obj
    }

    /// Messages loaded (an album's photos count one by one; rows do not).
    pub(crate) fn loaded_message_count(&self) -> usize {
        self.imp().raw_messages.borrow().len()
    }

    pub(crate) fn has_unloaded_newer(&self) -> bool {
        self.imp().has_unloaded_newer.get()
    }

    pub(crate) fn thread_filter(&self) -> i64 {
        self.imp().thread_filter.get()
    }

    pub(crate) fn set_thread_filter(&self, thread_id: i64) {
        let imp = self.imp();
        if imp.thread_filter.replace(thread_id) != thread_id {
            // A page still on its way belongs to the old filter and must not hold up the
            // new one: its answer is dropped, and it no longer owns the loading flag.
            imp.load_generation.set(imp.load_generation.get().wrapping_add(1));
            imp.is_loading.set(false);
            imp.no_older_streak.set(0);
            imp.no_newer_streak.set(0);
            // The window belongs to one topic: trimming a window that mixes topics would
            // drop the newly selected topic's page (it is the newest), and "start reached"
            // or "newer unloaded" knowledge about the old topic says nothing about this one.
            imp.raw_messages.borrow_mut().clear();
            imp.single_item_cache.borrow_mut().clear();
            imp.album_item_cache.borrow_mut().clear();
            imp.reached_start.borrow_mut().clear();
            imp.has_unloaded_newer.set(false);
            self.rebuild_and_emit();
        }
    }

    /// One page of the whole chat (`thread_id` 0) or of a forum topic, from `from_id` on.
    async fn fetch_page(
        chat: &model::Chat,
        thread_id: i64,
        from_id: i64,
        offset: i32,
        limit: i32,
    ) -> Result<Vec<model::Message>, tdlib::types::Error> {
        if thread_id == 0 {
            let client_id = chat.session_().client_().id();
            let tdlib::enums::Messages::Messages(data) =
                tdlib::functions::get_chat_history(chat.id(), from_id, offset, limit, false, client_id)
                    .await?;
            return Ok(data
                .messages
                .into_iter()
                .flatten()
                .map(|td_m| chat.upsert_td_message(td_m))
                .collect());
        }
        let client_id = chat.session_().client_().id();
        let tdlib::enums::Messages::Messages(data) = tdlib::functions::get_forum_topic_history(
            chat.id(),
            thread_id as i32,
            from_id,
            offset,
            limit,
            client_id,
        )
        .await?;
        Ok(data
            .messages
            .into_iter()
            .flatten()
            .map(|td_m| chat.upsert_td_message(td_m))
            .collect())
    }

    /// Tells the model whether the view is scrolled away from the newest message. While it
    /// is, arriving messages never evict the older rows being read; the window is trimmed
    /// once the view is back at the newest message.
    pub(crate) fn set_reading_back(&self, reading_back: bool) {
        let imp = self.imp();
        if imp.reading_back.replace(reading_back) == reading_back || reading_back {
            return;
        }
        if self.trim_cache_around(None) {
            self.rebuild_and_emit();
        }
    }

    /// Returns all currently loaded messages (matching active thread filter if set) in chronological order (oldest -> newest).
    pub(crate) fn all_messages_chronological(&self) -> Vec<model::Message> {
        let filter_tid = self.imp().thread_filter.get();
        let raw = self.imp().raw_messages.borrow();
        let mut out: Vec<model::Message> = raw
            .iter()
            .filter(|m| message_in_thread(filter_tid, m))
            .cloned()
            .collect();
        out.reverse();
        out
    }

    /// Starts a load: marks the model loading and returns the generation that owns the flag.
    fn begin_load(&self) -> u64 {
        let imp = self.imp();
        imp.is_loading.set(true);
        imp.load_generation.get()
    }

    /// Ends a load started with `begin_load`. False when something else took over the
    /// loading state meanwhile (the filter changed): then the answer must be dropped.
    fn finish_load(&self, generation: u64) -> bool {
        let imp = self.imp();
        if imp.load_generation.get() != generation {
            return false;
        }
        imp.is_loading.set(false);
        true
    }

    /// Loads older messages from this chat history (or active forum topic thread).
    pub(crate) async fn load_older_messages(&self, limit: i32) -> Result<bool, ChatHistoryError> {
        let imp = self.imp();

        if imp.is_loading.get() {
            return Err(ChatHistoryError::AlreadyLoading);
        }

        let thread_id = imp.thread_filter.get();
        if thread_id == PENDING_TOPIC || imp.reached_start.borrow().contains(&thread_id) {
            return Ok(false);
        }
        let Some(chat) = imp.chat.upgrade() else {
            return Ok(false);
        };
        HISTORY_PAGE_REQUESTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let oldest_message_id = imp
            .raw_messages
            .borrow()
            .iter()
            .rev()
            .find(|m| message_in_thread(thread_id, m))
            .map(|m| m.id())
            .unwrap_or_default();

        let generation = self.begin_load();

        let result = if thread_id != 0 {
            let client_id = chat.session_().client_().id();
            tdlib::functions::get_forum_topic_history(
                chat.id(),
                thread_id as i32,
                oldest_message_id,
                0,
                limit,
                client_id,
            )
            .await
            .map(|tdlib::enums::Messages::Messages(data)| {
                data.messages
                    .into_iter()
                    .flatten()
                    .map(|td_m| chat.upsert_td_message(td_m))
                    .collect::<Vec<_>>()
            })
        } else {
            chat.get_chat_history(oldest_message_id, limit).await
        };

        if !self.finish_load(generation) {
            return Ok(false);
        }

        let messages = result.map_err(ChatHistoryError::Tdlib)?;

        // TDLib answers from the given message on: a page with nothing older than the oldest
        // loaded message has no more history (twice in a row, as a first answer may be partial).
        let brought_older = page_has_older(oldest_message_id, messages.iter().map(model::Message::id));
        if brought_older {
            imp.no_older_streak.set(0);
        } else {
            let streak = imp.no_older_streak.get().saturating_add(1);
            imp.no_older_streak.set(streak);
            if streak >= EMPTY_PAGES_FOR_START {
                imp.reached_start.borrow_mut().insert(thread_id);
            }
        }
        if messages.is_empty() {
            imp.reached_start.borrow_mut().insert(thread_id);
            return Ok(false);
        }

        self.append(messages);
        Ok(brought_older)
    }

    /// Random-access bidirectional slice load centered on `anchor_message_id` (#445).
    /// Fetches `half_window` newer and `half_window` older messages in one TDLib call without sequential paging.
    /// Returns false, and leaves the loaded messages alone, when that message is gone.
    pub(crate) async fn load_around_message(
        &self,
        anchor_message_id: i64,
        half_window: i32,
    ) -> Result<bool, ChatHistoryError> {
        let imp = self.imp();
        if anchor_message_id == 0 {
            return Ok(false);
        }
        if imp.is_loading.get() {
            return Err(ChatHistoryError::AlreadyLoading);
        }
        let Some(chat) = imp.chat.upgrade() else {
            return Ok(false);
        };
        let thread_id = imp.thread_filter.get();
        if thread_id == PENDING_TOPIC {
            return Ok(false);
        }

        let generation = self.begin_load();
        let hw = half_window.clamp(10, 45);
        let mut slice = Self::fetch_page(&chat, thread_id, anchor_message_id, -hw, hw * 2 + 1).await;

        // Around a message that is gone, TDLib answers with its neighbours.
        let is_anchor = |m: &model::Message| m.id() == anchor_message_id;
        if let Ok(slice) = &mut slice {
            if !slice.iter().any(is_anchor) {
                let anchor = chat.fetch_message(anchor_message_id).await.ok();
                slice.extend(anchor.filter(|m| message_in_thread(thread_id, m)));
            }
        }

        if !self.finish_load(generation) {
            return Ok(false);
        }

        let slice_msgs = slice.map_err(ChatHistoryError::Tdlib)?;
        if !slice_msgs.iter().any(is_anchor) {
            return Ok(false);
        }

        imp.raw_messages.borrow_mut().clear();
        imp.single_item_cache.borrow_mut().clear();
        imp.album_item_cache.borrow_mut().clear();
        imp.reached_start.borrow_mut().clear();
        imp.no_older_streak.set(0);
        for m in slice_msgs {
            self.insert_raw_sorted(m);
        }

        let newest_loaded_id = imp
            .raw_messages
            .borrow()
            .first()
            .map(model::Message::id)
            .unwrap_or(0);
        let chat_latest_id = chat.last_message().map(|m| m.id()).unwrap_or(0);
        imp.has_unloaded_newer
            .set(chat_latest_id > 0 && newest_loaded_id > 0 && newest_loaded_id < chat_latest_id);
        imp.no_newer_streak.set(0);

        self.trim_cache_around(Some(anchor_message_id));
        self.rebuild_and_emit();
        Ok(true)
    }

    /// Loads newer messages when detached on an older history slice (#445).
    pub(crate) async fn load_newer_messages(&self, limit: i32) -> Result<bool, ChatHistoryError> {
        let imp = self.imp();
        if !imp.has_unloaded_newer.get() {
            return Ok(false);
        }
        if imp.is_loading.get() {
            return Err(ChatHistoryError::AlreadyLoading);
        }
        let Some(chat) = imp.chat.upgrade() else {
            return Ok(false);
        };
        HISTORY_PAGE_REQUESTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);

        let thread_id = imp.thread_filter.get();
        if thread_id == PENDING_TOPIC {
            return Ok(false);
        }
        let Some(newest_id) = imp
            .raw_messages
            .borrow()
            .iter()
            .find(|m| message_in_thread(thread_id, m))
            .map(model::Message::id)
        else {
            imp.has_unloaded_newer.set(false);
            return Ok(false);
        };

        let generation = self.begin_load();
        let lim = limit.clamp(10, 40);

        let res = Self::fetch_page(&chat, thread_id, newest_id, -lim, lim + 1).await;
        if !self.finish_load(generation) {
            return Ok(false);
        }

        let page = res.map_err(ChatHistoryError::Tdlib)?;
        let mut added_newer = 0usize;
        for m in page {
            if m.id() > newest_id {
                added_newer += 1;
            }
            self.insert_raw_sorted(m);
        }

        let new_top = imp
            .raw_messages
            .borrow()
            .iter()
            .find(|m| message_in_thread(thread_id, m))
            .map(model::Message::id)
            .unwrap_or(0);
        let chat_latest_id = chat.last_message().map(|m| m.id()).unwrap_or(0);
        // Detached until the newest message is loaded. A page with nothing newer is no proof
        // of that (TDLib may answer partially), so it only counts after repeating.
        if added_newer == 0 {
            let streak = imp.no_newer_streak.get().saturating_add(1);
            imp.no_newer_streak.set(streak);
            if streak >= EMPTY_PAGES_FOR_START {
                imp.has_unloaded_newer.set(false);
            }
        } else {
            imp.no_newer_streak.set(0);
        }
        // The chat's latest message may belong to another topic: inside a topic only the
        // repeated empty page proves the tail is reached.
        if thread_id == 0 && (chat_latest_id == 0 || new_top >= chat_latest_id) {
            imp.has_unloaded_newer.set(false);
        }

        self.trim_cache_around(None);
        self.rebuild_and_emit();
        Ok(added_newer > 0)
    }

    /// Re-attaches the model back to the live latest message tail (#445).
    pub(crate) async fn reset_to_latest(&self) -> Result<(), ChatHistoryError> {
        let imp = self.imp();
        if imp.is_loading.get() {
            return Err(ChatHistoryError::AlreadyLoading);
        }
        let Some(chat) = imp.chat.upgrade() else {
            return Ok(());
        };
        let thread_id = imp.thread_filter.get();
        if thread_id == PENDING_TOPIC {
            return Ok(());
        }
        let generation = self.begin_load();
        let latest = Self::fetch_page(&chat, thread_id, 0, 0, 35).await;
        // A topic chosen meanwhile owns the cache and the loading flag (set_thread_filter reset it).
        if !self.finish_load(generation) {
            return Ok(());
        }

        let msgs = latest.map_err(ChatHistoryError::Tdlib)?;
        imp.has_unloaded_newer.set(false);
        imp.raw_messages.borrow_mut().clear();
        imp.single_item_cache.borrow_mut().clear();
        imp.album_item_cache.borrow_mut().clear();
        imp.reached_start.borrow_mut().clear();
        imp.no_older_streak.set(0);
        for m in msgs {
            self.insert_raw_sorted(m);
        }
        self.trim_cache_around(None);
        self.rebuild_and_emit();
        Ok(())
    }

    /// Keeps the window of loaded messages within its ceiling, dropping the ones farthest
    /// from `preserve_id` (or, with none, the oldest). Returns whether anything was dropped.
    fn trim_cache_around(&self, preserve_id: Option<i64>) -> bool {
        let imp = self.imp();
        let mut raw = imp.raw_messages.borrow_mut();
        let len = raw.len();
        if len <= MAX_CACHED_HISTORY_MESSAGES {
            return false;
        }

        if let Some(anchor) = preserve_id {
            if let Some(pos) = raw.iter().position(|m| m.id() == anchor) {
                let half = MAX_CACHED_HISTORY_MESSAGES / 2;
                let start = pos.saturating_sub(half);
                let end = (start + MAX_CACHED_HISTORY_MESSAGES).min(raw.len());
                if start > 0 {
                    imp.has_unloaded_newer.set(true);
                }
                if end < raw.len() {
                    imp.reached_start.borrow_mut().clear();
                }
                *raw = raw[start..end].to_vec();
            } else {
                raw.truncate(MAX_CACHED_HISTORY_MESSAGES);
                imp.reached_start.borrow_mut().clear();
            }
            return true;
        }

        // Dropping the oldest messages would pull the rows out from under a reader of
        // older history: tolerate a bigger window until the view is back at the bottom.
        if imp.reading_back.get() && len <= MAX_CACHED_HISTORY_MESSAGES_READING_BACK {
            return false;
        }
        raw.truncate(MAX_CACHED_HISTORY_MESSAGES);
        imp.reached_start.borrow_mut().clear();
        true
    }

    /// After an older page: a window over its ceiling drops its newest messages (far from
    /// the rows being read) and is then detached from the live tail, which
    /// `load_newer_messages` re-attaches.
    fn trim_newest_beyond_ceiling(&self) -> bool {
        let imp = self.imp();
        let mut raw = imp.raw_messages.borrow_mut();
        let excess = raw.len().saturating_sub(MAX_CACHED_HISTORY_MESSAGES);
        if excess == 0 {
            return false;
        }
        raw.drain(..excess);
        imp.has_unloaded_newer.set(true);
        imp.no_newer_streak.set(0);
        true
    }

    fn rebuild_and_emit(&self) {
        let imp = self.imp();
        let thread_id = imp.thread_filter.get();
        imp.reply_index.replace(None);

        let filtered: Vec<model::Message> = imp
            .raw_messages
            .borrow()
            .iter()
            .filter(|m| message_in_thread(thread_id, m))
            .cloned()
            .collect();

        // Step 1: Coalesce consecutive album items (newest-first in `filtered`, chronological inside each album)
        let mut msg_items: Vec<model::ChatHistoryItem> = Vec::with_capacity(filtered.len());
        let mut single_cache = imp.single_item_cache.borrow_mut();
        let mut album_cache = imp.album_item_cache.borrow_mut();
        let mut used_single: HashSet<i64> = HashSet::new();
        let mut used_album: HashSet<(i64, Vec<i64>)> = HashSet::new();

        let mut i = 0;
        while i < filtered.len() {
            let first = &filtered[i];
            if is_album_eligible(first) {
                let album_id = first.media_album_id();
                let mut group = vec![first.clone()];
                let mut j = i + 1;
                while j < filtered.len() && group.len() < 10 {
                    let cand = &filtered[j];
                    if is_album_eligible(cand) && cand.media_album_id() == album_id {
                        group.push(cand.clone());
                        j += 1;
                    } else {
                        break;
                    }
                }
                if group.len() >= 2 {
                    // Chronological order inside the mosaic (oldest first -> top-left of grid)
                    group.reverse();
                    let sig: Vec<i64> = group.iter().map(model::Message::id).collect();
                    let key = (album_id, sig);
                    // A cached item over message objects since replaced would show stale rows.
                    let item = match album_cache.get(&key) {
                        Some(item) if item.album_messages() == Some(group.as_slice()) => {
                            item.clone()
                        }
                        _ => {
                            let item = model::ChatHistoryItem::for_album(group);
                            album_cache.insert(key.clone(), item.clone());
                            item
                        }
                    };
                    used_album.insert(key);
                    msg_items.push(item);
                    i = j;
                    continue;
                }
            }
            let item = match single_cache.get(&first.id()) {
                Some(item) if item.message() == Some(first) => item.clone(),
                _ => {
                    let item = model::ChatHistoryItem::for_message(first.clone());
                    single_cache.insert(first.id(), item.clone());
                    item
                }
            };
            used_single.insert(first.id());
            msg_items.push(item);
            i += 1;
        }
        single_cache.retain(|id, _| used_single.contains(id));
        album_cache.retain(|key, _| used_album.contains(key));

        // Step 2: Insert day dividers (remember `msg_items` is newest-first, so divider sits AFTER the oldest item of each day)
        let mut new_list: VecDeque<model::ChatHistoryItem> = VecDeque::with_capacity(msg_items.len() + 8);
        let mut div_cache = imp.divider_cache.borrow_mut();
        let mut used_dividers: HashSet<(i32, i32, i32)> = HashSet::new();

        for idx in 0..msg_items.len() {
            let curr = &msg_items[idx];
            new_list.push_back(curr.clone());

            if let Some(curr_ts) = curr.message_timestamp() {
                let older_ymd = msg_items
                    .get(idx + 1)
                    .and_then(|older| older.message_timestamp())
                    .map(|t| t.ymd());
                let curr_ymd = curr_ts.ymd();
                if Some(curr_ymd) != older_ymd {
                    let div = div_cache
                        .entry(curr_ymd)
                        .or_insert_with(|| model::ChatHistoryItem::for_day_divider(curr_ts))
                        .clone();
                    used_dividers.insert(curr_ymd);
                    new_list.push_back(div);
                }
            }
        }
        div_cache.retain(|ymd, _| used_dividers.contains(ymd));

        drop(single_cache);
        drop(album_cache);
        drop(div_cache);

        // Step 3: Compute bidirectional consecutive same-sender grouping within 300s
        // (`new_list` is newest-first: `idx + 1` is older/above, `idx - 1` is newer/below).
        let mut grouped_older_flags = vec![false; new_list.len()];
        for idx in 0..new_list.len() {
            grouped_older_flags[idx] = if let (Some(curr_msg), Some(older_msg)) = (
                new_list.get(idx).and_then(|it| it.message()),
                new_list.get(idx + 1).and_then(|it| it.message()),
            ) {
                !curr_msg.is_event_line()
                    && !older_msg.is_event_line()
                    && curr_msg.forward_info().is_none()
                    && older_msg.forward_info().is_none()
                    && curr_msg.is_outgoing() == older_msg.is_outgoing()
                    && curr_msg.sender().id() == older_msg.sender().id()
                    && curr_msg.author_signature() == older_msg.author_signature()
                    && (curr_msg.date() - older_msg.date()).abs() <= 300
            } else {
                false
            };
        }

        let mut pending_anim = imp.pending_animate_ids.borrow_mut();
        let mut grouping_changes: Vec<usize> = Vec::new();
        for idx in 0..new_list.len() {
            let older = grouped_older_flags[idx];
            let newer = idx > 0 && grouped_older_flags[idx - 1];
            if let Some(item) = new_list.get(idx) {
                if !pending_anim.is_empty()
                    && item
                        .all_message_ids()
                        .iter()
                        .any(|id| pending_anim.remove(id))
                {
                    item.mark_animate_entrance();
                }
                if item.grouped_with_older() != older || item.grouped_with_newer() != newer {
                    item.set_grouped_with_older(older);
                    item.set_grouped_with_newer(newer);
                    grouping_changes.push(idx);
                }
            }
        }
        pending_anim.clear();
        drop(pending_anim);

        // Step 4: Exact minimal [prefix..old_len-suffix] -> [prefix..new_len-suffix] ListModel diff
        let (pos, removed, added) = {
            let mut old_list = imp.list.borrow_mut();
            let old_len = old_list.len();
            let new_len = new_list.len();
            let min_len = old_len.min(new_len);

            let mut prefix = 0usize;
            while prefix < min_len
                && old_list[prefix] == new_list[prefix]
                && !grouping_changes.contains(&prefix)
            {
                prefix += 1;
            }

            let mut suffix = 0usize;
            while suffix < (min_len - prefix)
                && old_list[old_len - 1 - suffix] == new_list[new_len - 1 - suffix]
                && !grouping_changes.contains(&(new_len - 1 - suffix))
            {
                suffix += 1;
            }

            let removed = old_len - prefix - suffix;
            let added = new_len - prefix - suffix;
            *old_list = new_list;
            (prefix as u32, removed as u32, added as u32)
        };

        if removed > 0 || added > 0 {
            self.upcast_ref::<gio::ListModel>()
                .items_changed(pos, removed, added);
        }
    }

    fn insert_raw_sorted(&self, msg: model::Message) {
        let mut raw = self.imp().raw_messages.borrow_mut();
        let id = msg.id();
        if let Some(existing_pos) = raw.iter().position(|m| m.id() == id) {
            raw[existing_pos] = msg;
            return;
        }
        // Maintain newest-first ordering by (date DESC, id DESC)
        let pos = raw
            .iter()
            .position(|m| (msg.date(), msg.id()) > (m.date(), m.id()))
            .unwrap_or(raw.len());
        raw.insert(pos, msg);
    }

    fn contains_raw(&self, message_id: i64) -> bool {
        self.imp()
            .raw_messages
            .borrow()
            .iter()
            .any(|m| m.id() == message_id)
    }

    /// Swaps a sent message's pending copy for the server's confirmed one in a single
    /// list update, so the row stays put and its entrance carries on instead of
    /// replaying. Returns false when the pending copy is not loaded here.
    fn replace_message(&self, old_id: i64, message: model::Message) -> bool {
        {
            let mut raw = self.imp().raw_messages.borrow_mut();
            let Some(pos) = raw.iter().position(|m| m.id() == old_id) else {
                return false;
            };
            raw.remove(pos);
        }
        self.imp().single_item_cache.borrow_mut().remove(&old_id);
        let new_key = crate::ui::motion::entrance_key(&message);
        crate::ui::motion::carry_entrance((new_key.0, new_key.1, old_id), new_key);
        self.insert_raw_sorted(message);
        self.rebuild_and_emit();
        true
    }

    fn push_front(&self, message: model::Message) {
        let msg_id = message.id();
        {
            let mut pending = self.imp().pending_animate_ids.borrow_mut();
            if pending.len() >= 16 {
                pending.clear();
            }
            pending.insert(msg_id);
        }
        self.insert_raw_sorted(message);
        self.trim_cache_around(None);
        self.rebuild_and_emit();
    }

    fn append(&self, messages: Vec<model::Message>) {
        {
            let mut raw = self.imp().raw_messages.borrow_mut();
            raw.reserve(messages.len());
        }
        for message in messages {
            self.insert_raw_sorted(message);
        }
        self.trim_newest_beyond_ceiling();
        self.rebuild_and_emit();
    }

    fn remove(&self, message: model::Message) {
        let target_id = message.id();
        let removed_any = {
            let mut raw = self.imp().raw_messages.borrow_mut();
            let before = raw.len();
            raw.retain(|m| m.id() != target_id);
            raw.len() != before
        };
        self.imp().single_item_cache.borrow_mut().remove(&target_id);
        if removed_any {
            self.rebuild_and_emit();
        }
    }

    /// Collects all loaded messages in this chat that reply directly or transitively
    /// to `root_message_id`, returned in chronological (oldest-first) order.
    pub(crate) fn reply_chain_for(&self, root_message_id: i64) -> Vec<model::Message> {
        let imp = self.imp();
        let raw = imp.raw_messages.borrow();
        let mut index = imp.reply_index.borrow_mut();
        let index = index.get_or_insert_with(|| {
            let chat_id = imp.chat.upgrade().map_or(0, |c| c.id());
            build_reply_index(
                raw.iter().enumerate().map(|(pos, msg)| {
                    let parent_id = msg.reply_to().and_then(|r| match r.0 {
                        tdlib::enums::MessageReplyTo::Message(ref m)
                            if m.chat_id == chat_id && m.message_id != 0 =>
                        {
                            Some(m.message_id)
                        }
                        _ => None,
                    });
                    (msg.id(), parent_id, pos)
                }),
            )
        });
        let mut positions: Vec<usize> = collect_reply_chain_ids(root_message_id, &index.children)
            .into_iter()
            .filter_map(|id| index.position.get(&id).copied())
            .collect();
        // `raw` is newest first.
        positions.sort_unstable_by(|a, b| b.cmp(a));
        positions
            .into_iter()
            .filter_map(|pos| raw.get(pos).cloned())
            .collect()
    }

    /// Returns a compact summary (ids, up to 3 unique repliers, latest single-line snippet,
    /// and latest timestamp) for loaded local replies to `root_message_id`.
    pub(crate) fn reply_summary_for(&self, root_message_id: i64) -> Option<LocalReplySummary> {
        let chain = self.reply_chain_for(root_message_id);
        if chain.is_empty() {
            return None;
        }
        let mut repliers: Vec<model::MessageSender> = Vec::new();
        let mut seen_keys: HashSet<(u8, i64)> = HashSet::new();
        for msg in &chain {
            let sender = msg.sender();
            let key = match &sender {
                model::MessageSender::User(u) => (0u8, u.id()),
                model::MessageSender::Chat(c) => (1u8, c.id()),
            };
            if seen_keys.insert(key) {
                repliers.push(sender);
                if repliers.len() >= 3 {
                    break;
                }
            }
        }
        let latest = chain.last()?;
        let latest_preview = crate::strings::message_content(latest)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        Some(LocalReplySummary {
            ids: chain.iter().map(model::Message::id).collect(),
            repliers,
            latest_preview,
            latest_date: latest.date(),
        })
    }
}

#[derive(Clone, Debug)]
pub(crate) struct LocalReplySummary {
    pub(crate) ids: Vec<i64>,
    pub(crate) repliers: Vec<model::MessageSender>,
    pub(crate) latest_preview: String,
    pub(crate) latest_date: i32,
}

/// Whether a page of history (TDLib answers from the given message on) holds anything
/// older than `oldest_loaded` (0 = nothing loaded yet).
fn page_has_older(oldest_loaded: i64, mut ids: impl Iterator<Item = i64>) -> bool {
    oldest_loaded == 0 || ids.any(|id| id < oldest_loaded)
}

/// Builds the reply index from `(message_id, reply_to_message_id, position)` triples.
fn build_reply_index(messages: impl Iterator<Item = (i64, Option<i64>, usize)>) -> ReplyIndex {
    let mut index = ReplyIndex::default();
    for (id, parent, pos) in messages {
        index.position.insert(id, pos);
        if let Some(parent) = parent {
            index.children.entry(parent).or_default().push(id);
        }
    }
    index
}

/// Ids of all messages that directly or transitively reply to `root_id` (unordered).
fn collect_reply_chain_ids(root_id: i64, children: &HashMap<i64, Vec<i64>>) -> Vec<i64> {
    if root_id == 0 {
        return Vec::new();
    }
    let mut seen = HashSet::new();
    seen.insert(root_id);
    let mut result = Vec::new();
    let mut queue = VecDeque::from([root_id]);
    while let Some(id) = queue.pop_front() {
        for &child in children.get(&id).into_iter().flatten() {
            if seen.insert(child) {
                result.push(child);
                queue.push_back(child);
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thread_filter_matches_topics_and_general() {
        // Filter 0 is the whole chat.
        assert!(in_thread(0, 0));
        assert!(in_thread(0, 42));
        // A topic, General too, shows its own messages only.
        assert!(in_thread(GENERAL_FORUM_TOPIC_ID, GENERAL_FORUM_TOPIC_ID));
        assert!(!in_thread(GENERAL_FORUM_TOPIC_ID, 42));
        assert!(in_thread(42, 42));
        assert!(!in_thread(42, GENERAL_FORUM_TOPIC_ID));
        assert!(!in_thread(42, 0));
        // The pending sentinel matches nothing.
        assert!(!in_thread(PENDING_TOPIC, 0));
        assert!(!in_thread(PENDING_TOPIC, 42));
    }

    #[test]
    fn reply_chain_collects_direct_and_transitive_replies() {
        // (id, replies to); position is irrelevant here.
        let msgs = [
            (10, None),
            (11, Some(10)),
            (12, None),
            (13, Some(11)),
            (14, Some(12)),
            (15, Some(10)),
            (16, Some(13)),
        ];
        let index = build_reply_index(msgs.iter().enumerate().map(|(i, &(id, p))| (id, p, i)));
        let sorted = |root| {
            let mut ids = collect_reply_chain_ids(root, &index.children);
            ids.sort_unstable();
            ids
        };
        assert_eq!(sorted(10), vec![11, 13, 15, 16]);
        assert_eq!(sorted(12), vec![14]);
        assert_eq!(sorted(16), Vec::<i64>::new());
        assert_eq!(sorted(0), Vec::<i64>::new());
        assert_eq!(index.position[&13], 3);
    }

    #[test]
    fn a_page_of_only_the_oldest_loaded_message_has_nothing_older() {
        assert!(page_has_older(0, std::iter::empty()));
        assert!(page_has_older(500, [500, 400, 300].into_iter()));
        assert!(!page_has_older(500, [500].into_iter()));
        assert!(!page_has_older(500, std::iter::empty()));
    }

    #[test]
    fn reply_cycles_terminate() {
        let index = build_reply_index([(1, Some(2), 0), (2, Some(1), 1)].into_iter());
        let mut ids = collect_reply_chain_ids(1, &index.children);
        ids.sort_unstable();
        assert_eq!(ids, vec![2]);
    }
}
