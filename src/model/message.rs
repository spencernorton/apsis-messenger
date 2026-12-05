use std::cell::Cell;
use std::cell::OnceCell;
use std::cell::RefCell;

use gettextrs::gettext;
use glib::clone;
use glib::Properties;
use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;

use crate::expressions;
use crate::model;
use crate::types::MessageSenderId;
use crate::utils;

#[derive(Clone, Debug, glib::Boxed)]
#[boxed_type(name = "MessageSender")]
pub(crate) enum MessageSender {
    User(model::User),
    Chat(model::Chat),
}

/// The user of `user_id`; when TDLib has not described it yet (a message may name an
/// account the client never saw), a placeholder that the real data fills in once fetched.
pub(crate) fn user_or_placeholder(
    session: &model::ClientStateSession,
    user_id: i64,
) -> model::User {
    if let Some(user) = session.try_user(user_id) {
        return user;
    }
    log::warn!("Message names the unknown user {user_id}; fetching it");
    let user = session.upsert_user(placeholder_user(user_id));
    let client_id = session.client_().id();
    utils::spawn(clone!(#[weak] session, async move {
        match tdlib::functions::get_user(user_id, client_id).await {
            Ok(tdlib::enums::User::User(td_user)) => {
                session.upsert_user(td_user);
            }
            Err(e) => log::warn!("Failed to fetch user {user_id}: {}", e.message),
        }
    }));
    user
}

/// The chat of `chat_id`; when it is not known yet, a detached placeholder (the real chat is
/// fetched so later lookups find it).
pub(crate) fn chat_or_placeholder(
    session: &model::ClientStateSession,
    chat_id: i64,
) -> model::Chat {
    if let Some(chat) = session.try_chat(chat_id) {
        return chat;
    }
    log::warn!("Message names the unknown chat {chat_id}; fetching it");
    let user_id = if chat_id > 0 { chat_id } else { 0 };
    let user = user_or_placeholder_quiet(session, user_id);
    let chat = model::Chat::new(session, placeholder_chat(chat_id, user.id()));
    utils::spawn(clone!(#[weak] session, async move {
        if let Err(e) = session.fetch_chat(chat_id).await {
            log::warn!("Failed to fetch chat {chat_id}: {}", e.message);
        }
    }));
    chat
}

fn placeholder_user(id: i64) -> tdlib::types::User {
    tdlib::types::User {
        id,
        first_name: gettext("Unknown user"),
        last_name: String::new(),
        usernames: None,
        phone_number: String::new(),
        status: tdlib::enums::UserStatus::Empty,
        profile_photo: None,
        accent_color_id: 0,
        background_custom_emoji_id: 0,
        upgraded_gift_colors: None,
        profile_accent_color_id: -1,
        profile_background_custom_emoji_id: 0,
        emoji_status: None,
        is_contact: false,
        is_mutual_contact: false,
        is_close_friend: false,
        verification_status: None,
        is_premium: false,
        is_support: false,
        restriction_info: None,
        active_story_state: None,
        restricts_new_chats: false,
        paid_message_star_count: 0,
        have_access: false,
        r#type: tdlib::enums::UserType::Unknown,
        language_code: String::new(),
        added_to_attachment_menu: false,
    }
}

fn placeholder_chat(id: i64, user_id: i64) -> tdlib::types::Chat {
    tdlib::types::Chat {
        id,
        r#type: tdlib::enums::ChatType::Private(tdlib::types::ChatTypePrivate { user_id }),
        title: gettext("Unknown chat"),
        photo: None,
        accent_color_id: 0,
        background_custom_emoji_id: 0,
        upgraded_gift_colors: None,
        profile_accent_color_id: -1,
        profile_background_custom_emoji_id: 0,
        permissions: tdlib::types::ChatPermissions::default(),
        last_message: None,
        positions: vec![],
        chat_lists: vec![],
        message_sender_id: None,
        block_list: None,
        has_protected_content: false,
        is_translatable: false,
        is_marked_as_unread: false,
        view_as_topics: false,
        has_scheduled_messages: false,
        has_welcome_messages: false,
        can_be_deleted_only_for_self: false,
        can_be_deleted_for_all_users: false,
        can_be_reported: false,
        default_disable_notification: false,
        unread_count: 0,
        last_read_inbox_message_id: 0,
        last_read_outbox_message_id: 0,
        unread_mention_count: 0,
        unread_reaction_count: 0,
        unread_poll_vote_count: 0,
        notification_settings: tdlib::types::ChatNotificationSettings::default(),
        available_reactions: tdlib::enums::ChatAvailableReactions::Some(
            tdlib::types::ChatAvailableReactionsSome::default(),
        ),
        message_auto_delete_time: 0,
        emoji_status: None,
        background: None,
        theme: None,
        action_bar: None,
        business_bot_manage_bar: None,
        video_chat: tdlib::types::VideoChat::default(),
        pending_join_requests: None,
        reply_markup_message_id: 0,
        draft_message: None,
        text_composition_parameters: None,
        client_data: String::new(),
    }
}

/// A placeholder user needed only to give a placeholder chat a type; never fetched.
fn user_or_placeholder_quiet(session: &model::ClientStateSession, user_id: i64) -> model::User {
    session
        .try_user(user_id)
        .unwrap_or_else(|| session.upsert_user(placeholder_user(user_id)))
}

impl MessageSender {
    pub(crate) fn new(
        session: &model::ClientStateSession,
        sender: &tdlib::enums::MessageSender,
    ) -> Self {
        use tdlib::enums::MessageSender::*;

        match sender {
            User(data) => Self::User(user_or_placeholder(session, data.user_id)),
            Chat(data) => Self::Chat(chat_or_placeholder(session, data.chat_id)),
        }
    }

    pub(crate) fn as_user(&self) -> Option<&model::User> {
        match self {
            Self::User(user) => Some(user),
            _ => None,
        }
    }

    pub(crate) fn id(&self) -> MessageSenderId {
        match self {
            Self::User(user) => user.id(),
            Self::Chat(chat) => chat.id(),
        }
    }
}

mod imp {
    use super::*;

    #[derive(Debug, Properties, Default)]
    #[properties(wrapper_type = super::Message)]
    pub(crate) struct Message {
        #[property(get, set, construct_only)]
        pub(super) chat: glib::WeakRef<model::Chat>,
        #[property(get, set, construct_only)]
        pub(super) id: OnceCell<i64>,
        #[property(get, set, construct_only)]
        pub(super) sender: OnceCell<MessageSender>,
        #[property(get, set, construct_only)]
        pub(super) is_outgoing: OnceCell<bool>,
        #[property(get, set = Self::set_can_be_saved, explicit_notify)]
        pub(super) can_be_saved: Cell<bool>,
        /// Set once TDLib answered `getMessageProperties` for this message.
        #[property(get)]
        pub(super) properties_loaded: Cell<bool>,
        /// Bumped per properties request; only the latest answer is applied.
        pub(super) properties_seq: Cell<u64>,
        pub(super) properties: RefCell<tdlib::types::MessageProperties>,
        #[property(get, set, construct_only)]
        pub(super) sending_state: OnceCell<Option<model::BoxedMessageSendingState>>,
        #[property(get, set, construct_only)]
        pub(super) date: OnceCell<i32>,
        #[property(get, set, construct_only)]
        pub(super) interaction_info: OnceCell<model::MessageInteractionInfo>,
        #[property(get, set, construct_only)]
        pub(super) forward_info: OnceCell<Option<model::MessageForwardInfo>>,
        #[property(get, set, construct_only)]
        pub(super) reply_to: OnceCell<Option<model::BoxedMessageReplyTo>>,
        #[property(get)]
        pub(super) content: RefCell<model::BoxedMessageContent>,
        #[property(get)]
        pub(super) is_edited: Cell<bool>,
        #[property(get)]
        pub(super) is_pinned: Cell<bool>,
        pub(super) media_album_id: Cell<i64>,
        pub(super) forum_topic_id: Cell<i64>,
        pub(super) reply_markup: RefCell<Option<model::BoxedReplyMarkup>>,
        pub(super) self_destruct_in: Cell<f64>,
        pub(super) self_destruct_seconds: Cell<i32>,
        pub(super) is_view_once: Cell<bool>,
        pub(super) is_content_opened: Cell<bool>,
        pub(super) author_signature: RefCell<String>,
    }

    impl Message {
        fn set_can_be_saved(&self, can_be_saved: bool) {
            if self.can_be_saved.replace(can_be_saved) != can_be_saved {
                self.obj().notify_can_be_saved();
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Message {
        const NAME: &'static str = "Message";
        type Type = super::Message;
    }

    impl ObjectImpl for Message {
        fn signals() -> &'static [glib::subclass::Signal] {
            static SIGNALS: std::sync::OnceLock<Vec<glib::subclass::Signal>> =
                std::sync::OnceLock::new();
            SIGNALS.get_or_init(|| {
                vec![glib::subclass::Signal::builder("animated-emoji-clicked")
                    .param_types([model::BoxedSticker::static_type()])
                    .build()]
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
}

glib::wrapper! {
    pub(crate) struct Message(ObjectSubclass<imp::Message>);
}

impl Message {
    pub(crate) fn new(chat: &model::Chat, td_message: tdlib::types::Message) -> Self {
        let obj: Self = glib::Object::builder()
            .property("chat", chat)
            .property("id", td_message.id)
            .property(
                "sender",
                model::MessageSender::new(&chat.session_(), &td_message.sender_id),
            )
            .property("is-outgoing", td_message.is_outgoing)
            .property("can-be-saved", td_message.can_be_saved)
            .property(
                "sending-state",
                td_message
                    .sending_state
                    .map(model::BoxedMessageSendingState),
            )
            .property("date", td_message.date)
            .property(
                "interaction-info",
                model::MessageInteractionInfo::from(td_message.interaction_info),
            )
            .property(
                "forward-info",
                td_message
                    .forward_info
                    .map(|forward_info| model::MessageForwardInfo::new(chat, forward_info))
                    .or_else(|| td_message.import_info.map(model::MessageForwardInfo::imported)),
            )
            .property(
                "reply-to",
                td_message.reply_to.map(model::BoxedMessageReplyTo),
            )
            .build();

        let imp = obj.imp();

        imp.content
            .replace(model::BoxedMessageContent(td_message.content));
        imp.is_edited.set(td_message.edit_date > 0);
        imp.is_pinned.set(td_message.is_pinned);
        imp.media_album_id.set(td_message.media_album_id);
        imp.forum_topic_id.set(utils::forum_topic_id(&td_message.topic_id));
        imp.reply_markup
            .replace(td_message.reply_markup.map(model::BoxedReplyMarkup));
        imp.self_destruct_in.set(td_message.self_destruct_in);
        imp.author_signature
            .replace(td_message.author_signature.trim().to_string());
        match td_message.self_destruct_type {
            Some(tdlib::enums::MessageSelfDestructType::Timer(t)) => {
                imp.self_destruct_seconds.set(t.self_destruct_time);
            }
            Some(tdlib::enums::MessageSelfDestructType::Immediately) => {
                imp.is_view_once.set(true);
            }
            None => {}
        }

        // What may be done with a message matters once a history shows it (its row's
        // actions); a background chat's messages are asked again when it opens.
        if chat.history_open() {
            obj.refresh_properties();
        }

        obj
    }

    /// Re-reads what the user may do with the message (edit, delete, forward, ...). TDLib
    /// moved the can_* flags off `message`; the call is answered offline, at once. It is
    /// repeated when the message actions open, as permissions change without an update.
    pub(crate) fn refresh_properties(&self) {
        let Some(chat) = self.chat() else {
            return;
        };
        let (chat_id, message_id) = (chat.id(), self.id());
        let Some(session) = chat.session() else {
            return;
        };
        let client_id = session.client_().id();
        let seq = self.imp().properties_seq.get().wrapping_add(1);
        self.imp().properties_seq.set(seq);
        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            if let Ok(tdlib::enums::MessageProperties::MessageProperties(properties)) =
                tdlib::functions::get_message_properties(chat_id, message_id, client_id).await
            {
                // An older request answering late must not undo a newer answer.
                if obj.imp().properties_seq.get() != seq {
                    return;
                }
                let changed = !obj.imp().properties_loaded.get()
                    || *obj.imp().properties.borrow() != properties;
                // Content protection can be switched on (or off) after the message was
                // cached: the latest answer decides whether its media may be saved.
                obj.set_can_be_saved(properties.can_be_saved);
                obj.imp().properties.replace(properties);
                obj.imp().properties_loaded.set(true);
                if changed {
                    obj.notify_properties_loaded();
                }
            }
        }));
    }

    /// Brings this message up to date with a fresh copy from TDLib (a history page that
    /// loads a message this client already holds), so rows bound to it follow along.
    pub(crate) fn update_from_td(&self, td_message: &tdlib::types::Message) {
        let imp = self.imp();
        self.set_content(model::BoxedMessageContent(td_message.content.clone()));
        self.set_is_edited(td_message.edit_date > 0);
        self.set_is_pinned(td_message.is_pinned);
        self.set_can_be_saved(td_message.can_be_saved);
        let next_markup = td_message.reply_markup.clone().map(model::BoxedReplyMarkup);
        if *imp.reply_markup.borrow() != next_markup {
            imp.reply_markup.replace(next_markup);
            self.notify_content();
        }
        self.interaction_info()
            .update(td_message.interaction_info.clone());
        imp.self_destruct_in.set(td_message.self_destruct_in);
        if self.chat().is_some_and(|chat| chat.history_open()) {
            self.refresh_properties();
        }
    }

    /// Shown as a centred event line, not a bubble.
    pub(crate) fn is_event_line(&self) -> bool {
        is_event_content(&self.imp().content.borrow().0)
    }

    pub(crate) fn chat_(&self) -> model::Chat {
        self.chat().unwrap()
    }

    pub(crate) fn media_album_id(&self) -> i64 {
        self.imp().media_album_id.get()
    }

    pub(crate) fn forum_topic_id(&self) -> i64 {
        self.imp().forum_topic_id.get()
    }

    pub(crate) fn can_get_viewers(&self) -> bool {
        self.imp().properties.borrow().can_get_viewers
    }

    pub(crate) fn can_get_message_thread(&self) -> bool {
        self.imp().properties.borrow().can_get_message_thread
    }

    pub(crate) fn can_be_edited(&self) -> bool {
        self.imp().properties.borrow().can_be_edited
    }

    pub(crate) fn can_be_forwarded(&self) -> bool {
        self.imp().properties.borrow().can_be_forwarded
    }

    pub(crate) fn can_be_deleted_only_for_self(&self) -> bool {
        self.imp().properties.borrow().can_be_deleted_only_for_self
    }

    pub(crate) fn can_be_deleted_for_all_users(&self) -> bool {
        self.imp().properties.borrow().can_be_deleted_for_all_users
    }

    pub(crate) fn reply_markup(&self) -> Option<tdlib::enums::ReplyMarkup> {
        self.imp().reply_markup.borrow().as_ref().map(|b| b.0.clone())
    }

    pub(crate) fn self_destruct_in(&self) -> f64 {
        self.imp().self_destruct_in.get()
    }

    pub(crate) fn self_destruct_seconds(&self) -> i32 {
        self.imp().self_destruct_seconds.get()
    }

    pub(crate) fn is_view_once(&self) -> bool {
        self.imp().is_view_once.get()
    }

    pub(crate) fn author_signature(&self) -> String {
        self.imp().author_signature.borrow().clone()
    }

    pub(crate) fn has_timed_self_destruct(&self) -> bool {
        self.is_view_once()
            || self.self_destruct_seconds() > 0
            || self.self_destruct_in() > 0.0
    }

    pub(crate) fn ttl_badge_text(&self) -> Option<String> {
        if self.is_view_once() {
            return Some("👁 View Once".to_string());
        }
        let remain = self.self_destruct_in();
        if remain > 0.0 {
            return Some(format!("⏱ {}", crate::secret_chat::format_ttl_short(remain.ceil() as i32)));
        }
        let configured = self.self_destruct_seconds();
        if configured > 0 {
            return Some(format!("⏱ {}", crate::secret_chat::format_ttl_short(configured)));
        }
        None
    }

    pub(crate) fn handle_update(&self, update: tdlib::enums::Update) {
        use tdlib::enums::Update::*;

        match update {
            MessageContent(data) => {
                let new_content = model::BoxedMessageContent(data.new_content);
                self.set_content(new_content);
            }
            MessageEdited(data) => {
                self.set_is_edited(data.edit_date > 0);
                let next_markup = data.reply_markup.map(model::BoxedReplyMarkup);
                if *self.imp().reply_markup.borrow() != next_markup {
                    self.imp().reply_markup.replace(next_markup);
                    self.notify_content();
                }
            }
            MessageIsPinned(data) => self.set_is_pinned(data.is_pinned),
            AnimatedEmojiMessageClicked(data) => {
                self.emit_by_name::<()>("animated-emoji-clicked", &[&model::BoxedSticker(data.sticker)]);
            }
            MessageInteractionInfo(data) => self.interaction_info().update(data.interaction_info),
            MessageContentOpened(_) => {
                self.imp().is_content_opened.set(true);
                self.notify_content();
            }
            _ => {}
        }
    }

    /// TDLib sends no `updateMessageContent` when a document's file finishes downloading, so
    /// a row bound to this message later would still see the old, not-yet-downloaded file and
    /// offer the download again. Stores the newer state of the document's file (same id).
    pub(crate) fn update_document_file(&self, file: &tdlib::types::File) {
        if let tdlib::enums::MessageContent::MessageDocument(mut data) = self.content().0 {
            if data.document.document.id == file.id && data.document.document != *file {
                data.document.document = file.clone();
                self.set_content(model::BoxedMessageContent(
                    tdlib::enums::MessageContent::MessageDocument(data),
                ));
            }
        }
    }

    fn set_content(&self, content: model::BoxedMessageContent) {
        if self.content() == content {
            return;
        }
        self.imp().content.replace(content);
        self.notify_content();
    }

    fn set_is_edited(&self, is_edited: bool) {
        if self.is_edited() == is_edited {
            return;
        }
        self.imp().is_edited.set(is_edited);
        self.notify_is_edited();
    }

    fn set_is_pinned(&self, is_pinned: bool) {
        if self.is_pinned() == is_pinned {
            return;
        }
        self.imp().is_pinned.set(is_pinned);
        self.notify_is_pinned();
    }

    pub(crate) fn forward_origin_name(&self) -> Option<String> {
        let info = self.forward_info()?;
        Some(match info.origin() {
            model::MessageForwardOrigin::User(user) => crate::strings::user_display_name(&user, true),
            model::MessageForwardOrigin::Chat { chat }
            | model::MessageForwardOrigin::Channel { chat } => chat.title(),
            model::MessageForwardOrigin::HiddenUser { sender_name }
            | model::MessageForwardOrigin::MessageImport { sender_name } => sender_name,
        })
    }

    pub(crate) fn sender_name_expression(&self) -> gtk::Expression {
        match self.sender() {
            MessageSender::User(user) => {
                let user_expression = gtk::ConstantExpression::new(user);
                expressions::user_display_name(&user_expression)
            }
            MessageSender::Chat(chat) => gtk::ConstantExpression::new(chat)
                .chain_property::<model::Chat>("title")
                .upcast(),
        }
    }

    pub(crate) fn sender_display_name_expression(&self) -> gtk::Expression {
        if self.chat_().is_own_chat() {
            self.forward_info()
                .map(|forward_info| forward_info.origin())
                .map(|forward_origin| match forward_origin {
                    model::MessageForwardOrigin::User(user) => {
                        let user_expression = gtk::ObjectExpression::new(&user);
                        expressions::user_display_name(&user_expression)
                    }
                    model::MessageForwardOrigin::Chat { chat, .. }
                    | model::MessageForwardOrigin::Channel { chat, .. } => {
                        gtk::ConstantExpression::new(chat)
                            .chain_property::<model::Chat>("title")
                            .upcast()
                    }
                    model::MessageForwardOrigin::HiddenUser { sender_name }
                    | model::MessageForwardOrigin::MessageImport { sender_name } => {
                        gtk::ConstantExpression::new(sender_name).upcast()
                    }
                })
                .unwrap_or_else(|| self.sender_name_expression())
        } else {
            self.sender_name_expression()
        }
    }
}

pub(crate) fn is_event_content(content: &tdlib::enums::MessageContent) -> bool {
    use tdlib::enums::MessageContent::*;

    matches!(
        content,
        MessageExpiredPhoto
            | MessageExpiredVideo
            | MessageCall(_)
            | MessageBasicGroupChatCreate(_)
            | MessageSupergroupChatCreate(_)
            | MessageChatChangeTitle(_)
            | MessageChatChangePhoto(_) // TODO: Show photo thumbnail
            | MessageChatDeletePhoto
            | MessageChatAddMembers(_)
            | MessageChatJoinByLink
            | MessageChatJoinByRequest
            | MessageChatDeleteMember(_)
            | MessagePinMessage(_)
            | MessageScreenshotTaken
            | MessageChatSetMessageAutoDeleteTime(_)
            | MessageGameScore(_)
            | MessageContactRegistered
            | MessageForumTopicCreated(_)
            | MessageForumTopicEdited(_)
            | MessageForumTopicIsClosedToggled(_)
            | MessageForumTopicIsHiddenToggled(_)
            | MessageVideoChatScheduled(_)
            | MessageVideoChatStarted(_)
            | MessageVideoChatEnded(_)
            | MessageInviteVideoChatParticipants(_)
            | MessageChatUpgradeTo(_)
            | MessageChatUpgradeFrom(_)
            | MessageChatSetBackground(_)
            | MessageChatSetTheme(_)
            | MessageSuggestProfilePhoto(_)
            | MessageCustomServiceAction(_)
            | MessagePaymentSuccessful(_)
            | MessageGiftedPremium(_)
            | MessageUsersShared(_)
            | MessageChatShared(_)
            | MessageBotWriteAccessAllowed(_)
            | MessageWebAppDataSent(_)
            | MessagePassportDataSent(_)
            | MessageProximityAlertTriggered(_)
            | MessageExpiredVideoNote
            | MessageExpiredVoiceNote
            | MessageGroupCall(_)
            | MessagePollOptionAdded(_)
            | MessagePollOptionDeleted(_)
            | MessageChatOwnerLeft(_)
            | MessageChatOwnerChanged(_)
            | MessageChatHasProtectedContentToggled(_)
            | MessageChatHasProtectedContentDisableRequested(_)
            | MessageChatAddedToCommunity(_)
            | MessageChatRemovedFromCommunity
            | MessageChatJoinFromCommunity(_)
            | MessageBotInvite(_)
            | MessageTonWalletTransfer(_)
            | MessageTonConnectRequest(_)
            | MessageUnpaidMessagesAllowedByLink
            | MessageUpgradedGiftOnChainPurchaseOffer(_)
            | MessageChatBoost(_)
            | MessageSuggestBirthdate(_)
            | MessageManagedBotCreated(_)
            | MessagePaymentSuccessfulBot(_)
            | MessagePaymentRefunded(_)
            | MessagePremiumGiftCode(_)
            | MessageGiveawayCreated(_)
            | MessageGiveawayCompleted(_)
            | MessageGiftedStars(_)
            | MessageGiftedGrams(_)
            | MessageGiveawayPrizeStars(_)
            | MessageGift(_)
            | MessageUpgradedGift(_)
            | MessageRefundedUpgradedGift(_)
            | MessageUpgradedGiftPurchaseOffer(_)
            | MessageUpgradedGiftPurchaseOfferRejected(_)
            | MessagePaidMessagesRefunded(_)
            | MessagePaidMessagePriceChanged(_)
            | MessageDirectMessagePriceChanged(_)
            | MessageChecklistTasksDone(_)
            | MessageChecklistTasksAdded(_)
            | MessageSuggestedPostApprovalFailed(_)
            | MessageSuggestedPostApproved(_)
            | MessageSuggestedPostDeclined(_)
            | MessageSuggestedPostPaid(_)
            | MessageSuggestedPostRefunded(_)
    )
}

#[cfg(test)]
mod tests {
    use tdlib::enums::MessageContent as C;

    use super::is_event_content;

    #[test]
    fn event_lines_are_not_bubbles() {
        assert!(is_event_content(&C::MessageForumTopicCreated(Default::default())));
        assert!(is_event_content(&C::MessageScreenshotTaken));
        assert!(is_event_content(&C::MessageChatBoost(Default::default())));
        assert!(is_event_content(&C::MessageUnpaidMessagesAllowedByLink));
        assert!(!is_event_content(&C::MessageWidget(Default::default())));
        assert!(!is_event_content(&C::MessageText(tdlib::types::MessageText {
            text: Default::default(),
            link_preview: None,
            link_preview_options: None,
        })));
    }
}
