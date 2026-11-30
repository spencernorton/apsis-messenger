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
            let obj = self.obj();

            match pspec.name() {
                "chat" => obj.chat().to_value(),
                _ => unimplemented!(),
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

impl ChatHistoryModel {
    pub(crate) fn new(chat: &model::Chat) -> Self {
        let obj: ChatHistoryModel = glib::Object::new();

        obj.imp().chat.set(Some(chat));

        chat.connect_new_message(clone!(@weak obj => move |_, message| {
            // Do not create a timeline discontinuity if detached on an old slice (#445)
            if !obj.has_unloaded_newer() {
                obj.push_front(message);
            }
        }));
        chat.connect_deleted_message(clone!(@weak obj => move |_, message| {
            obj.remove(message);
        }));

        obj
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
            // A page still on its way belongs to the old filter and must not hold up the new one.
            imp.is_loading.set(false);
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

    /// Loads older messages from this chat history (or active forum topic thread).
    pub(crate) async fn load_older_messages(&self, limit: i32) -> Result<bool, ChatHistoryError> {
        let imp = self.imp();

        if imp.is_loading.get() {
            return Err(ChatHistoryError::AlreadyLoading);
        }

        let thread_id = imp.thread_filter.get();
        if thread_id == PENDING_TOPIC {
            return Ok(false);
        }
        let oldest_message_id = imp
            .raw_messages
            .borrow()
            .iter()
            .rev()
            .find(|m| message_in_thread(thread_id, m))
            .map(|m| m.id())
            .unwrap_or_default();

        imp.is_loading.set(true);

        let chat = self.chat();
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

        imp.is_loading.set(false);

        let messages = result.map_err(ChatHistoryError::Tdlib)?;

        if messages.is_empty() {
            return Ok(false);
        }

        self.append(messages);
        Ok(true)
    }

    /// Random-access bidirectional slice load centered on `anchor_message_id` (#445).
    /// Fetches `half_window` newer and `half_window` older messages in one TDLib call without sequential paging.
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

        imp.is_loading.set(true);
        let chat = self.chat();
        let client_id = chat.session_().client_().id();
        let hw = half_window.clamp(10, 45);

        let slice_res = tdlib::functions::get_chat_history(
            chat.id(),
            anchor_message_id,
            -hw,
            hw * 2 + 1,
            false,
            client_id,
        )
        .await;

        let mut slice_msgs: Vec<model::Message> = match slice_res {
            Ok(tdlib::enums::Messages::Messages(data)) => data
                .messages
                .into_iter()
                .flatten()
                .map(|td_m| chat.upsert_td_message(td_m))
                .collect(),
            Err(e) => {
                imp.is_loading.set(false);
                return Err(ChatHistoryError::Tdlib(e));
            }
        };

        if !slice_msgs.iter().any(|m| m.id() == anchor_message_id) {
            if let Ok(anchor_msg) = chat.fetch_message(anchor_message_id).await {
                slice_msgs.push(anchor_msg);
            }
        }

        imp.is_loading.set(false);

        if slice_msgs.is_empty() {
            return Ok(false);
        }

        {
            let mut raw = imp.raw_messages.borrow_mut();
            raw.clear();
        }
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

        let Some(newest_id) = imp.raw_messages.borrow().first().map(model::Message::id) else {
            imp.has_unloaded_newer.set(false);
            return Ok(false);
        };

        imp.is_loading.set(true);
        let chat = self.chat();
        let client_id = chat.session_().client_().id();
        let lim = limit.clamp(10, 40);

        let res = tdlib::functions::get_chat_history(
            chat.id(),
            newest_id,
            -lim,
            lim + 1,
            false,
            client_id,
        )
        .await;
        imp.is_loading.set(false);

        let tdlib::enums::Messages::Messages(data) = res.map_err(ChatHistoryError::Tdlib)?;
        let mut added_newer = 0usize;
        for td_m in data.messages.into_iter().flatten() {
            if td_m.id > newest_id {
                added_newer += 1;
            }
            let m = chat.upsert_td_message(td_m);
            self.insert_raw_sorted(m);
        }

        let new_top = imp
            .raw_messages
            .borrow()
            .first()
            .map(model::Message::id)
            .unwrap_or(0);
        let chat_latest_id = chat.last_message().map(|m| m.id()).unwrap_or(0);
        if added_newer == 0 || (chat_latest_id > 0 && new_top >= chat_latest_id) {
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
        imp.is_loading.set(true);
        let filter = imp.thread_filter.get();
        let chat = self.chat();
        let latest = chat.get_chat_history(0, 35).await;
        // A topic chosen meanwhile owns the cache and the loading flag (set_thread_filter reset it).
        if imp.thread_filter.get() != filter {
            return Ok(());
        }
        imp.is_loading.set(false);

        let msgs = latest.map_err(ChatHistoryError::Tdlib)?;
        imp.has_unloaded_newer.set(false);
        {
            let mut raw = imp.raw_messages.borrow_mut();
            raw.clear();
        }
        for m in msgs {
            self.insert_raw_sorted(m);
        }
        self.trim_cache_around(None);
        self.rebuild_and_emit();
        Ok(())
    }

    fn trim_cache_around(&self, preserve_id: Option<i64>) {
        let imp = self.imp();
        let mut raw = imp.raw_messages.borrow_mut();
        if raw.len() <= MAX_CACHED_HISTORY_MESSAGES {
            return;
        }

        if let Some(anchor) = preserve_id {
            if let Some(pos) = raw.iter().position(|m| m.id() == anchor) {
                let half = MAX_CACHED_HISTORY_MESSAGES / 2;
                let start = pos.saturating_sub(half);
                let end = (start + MAX_CACHED_HISTORY_MESSAGES).min(raw.len());
                if start > 0 {
                    imp.has_unloaded_newer.set(true);
                }
                *raw = raw[start..end].to_vec();
            } else {
                raw.truncate(MAX_CACHED_HISTORY_MESSAGES);
            }
        } else if !imp.has_unloaded_newer.get() {
            // At live tail: drop oldest items beyond MAX_CACHED_HISTORY_MESSAGES
            raw.truncate(MAX_CACHED_HISTORY_MESSAGES);
        } else {
            // Moving toward newer while detached: drop oldest tail items
            raw.truncate(MAX_CACHED_HISTORY_MESSAGES);
        }

        let live_ids: HashSet<i64> = raw.iter().map(model::Message::id).collect();
        drop(raw);
        imp.single_item_cache
            .borrow_mut()
            .retain(|id, _| live_ids.contains(id));
        imp.album_item_cache
            .borrow_mut()
            .retain(|(_, ids), _| ids.iter().any(|id| live_ids.contains(id)));
    }

    fn rebuild_and_emit(&self) {
        let imp = self.imp();
        let thread_id = imp.thread_filter.get();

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
                    let item = album_cache
                        .entry((album_id, sig))
                        .or_insert_with(|| model::ChatHistoryItem::for_album(group))
                        .clone();
                    msg_items.push(item);
                    i = j;
                    continue;
                }
            }
            let item = single_cache
                .entry(first.id())
                .or_insert_with(|| model::ChatHistoryItem::for_message(first.clone()))
                .clone();
            msg_items.push(item);
            i += 1;
        }

        // Step 2: Insert day dividers (remember `msg_items` is newest-first, so divider sits AFTER the oldest item of each day)
        let mut new_list: VecDeque<model::ChatHistoryItem> = VecDeque::with_capacity(msg_items.len() + 8);
        let mut div_cache = imp.divider_cache.borrow_mut();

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
                    new_list.push_back(div);
                }
            }
        }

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

    pub(crate) fn chat(&self) -> model::Chat {
        self.imp().chat.upgrade().unwrap()
    }

    /// Collects all loaded messages in this chat that reply directly or transitively
    /// to `root_message_id`, returned in chronological (oldest-first) order.
    pub(crate) fn reply_chain_for(&self, root_message_id: i64) -> Vec<model::Message> {
        let chat_id = self.chat().id();
        let raw = self.imp().raw_messages.borrow();
        let pairs: Vec<(i64, Option<i64>)> = raw
            .iter()
            .rev()
            .map(|msg| {
                let parent_id = msg.reply_to().and_then(|r| match r.0 {
                    tdlib::enums::MessageReplyTo::Message(ref m)
                        if m.chat_id == chat_id && m.message_id != 0 =>
                    {
                        Some(m.message_id)
                    }
                    _ => None,
                });
                (msg.id(), parent_id)
            })
            .collect();
        let chain_ids: HashSet<i64> = collect_reply_chain_ids(root_message_id, &pairs)
            .into_iter()
            .collect();
        raw.iter()
            .rev()
            .filter(|m| chain_ids.contains(&m.id()))
            .cloned()
            .collect()
    }

    /// Returns a compact summary (count, up to 3 unique repliers, latest single-line snippet,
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
            count: chain.len() as u32,
            repliers,
            latest_preview,
            latest_date: latest.date(),
        })
    }
}

#[derive(Clone, Debug)]
pub(crate) struct LocalReplySummary {
    pub(crate) count: u32,
    pub(crate) repliers: Vec<model::MessageSender>,
    pub(crate) latest_preview: String,
    pub(crate) latest_date: i32,
}

/// Given chronological `(message_id, reply_to_message_id)` pairs, returns IDs of all
/// messages that directly or transitively reply to `root_id`, preserving chronological order.
fn collect_reply_chain_ids(root_id: i64, chronological_pairs: &[(i64, Option<i64>)]) -> Vec<i64> {
    if root_id == 0 {
        return Vec::new();
    }
    let mut in_chain = HashSet::new();
    in_chain.insert(root_id);
    let mut result = Vec::new();
    for &(id, parent) in chronological_pairs {
        if id == root_id {
            continue;
        }
        if parent.is_some_and(|p| in_chain.contains(&p)) {
            in_chain.insert(id);
            result.push(id);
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
    fn reply_chain_collects_direct_and_transitive_replies_in_order() {
        let pairs = [
            (10, None),
            (11, Some(10)),
            (12, None),
            (13, Some(11)),
            (14, Some(12)),
            (15, Some(10)),
            (16, Some(13)),
        ];
        assert_eq!(collect_reply_chain_ids(10, &pairs), vec![11, 13, 15, 16]);
        assert_eq!(collect_reply_chain_ids(12, &pairs), vec![14]);
        assert_eq!(collect_reply_chain_ids(16, &pairs), Vec::<i64>::new());
    }
}
