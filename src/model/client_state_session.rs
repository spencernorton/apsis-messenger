use std::cell::Cell;
use std::cell::OnceCell;
use std::sync::OnceLock;
use std::cell::RefCell;
use std::collections::hash_map::Entry;
use std::collections::HashMap;

use glib::clone;
use glib::prelude::*;
use glib::subclass::prelude::*;
use glib::Properties;
use gettextrs::gettext;
use gtk::gio;
use gtk::glib;
use gio::prelude::ApplicationExt;

use crate::model;
use crate::types::ChatId;
use crate::types::SecretChatId;
use crate::types::UserId;
use crate::utils;

mod imp {
    use super::*;

    #[derive(Debug, Properties, Default)]
    #[properties(wrapper_type = super::ClientStateSession)]
    pub(crate) struct ClientStateSession {
        pub(super) chats: RefCell<HashMap<i64, model::Chat>>,
        pub(super) users: RefCell<HashMap<i64, model::User>>,
        pub(super) basic_groups: RefCell<HashMap<i64, model::BasicGroup>>,
        pub(super) supergroups: RefCell<HashMap<i64, model::Supergroup>>,
        pub(super) secret_chats: RefCell<HashMap<i32, model::SecretChat>>,
        pub(super) calls: RefCell<HashMap<i32, tdlib::types::Call>>,
        pub(super) active_call_id: Cell<i32>,
        /// Incoming calls turned away because another call was live.
        pub(super) declined_busy_calls: RefCell<std::collections::HashSet<i32>>,
        pub(super) group_calls: RefCell<HashMap<i32, tdlib::types::GroupCall>>,
        pub(super) group_call_participants:
            RefCell<HashMap<i32, Vec<tdlib::types::GroupCallParticipant>>>,
        pub(super) downloading_files:
            RefCell<HashMap<i32, Vec<async_channel::Sender<tdlib::types::File>>>>,

        #[property(get, set, construct_only)]
        pub(super) client: glib::WeakRef<model::Client>,
        #[property(get)]
        pub(super) me: glib::WeakRef<model::User>,
        #[property(get = Self::main_chat_list)]
        pub(super) main_chat_list: OnceCell<model::ChatList>,
        #[property(get = Self::archive_chat_list)]
        pub(super) archive_chat_list: OnceCell<model::ChatList>,
        #[property(get = Self::chat_folder_list)]
        pub(super) chat_folder_list: OnceCell<model::ChatFolderList>,
        #[property(get)]
        pub(super) private_chats_notification_settings:
            RefCell<model::BoxedScopeNotificationSettings>,
        #[property(get)]
        pub(super) group_chats_notification_settings:
            RefCell<model::BoxedScopeNotificationSettings>,
        #[property(get)]
        pub(super) channel_chats_notification_settings:
            RefCell<model::BoxedScopeNotificationSettings>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ClientStateSession {
        const NAME: &'static str = "ClientStateSession";
        type Type = super::ClientStateSession;
    }

    impl ObjectImpl for ClientStateSession {
        fn signals() -> &'static [glib::subclass::Signal] {
            static SIGNALS: OnceLock<Vec<glib::subclass::Signal>> = OnceLock::new();
            SIGNALS.get_or_init(|| {
                vec![
                    glib::subclass::Signal::builder("call-changed").build(),
                    // (call_id: i32) — one call changed, including the update
                    // that ends it; `ClientStateSession::call` still returns
                    // it while the signal is emitted.
                    glib::subclass::Signal::builder("call-updated")
                        .param_types([i32::static_type()])
                        .build(),
                    // (call_id: i32, data: String base64) — encrypted tgcalls
                    // signaling payload from Update::NewCallSignalingData.
                    glib::subclass::Signal::builder("new-call-signaling-data")
                        .param_types([i32::static_type(), String::static_type()])
                        .build(),
                    // (group_call_json: String) — serde_json-serialized
                    // tdlib::types::GroupCall from Update::GroupCall.
                    glib::subclass::Signal::builder("group-call-updated")
                        .param_types([String::static_type()])
                        .build(),
                    // (group_call_id: i32, participant_json: String) —
                    // serde_json-serialized GroupCallParticipant from
                    // Update::GroupCallParticipant.
                    glib::subclass::Signal::builder("group-call-participant-updated")
                        .param_types([i32::static_type(), String::static_type()])
                        .build(),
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

        fn constructed(&self) {
            self.parent_constructed();

            let obj = &*self.obj();

            utils::spawn(clone!(#[weak] obj, async move {
                if let Err(e) = tdlib::functions::set_option(
                    "notification_group_count_max".to_string(),
                    Some(tdlib::enums::OptionValue::Integer(tdlib::types::OptionValueInteger {
                        value: 5,
                    })),
                    obj.client_().id(),
                )
                .await
                {
                    log::warn!(
                        "Error setting the notification_group_count_max option: {:?}",
                        e
                    );
                }

                obj.fetch_chats();
            }));
        }
    }

    impl ClientStateSession {
        /// Returns the main chat list.
        pub(crate) fn main_chat_list(&self) -> model::ChatList {
            self.main_chat_list
                .get_or_init(|| model::ChatList::new(&self.obj(), tdlib::enums::ChatList::Main))
                .to_owned()
        }

        /// Returns the list of archived chats.
        pub(crate) fn archive_chat_list(&self) -> model::ChatList {
            self.archive_chat_list
                .get_or_init(|| model::ChatList::new(&self.obj(), tdlib::enums::ChatList::Archive))
                .to_owned()
        }

        pub(crate) fn chat_folder_list(&self) -> model::ChatFolderList {
            self.chat_folder_list
                .get_or_init(|| model::ChatFolderList::from(&*self.obj()))
                .to_owned()
        }
    }
}

glib::wrapper! {
    pub(crate) struct ClientStateSession(ObjectSubclass<imp::ClientStateSession>);
}

impl ClientStateSession {
    pub(crate) fn new(client: &model::Client, me: tdlib::types::User) -> Self {
        let obj: Self = glib::Object::builder().property("client", client).build();
        obj.imp().me.set(Some(&obj.upsert_user(me)));
        obj
    }

    pub(crate) fn client_(&self) -> model::Client {
        self.client().unwrap()
    }

    pub(crate) fn me_(&self) -> model::User {
        self.me().unwrap()
    }

    /// Returns the `model::Chat` of the specified id, if present.
    /// Messages cached by all of this account's chats (QA resource profile).
    #[cfg(feature = "qa")]
    pub(crate) fn qa_cached_message_count(&self) -> usize {
        self.imp().chats.borrow().values().map(|c| c.qa_cached_message_count()).sum()
    }

    pub(crate) fn try_chat(&self, id: ChatId) -> Option<model::Chat> {
        self.imp().chats.borrow().get(&id).cloned()
    }

    /// Resolves a `model::Chat` by chat id (or private user id if > 0), fetching from TDLib if needed.
    pub(crate) async fn fetch_chat(&self, id: ChatId) -> Result<model::Chat, tdlib::types::Error> {
        if let Some(chat) = self.try_chat(id) {
            return Ok(chat);
        }

        let client_id = self.client_().id();
        let td_chat = match tdlib::functions::get_chat(id, client_id).await {
            Ok(tdlib::enums::Chat::Chat(data)) => data,
            Err(_) if id > 0 => {
                let tdlib::enums::Chat::Chat(data) =
                    tdlib::functions::create_private_chat(id, false, client_id).await?;
                data
            }
            Err(e) => return Err(e),
        };

        if let Some(chat) = self.try_chat(td_chat.id) {
            return Ok(chat);
        }

        let chat = model::Chat::new(self, td_chat);
        self.imp()
            .chats
            .borrow_mut()
            .entry(chat.id())
            .or_insert_with(|| chat.clone());
        Ok(self.try_chat(chat.id()).unwrap_or(chat))
    }

    /// Returns the `model::Chat` of the specified id. Panics if the chat is not present.
    ///
    /// Note that TDLib guarantees that types are always returned before their ids,
    /// so if you use an id returned by TDLib, it should be expected that the
    /// relative `model::Chat` exists in the list.
    pub(crate) fn chat(&self, id: ChatId) -> model::Chat {
        self.try_chat(id)
            .expect("Failed to get expected model::Chat")
    }

    pub(crate) fn upsert_user(&self, td_user: tdlib::types::User) -> model::User {
        // The borrow must not be held while the user is updated: its property
        // notifications run handlers that look users up in this session.
        let existing = self.imp().users.borrow().get(&td_user.id).cloned();
        match existing {
            Some(user) => {
                user.update(td_user);
                user
            }
            None => {
                let id = td_user.id;
                let user = model::User::new(self, td_user);
                self.imp().users.borrow_mut().insert(id, user.clone());
                user
            }
        }
    }

    /// Returns the `model::User` of the specified id. Panics if the user is not present.
    ///
    /// Note that TDLib guarantees that types are always returned before their ids,
    /// so if you use an id returned by TDLib, it should be expected that the
    /// relative `model::User` exists in the list.
    pub(crate) fn user(&self, user_id: UserId) -> model::User {
        self.imp().users.borrow().get(&user_id).unwrap().clone()
    }

    /// Returns the `model::BasicGroup` of the specified id. Panics if the basic group is not present.
    ///
    /// Note that TDLib guarantees that types are always returned before their ids,
    /// so if you use an id returned by TDLib, it should be expected that the
    /// relative `model::BasicGroup` exists in the list.
    pub(crate) fn basic_group(&self, basic_group_id: i64) -> model::BasicGroup {
        self.imp()
            .basic_groups
            .borrow()
            .get(&basic_group_id)
            .expect("Failed to get expected model::BasicGroup")
            .clone()
    }

    /// Returns the `model::Supergroup` of the specified id. Panics if the supergroup is not present.
    ///
    /// Note that TDLib guarantees that types are always returned before their ids,
    /// so if you use an id returned by TDLib, it should be expected that the
    /// relative `model::Supergroup` exists in the list.
    pub(crate) fn supergroup(&self, supergroup_id: i64) -> model::Supergroup {
        self.imp()
            .supergroups
            .borrow()
            .get(&supergroup_id)
            .expect("Failed to get expected model::Supergroup")
            .clone()
    }

    /// Returns the `model::SecretChat` of the specified id. Panics if the secret chat is not present.
    ///
    /// Note that TDLib guarantees that types are always returned before their ids,
    /// so if you use an id returned by TDLib, it should be expected that the
    /// relative `model::SecretChat` exists in the list.
    pub(crate) fn secret_chat(&self, id: SecretChatId) -> model::SecretChat {
        self.imp()
            .secret_chats
            .borrow()
            .get(&id)
            .expect("Failed to get expected model::SecretChat")
            .clone()
    }

    pub(crate) fn fetch_chats(&self) {
        self.archive_chat_list().fetch();
        self.main_chat_list().fetch();
    }

    /// Fetches the contacts of the user.
    pub(crate) async fn fetch_contacts(&self) -> Result<Vec<model::User>, tdlib::types::Error> {
        let result = tdlib::functions::get_contacts(self.client_().id()).await;

        result.map(|data| {
            let tdlib::enums::Users::Users(users) = data;
            users
                .user_ids
                .into_iter()
                .filter_map(|id| self.try_user(id))
                .collect()
        })
    }

    fn set_private_chats_notification_settings(
        &self,
        settings: model::BoxedScopeNotificationSettings,
    ) {
        if self.private_chats_notification_settings() == settings {
            return;
        }
        self.imp()
            .private_chats_notification_settings
            .replace(settings);
        self.notify_private_chats_notification_settings();
    }

    fn set_group_chats_notification_settings(
        &self,
        settings: model::BoxedScopeNotificationSettings,
    ) {
        if self.group_chats_notification_settings() == settings {
            return;
        }
        self.imp()
            .group_chats_notification_settings
            .replace(settings);
        self.notify_group_chats_notification_settings();
    }

    fn set_channel_chats_notification_settings(
        &self,
        settings: model::BoxedScopeNotificationSettings,
    ) {
        if self.channel_chats_notification_settings() == settings {
            return;
        }
        self.imp()
            .channel_chats_notification_settings
            .replace(settings);
        self.notify_channel_chats_notification_settings();
    }

    /// Downloads a file of the specified id. This will only return when the file
    /// downloading has completed or has failed.
    pub(crate) async fn download_file(
        &self,
        file_id: i32,
    ) -> Result<tdlib::types::File, tdlib::types::Error> {
        let client_id = self.client_().id();
        let result = tdlib::functions::download_file(file_id, 5, 0, 0, true, client_id).await;

        result.map(|data| {
            let tdlib::enums::File::File(file) = data;
            file
        })
    }

    /// Downloads a file of the specified id and calls a closure every time there's an update
    /// about the progress or when the download has completed.
    pub(crate) fn download_file_with_updates<F: Fn(tdlib::types::File) + 'static>(
        &self,
        file_id: i32,
        f: F,
    ) {
        let (sender, receiver) = async_channel::unbounded::<tdlib::types::File>();

        glib::spawn_future_local(async move {
            while let Ok(file) = receiver.recv().await {
                let is_active = file.local.is_downloading_active;
                f(file);
                if !is_active {
                    break;
                }
            }
        });

        let mut downloading_files = self.imp().downloading_files.borrow_mut();
        match downloading_files.entry(file_id) {
            Entry::Occupied(mut entry) => {
                entry.get_mut().push(sender);
            }
            Entry::Vacant(entry) => {
                entry.insert(vec![sender]);

                let client_id = self.client_().id();
                utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
                    let result = tdlib::functions::download_file(file_id, 5, 0, 0, false, client_id).await;
                    match result {
                        Ok(tdlib::enums::File::File(file)) => {
                            obj.handle_file_update(file);
                        }
                        Err(e) => {
                            obj.imp().downloading_files.borrow_mut().remove(&file_id);
                            log::warn!("Error downloading a file: {:?}", e);
                        }
                    }
                }));
            }
        }
    }

    pub(crate) fn cancel_download_file(&self, file_id: i32) {
        let client_id = self.client_().id();
        utils::spawn(async move {
            if let Err(e) = tdlib::functions::cancel_download_file(file_id, false, client_id).await
            {
                log::warn!("Error canceling a file: {:?}", e);
            }
        });
    }

    fn handle_chat_position_update(
        &self,
        chat: &model::Chat,
        position: &tdlib::types::ChatPosition,
    ) {
        use tdlib::enums::ChatList::*;

        match &position.list {
            Main => {
                self.main_chat_list().update_chat_position(chat, position);
            }
            Archive => {
                self.archive_chat_list()
                    .update_chat_position(chat, position);
            }
            Folder(data) => {
                self.chat_folder_list()
                    .get_or_create(data.chat_folder_id)
                    .update_chat_position(chat, position);
            }
        }
    }

    fn handle_file_update(&self, file: tdlib::types::File) {
        let mut downloading_files = self.imp().downloading_files.borrow_mut();
        if let Entry::Occupied(mut entry) = downloading_files.entry(file.id) {
            entry
                .get_mut()
                .retain(|sender| sender.try_send(file.clone()).is_ok());

            if !file.local.is_downloading_active || entry.get().is_empty() {
                entry.remove();
            }
        }
    }

    pub(crate) fn handle_update(&self, update: tdlib::enums::Update) {
        use tdlib::enums::Update::*;

        match update {
            NewChat(data) => {
                // No need to update the chat positions here, tdlib sends
                // the correct chat positions in other updates later
                let chat_id = data.chat.id;
                if self.try_chat(chat_id).is_none() {
                    // Build the chat before borrowing the map: creating it parses the
                    // last message, which looks chats up in this very map.
                    let chat = model::Chat::new(self, data.chat);
                    self.imp()
                        .chats
                        .borrow_mut()
                        .entry(chat_id)
                        .or_insert(chat);
                }
            }
            ChatTitle(ref data) => self.with_chat(data.chat_id, |chat| chat.handle_update(update)),
            ChatPhoto(ref data) => self.with_chat(data.chat_id, |chat| chat.handle_update(update)),
            ChatPermissions(ref data) => self.with_chat(data.chat_id, |chat| chat.handle_update(update)),
            ChatLastMessage(ref data) => {
                let Some(chat) = self.chat_for_update(data.chat_id) else {
                    return;
                };
                for position in &data.positions {
                    self.handle_chat_position_update(&chat, position);
                }
                chat.handle_update(update);
            }
            ChatPosition(ref data) => {
                if let Some(chat) = self.chat_for_update(data.chat_id) {
                    self.handle_chat_position_update(&chat, &data.position)
                }
            }
            ChatReadInbox(ref data) => self.with_chat(data.chat_id, |chat| chat.handle_update(update)),
            ChatReadOutbox(ref data) => self.with_chat(data.chat_id, |chat| chat.handle_update(update)),
            ChatDraftMessage(ref data) => {
                let Some(chat) = self.chat_for_update(data.chat_id) else {
                    return;
                };
                for position in &data.positions {
                    self.handle_chat_position_update(&chat, position);
                }
                chat.handle_update(update);
            }
            ChatFolders(_) => self.chat_folder_list().handle_update(update),
            ChatNotificationSettings(ref data) => self.with_chat(data.chat_id, |chat| chat.handle_update(update)),
            ChatUnreadMentionCount(ref data) => self.with_chat(data.chat_id, |chat| chat.handle_update(update)),
            ChatBlockList(ref data) => self.with_chat(data.chat_id, |chat| chat.handle_update(update)),
            ChatIsMarkedAsUnread(ref data) => self.with_chat(data.chat_id, |chat| chat.handle_update(update)),
            ChatHasProtectedContent(ref data) => self.with_chat(data.chat_id, |chat| chat.handle_update(update)),
            DeleteMessages(ref data) => self.with_chat(data.chat_id, |chat| chat.handle_update(update)),
            ChatAction(ref data) => self.with_chat(data.chat_id, |chat| chat.handle_update(update)),
            MessageContent(ref data) => self.with_chat(data.chat_id, |chat| chat.handle_update(update)),
            AnimatedEmojiMessageClicked(ref data) => {
                self.with_chat(data.chat_id, |chat| chat.handle_update(update))
            }
            MessageContentOpened(ref data) => self.with_chat(data.chat_id, |chat| chat.handle_update(update)),
            MessageEdited(ref data) => self.with_chat(data.chat_id, |chat| chat.handle_update(update)),
            MessageIsPinned(ref data) => self.with_chat(data.chat_id, |chat| chat.handle_update(update)),
            MessageInteractionInfo(ref data) => self.with_chat(data.chat_id, |chat| chat.handle_update(update)),
            MessageMentionRead(ref data) => self.with_chat(data.chat_id, |chat| chat.handle_update(update)),
            MessageSendSucceeded(ref data) => self.with_chat(data.message.chat_id, |chat| chat.handle_update(update)),
            MessageSendFailed(ref data) => self.with_chat(data.message.chat_id, |chat| chat.handle_update(update)),
            NewMessage(ref data) => self.with_chat(data.message.chat_id, |chat| chat.handle_update(update)),
            BasicGroup(data) => {
                // Never update while the map is borrowed: handlers look groups up.
                let existing = self
                    .imp()
                    .basic_groups
                    .borrow()
                    .get(&data.basic_group.id)
                    .cloned();
                match existing {
                    Some(group) => group.update(data.basic_group),
                    None => {
                        let id = data.basic_group.id;
                        let group = model::BasicGroup::from(data.basic_group);
                        self.imp().basic_groups.borrow_mut().insert(id, group);
                    }
                }
            }
            File(update) => {
                self.handle_file_update(update.file);
            }
            ScopeNotificationSettings(update) => {
                use tdlib::enums::NotificationSettingsScope::*;

                let settings = model::BoxedScopeNotificationSettings(update.notification_settings);
                match update.scope {
                    PrivateChats => {
                        self.set_private_chats_notification_settings(settings);
                    }
                    GroupChats => {
                        self.set_group_chats_notification_settings(settings);
                    }
                    ChannelChats => {
                        self.set_channel_chats_notification_settings(settings);
                    }
                }
            }
            SecretChat(data) => {
                let existing = self
                    .imp()
                    .secret_chats
                    .borrow()
                    .get(&data.secret_chat.id)
                    .cloned();
                match existing {
                    Some(secret_chat) => secret_chat.update(data.secret_chat),
                    None => match self.try_user(data.secret_chat.user_id) {
                        Some(user) => {
                            let id = data.secret_chat.id;
                            let secret_chat = model::SecretChat::new(user, data.secret_chat);
                            self.imp().secret_chats.borrow_mut().insert(id, secret_chat);
                        }
                        None => self.retry_after_fetching_user(
                            data.secret_chat.user_id,
                            SecretChat(data),
                        ),
                    },
                }
            }
            Supergroup(data) => {
                let existing = self
                    .imp()
                    .supergroups
                    .borrow()
                    .get(&data.supergroup.id)
                    .cloned();
                match existing {
                    Some(group) => group.update(data.supergroup),
                    None => {
                        let id = data.supergroup.id;
                        let group = model::Supergroup::from(data.supergroup);
                        self.imp().supergroups.borrow_mut().insert(id, group);
                    }
                }
            }
            UnreadChatCount(data) => {
                use tdlib::enums::ChatList::*;

                match data.chat_list {
                    Main => {
                        self.main_chat_list()
                            .set_unread_chat_count(data.unread_count);
                    }
                    Archive => {
                        self.archive_chat_list()
                            .set_unread_chat_count(data.unread_count);
                    }
                    Folder(data_) => {
                        self.chat_folder_list()
                            .get_or_create(data_.chat_folder_id)
                            .set_unread_chat_count(data.unread_count);
                    }
                }
            }
            UnreadMessageCount(data) => {
                use tdlib::enums::ChatList::*;

                match data.chat_list {
                    Main => {
                        let list = self.main_chat_list();
                        list.set_unread_message_count(data.unread_count);
                        list.set_unread_unmuted_message_count(data.unread_unmuted_count);
                    }
                    Archive => {
                        let list = self.archive_chat_list();
                        list.set_unread_message_count(data.unread_count);
                        list.set_unread_unmuted_message_count(data.unread_unmuted_count);
                    }
                    Folder(data_) => {
                        let list = self.chat_folder_list().get_or_create(data_.chat_folder_id);
                        list.set_unread_message_count(data.unread_count);
                        list.set_unread_unmuted_message_count(data.unread_unmuted_count);
                    }
                }
            }
            User(data) => {
                self.upsert_user(data.user);
            }
            UserStatus(data) => {
                match self.try_user(data.user_id) {
                    Some(user) => user.update_status(data.status),
                    None => log::warn!("Ignoring a status update of the unknown user {}", data.user_id),
                }
            }
            Call(data) => {
                let call = data.call;
                let call_id = call.id;
                let is_live = matches!(
                    call.state,
                    tdlib::enums::CallState::Pending(_)
                        | tdlib::enums::CallState::ExchangingKeys
                        | tdlib::enums::CallState::Ready(_)
                );
                let is_incoming_ringing = !call.is_outgoing
                    && matches!(call.state, tdlib::enums::CallState::Pending(ref p) if !p.is_received || !p.is_created);

                let slot = call_slot(
                    self.imp().active_call_id.get(),
                    call_id,
                    is_live,
                    call.is_outgoing,
                    self.imp().declined_busy_calls.borrow().contains(&call_id),
                );
                match slot {
                    CallSlot::Primary => self.imp().active_call_id.set(call_id),
                    CallSlot::Busy => {}
                    CallSlot::Ended => {
                        if self.imp().active_call_id.get() == call_id {
                            self.imp().active_call_id.set(0);
                        }
                    }
                }

                let first_seen = !self.imp().calls.borrow().contains_key(&call_id);
                self.imp().calls.borrow_mut().insert(call_id, call.clone());

                if slot == CallSlot::Busy {
                    // Another call is live: turn this one away, as Telegram's
                    // apps do, without ringing or notifying.
                    if self.imp().declined_busy_calls.borrow_mut().insert(call_id) {
                        log::info!("call {call_id}: declined, another call is in progress");
                        let client_id = self.client_().id();
                        let is_video = call.is_video;
                        utils::spawn(async move {
                            if let Err(e) = tdlib::functions::discard_call(
                                call_id,
                                false,
                                String::new(),
                                0,
                                is_video,
                                0,
                                client_id,
                            )
                            .await
                            {
                                log::warn!("call {call_id}: could not decline: {}", e.message);
                            }
                        });
                    }
                } else if is_incoming_ringing && first_seen {
                    let caller_name = self
                        .imp()
                        .users
                        .borrow()
                        .get(&call.user_id)
                        .map(|u| crate::strings::user_display_name(u, true))
                        .unwrap_or_else(|| format!("User #{}", call.user_id));
                    if let Some(app) = gio::Application::default() {
                        let title = if call.is_video {
                            gettext("Incoming Video Call")
                        } else {
                            gettext("Incoming Voice Call")
                        };
                        let notif = gio::Notification::new(&title);
                        notif.set_body(Some(&if crate::ui::app_is_locked() {
                            gettext("Locked — unlock Apsis Messenger to see who is calling")
                        } else {
                            caller_name
                        }));
                        notif.set_priority(gio::NotificationPriority::Urgent);
                        let client_id = self.client_().id();
                        notif.set_default_action_and_target_value(
                            "app.select-chat",
                            Some(&(client_id, call.user_id).to_variant()),
                        );
                        let key = format!("call-{call_id}");
                        crate::ui::track_call_notification(&key);
                        app.send_notification(Some(&key), &notif);
                    }
                } else if !is_live {
                    if let Some(app) = gio::Application::default() {
                        let key = format!("call-{call_id}");
                        crate::ui::untrack_call_notification(&key);
                        app.withdraw_notification(&key);
                    }
                }

                if slot != CallSlot::Busy {
                    self.emit_by_name::<()>("call-updated", &[&call_id]);
                    self.emit_by_name::<()>("call-changed", &[]);
                }
                if slot == CallSlot::Ended {
                    // An ended call is not kept: listeners saw it above.
                    self.imp().calls.borrow_mut().remove(&call_id);
                    self.imp().declined_busy_calls.borrow_mut().remove(&call_id);
                }
            }
            NewCallSignalingData(data) => {
                // Relay the encrypted tgcalls payload to the call window;
                // `data` is TDLib's base64 encoding of the packet bytes.
                self.emit_by_name::<()>(
                    "new-call-signaling-data",
                    &[&data.call_id, &data.data],
                );
            }
            GroupCall(data) => {
                self.imp()
                    .group_calls
                    .borrow_mut()
                    .insert(data.group_call.id, data.group_call.clone());
                match serde_json::to_string(&data.group_call) {
                    Ok(json) => {
                        self.emit_by_name::<()>("group-call-updated", &[&json]);
                    }
                    Err(e) => {
                        log::warn!("Error serializing a group call update: {e}");
                    }
                }
            }
            GroupCallParticipant(data) => {
                let participant_key = |p: &tdlib::types::GroupCallParticipant| match &p.participant_id {
                    tdlib::enums::MessageSender::User(user) => user.user_id,
                    tdlib::enums::MessageSender::Chat(chat) => chat.chat_id,
                };
                {
                    let mut all_participants = self.imp().group_call_participants.borrow_mut();
                    let list = all_participants.entry(data.group_call_id).or_default();
                    let key = participant_key(&data.participant);
                    if data.participant.order.is_empty() {
                        // An empty order means the participant left.
                        list.retain(|p| participant_key(p) != key);
                    } else {
                        match list.iter_mut().find(|p| participant_key(p) == key) {
                            Some(existing) => *existing = data.participant.clone(),
                            None => list.push(data.participant.clone()),
                        }
                        // Keep participants in TDLib list order (largest
                        // lexicographic order first).
                        list.sort_by(|a, b| b.order.cmp(&a.order));
                    }
                }
                match serde_json::to_string(&data.participant) {
                    Ok(json) => {
                        self.emit_by_name::<()>(
                            "group-call-participant-updated",
                            &[&data.group_call_id, &json],
                        );
                    }
                    Err(e) => {
                        log::warn!("Error serializing a group call participant update: {e}");
                    }
                }
            }
            ConnectionState(data) => {
                crate::connection::on_connection_state(self.client_().id(), &data.state);
            }
            _ => {}
        }
    }
}

impl ClientStateSession {
    /// The chat an update is about. TDLib describes a chat before it refers to it, so a
    /// miss means an update we cannot apply: it is skipped, never a crash.
    fn chat_for_update(&self, chat_id: ChatId) -> Option<model::Chat> {
        let chat = self.try_chat(chat_id);
        if chat.is_none() {
            log::warn!("Ignoring an update for the unknown chat {chat_id}");
        }
        chat
    }

    fn with_chat(&self, chat_id: ChatId, f: impl FnOnce(&model::Chat)) {
        if let Some(chat) = self.chat_for_update(chat_id) {
            f(&chat);
        }
    }

    /// Fetches a user TDLib has not described yet, then handles `update` again. The
    /// answer reaches us after TDLib's `updateUser` for it, so the second attempt finds it.
    fn retry_after_fetching_user(&self, user_id: UserId, update: tdlib::enums::Update) {
        log::warn!("An update names the unknown user {user_id}; fetching it first");
        let client_id = self.client_().id();
        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            match tdlib::functions::get_user(user_id, client_id).await {
                Ok(tdlib::enums::User::User(td_user)) => {
                    obj.upsert_user(td_user);
                    if obj.try_user(user_id).is_some() {
                        obj.handle_update(update);
                    }
                }
                Err(e) => log::warn!("Failed to fetch user {user_id}: {}", e.message),
            }
        }));
    }

    pub(crate) fn try_user(&self, user_id: UserId) -> Option<model::User> {
        self.imp().users.borrow().get(&user_id).cloned()
    }

    /// How many users TDLib has described to this session (QA).
    #[cfg(feature = "qa")]
    pub(crate) fn known_user_count(&self) -> usize {
        self.imp().users.borrow().len()
    }

    /// The latest state of one call, while it is live or being announced as
    /// ended (ended calls are dropped right after their last update).
    pub(crate) fn call(&self, call_id: i32) -> Option<tdlib::types::Call> {
        self.imp().calls.borrow().get(&call_id).cloned()
    }

    /// Connects to updates of one call (its id); read it with [`Self::call`].
    pub(crate) fn connect_call_updated<F: Fn(&Self, i32) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("call-updated", true, move |values| {
            let obj = values[0].get().unwrap();
            let call_id: i32 = values[1].get().unwrap();
            f(obj, call_id);
            None
        })
    }

    pub(crate) fn active_call(&self) -> Option<tdlib::types::Call> {
        let id = self.imp().active_call_id.get();
        if id == 0 {
            return None;
        }
        self.imp().calls.borrow().get(&id).cloned()
    }

    pub(crate) fn connect_call_changed<F: Fn(&Self) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("call-changed", true, move |values| {
            let obj = values[0].get().unwrap();
            f(obj);
            None
        })
    }

    /// Returns the latest known state of the given group call, if any
    /// `Update::GroupCall` has been received for it.
    pub(crate) fn group_call(&self, group_call_id: i32) -> Option<tdlib::types::GroupCall> {
        self.imp()
            .group_calls
            .borrow()
            .get(&group_call_id)
            .cloned()
    }

    /// Returns the known participants of the given group call, in TDLib
    /// list order.
    pub(crate) fn group_call_participants(
        &self,
        group_call_id: i32,
    ) -> Vec<tdlib::types::GroupCallParticipant> {
        self.imp()
            .group_call_participants
            .borrow()
            .get(&group_call_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Connects to encrypted call signaling packets. `data` is TDLib's
    /// base64 encoding of the raw packet for the given call.
    pub(crate) fn connect_new_call_signaling_data<F: Fn(&Self, i32, String) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("new-call-signaling-data", true, move |values| {
            let obj = values[0].get().unwrap();
            let call_id: i32 = values[1].get().unwrap();
            let data: String = values[2].get().unwrap();
            f(obj, call_id, data);
            None
        })
    }

    /// Connects to group call state updates. `group_call_json` is a
    /// serde_json-serialized `tdlib::types::GroupCall`.
    pub(crate) fn connect_group_call_updated<F: Fn(&Self, String) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("group-call-updated", true, move |values| {
            let obj = values[0].get().unwrap();
            let group_call_json: String = values[1].get().unwrap();
            f(obj, group_call_json);
            None
        })
    }

    /// Connects to group call participant updates. `participant_json` is a
    /// serde_json-serialized `tdlib::types::GroupCallParticipant`.
    pub(crate) fn connect_group_call_participant_updated<F: Fn(&Self, i32, String) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("group-call-participant-updated", true, move |values| {
            let obj = values[0].get().unwrap();
            let group_call_id: i32 = values[1].get().unwrap();
            let participant_json: String = values[2].get().unwrap();
            f(obj, group_call_id, participant_json);
            None
        })
    }
}

/// Which slot a call update belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CallSlot {
    /// The call the banner and window follow.
    Primary,
    /// An incoming call arriving while another one is live: declined.
    Busy,
    /// The call is over.
    Ended,
}

fn call_slot(active_id: i32, call_id: i32, is_live: bool, is_outgoing: bool, declined: bool) -> CallSlot {
    if !is_live {
        CallSlot::Ended
    } else if declined {
        CallSlot::Busy
    } else if active_id == 0 || active_id == call_id || is_outgoing {
        CallSlot::Primary
    } else {
        CallSlot::Busy
    }
}

#[cfg(test)]
mod call_slot_tests {
    use super::*;

    #[test]
    fn a_second_incoming_call_is_busy_and_stays_busy() {
        assert_eq!(call_slot(0, 5, true, false, false), CallSlot::Primary);
        assert_eq!(call_slot(5, 5, true, false, false), CallSlot::Primary);
        assert_eq!(call_slot(5, 6, true, false, false), CallSlot::Busy);
        assert_eq!(call_slot(0, 6, true, false, true), CallSlot::Busy);
    }

    #[test]
    fn ended_calls_free_the_slot_and_own_calls_are_never_busy() {
        assert_eq!(call_slot(5, 6, false, false, false), CallSlot::Ended);
        assert_eq!(call_slot(5, 6, false, false, true), CallSlot::Ended);
        assert_eq!(call_slot(5, 6, true, true, false), CallSlot::Primary);
    }
}
