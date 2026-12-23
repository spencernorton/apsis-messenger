use std::cell::Cell;
use std::cell::OnceCell;
use std::cell::RefCell;
use std::collections::HashMap;
use std::collections::HashSet;
use std::sync::OnceLock;

use glib::clone;
use glib::subclass::Signal;
use glib::Properties;
use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;

use crate::model;
use crate::types::ChatId;
use crate::types::MessageId;

/// Messages the chat keeps cached before it lets go of unreferenced old ones, while its
/// history is on screen...
const MAX_CACHED_MESSAGES: usize = 2000;
/// ...and while it is not: enough for reply previews and the chat list, without holding
/// every message a busy group receives while it sits in the background. Opening the chat
/// loads its history from TDLib's database again.
const MAX_CACHED_MESSAGES_CLOSED: usize = 200;

/// The cached messages `Chat::trim_message_cache` drops, oldest first. `entries` are
/// `(id, held elsewhere, outgoing)`: held messages, the pinned and the last one always stay.
fn messages_to_evict(
    entries: &[(i64, bool, bool)],
    history_open: bool,
    pinned: MessageId,
    last: Option<MessageId>,
) -> Vec<i64> {
    let len = entries.len();
    let (limit, outgoing_too) = if len > MAX_CACHED_MESSAGES {
        (MAX_CACHED_MESSAGES, true)
    } else if !history_open && len > MAX_CACHED_MESSAGES_CLOSED {
        (MAX_CACHED_MESSAGES_CLOSED, false)
    } else {
        return Vec::new();
    };
    let mut evictable: Vec<i64> = entries
        .iter()
        .filter(|(id, held, outgoing)| {
            !held && *id != pinned && Some(*id) != last && (outgoing_too || !outgoing)
        })
        .map(|(id, _, _)| *id)
        .collect();
    evictable.sort_unstable();
    evictable.truncate(len - limit * 3 / 4);
    evictable
}

#[derive(Clone, Debug, glib::Boxed)]
#[boxed_type(name = "ChatType")]
pub(crate) enum ChatType {
    Private(model::User),
    BasicGroup(model::BasicGroup),
    Supergroup(model::Supergroup),
    Secret(model::SecretChat),
}

impl ChatType {
    pub(crate) fn from_td_object(
        _type: &tdlib::enums::ChatType,
        session: &model::ClientStateSession,
    ) -> Self {
        use tdlib::enums::ChatType::*;

        match _type {
            Private(data) => {
                let user = session.user(data.user_id);
                Self::Private(user)
            }
            BasicGroup(data) => {
                let basic_group = session.basic_group(data.basic_group_id);
                Self::BasicGroup(basic_group)
            }
            Supergroup(data) => {
                let supergroup = session.supergroup(data.supergroup_id);
                Self::Supergroup(supergroup)
            }
            Secret(data) => {
                let secret_chat = session.secret_chat(data.secret_chat_id);
                Self::Secret(secret_chat)
            }
        }
    }

    pub(crate) fn user(&self) -> Option<model::User> {
        Some(match self {
            ChatType::Private(user) => user.to_owned(),
            ChatType::Secret(secret_chat) => secret_chat.user_(),
            _ => return None,
        })
    }

    pub(crate) fn basic_group(&self) -> Option<&model::BasicGroup> {
        Some(match self {
            ChatType::BasicGroup(basic_group) => basic_group,
            _ => return None,
        })
    }

    pub(crate) fn supergroup(&self) -> Option<&model::Supergroup> {
        Some(match self {
            ChatType::Supergroup(supergroup) => supergroup,
            _ => return None,
        })
    }
}

mod imp {
    use super::*;

    #[derive(Debug, Properties, Default)]
    #[properties(wrapper_type = super::Chat)]
    pub(crate) struct Chat {
        pub(super) messages: RefCell<HashMap<i64, model::Message>>,
        /// Chat histories showing this chat (`open_history` / `close_history`).
        pub(super) open_histories: Cell<u32>,
        /// Ids TDLib said do not exist (a reply to a deleted message): asked for once.
        pub(super) missing_messages: RefCell<HashSet<i64>>,
        pub(super) admin_titles: RefCell<HashMap<i64, String>>,
        pub(super) admins_loaded: Cell<bool>,
        pub(super) admins_fetching: Cell<bool>,
        pub(super) admins_last_attempt: Cell<Option<std::time::Instant>>,
        pub(super) tracked_pinned_message_id: Cell<MessageId>,
        /// The pending id a confirmed sent message replaces, while its
        /// `deleted-message` / `new-message` pair is emitted (0 otherwise).
        pub(super) replacing_message_id: Cell<MessageId>,
        /// TDLib's `(can_be_deleted_only_for_self, can_be_deleted_for_all_users)` as
        /// the chat arrived; TDLib sends no update for them, so callers re-read with
        /// `getChat` and fall back to these.
        pub(super) deletion_flags: Cell<(bool, bool)>,
        #[property(get, set, construct_only)]
        pub(super) session: glib::WeakRef<model::ClientStateSession>,
        #[property(get, set, construct_only)]
        pub(super) id: Cell<ChatId>,
        #[property(get, set, construct_only)]
        pub(super) chat_type: OnceCell<ChatType>,
        #[property(get)]
        pub(super) block_list: RefCell<Option<model::BoxedBlockList>>,
        #[property(get)]
        pub(super) title: RefCell<String>,
        #[property(get)]
        pub(super) avatar: RefCell<Option<model::Avatar>>,
        #[property(get)]
        pub(super) last_read_inbox_message_id: Cell<MessageId>,
        #[property(get)]
        pub(super) last_read_outbox_message_id: Cell<MessageId>,
        #[property(get)]
        pub(super) is_marked_as_unread: Cell<bool>,
        /// The chat restricts saving content: nothing may be saved, copied or forwarded.
        #[property(get)]
        pub(super) has_protected_content: Cell<bool>,
        #[property(get)]
        pub(super) last_message: RefCell<Option<model::Message>>,
        #[property(get)]
        pub(super) unread_mention_count: Cell<i32>,
        #[property(get)]
        pub(super) unread_count: Cell<i32>,
        #[property(get)]
        pub(super) draft_message: RefCell<Option<model::BoxedDraftMessage>>,
        #[property(get)]
        pub(super) notification_settings: RefCell<model::BoxedChatNotificationSettings>,
        #[property(get = Self::actions)]
        pub(super) actions: OnceCell<model::ChatActionList>,
        #[property(get)]
        pub(super) permissions: RefCell<model::BoxedChatPermissions>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Chat {
        const NAME: &'static str = "Chat";
        type Type = super::Chat;
    }

    impl ObjectImpl for Chat {
        fn signals() -> &'static [Signal] {
            static SIGNALS: OnceLock<Vec<Signal>> = OnceLock::new();
            SIGNALS.get_or_init(|| {
                vec![
                    Signal::builder("new-message")
                        .param_types([model::Message::static_type()])
                        .build(),
                    Signal::builder("deleted-message")
                        .param_types([model::Message::static_type()])
                        .build(),
                    // The server refused a message; the text says why.
                    Signal::builder("send-failed")
                        .param_types([String::static_type()])
                        .build(),
                    // TDLib's deletion flags were re-read and differ (menus recompute).
                    Signal::builder("deletion-flags-changed").build(),
                    Signal::builder("pinned-message-changed").build(),
                    Signal::builder("administrators-changed").build(),
                ]
            })
        }

        fn properties() -> &'static [glib::ParamSpec] {
            Self::derived_properties()
        }

        fn set_property(&self, id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
            self.derived_set_property(id, value, pspec)
        }

        fn property(&self, id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            self.derived_property(id, pspec)
        }
    }

    impl Chat {
        pub(crate) fn actions(&self) -> model::ChatActionList {
            self.actions
                .get_or_init(|| model::ChatActionList::from(&*self.obj()))
                .to_owned()
        }
    }
}

glib::wrapper! {
    pub(crate) struct Chat(ObjectSubclass<imp::Chat>);
}

impl Chat {
    pub(crate) fn new(session: &model::ClientStateSession, td_chat: tdlib::types::Chat) -> Self {
        let obj: Self = glib::Object::builder()
            .property("session", session)
            .property("id", td_chat.id)
            .property(
                "chat-type",
                ChatType::from_td_object(&td_chat.r#type, session),
            )
            .build();

        let imp = obj.imp();

        imp.deletion_flags.set((
            td_chat.can_be_deleted_only_for_self,
            td_chat.can_be_deleted_for_all_users,
        ));
        imp.block_list
            .replace(td_chat.block_list.map(model::BoxedBlockList));
        imp.title.replace(td_chat.title);
        imp.avatar.replace(td_chat.photo.map(model::Avatar::from));
        imp.last_read_inbox_message_id
            .set(td_chat.last_read_inbox_message_id);
        imp.last_read_outbox_message_id
            .set(td_chat.last_read_outbox_message_id);
        imp.is_marked_as_unread.set(td_chat.is_marked_as_unread);
        imp.has_protected_content.set(td_chat.has_protected_content);
        imp.last_message.replace(
            td_chat
                .last_message
                .map(|message| model::Message::new(&obj, message)),
        );
        imp.unread_mention_count.set(td_chat.unread_mention_count);
        imp.unread_count.set(td_chat.unread_count);
        imp.draft_message
            .replace(td_chat.draft_message.map(model::BoxedDraftMessage));
        imp.notification_settings
            .replace(model::BoxedChatNotificationSettings(
                td_chat.notification_settings,
            ));
        imp.permissions
            .replace(model::BoxedChatPermissions(td_chat.permissions));

        obj
    }

    pub(crate) fn handle_update(&self, update: tdlib::enums::Update) {
        use tdlib::enums::Update::*;

        let imp = self.imp();

        match update {
            ChatAction(update) => {
                self.actions().handle_update(update);
                // TODO: Remove this at some point. Widgets should use the `items-changed` signal
                // for updating their state in the future.
                self.notify_actions();
            }
            ChatDraftMessage(update) => {
                self.set_draft_message(update.draft_message.map(model::BoxedDraftMessage));
            }
            ChatBlockList(update) => {
                self.set_block_list(update.block_list.map(model::BoxedBlockList))
            }
            ChatIsMarkedAsUnread(update) => self.set_marked_as_unread(update.is_marked_as_unread),
            ChatHasProtectedContent(update) => {
                self.set_has_protected_content(update.has_protected_content)
            }
            ChatLastMessage(update) => {
                self.set_last_message(update.last_message.map(|m| model::Message::new(self, m)));
            }
            ChatNotificationSettings(update) => {
                self.set_notification_settings(model::BoxedChatNotificationSettings(
                    update.notification_settings,
                ));
            }
            ChatPermissions(update) => {
                self.set_permissions(model::BoxedChatPermissions(update.permissions))
            }
            ChatPhoto(update) => self.set_avatar(update.photo.map(Into::into)),
            ChatReadInbox(update) => {
                self.set_last_read_inbox_message_id(update.last_read_inbox_message_id);
                self.set_unread_count(update.unread_count);
            }
            ChatReadOutbox(update) => {
                self.set_last_read_outbox_message_id(update.last_read_outbox_message_id);
            }
            ChatTitle(update) => self.set_title(update.title),
            ChatUnreadMentionCount(update) => {
                self.set_unread_mention_count(update.unread_mention_count)
            }
            DeleteMessages(data) => {
                // FIXME: This should be removed after we notify opened and closed chats to TDLib
                // See discussion here: https://t.me/tdlibchat/65304
                if !data.from_cache {
                    let tracked_pin = imp.tracked_pinned_message_id.get();
                    let mut deleted_pinned =
                        tracked_pin != 0 && data.message_ids.contains(&tracked_pin);
                    let mut messages = imp.messages.borrow_mut();
                    let deleted_messages: Vec<model::Message> = data
                        .message_ids
                        .into_iter()
                        .filter_map(|id| messages.remove(&id))
                        .collect();

                    drop(messages);
                    for message in deleted_messages {
                        if message.is_pinned() {
                            deleted_pinned = true;
                        }
                        self.emit_by_name::<()>("deleted-message", &[&message]);
                    }
                    if deleted_pinned {
                        self.emit_by_name::<()>("pinned-message-changed", &[]);
                    }
                }
            }
            AnimatedEmojiMessageClicked(ref data) => {
                if let Some(message) = self.message(data.message_id) {
                    message.handle_update(update);
                }
            }
            MessageContentOpened(ref data) => {
                if let Some(message) = self.message(data.message_id) {
                    message.handle_update(update);
                }
            }
            MessageContent(ref data) => {
                if let Some(message) = self.message(data.message_id) {
                    message.handle_update(update);
                }
            }
            MessageEdited(ref data) => {
                if let Some(message) = self.message(data.message_id) {
                    message.handle_update(update);
                }
            }
            MessageIsPinned(ref data) => {
                if let Some(message) = self.message(data.message_id) {
                    message.handle_update(update);
                }
                self.emit_by_name::<()>("pinned-message-changed", &[]);
            }
            MessageInteractionInfo(ref data) => {
                if let Some(message) = self.message(data.message_id) {
                    message.handle_update(update);
                }
            }
            MessageSendSucceeded(data) => self.replace_pending(data.old_message_id, data.message),
            MessageSendFailed(data) => {
                self.replace_pending(data.old_message_id, data.message);
                self.emit_by_name::<()>("send-failed", &[&data.error.message]);
            }
            // A scheduled message has no date yet. The composer lists those on their own.
            NewMessage(data) if data.message.scheduling_state.is_some() => {}
            NewMessage(data) => {
                let is_pin_event = matches!(
                    data.message.content,
                    tdlib::enums::MessageContent::MessagePinMessage(_)
                );
                let message_id = data.message.id;
                self.trim_message_cache();
                let message = model::Message::new(self, data.message);
                imp.messages
                    .borrow_mut()
                    .insert(message_id, message.clone());

                self.emit_by_name::<()>("new-message", &[&message]);
                if is_pin_event {
                    self.emit_by_name::<()>("pinned-message-changed", &[]);
                }
            }
            MessageMentionRead(update) => {
                self.set_unread_mention_count(update.unread_mention_count)
            }
            _ => {}
        }
    }

    /// Puts `message`, sent or refused by the server, in the place of the pending one.
    fn replace_pending(&self, old_message_id: MessageId, message: tdlib::types::Message) {
        let imp = self.imp();
        let old_message = imp.messages.borrow_mut().remove(&old_message_id);
        if message.scheduling_state.is_some() {
            // It was scheduled instead of sent: not part of the history yet.
            if let Some(old_message) = old_message {
                self.emit_by_name::<()>("deleted-message", &[&old_message]);
            }
            return;
        }
        let message = model::Message::new(self, message);
        imp.messages.borrow_mut().insert(message.id(), message.clone());

        // Listeners that keep a list (the chat history) swap the pending message for the
        // new one in place instead of removing and re-adding it.
        imp.replacing_message_id.set(old_message_id);
        if let Some(old_message) = old_message {
            self.emit_by_name::<()>("deleted-message", &[&old_message]);
        }
        self.emit_by_name::<()>("new-message", &[&message]);
        imp.replacing_message_id.set(0);
    }

    /// `(can_be_deleted_only_for_self, can_be_deleted_for_all_users)` as last known.
    pub(crate) fn deletion_flags(&self) -> (bool, bool) {
        self.imp().deletion_flags.get()
    }

    pub(crate) fn set_deletion_flags(&self, flags: (bool, bool)) {
        if self.imp().deletion_flags.replace(flags) != flags {
            self.emit_by_name::<()>("deletion-flags-changed", &[]);
        }
    }

    pub(crate) fn connect_deletion_flags_changed<F: Fn(&Self) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("deletion-flags-changed", true, move |values| {
            f(&values[0].get::<Self>().unwrap());
            None
        })
    }

    /// While a sent or refused message is announced: the pending id it replaces.
    pub(crate) fn replacing_message_id(&self) -> MessageId {
        self.imp().replacing_message_id.get()
    }

    pub(crate) fn session_(&self) -> model::ClientStateSession {
        self.session().unwrap()
    }

    pub(crate) fn is_blocked(&self) -> bool {
        matches!(
            self.block_list(),
            Some(model::BoxedBlockList(tdlib::enums::BlockList::Main))
        )
    }

    fn set_block_list(&self, block_list: Option<model::BoxedBlockList>) {
        if self.block_list() == block_list {
            return;
        }
        self.imp().block_list.replace(block_list);
        self.notify_block_list();
    }

    fn set_title(&self, title: String) {
        if self.title() == title {
            return;
        }
        self.imp().title.replace(title);
        self.notify_title();
    }

    fn set_avatar(&self, avatar: Option<model::Avatar>) {
        if self.avatar() == avatar {
            return;
        }
        self.imp().avatar.replace(avatar);
        self.notify_avatar();
    }

    fn set_last_read_inbox_message_id(&self, id: MessageId) {
        if self.last_read_inbox_message_id() == id {
            return;
        }
        self.imp().last_read_inbox_message_id.set(id);
        self.notify_last_read_inbox_message_id();
    }

    fn set_last_read_outbox_message_id(&self, id: MessageId) {
        if self.last_read_outbox_message_id() == id {
            return;
        }
        self.imp().last_read_outbox_message_id.set(id);
        self.notify_last_read_outbox_message_id();
    }

    fn set_has_protected_content(&self, has_protected_content: bool) {
        if self.has_protected_content() == has_protected_content {
            return;
        }
        self.imp().has_protected_content.set(has_protected_content);
        self.notify_has_protected_content();
    }

    fn set_marked_as_unread(&self, is_marked_as_unread: bool) {
        if self.is_marked_as_unread() == is_marked_as_unread {
            return;
        }
        self.imp().is_marked_as_unread.set(is_marked_as_unread);
        self.notify_is_marked_as_unread();
    }

    fn set_last_message(&self, last_message: Option<model::Message>) {
        if self.last_message() == last_message {
            return;
        }
        self.imp().last_message.replace(last_message);
        self.notify_last_message();
    }

    fn set_unread_mention_count(&self, unread_mention_count: i32) {
        if self.unread_mention_count() == unread_mention_count {
            return;
        }
        self.imp().unread_mention_count.set(unread_mention_count);
        self.notify_unread_mention_count();
    }

    fn set_unread_count(&self, unread_count: i32) {
        if self.unread_count() == unread_count {
            return;
        }
        self.imp().unread_count.set(unread_count);
        self.notify_unread_count()
    }

    pub(crate) fn set_draft_message(&self, draft_message: Option<model::BoxedDraftMessage>) {
        if self.draft_message() == draft_message {
            return;
        }
        self.imp().draft_message.replace(draft_message);
        self.notify_draft_message();
    }

    fn set_notification_settings(
        &self,
        notification_settings: model::BoxedChatNotificationSettings,
    ) {
        if self.notification_settings() == notification_settings {
            return;
        }
        self.imp()
            .notification_settings
            .replace(notification_settings);
        self.notify_notification_settings();
    }

    pub(crate) fn is_own_chat(&self) -> bool {
        self.chat_type().user() == Some(self.session_().me_())
    }

    fn set_permissions(&self, permissions: model::BoxedChatPermissions) {
        if self.permissions() == permissions {
            return;
        }
        self.imp().permissions.replace(permissions);
        self.notify_permissions();
    }

    pub(crate) fn connect_new_message<F: Fn(&Self, model::Message) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("new-message", true, move |values| {
            let obj = values[0].get().unwrap();
            let message = values[1].get().unwrap();
            f(obj, message);
            None
        })
    }

    pub(crate) fn connect_deleted_message<F: Fn(&Self, model::Message) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("deleted-message", true, move |values| {
            let obj = values[0].get().unwrap();
            let message = values[1].get().unwrap();
            f(obj, message);
            None
        })
    }

    pub(crate) fn connect_pinned_message_changed<F: Fn(&Self) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("pinned-message-changed", true, move |values| {
            let obj = values[0].get().unwrap();
            f(obj);
            None
        })
    }

    pub(crate) fn connect_administrators_changed<F: Fn(&Self) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("administrators-changed", true, move |values| {
            let obj = values[0].get().unwrap();
            f(obj);
            None
        })
    }

    pub(crate) fn admin_title_for_user(&self, user_id: i64) -> Option<String> {
        self.imp().admin_titles.borrow().get(&user_id).cloned()
    }

    pub(crate) fn invalidate_administrators(&self) {
        self.imp().admins_loaded.set(false);
        self.imp().admins_last_attempt.set(None);
    }

    pub(crate) fn ensure_administrators_loaded(&self) {
        let imp = self.imp();
        if imp.admins_loaded.get() {
            return;
        }
        if let Some(last) = imp.admins_last_attempt.get() {
            if last.elapsed() < std::time::Duration::from_secs(60) {
                return;
            }
        }
        self.refresh_administrators();
    }

    pub(crate) fn refresh_administrators(&self) {
        let is_group = match self.chat_type() {
            model::ChatType::BasicGroup(_) => true,
            model::ChatType::Supergroup(sg) => !sg.is_channel(),
            _ => false,
        };
        if !is_group {
            return;
        }
        let imp = self.imp();
        if let Some(last) = imp.admins_last_attempt.get() {
            let cooldown = if imp.admins_loaded.get() { 300 } else { 60 };
            if last.elapsed() < std::time::Duration::from_secs(cooldown) {
                return;
            }
        }
        if imp.admins_fetching.replace(true) {
            return;
        }
        imp.admins_last_attempt.set(Some(std::time::Instant::now()));

        let chat_id = self.id();
        let client_id = self.session_().client_().id();
        crate::utils::spawn(glib::clone!(#[weak(rename_to = obj)] self, async move {
            match tdlib::functions::get_chat_administrators(chat_id, client_id).await {
                Ok(tdlib::enums::ChatAdministrators::ChatAdministrators(data)) => {
                    obj.imp().admins_loaded.set(true);
                    let mut map = HashMap::new();
                    for admin in data.administrators {
                        let title = format_admin_alias(&admin.custom_title, admin.is_owner);
                        map.insert(admin.user_id, title);
                    }
                    let changed = {
                        let mut titles = obj.imp().admin_titles.borrow_mut();
                        if *titles != map {
                            *titles = map;
                            true
                        } else {
                            false
                        }
                    };
                    if changed {
                        obj.emit_by_name::<()>("administrators-changed", &[]);
                    }
                }
                Err(e) => {
                    log::debug!("get_chat_administrators({chat_id}) failed: {e:?}");
                }
            }
            obj.imp().admins_fetching.set(false);
        }));
    }

    pub(crate) fn can_pin_messages(&self) -> bool {
        use tdlib::enums::ChatMemberStatus::*;
        match self.chat_type() {
            model::ChatType::Supergroup(sg) => match sg.status().0 {
                Creator(_) => true,
                Administrator(admin) => {
                    if sg.is_channel() {
                        admin.rights.can_edit_messages
                    } else {
                        admin.rights.can_pin_messages
                    }
                }
                Member(_) => !sg.is_channel() && self.permissions().0.can_pin_messages,
                Restricted(r) => {
                    !sg.is_channel()
                        && self.permissions().0.can_pin_messages
                        && r.permissions.can_pin_messages
                }
                Left | Banned(_) => false,
            },
            model::ChatType::BasicGroup(bg) => match bg.status().0 {
                Creator(_) => true,
                Administrator(admin) => admin.rights.can_pin_messages,
                Member(_) => self.permissions().0.can_pin_messages,
                Restricted(r) => {
                    self.permissions().0.can_pin_messages && r.permissions.can_pin_messages
                }
                Left | Banned(_) => false,
            },
            model::ChatType::Private(_) => {
                self.is_own_chat() || self.permissions().0.can_pin_messages
            }
            model::ChatType::Secret(_) => false,
        }
    }

    pub(crate) async fn fetch_pinned_message(
        &self,
    ) -> Result<Option<model::Message>, tdlib::types::Error> {
        let client_id = self.session_().client_().id();
        match tdlib::functions::get_chat_pinned_message(self.id(), client_id).await {
            Ok(tdlib::enums::Message::Message(td_msg)) => {
                let id = td_msg.id;
                self.imp().tracked_pinned_message_id.set(id);
                let msg = self
                    .imp()
                    .messages
                    .borrow_mut()
                    .entry(id)
                    .and_modify(|existing| {
                        existing.handle_update(tdlib::enums::Update::MessageIsPinned(
                            tdlib::types::UpdateMessageIsPinned {
                                chat_id: self.id(),
                                message_id: id,
                                is_pinned: true,
                            },
                        ));
                    })
                    .or_insert_with(|| model::Message::new(self, td_msg))
                    .clone();
                Ok(Some(msg))
            }
            Err(e) if e.code == 404 => {
                self.imp().tracked_pinned_message_id.set(0);
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    /// Returns the `Message` of the specified id, if present in the cache.
    pub(crate) fn message(&self, id: MessageId) -> Option<model::Message> {
        self.imp().messages.borrow().get(&id).cloned()
    }

    /// The cached message of this id brought up to date with `td_msg`, or a new one.
    pub(crate) fn upsert_td_message(&self, td_msg: tdlib::types::Message) -> model::Message {
        let id = td_msg.id;
        let existing = self.imp().messages.borrow().get(&id).cloned();
        if let Some(message) = existing {
            message.update_from_td(&td_msg);
            return message;
        }
        self.trim_message_cache();
        self.imp().missing_messages.borrow_mut().remove(&id);
        let message = model::Message::new(self, td_msg);
        self.imp().messages.borrow_mut().insert(id, message.clone());
        message
    }

    /// A chat history starts showing this chat: messages get their full model again
    /// (`Message::refresh_properties`) and the cache its large ceiling.
    pub(crate) fn open_history(&self) {
        let imp = self.imp();
        let was_closed = imp.open_histories.get() == 0;
        imp.open_histories.set(imp.open_histories.get().saturating_add(1));
        if was_closed {
            // The user's own messages that arrived while no history showed the chat (sent
            // from another device) are what editing the last message looks for, also beyond
            // the pages the history loads; they are few, and TDLib answers at once.
            let unknown: Vec<model::Message> = imp
                .messages
                .borrow()
                .values()
                .filter(|m| m.is_outgoing() && !m.properties_loaded())
                .cloned()
                .collect();
            for message in unknown {
                message.refresh_properties();
            }
        }
    }

    /// A chat history stops showing this chat. Once the rows have let go of their messages,
    /// the cache shrinks to the background ceiling.
    pub(crate) fn close_history(&self) {
        let imp = self.imp();
        imp.open_histories.set(imp.open_histories.get().saturating_sub(1));
        if imp.open_histories.get() == 0 {
            glib::idle_add_local_once(clone!(#[weak(rename_to = chat)] self, move || {
                chat.trim_message_cache();
            }));
        }
    }

    /// Whether a chat history shows this chat.
    pub(crate) fn history_open(&self) -> bool {
        self.imp().open_histories.get() > 0
    }

    /// Keeps the message cache bounded. Past the overall ceiling the oldest messages nothing
    /// else holds go (loaded history rows, open threads and dialogs hold their own
    /// references, so only unreferenced ones go), sparing the last and the pinned message.
    /// While no history shows the chat, a smaller ceiling applies to incoming messages: the
    /// user's own stay up to the overall ceiling, as editing the last message looks for them
    /// here.
    fn trim_message_cache(&self) {
        let imp = self.imp();
        let mut messages = imp.messages.borrow_mut();
        let entries: Vec<(i64, bool, bool)> = messages
            .iter()
            .map(|(id, m)| (*id, m.ref_count() > 1, m.is_outgoing()))
            .collect();
        let pinned = imp.tracked_pinned_message_id.get();
        let last = self.last_message().map(|m| m.id());
        for id in messages_to_evict(&entries, self.history_open(), pinned, last) {
            messages.remove(&id);
        }
    }

    /// How many messages this chat keeps cached (QA resource profile).
    #[cfg(feature = "qa")]
    pub(crate) fn qa_cached_message_count(&self) -> usize {
        self.imp().messages.borrow().len()
    }

    /// Returns the id of the latest cached outgoing text message that can be edited.
    pub(crate) fn last_editable_text_message_id(&self) -> Option<MessageId> {
        self.imp()
            .messages
            .borrow()
            .values()
            .filter(|m| {
                m.is_outgoing()
                    && m.can_be_edited()
                    && matches!(
                        m.content().0,
                        tdlib::enums::MessageContent::MessageText(_)
                            | tdlib::enums::MessageContent::MessageAnimatedEmoji(_)
                            | tdlib::enums::MessageContent::MessagePhoto(_)
                            | tdlib::enums::MessageContent::MessageVideo(_)
                            | tdlib::enums::MessageContent::MessageDocument(_)
                            | tdlib::enums::MessageContent::MessageAudio(_)
                            | tdlib::enums::MessageContent::MessageVoiceNote(_)
                            | tdlib::enums::MessageContent::MessageAnimation(_)
                    )
            })
            .max_by_key(|m| (m.date(), m.id()))
            .map(|m| m.id())
    }

    /// Returns the `Message` of the specified id, if present in the cache. Otherwise it
    /// fetches it from the server and then it returns the result.
    pub(crate) async fn fetch_message(
        &self,
        id: MessageId,
    ) -> Result<model::Message, tdlib::types::Error> {
        if let Some(message) = self.message(id) {
            return Ok(message);
        }

        if self.imp().missing_messages.borrow().contains(&id) {
            return Err(tdlib::types::Error {
                code: 404,
                message: "Message not found".to_string(),
            });
        }

        let client_id = self.session_().client_().id();
        let result = tdlib::functions::get_message(self.id(), id, client_id).await;

        if let Err(e) = &result {
            // Only a definite "no such message" is remembered, not a failure to ask.
            if e.code == 404 || e.code == 400 {
                let mut missing = self.imp().missing_messages.borrow_mut();
                if missing.len() >= 512 {
                    missing.clear();
                }
                missing.insert(id);
            }
        }

        result.map(|r| {
            let tdlib::enums::Message::Message(message) = r;

            self.imp()
                .messages
                .borrow_mut()
                .entry(id)
                .or_insert_with(|| model::Message::new(self, message))
                .clone()
        })
    }

    pub(crate) async fn get_chat_history(
        &self,
        from_id: MessageId,
        limit: i32,
    ) -> Result<Vec<model::Message>, tdlib::types::Error> {
        let client_id = self.session_().client_().id();
        let result =
            tdlib::functions::get_chat_history(self.id(), from_id, 0, limit, false, client_id)
                .await;

        let tdlib::enums::Messages::Messages(data) = result?;

        let loaded_messages: Vec<model::Message> = data
            .messages
            .into_iter()
            .flatten()
            .map(|m| self.upsert_td_message(m))
            .collect();

        Ok(loaded_messages)
    }

    pub(crate) async fn mark_as_read(&self) -> Result<(), tdlib::types::Error> {
        if let Some(message) = self.last_message() {
            tdlib::functions::view_messages(
                self.id(),
                vec![message.id()],
                None,
                true,
                self.session_().client_().id(),
            )
            .await?;
        }

        tdlib::functions::toggle_chat_is_marked_as_unread(
            self.id(),
            false,
            self.session_().client_().id(),
        )
        .await
    }

    pub(crate) async fn mark_as_unread(&self) -> Result<(), tdlib::types::Error> {
        tdlib::functions::toggle_chat_is_marked_as_unread(
            self.id(),
            true,
            self.session_().client_().id(),
        )
        .await
    }
}

pub(crate) fn format_admin_alias(custom_title: &str, is_owner: bool) -> String {
    let trimmed = custom_title.trim();
    if !trimmed.is_empty() {
        trimmed.to_string()
    } else if is_owner {
        gettextrs::gettext("owner")
    } else {
        gettextrs::gettext("admin")
    }
}

#[cfg(test)]
mod tests {
    use super::format_admin_alias;
    use super::messages_to_evict;
    use super::MAX_CACHED_MESSAGES;
    use super::MAX_CACHED_MESSAGES_CLOSED;

    /// `n` unreferenced messages with ids 1..=n; `outgoing` picks the user's own.
    fn cache(n: i64, outgoing: impl Fn(i64) -> bool) -> Vec<(i64, bool, bool)> {
        (1..=n).map(|id| (id, false, outgoing(id))).collect()
    }

    #[test]
    fn an_open_chat_keeps_its_large_cache() {
        let full = cache(MAX_CACHED_MESSAGES as i64, |_| false);
        assert!(messages_to_evict(&full, true, 0, None).is_empty());
        // Past the ceiling the oldest go, the user's own included, down to three quarters.
        let over = cache(MAX_CACHED_MESSAGES as i64 + 1, |id| id % 2 == 0);
        let evicted = messages_to_evict(&over, true, 0, None);
        assert_eq!(evicted.len(), over.len() - MAX_CACHED_MESSAGES * 3 / 4);
        assert_eq!(evicted[..3], [1, 2, 3]);
    }

    #[test]
    fn a_closed_chat_drops_old_incoming_messages_only() {
        let n = MAX_CACHED_MESSAGES_CLOSED as i64 + 50;
        // The ten oldest are the user's own: they stay for editing the last message.
        let entries = cache(n, |id| id <= 10);
        let evicted = messages_to_evict(&entries, false, 0, None);
        assert_eq!(evicted.len(), entries.len() - MAX_CACHED_MESSAGES_CLOSED * 3 / 4);
        assert!(evicted.iter().all(|id| *id > 10));
        assert_eq!(evicted[0], 11);
        // Nothing goes while a history shows the chat.
        assert!(messages_to_evict(&entries, true, 0, None).is_empty());
    }

    #[test]
    fn held_pinned_and_last_messages_always_stay() {
        let mut entries = cache(MAX_CACHED_MESSAGES as i64 + 10, |_| false);
        entries[0].1 = true; // id 1, held by a row
        let evicted = messages_to_evict(&entries, false, 2, Some(3));
        assert!(!evicted.contains(&1) && !evicted.contains(&2) && !evicted.contains(&3));
        assert_eq!(evicted[0], 4);
    }

    #[test]
    fn admin_alias_prefers_custom_title_and_falls_back_to_role() {
        assert_eq!(format_admin_alias("  Founder  ", true), "Founder");
        assert_eq!(format_admin_alias("Moderator", false), "Moderator");
        assert_eq!(format_admin_alias("   ", true), "owner");
        assert_eq!(format_admin_alias("", false), "admin");
    }
}
