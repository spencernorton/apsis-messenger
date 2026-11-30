mod bot_and_dialogs;
pub(crate) use self::bot_and_dialogs::build_bot_controls_sandbox_preview;
pub(crate) use self::bot_and_dialogs::build_create_poll_sandbox_window;
mod expressions_picker;
mod media_recording;

use std::cell::Cell;
use std::cell::OnceCell;
use std::cell::RefCell;
use std::sync::OnceLock;

use anyhow::anyhow;
use gettextrs::gettext;
use glib::clone;
use gtk::gio;
use gtk::glib;
use adw::prelude::*;
use gtk::subclass::prelude::*;
use gtk::CompositeTemplate;

use std::path::PathBuf;
use std::process::Child;
use std::process::Command;
use std::process::Stdio;
use std::time::Instant;

use crate::ai_local;
use crate::expressions;
use crate::i18n::gettext_f;
use crate::model;
use crate::strings;
use crate::types::MessageId;
use crate::ui;
use crate::utils;

const PHOTO_MIME_TYPES: &[&str] = &["image/png", "image/jpeg", "image/jpg", "image/webp"];

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum ChatActionBarState {
    #[default]
    Composing,
    Replying(i64),
    Editing(i64),
}

impl ChatActionBarState {
    pub(super) fn replying(&self) -> i64 {
        match self {
            Self::Replying(message_id) => *message_id,
            _ => 0,
        }
    }
}

mod imp {
    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/norvitech/apsis-messenger/ui/session/content/chat_action_bar.ui")]
    pub(crate) struct ChatActionBar {
        pub(super) chat: glib::WeakRef<model::Chat>,
        pub(super) chat_action_in_cooldown: Cell<bool>,
        pub(super) state: Cell<ChatActionBarState>,
        /// Reply and text as `load_draft_message` showed them.
        pub(super) loaded_draft: RefCell<Option<(i64, Option<model::BoxedFormattedText>)>>,
        pub(super) expressions_popover: RefCell<Option<gtk::Popover>>,
        pub(super) bot_commands_popover: RefCell<Option<gtk::Popover>>,
        pub(super) bot_commands: RefCell<Vec<tdlib::types::BotCommand>>,
        pub(super) bot_menu_button: RefCell<Option<tdlib::types::BotMenuButton>>,
        pub(super) bot_user_id: Cell<i64>,
        pub(super) active_thread_id: Cell<i64>,
        pub(super) inline_query_seq: Cell<u64>,
        pub(super) link_preview_seq: Cell<u64>,
        pub(super) link_preview_url: RefCell<Option<String>>,
        pub(super) link_preview_disabled_url: RefCell<Option<String>>,
        pub(super) voice_recorder: RefCell<Option<(Child, PathBuf, Instant)>>,
        pub(super) voice_timer_source: RefCell<Option<glib::SourceId>>,
        pub(super) chat_signal_group: OnceCell<glib::SignalGroup>,
        pub(super) basic_group_signal_group: OnceCell<glib::SignalGroup>,
        pub(super) supergroup_signal_group: OnceCell<glib::SignalGroup>,
        pub(super) secret_chat_signal_group: OnceCell<glib::SignalGroup>,
        pub(super) bindings: RefCell<Vec<gtk::ExpressionWatch>>,
        #[template_child]
        pub(super) inline_bot_revealer: TemplateChild<gtk::Revealer>,
        #[template_child]
        pub(super) inline_bot_header_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub(super) inline_bot_close_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) inline_bot_results_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub(super) link_preview_revealer: TemplateChild<gtk::Revealer>,
        #[template_child]
        pub(super) link_preview_thumb: TemplateChild<gtk::Picture>,
        #[template_child]
        pub(super) link_preview_site_label: TemplateChild<gtk::Inscription>,
        #[template_child]
        pub(super) link_preview_title_label: TemplateChild<gtk::Inscription>,
        #[template_child]
        pub(super) link_preview_close_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) top_bar_revealer: TemplateChild<gtk::Revealer>,
        #[template_child]
        pub(super) top_bar_image: TemplateChild<gtk::Image>,
        #[template_child]
        pub(super) top_bar_title_label: TemplateChild<gtk::Inscription>,
        #[template_child]
        pub(super) top_bar_message_label: TemplateChild<gtk::Inscription>,
        #[template_child]
        pub(super) message_entry: TemplateChild<ui::MessageEntry>,
        #[template_child]
        pub(super) send_options_button: TemplateChild<gtk::MenuButton>,
        #[template_child]
        pub(super) record_voice_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) record_video_note_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) scheduled_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) send_message_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) recording_timer_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub(super) select_file_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) restriction_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub(super) mute_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) bot_keyboard_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub(super) bot_commands_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) bot_webapp_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) bot_keyboard_toggle_button: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub(super) action_bar_stack: TemplateChild<gtk::Stack>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ChatActionBar {
        const NAME: &'static str = "PaplChatActionBar";
        type Type = super::ChatActionBar;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();

            klass.install_action(
                "chat-action-bar.cancel-action",
                None,
                move |widget, _, _| {
                    widget.cancel_action();
                },
            );
            klass.install_action_async(
                "chat-action-bar.select-file",
                None,
                |widget, _, _| async move {
                    widget.select_file().await;
                },
            );
            klass.install_action_async(
                "chat-action-bar.send-message",
                None,
                |widget, _, _| async move {
                    if let ChatActionBarState::Editing(_) = widget.imp().state.get() {
                        widget.edit_message().await;
                    } else {
                        widget.send_text_message_with_options(None).await;
                    }
                },
            );
            klass.install_action_async(
                "chat-action-bar.send-silent",
                None,
                |widget, _, _| async move {
                    if !matches!(widget.imp().state.get(), ChatActionBarState::Editing(_)) {
                        let opts = tdlib::types::MessageSendOptions {
                            disable_notification: true,
                            from_background: false,
                            update_order_of_installed_sticker_sets: false,
                            scheduling_state: None,
                            sending_id: 0,
                            ..Default::default()
                        };
                        widget.send_text_message_with_options(Some(opts)).await;
                    }
                },
            );
            klass.install_action_async(
                "chat-action-bar.send-when-online",
                None,
                |widget, _, _| async move {
                    if !matches!(widget.imp().state.get(), ChatActionBarState::Editing(_)) {
                        let opts = tdlib::types::MessageSendOptions {
                            disable_notification: false,
                            from_background: false,
                            update_order_of_installed_sticker_sets: false,
                            scheduling_state: Some(tdlib::enums::MessageSchedulingState::SendWhenOnline),
                            sending_id: 0,
                            ..Default::default()
                        };
                        widget.send_text_message_with_options(Some(opts)).await;
                    }
                },
            );
            klass.install_action(
                "chat-action-bar.schedule-message",
                None,
                move |widget, _, _| {
                    widget.show_schedule_dialog();
                },
            );
            klass.install_action(
                "chat-action-bar.create-poll",
                None,
                move |widget, _, _| {
                    widget.show_create_poll_dialog();
                },
            );
            klass.install_action(
                "chat-action-bar.share-location",
                None,
                move |widget, _, _| {
                    widget.show_share_location_dialog();
                },
            );
            klass.install_action(
                "chat-action-bar.share-contact",
                None,
                move |widget, _, _| {
                    widget.show_share_contact_dialog();
                },
            );
            klass.install_action(
                "chat-action-bar.quick-snippets",
                None,
                move |widget, _, _| {
                    widget.show_quick_snippets_dialog();
                },
            );
            klass.install_action(
                "chat-action-bar.send-as",
                None,
                move |widget, _, _| {
                    widget.show_send_as_dialog();
                },
            );
            klass.install_action(
                "chat-action-bar.start-voice-record",
                None,
                move |widget, _, _| {
                    widget.start_voice_recording();
                },
            );
            klass.install_action(
                "chat-action-bar.cancel-voice-record",
                None,
                move |widget, _, _| {
                    widget.cancel_voice_recording();
                },
            );
            klass.install_action_async(
                "chat-action-bar.finish-voice-record",
                None,
                |widget, _, _| async move {
                    widget.finish_voice_recording().await;
                },
            );
            klass.install_action(
                "chat-action-bar.record-video-note",
                None,
                move |widget, _, _| {
                    widget.show_video_note_dialog();
                },
            );
            klass.install_action(
                "chat-action-bar.show-scheduled",
                None,
                move |widget, _, _| {
                    widget.show_scheduled_dialog();
                },
            );
            klass.install_action_async(
                "chat-action-bar.join-chat",
                None,
                |widget, _, _| async move {
                    let chat = widget.chat().unwrap();
                    match tdlib::functions::join_chat(chat.id(), chat.session_().client_().id())
                        .await
                    {
                        Ok(tdlib::enums::ChatJoinResult::Success(_)) => {
                            let sidebar = utils::ancestor::<_, ui::Sidebar>(&widget);
                            // Select chat recently joined by the user
                            sidebar.set_selected_chat(Some(&chat));
                        }
                        Ok(tdlib::enums::ChatJoinResult::RequestSent) => {
                            utils::show_toast(&widget, gettext("Join request sent"));
                        }
                        Ok(result) => {
                            log::warn!("Chat join not completed: {result:?}");
                            utils::show_toast(&widget, gettext("Could not join this chat"));
                        }
                        Err(e) => {
                            log::warn!("Failed to join chat: {e:?}");
                            utils::show_toast(
                                &widget,
                                gettext_f("Failed to join chat: {error}", &[("error", &e.message)]),
                            );
                        }
                    }
                },
            );
            klass.install_action_async(
                "chat-action-bar.toggle-mute",
                None,
                |widget, _, _| async move {
                    widget.toggle_mute().await;
                },
            );
            klass.install_action_async(
                "chat-action-bar.unblock-chat",
                None,
                |widget, _, _| async move {
                    let chat = widget.chat().unwrap();
                    if let model::ChatType::Private(user) = chat.chat_type() {
                        let message_sender =
                            tdlib::enums::MessageSender::User(tdlib::types::MessageSenderUser {
                                user_id: user.id(),
                            });
                        let result = tdlib::functions::set_message_sender_block_list(
                            message_sender,
                            None,
                            chat.session_().client_().id(),
                        )
                        .await;
                        if let Err(e) = result {
                            log::warn!("Failed to unblock user: {:?}", e);
                        }
                    }
                },
            )
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for ChatActionBar {
        fn properties() -> &'static [glib::ParamSpec] {
            static PROPERTIES: OnceLock<Vec<glib::ParamSpec>> = OnceLock::new();
            PROPERTIES.get_or_init(|| {
                vec![glib::ParamSpecObject::builder::<model::Chat>("chat")
                    .explicit_notify()
                    .build()]
            })
        }

        fn set_property(&self, _id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
            match pspec.name() {
                "chat" => self.obj().set_chat(value.get().unwrap()),
                _ => unimplemented!(),
            }
        }

        fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            match pspec.name() {
                "chat" => self.obj().chat().to_value(),
                _ => unimplemented!(),
            }
        }

        fn constructed(&self) {
            self.parent_constructed();

            let obj = self.obj();

            obj.layout_manager()
                .and_then(|l| l.downcast::<gtk::BoxLayout>().ok())
                .unwrap()
                .set_orientation(gtk::Orientation::Vertical);

            self.message_entry.connect_formatted_text_notify(
                clone!(@weak obj => move |message_entry, _| {
                    // Enable the send-message action only when the message entry contains
                    // at least one non-whitespace character
                    let raw_txt = message_entry
                        .formatted_text()
                        .map(|f| f.0.text)
                        .unwrap_or_default();
                    let should_enable = raw_txt.contains(|c: char| !c.is_whitespace());
                    let is_editing = matches!(obj.imp().state.get(), ChatActionBarState::Editing(_));
                    obj.action_set_enabled("chat-action-bar.send-message", should_enable);
                    obj.imp().send_message_button.set_visible(should_enable || is_editing);
                    obj.imp().record_voice_button.set_visible(!should_enable && !is_editing);
                    obj.imp()
                        .record_video_note_button
                        .set_visible(!should_enable && !is_editing);
                    let can_send_special = should_enable && !is_editing;
                    obj.action_set_enabled("chat-action-bar.send-silent", can_send_special);
                    obj.action_set_enabled("chat-action-bar.schedule-message", can_send_special);
                    let is_private = obj.chat().is_some_and(|c| matches!(c.chat_type(), model::ChatType::Private(_)));
                    obj.action_set_enabled("chat-action-bar.send-when-online", can_send_special && is_private);
                    obj.check_inline_bot_query(&raw_txt);
                    obj.schedule_composer_link_preview(&raw_txt);

                    // Send typing action
                    utils::spawn(clone!(@weak obj => async move {
                        obj.send_chat_action(tdlib::enums::ChatAction::Typing).await;
                    }));
                }),
            );

            self.message_entry
                .connect_paste_clipboard(clone!(@weak obj => move |_| {
                    obj.handle_paste_action();
                }));

            self.message_entry
                .connect_emoji_button_press(clone!(@weak obj => move |_, button| {
                    obj.show_emoji_chooser(&button);
                }));

            // The message entry is always empty at this point, so disable the
            // send-message action
            obj.action_set_enabled("chat-action-bar.send-message", false);
            obj.action_set_enabled("chat-action-bar.send-silent", false);
            obj.action_set_enabled("chat-action-bar.send-when-online", false);
            obj.action_set_enabled("chat-action-bar.schedule-message", false);
            obj.action_set_enabled("chat-action-bar.create-poll", true);

            self.inline_bot_close_button
                .connect_clicked(clone!(@weak obj => move |_| {
                    obj.clear_inline_bot_results();
                }));

            self.link_preview_close_button
                .connect_clicked(clone!(@weak obj => move |_| {
                    obj.dismiss_composer_link_preview();
                }));

            self.bot_commands_button
                .connect_clicked(clone!(@weak obj => move |_| {
                    obj.show_bot_commands_popover();
                }));

            self.bot_webapp_button
                .connect_clicked(clone!(@weak obj => move |_| {
                    obj.open_bot_menu_web_app();
                }));

            self.bot_keyboard_toggle_button
                .connect_toggled(clone!(@weak obj => move |btn| {
                    let imp = obj.imp();
                    let has_rows = imp.bot_keyboard_box.first_child().is_some();
                    imp.bot_keyboard_box.set_visible(btn.is_active() && has_rows);
                }));

            self.message_entry
                .connect_activate(clone!(@weak obj => move |_| {
                    let _ = obj.activate_action("chat-action-bar.send-message", None);
                }));

            self.message_entry
                .connect_activate_silent(clone!(@weak obj => move |_| {
                    let _ = obj.activate_action("chat-action-bar.send-silent", None);
                }));

            self.message_entry
                .connect_cancel(clone!(@weak obj => move |_| {
                    if matches!(
                        obj.imp().state.get(),
                        ChatActionBarState::Replying(_) | ChatActionBarState::Editing(_)
                    ) {
                        obj.cancel_action();
                    }
                }));

            self.message_entry
                .connect_edit_last_message(clone!(@weak obj => move |_| {
                    if matches!(obj.imp().state.get(), ChatActionBarState::Composing) {
                        if let Some(id) = obj.chat().and_then(|c| c.last_editable_text_message_id()) {
                            obj.edit_message_id(id);
                        }
                    }
                }));

            // Multi-file drag-and-drop: open the album composer for dropped files.
            let drop_target = gtk::DropTarget::new(
                gtk::gdk::FileList::static_type(),
                gtk::gdk::DragAction::COPY,
            );
            drop_target.connect_accept(|_, _| true);
            drop_target.connect_drop(clone!(@weak obj => @default-return false, move |_, value, _, _| {
                let Ok(file_list) = value.get::<gtk::gdk::FileList>() else {
                    return false;
                };
                let mut paths: Vec<String> = Vec::new();
                for file in file_list.files() {
                    if paths.len() >= 10 {
                        break;
                    }
                    if let Some(p) = file.path().and_then(|pb| pb.to_str().map(str::to_owned)) {
                        paths.push(p);
                    }
                }
                if paths.is_empty() {
                    return false;
                }
                obj.open_send_media_for_paths(paths);
                true
            }));
            obj.add_controller(drop_target);

            obj.create_signal_groups();
        }

        fn dispose(&self) {
            self.obj().abort_voice_recorder_process();
            self.link_preview_seq
                .set(self.link_preview_seq.get().wrapping_add(1));
            self.inline_bot_revealer.unparent();
            self.link_preview_revealer.unparent();
            self.top_bar_revealer.unparent();
            self.bot_keyboard_box.unparent();
            self.action_bar_stack.unparent();
            if let Some(pop) = self.expressions_popover.take() {
                pop.unparent();
            }
            if let Some(pop) = self.bot_commands_popover.take() {
                pop.unparent();
            }
        }
    }

    impl WidgetImpl for ChatActionBar {}
}

glib::wrapper! {
    pub(crate) struct ChatActionBar(ObjectSubclass<imp::ChatActionBar>)
        @extends gtk::Widget;
}

impl Default for ChatActionBar {
    fn default() -> Self {
        Self::new()
    }
}

impl ChatActionBar {
    pub(crate) fn new() -> Self {
        glib::Object::new()
    }

    pub(super) fn create_signal_groups(&self) {
        let imp = self.imp();

        let chat_signal_group = glib::SignalGroup::new::<model::Chat>();
        chat_signal_group.connect_notify_local(
            Some("notification-settings"),
            clone!(@weak self as obj => move |_, _| {
                obj.update_stack_page();
            }),
        );
        chat_signal_group.connect_notify_local(
            Some("block-list"),
            clone!(@weak self as obj => move |_, _| {
                obj.update_stack_page();
            }),
        );
        chat_signal_group.connect_notify_local(
            Some("last-message"),
            clone!(@weak self as obj => move |_, _| {
                if let Some(markup) = obj
                    .chat()
                    .and_then(|c| c.last_message())
                    .and_then(|m| m.reply_markup())
                {
                    if matches!(
                        markup,
                        tdlib::enums::ReplyMarkup::ShowKeyboard(_)
                            | tdlib::enums::ReplyMarkup::RemoveKeyboard(_)
                    ) {
                        obj.sync_bot_reply_markup(Some(&markup));
                    }
                }
            }),
        );
        imp.chat_signal_group.set(chat_signal_group).unwrap();

        let basic_group_signal_group = glib::SignalGroup::new::<model::BasicGroup>();
        basic_group_signal_group.connect_notify_local(
            Some("status"),
            clone!(@weak self as obj => move |_, _| {
                obj.update_stack_page();
            }),
        );
        imp.basic_group_signal_group
            .set(basic_group_signal_group)
            .unwrap();

        let supergroup_signal_group = glib::SignalGroup::new::<model::Supergroup>();
        supergroup_signal_group.connect_notify_local(
            Some("status"),
            clone!(@weak self as obj => move |_, _| {
                obj.update_stack_page();
            }),
        );
        imp.supergroup_signal_group
            .set(supergroup_signal_group)
            .unwrap();

        let secret_chat_signal_group = glib::SignalGroup::new::<model::SecretChat>();
        secret_chat_signal_group.connect_notify_local(
            Some("state"),
            clone!(@weak self as obj => move |_, _| {
                obj.update_stack_page();
            }),
        );
        imp.secret_chat_signal_group
            .set(secret_chat_signal_group)
            .unwrap();
    }

    pub(super) fn cancel_action(&self) {
        use ChatActionBarState::*;

        if let Editing(_) = self.imp().state.get() {
            // If we were editing, go back to the previous state by loading the
            // draft message if we have one, otherwise just reset everything
            // and go back to the "Composing" state.
            if let Some(draft_message) = self.chat().and_then(|c| c.draft_message()) {
                self.load_draft_message(draft_message);
            } else {
                self.reset();
            }
        } else {
            // We were probably replying, so just go back to "Composing" state
            self.set_state(Composing);
        }
    }

    pub(super) fn set_state(&self, state: ChatActionBarState) {
        let imp = self.imp();
        if imp.state.get() == state {
            return;
        }

        // If we were editing, reset the message entry
        if let ChatActionBarState::Editing(_) = imp.state.get() {
            self.imp().message_entry.set_formatted_text(None);
        }

        // If the new state is "Editing", save the current
        // message composition state as draft message first
        if let ChatActionBarState::Editing(_) = state {
            utils::block_on(async move {
                self.save_message_as_draft().await;
            });
        }

        imp.state.set(state);

        self.update_top_bar();
        self.update_send_button();

        if let ChatActionBarState::Editing(message_id) = state {
            self.load_message_to_edit(message_id);
        }
    }

    pub(super) fn update_top_bar(&self) {
        use ChatActionBarState::*;
        let imp = self.imp();

        match imp.state.get() {
            Composing => {
                imp.top_bar_title_label.set_text(None);
                imp.top_bar_message_label.set_text(None);
                imp.top_bar_revealer.set_reveal_child(false);
            }
            Replying(message_id) => {
                if let Some(message) = self.chat().and_then(|c| c.message(message_id)) {
                    imp.top_bar_title_label
                        .set_text(Some(&strings::message_sender(&message.sender(), true)));
                    imp.top_bar_message_label
                        .set_text(Some(&strings::message_content(&message)));
                } else {
                    imp.top_bar_title_label.set_text(Some(&gettext("Reply")));
                    imp.top_bar_message_label
                        .set_text(Some(&gettext("Loading message…")));
                    self.fetch_top_bar_message(message_id, false);
                }

                imp.top_bar_image
                    .set_icon_name(Some("mail-reply-sender-symbolic"));
                imp.top_bar_revealer.set_reveal_child(true);
            }
            Editing(message_id) => {
                if let Some(message) = self.chat().and_then(|c| c.message(message_id)) {
                    imp.top_bar_title_label
                        .set_text(Some(&gettext("Edit Message")));
                    imp.top_bar_message_label
                        .set_text(Some(&strings::message_content(&message)));
                } else {
                    imp.top_bar_title_label
                        .set_text(Some(&gettext("Edit Message")));
                    imp.top_bar_message_label
                        .set_text(Some(&gettext("Loading message…")));
                    self.fetch_top_bar_message(message_id, true);
                }

                imp.top_bar_image.set_icon_name(Some("edit-symbolic"));
                imp.top_bar_revealer.set_reveal_child(true);
            }
        }
    }

    pub(super) fn update_send_button(&self) {
        use ChatActionBarState::*;
        let imp = self.imp();

        let has_text = imp
            .message_entry
            .formatted_text()
            .is_some_and(|f| f.0.text.contains(|c: char| !c.is_whitespace()));
        match imp.state.get() {
            Editing(_) => {
                imp.send_message_button.set_icon_name("done-symbolic");
                imp.send_message_button.set_visible(true);
                imp.record_voice_button.set_visible(false);
                imp.record_video_note_button.set_visible(false);
                imp.send_options_button.set_visible(false);
            }
            _ => {
                imp.send_message_button.set_icon_name("go-up-symbolic");
                imp.send_message_button.set_visible(has_text);
                imp.record_voice_button.set_visible(!has_text);
                imp.record_video_note_button.set_visible(!has_text);
                imp.send_options_button.set_visible(true);
            }
        }
    }

    pub(super) fn load_message_to_edit(&self, id: MessageId) {
        if let Some(chat) = self.chat() {
            let client_id = chat.session_().client_().id();

            if let Some(message) = chat.message(id) {
                use tdlib::enums::MessageContent::*;
                let editable_ft = match message.content().0 {
                    MessageText(data) => Some(data.text),
                    MessageAnimatedEmoji(data) => Some(tdlib::types::FormattedText {
                        text: data.emoji,
                        entities: vec![],
                    }),
                    MessagePhoto(data) => Some(data.caption),
                    MessageVideo(data) => Some(data.caption),
                    MessageDocument(data) => Some(data.caption),
                    MessageAudio(data) => Some(data.caption),
                    MessageVoiceNote(data) => Some(data.caption),
                    MessageAnimation(data) => Some(data.caption),
                    _ => None,
                };
                if let Some(ft) = editable_ft {
                    utils::block_on(async move {
                        let markdown_text = tdlib::functions::get_markdown_text(
                            ft.clone(),
                            client_id,
                        )
                        .await
                        .map(|tdlib::enums::FormattedText::FormattedText(t)| t)
                        .unwrap_or(ft);

                        let entry = &self.imp().message_entry;
                        entry.set_formatted_text(Some(model::BoxedFormattedText(markdown_text)));
                        entry.move_cursor_to_end();
                        entry.grab_focus();
                    });
                } else {
                    log::warn!("Editing this message type is not supported");
                    self.cancel_action();
                }
            }
        }
    }

    pub(super) fn reset(&self) {
        self.set_state(ChatActionBarState::Composing);
        self.clear_composer_link_preview();
        self.imp().message_entry.set_formatted_text(None);
    }

    pub(super) fn clear_composer_link_preview(&self) {
        let imp = self.imp();
        imp.link_preview_seq
            .set(imp.link_preview_seq.get().wrapping_add(1));
        imp.link_preview_url.replace(None);
        imp.link_preview_disabled_url.replace(None);
        imp.link_preview_revealer.set_reveal_child(false);
        imp.link_preview_thumb.set_paintable(gtk::gdk::Paintable::NONE);
        imp.link_preview_thumb.set_visible(false);
        imp.link_preview_site_label.set_text(None);
        imp.link_preview_title_label.set_text(None);
    }

    fn dismiss_composer_link_preview(&self) {
        let imp = self.imp();
        if let Some(url) = imp.link_preview_url.borrow().clone() {
            imp.link_preview_disabled_url.replace(Some(url));
        }
        imp.link_preview_revealer.set_reveal_child(false);
    }

    fn schedule_composer_link_preview(&self, raw_text: &str) {
        let imp = self.imp();
        let Some(chat) = self.chat() else {
            self.clear_composer_link_preview();
            return;
        };
        if crate::secret_chat::is_secret_chat(&chat) {
            self.clear_composer_link_preview();
            return;
        }
        let first_url = utils::extract_http_urls(raw_text).into_iter().next();
        let Some(url) = first_url else {
            if imp.link_preview_url.borrow().is_some()
                || imp.link_preview_revealer.reveals_child()
            {
                self.clear_composer_link_preview();
            }
            return;
        };
        if imp.link_preview_disabled_url.borrow().as_deref() == Some(url.as_str()) {
            return;
        }
        if imp.link_preview_url.borrow().as_deref() == Some(url.as_str()) {
            return;
        }

        imp.link_preview_disabled_url.replace(None);
        imp.link_preview_url.replace(Some(url.clone()));
        let seq = imp.link_preview_seq.get().wrapping_add(1);
        imp.link_preview_seq.set(seq);

        let session = chat.session_();
        let client_id = session.client_().id();
        let text_copy = raw_text.to_string();
        glib::timeout_add_local_once(
            std::time::Duration::from_millis(400),
            clone!(@weak self as obj, @weak session => move || {
                if obj.imp().link_preview_seq.get() != seq {
                    return;
                }
                utils::spawn(clone!(@weak obj, @weak session => async move {
                    let formatted = tdlib::types::FormattedText {
                        text: text_copy,
                        entities: vec![],
                    };
                    let Ok(tdlib::enums::LinkPreview::LinkPreview(preview)) =
                        tdlib::functions::get_link_preview(formatted, None, client_id).await
                    else {
                        if obj.imp().link_preview_seq.get() == seq {
                            obj.imp().link_preview_revealer.set_reveal_child(false);
                        }
                        return;
                    };
                    if obj.imp().link_preview_seq.get() != seq {
                        return;
                    }
                    let imp = obj.imp();
                    let site = super::message_row_link_preview::display_site_name(
                        &preview.site_name,
                        &preview.display_url,
                        &preview.url,
                    );
                    let title = if !preview.title.trim().is_empty() {
                        preview.title.trim().to_string()
                    } else if !preview.description.text.trim().is_empty() {
                        preview
                            .description
                            .text
                            .split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ")
                    } else {
                        preview.display_url.clone()
                    };
                    imp.link_preview_site_label.set_text(Some(&site));
                    imp.link_preview_title_label.set_text(Some(&title));
                    imp.link_preview_thumb.set_paintable(gtk::gdk::Paintable::NONE);
                    imp.link_preview_thumb.set_visible(false);
                    if let Some(cover) =
                        super::message_row_link_preview::extract_link_preview_cover(&preview)
                    {
                        super::message_row_link_preview::load_cover_into_picture(
                            &imp.link_preview_thumb,
                            &cover,
                            Some(&session),
                        );
                    }
                    imp.link_preview_revealer.set_reveal_child(true);
                }));
            }),
        );
    }

    fn effective_link_preview_options(&self) -> Option<tdlib::types::LinkPreviewOptions> {
        if let Some(chat) = self.chat() {
            if let Some(secret_opts) = crate::secret_chat::link_preview_options(&chat) {
                return Some(secret_opts);
            }
        }
        if self.imp().link_preview_disabled_url.borrow().is_some() {
            return Some(tdlib::types::LinkPreviewOptions {
                is_disabled: true,
                url: String::new(),
                force_small_media: false,
                force_large_media: false,
                show_above_text: false,
            });
        }
        None
    }

    pub(super) async fn compose_text_message(&self) -> Option<tdlib::enums::InputMessageContent> {
        if let Some(mut formatted_text) = self.imp().message_entry.as_markdown().await {
            if formatted_text.text.trim_start().starts_with('/') {
                let snippets = crate::snippets::load_snippets();
                if let Some(expanded) =
                    crate::snippets::expand_slash_trigger(&formatted_text.text, &snippets)
                {
                    formatted_text = tdlib::types::FormattedText {
                        text: expanded,
                        entities: vec![],
                    };
                }
            }
            // Lone Telegram dice emojis roll live animated dice (not supported in channels/secret chats).
            if formatted_text.entities.is_empty()
                && !matches!(self.imp().state.get(), ChatActionBarState::Editing(_))
            {
                let trimmed = formatted_text.text.trim();
                let is_dice = matches!(trimmed, "🎲" | "🎯" | "🏀" | "⚽" | "🎳" | "🎰");
                let dice_allowed = self.chat().is_some_and(|c| {
                    !matches!(c.chat_type(), model::ChatType::Secret(_))
                        && !matches!(
                            c.chat_type(),
                            model::ChatType::Supergroup(ref sg) if sg.is_channel()
                        )
                });
                if is_dice && dice_allowed {
                    return Some(tdlib::enums::InputMessageContent::InputMessageDice(
                        tdlib::types::InputMessageDice {
                            emoji: trimmed.to_string(),
                            clear_draft: true,
                        },
                    ));
                }
            }

            let content = tdlib::types::InputMessageText {
                text: formatted_text,
                link_preview_options: self.effective_link_preview_options(),
                clear_draft: true,
            };

            Some(tdlib::enums::InputMessageContent::InputMessageText(content))
        } else {
            None
        }
    }

    pub(crate) fn set_active_thread_id(&self, thread_id: i64) {
        self.imp().active_thread_id.set(thread_id);
    }

    pub(crate) fn active_thread_id(&self) -> i64 {
        self.imp().active_thread_id.get()
    }

    pub(crate) fn prefill_text(&self, text: &str) {
        let ft = tdlib::types::FormattedText {
            text: text.to_string(),
            entities: vec![],
        };
        self.imp()
            .message_entry
            .set_formatted_text(Some(model::BoxedFormattedText(ft)));
        self.imp().message_entry.move_cursor_to_end();
        self.imp().message_entry.grab_focus();
    }

    pub(crate) fn open_send_media_for_path(&self, path: String) {
        self.open_send_media_for_paths(vec![path]);
    }

    pub(crate) fn open_send_media_for_paths(&self, paths: Vec<String>) {
        let Some(parent) = self.root().and_downcast::<gtk::Window>() else {
            return;
        };
        let Some(chat) = self.chat() else {
            return;
        };
        let limited: Vec<String> = paths.into_iter().take(10).collect();
        let reply_id = self.imp().state.get().replying();
        let chat_id = chat.id();
        let window = ui::SendMediaWindow::new_many(
            Some(&parent),
            &chat,
            limited,
            reply_id,
            self.active_thread_id(),
        );
        window.connect_sent(clone!(@weak self as obj => move |_| {
            if obj.chat().map(|c| c.id()) == Some(chat_id)
                && obj.imp().state.get() == ChatActionBarState::Replying(reply_id)
            {
                obj.set_state(ChatActionBarState::Composing);
            }
        }));
        window.present();
    }

    pub(super) fn fetch_top_bar_message(&self, message_id: i64, is_edit: bool) {
        let Some(chat) = self.chat() else {
            return;
        };
        let chat_id = chat.id();
        utils::spawn(clone!(@weak self as obj, @weak chat => async move {
            let expected = if is_edit {
                ChatActionBarState::Editing(message_id)
            } else {
                ChatActionBarState::Replying(message_id)
            };
            match chat.fetch_message(message_id).await {
                Ok(msg) => {
                    if obj.chat().map(|c| c.id()) == Some(chat_id)
                        && obj.imp().state.get() == expected
                    {
                        if !is_edit {
                            obj.imp()
                                .top_bar_title_label
                                .set_text(Some(&strings::message_sender(&msg.sender(), true)));
                        }
                        obj.imp()
                            .top_bar_message_label
                            .set_text(Some(&strings::message_content(&msg)));
                    }
                }
                Err(_) => {
                    if obj.chat().map(|c| c.id()) == Some(chat_id)
                        && obj.imp().state.get() == expected
                    {
                        if !is_edit {
                            obj.imp().top_bar_title_label.set_text(Some(&gettext("Unknown")));
                        }
                        obj.imp()
                            .top_bar_message_label
                            .set_text(Some(&gettext("Deleted Message")));
                    }
                }
            }
        }));
    }

    pub(super) async fn edit_message(&self) {
        if let Some(chat) = self.chat() {
            if let ChatActionBarState::Editing(message_id) = self.imp().state.get() {
                let client_id = chat.session_().client_().id();
                let chat_id = chat.id();
                let is_text_msg = chat
                    .message(message_id)
                    .is_none_or(|m| {
                        matches!(
                            m.content().0,
                            tdlib::enums::MessageContent::MessageText(_)
                                | tdlib::enums::MessageContent::MessageAnimatedEmoji(_)
                        )
                    });

                if is_text_msg {
                    if let Some(message) = self.compose_text_message().await {
                        if let Err(e) = tdlib::functions::edit_message_text(
                            chat_id, message_id, message, client_id,
                        )
                        .await
                        {
                            log::warn!("Error editing text message: {:?}", e);
                        }
                        self.cancel_action();
                    }
                } else {
                    let caption = self.imp().message_entry.as_markdown().await;
                    // Keep a caption another client placed above the media there.
                    let show_caption_above_media = chat.message(message_id).is_some_and(|m| {
                        use tdlib::{enums::MessageContent as C, types as T};
                        matches!(
                            m.content().0,
                            C::MessagePhoto(T::MessagePhoto { show_caption_above_media: true, .. })
                                | C::MessageVideo(T::MessageVideo { show_caption_above_media: true, .. })
                                | C::MessageAnimation(T::MessageAnimation {
                                    show_caption_above_media: true,
                                    ..
                                })
                        )
                    });
                    if let Err(e) = tdlib::functions::edit_message_caption(
                        chat_id,
                        message_id,
                        caption,
                        show_caption_above_media,
                        client_id,
                    )
                    .await
                    {
                        log::warn!("Error editing media caption: {:?}", e);
                    }
                    self.cancel_action();
                }
            }
        }
    }

    pub(super) async fn send_text_message_with_options(&self, options: Option<tdlib::types::MessageSendOptions>) {
        if let Some(chat) = self.chat() {
            if let Some(message) = self.compose_text_message().await {
                let is_scheduled = options
                    .as_ref()
                    .and_then(|o| o.scheduling_state.as_ref())
                    .is_some();
                let is_silent = options.as_ref().is_some_and(|o| o.disable_notification);
                let client_id = chat.session_().client_().id();
                let chat_id = chat.id();
                let message_id = match self.imp().state.get() {
                    ChatActionBarState::Replying(id) => id,
                    _ => 0,
                };
                let reply_to = utils::reply_to_message(message_id);

                let thread_id = self.imp().active_thread_id.get();
                match tdlib::functions::send_message(chat_id, utils::send_topic(thread_id, &reply_to), reply_to, options, message, client_id).await {
                    Ok(_) => {
                        if is_scheduled {
                            utils::show_toast(self, gettext("Message scheduled"));
                            self.refresh_scheduled_button();
                        } else if is_silent {
                            utils::show_toast(self, gettext("Sent silently"));
                        }
                    }
                    Err(e) => {
                        log::warn!("Error sending a message: {:?}", e);
                        utils::show_toast(
                            self,
                            gettext_f("Failed to send: {error}", &[("error", &e.message)]),
                        );
                    }
                }

                self.reset();
            }
        }
    }

    pub(super) fn is_chat_muted(&self) -> bool {
        let chat = self.chat().unwrap();
        let notifications = chat.notification_settings().0;
        if notifications.use_default_mute_for {
            chat.session_()
                .channel_chats_notification_settings()
                .0
                .mute_for
                != 0
        } else {
            notifications.mute_for != 0
        }
    }

    pub(super) async fn toggle_mute(&self) {
        let chat = self.chat().unwrap();
        let mut notifications = chat.clone().notification_settings().0;
        let default = chat.session_().channel_chats_notification_settings().0;
        if default.mute_for == notifications.mute_for {
            notifications.use_default_mute_for = false;
            if notifications.mute_for == 0 {
                let now = glib::DateTime::now_utc().unwrap().to_unix() as i32;
                notifications.mute_for = i32::MAX - now
            } else {
                notifications.mute_for = 0
            }
        } else {
            notifications.use_default_mute_for = true;
        }

        let result = tdlib::functions::set_chat_notification_settings(
            chat.id(),
            notifications.clone(),
            chat.session_().client_().id(),
        )
        .await;
        if let Err(e) = result {
            log::warn!("Failed to unmute/mute chat: {:?}", e);
        }
    }

    /// Whether the entry still shows the loaded draft. Saving it then would only rewrite the draft,
    /// and lose one this can't show: a rich message, or a reply to another chat's message.
    fn draft_unchanged(&self) -> bool {
        let imp = self.imp();
        *imp.loaded_draft.borrow()
            == Some((imp.state.get().replying(), imp.message_entry.formatted_text()))
    }

    pub(super) async fn save_message_as_draft(&self) {
        if let Some(chat) = self.chat() {
            if !crate::secret_chat::allow_cloud_draft_sync(&chat) || self.draft_unchanged() {
                return;
            }
            let client_id = chat.session_().client_().id();
            let chat_id = chat.id();
            let reply_to_message_id =
                if let ChatActionBarState::Replying(id) = self.imp().state.get() {
                    id
                } else {
                    0
                };
            let draft_message = match self.compose_text_message().await {
                Some(tdlib::enums::InputMessageContent::InputMessageText(message)) => Some(
                    text_draft(reply_to_message_id, message.text, message.link_preview_options),
                ),
                _ => None,
            };

            // Save draft message
            let result =
                tdlib::functions::set_chat_draft_message(chat_id, None, draft_message, client_id)
                    .await;
            if let Err(e) = result {
                log::warn!("Error setting a draft message: {:?}", e);
            }
        }
    }

    pub(super) fn load_draft_message(&self, message: model::BoxedDraftMessage) {
        let imp = self.imp();

        match &message.0.reply_to {
            Some(tdlib::enums::InputMessageReplyTo::Message(reply)) if reply.message_id != 0 => {
                self.set_state(ChatActionBarState::Replying(reply.message_id));
            }
            _ => self.set_state(ChatActionBarState::Composing),
        }

        if let tdlib::enums::DraftMessageContent::Text(content) = message.0.content {
            imp.message_entry
                .set_formatted_text(Some(model::BoxedFormattedText(content.text)));
        } else {
            log::warn!("Unexpected draft message type: {:?}", message.0.content);
            imp.message_entry.set_formatted_text(None);
        }
        imp.loaded_draft
            .replace(Some((imp.state.get().replying(), imp.message_entry.formatted_text())));
    }

    pub(super) async fn send_chat_action(&self, action: tdlib::enums::ChatAction) {
        if utils::setting_bool("ghost-mode", false) {
            return;
        }
        let imp = self.imp();
        if imp.chat_action_in_cooldown.get() {
            return;
        }

        if let Some(chat) = self.chat() {
            let client_id = chat.session_().client_().id();
            let chat_id = chat.id();

            // Enable chat action cooldown right away
            imp.chat_action_in_cooldown.set(true);

            // Send typing action
            let result =
                tdlib::functions::send_chat_action(chat_id, None, Some(action), client_id).await;
            if result.is_ok() {
                glib::timeout_add_seconds_local_once(
                    5,
                    clone!(@weak self as obj =>move || {
                        obj.imp().chat_action_in_cooldown.set(false);
                    }),
                );
            } else {
                imp.chat_action_in_cooldown.set(false);
            }
        }
    }

    pub(crate) fn handle_paste_action(&self) {
        if let Some(chat) = self.chat() {
            utils::spawn(clone!(@weak self as obj => async move {
                if let Err(e) = obj.handle_image_clipboard(chat).await {
                    log::warn!("Error on pasting an image: {:?}", e);
                }
            }));
        }
    }

    pub(super) async fn handle_image_clipboard(&self, chat: model::Chat) -> Result<(), anyhow::Error> {
        if let Ok((stream, mime)) = self
            .clipboard()
            .read_future(PHOTO_MIME_TYPES, glib::Priority::DEFAULT)
            .await
        {
            let extension = match mime.as_str() {
                "image/png" => "png",
                "image/jpeg" | "image/jpg" => "jpg",
                "image/webp" => "webp",
                _ => return Ok(()),
            };

            let temp_dir = utils::temp_dir()
                .ok_or_else(|| anyhow!("The temporary directory doesn't exist"))?;
            let path = temp_dir.join("clipboard").with_extension(extension);

            save_stream_to_file(stream, &path).await?;
            utils::set_file_mode(&path, 0o600);

            // Clipboard paste also respects the active forum topic.
            let Some(parent) = self.root().and_downcast::<gtk::Window>() else {
                return Ok(());
            };
            let _ = &parent;
            let Some(path) = path.to_str().map(str::to_owned) else {
                return Ok(());
            };
            let _ = &chat;
            self.open_send_media_for_paths(vec![path]);
        }

        Ok(())
    }

    pub(crate) fn chat(&self) -> Option<model::Chat> {
        self.imp().chat.upgrade()
    }

    pub(super) fn set_chat(&self, chat: Option<&model::Chat>) {
        if self.chat().as_ref() == chat {
            return;
        }
        self.abort_voice_recorder_process();
        self.clear_inline_bot_results();
        self.clear_composer_link_preview();
        self.imp().active_thread_id.set(0);

        // Snapshot the outgoing chat's draft synchronously, before the
        // switch below replaces the current chat and resets/loads the
        // entry. Spawning save_message_as_draft() here would run after
        // the switch and read (or clear) the *new* chat's draft instead,
        // losing the outgoing text (upstream #611). An untouched draft stays as it is.
        if let Some(outgoing_chat) = self.chat().filter(|_| !self.draft_unchanged()) {
            let reply_to_message_id =
                if let ChatActionBarState::Replying(id) = self.imp().state.get() {
                    id
                } else {
                    0
                };
            // Keep the reply target even when nothing was typed yet.
            let formatted_text = self
                .imp()
                .message_entry
                .formatted_text()
                .map(|text| text.0)
                .or_else(|| {
                    (reply_to_message_id != 0).then(|| tdlib::types::FormattedText {
                        text: String::new(),
                        entities: vec![],
                    })
                });
            let link_preview_options = crate::secret_chat::link_preview_options(&outgoing_chat);
            let draft_message = formatted_text
                .map(|text| text_draft(reply_to_message_id, text, link_preview_options));
            // Update the local cache synchronously so a quick A -> B -> A
            // switch reloads this snapshot, not the pre-save draft.
            outgoing_chat
                .set_draft_message(draft_message.clone().map(model::BoxedDraftMessage));
            if crate::secret_chat::allow_cloud_draft_sync(&outgoing_chat) {
                let client_id = outgoing_chat.session_().client_().id();
                let chat_id = outgoing_chat.id();
                utils::spawn(async move {
                    let result = tdlib::functions::set_chat_draft_message(
                        chat_id,
                        None,
                        draft_message,
                        client_id,
                    )
                    .await;
                    if let Err(e) = result {
                        log::warn!("Error setting a draft message: {:?}", e);
                    }
                });
            }
        }

        let imp = self.imp();
        let mut bindings = imp.bindings.borrow_mut();
        while let Some(binding) = bindings.pop() {
            binding.unwatch();
        }

        imp.loaded_draft.replace(None);
        if let Some(chat) = chat {
            if let Some(draft_message) = chat.draft_message() {
                self.load_draft_message(draft_message);
            } else {
                self.reset();
            }

            imp.chat_action_in_cooldown.set(false);

            // Handle restriction_label caption
            let restriction_label_binding = expressions::restriction_expression(chat).bind(
                &*imp.restriction_label,
                "label",
                Some(chat),
            );

            bindings.push(restriction_label_binding);
        }

        imp.chat.set(chat);

        self.update_stack_page();
        self.update_signal_groups();
        self.refresh_scheduled_button();
        self.refresh_bot_controls();

        if chat.is_some()
            && self.imp().action_bar_stack.visible_child_name().as_deref() == Some("entry")
        {
            self.imp().message_entry.grab_focus();
        }

        self.notify("chat");
    }

    pub(crate) fn reply_to_message_id(&self, id: MessageId) {
        self.set_state(ChatActionBarState::Replying(id));
        self.imp().message_entry.grab_focus();
    }

    pub(crate) fn edit_message_id(&self, id: MessageId) {
        self.set_state(ChatActionBarState::Editing(id));
        self.imp().message_entry.grab_focus();
    }

    pub(super) fn update_stack_page(&self) {
        if let Some(chat) = self.chat() {
            let imp = self.imp();

            match chat.chat_type() {
                model::ChatType::Private(user) => {
                    let is_deleted = matches!(user.user_type().0, tdlib::enums::UserType::Deleted);
                    let is_blocked = chat.is_blocked();
                    if is_deleted {
                        // TODO: Add delete chat button
                        imp.action_bar_stack.set_visible_child_name("entry");
                    } else if is_blocked {
                        imp.action_bar_stack.set_visible_child_name("unblock");
                    } else {
                        imp.action_bar_stack.set_visible_child_name("entry");
                    }
                }
                model::ChatType::Secret(secret) => {
                    let is_blocked = chat.is_blocked();
                    match secret.state() {
                        model::SecretChatState::Pending => {
                            imp.action_bar_stack.set_visible_child_name("secret-pending");
                        }
                        model::SecretChatState::Closed => {
                            imp.action_bar_stack.set_visible_child_name("secret-closed");
                        }
                        model::SecretChatState::Ready => {
                            if is_blocked {
                                imp.action_bar_stack.set_visible_child_name("unblock");
                            } else {
                                imp.action_bar_stack.set_visible_child_name("entry");
                            }
                        }
                    }
                }
                model::ChatType::Supergroup(data) if data.is_channel() => match data.status().0 {
                    tdlib::enums::ChatMemberStatus::Creator(_)
                    | tdlib::enums::ChatMemberStatus::Administrator(_) => {
                        imp.action_bar_stack.set_visible_child_name("entry");
                    }
                    tdlib::enums::ChatMemberStatus::Left => {
                        imp.action_bar_stack.set_visible_child_name("join");
                    }
                    _ => {
                        imp.action_bar_stack.set_visible_child_name("mute");

                        if self.is_chat_muted() {
                            imp.mute_button.set_label(&gettext("Unmute"));
                        } else {
                            imp.mute_button.set_label(&gettext("Mute"));
                        }
                    }
                },
                model::ChatType::Supergroup(data) => match data.status().0 {
                    tdlib::enums::ChatMemberStatus::Restricted(data)
                        if !data.permissions.can_send_basic_messages =>
                    {
                        imp.action_bar_stack.set_visible_child_name("restricted");
                    }
                    tdlib::enums::ChatMemberStatus::Left => {
                        imp.action_bar_stack.set_visible_child_name("join");
                    }
                    _ => {
                        imp.action_bar_stack.set_visible_child_name("entry");
                    }
                },
                model::ChatType::BasicGroup(data) => match data.status().0 {
                    tdlib::enums::ChatMemberStatus::Restricted(_) => {
                        imp.action_bar_stack.set_visible_child_name("restricted");
                    }
                    tdlib::enums::ChatMemberStatus::Left => {
                        imp.action_bar_stack.set_visible_child_name("join");
                    }
                    _ => {
                        imp.action_bar_stack.set_visible_child_name("entry");
                    }
                },
            }
        }
    }

    pub(super) fn update_signal_groups(&self) {
        let imp = self.imp();

        let chat = self.chat();
        imp.chat_signal_group
            .get()
            .unwrap()
            .set_target(chat.as_ref());

        let basic_group = chat
            .as_ref()
            .and_then(|c| c.chat_type().basic_group().cloned());
        imp.basic_group_signal_group
            .get()
            .unwrap()
            .set_target(basic_group.as_ref());

        let supergroup = chat.and_then(|c| c.chat_type().supergroup().cloned());
        imp.supergroup_signal_group
            .get()
            .unwrap()
            .set_target(supergroup.as_ref());
    }

    pub(super) fn current_bot_user_id(&self) -> i64 {
        let stored = self.imp().bot_user_id.get();
        if stored != 0 {
            return stored;
        }
        self.chat()
            .and_then(|c| c.chat_type().user())
            .map(|u| u.id())
            .unwrap_or(0)
    }

    pub(super) fn refresh_bot_controls(&self) {
        let imp = self.imp();
        imp.bot_commands.borrow_mut().clear();
        *imp.bot_menu_button.borrow_mut() = None;
        imp.bot_user_id.set(0);
        imp.bot_commands_button.set_visible(false);
        imp.bot_webapp_button.set_visible(false);
        self.sync_bot_reply_markup(None);

        let Some(chat) = self.chat() else {
            return;
        };
        if let Some(markup) = chat.last_message().and_then(|m| m.reply_markup()) {
            self.sync_bot_reply_markup(Some(&markup));
        }

        let Some(user) = chat.chat_type().user() else {
            return;
        };
        if !matches!(user.user_type().0, tdlib::enums::UserType::Bot(_)) {
            return;
        }
        let bot_user_id = user.id();
        imp.bot_user_id.set(bot_user_id);
        let client_id = chat.session_().client_().id();
        utils::spawn(clone!(@weak self as obj => async move {
            if let Ok(tdlib::enums::UserFullInfo::UserFullInfo(full)) =
                tdlib::functions::get_user_full_info(bot_user_id, client_id).await
            {
                if obj.imp().bot_user_id.get() != bot_user_id {
                    return;
                }
                if let Some(bot_info) = full.bot_info {
                    obj.apply_bot_info(bot_info.commands, bot_info.menu_button);
                }
            }
        }));
    }

    pub(super) fn apply_bot_info(
        &self,
        commands: Vec<tdlib::types::BotCommand>,
        menu_button: Option<tdlib::types::BotMenuButton>,
    ) {
        let imp = self.imp();
        imp.bot_commands_button.set_visible(!commands.is_empty());
        imp.bot_commands.replace(commands);
        match menu_button {
            Some(mb) => {
                let label = if mb.text.trim().is_empty() {
                    gettext("Menu")
                } else {
                    mb.text.clone()
                };
                let pill_lbl = gtk::Label::builder()
                    .label(&label)
                    .ellipsize(gtk::pango::EllipsizeMode::End)
                    .max_width_chars(14)
                    .build();
                imp.bot_webapp_button.set_child(Some(&pill_lbl));
                imp.bot_webapp_button.set_visible(true);
                imp.bot_menu_button.replace(Some(mb));
            }
            None => {
                imp.bot_webapp_button.set_visible(false);
                imp.bot_menu_button.replace(None);
            }
        }
    }

    pub(crate) fn sync_bot_reply_markup(&self, markup: Option<&tdlib::enums::ReplyMarkup>) {
        use tdlib::enums::ReplyMarkup;
        match markup {
            Some(ReplyMarkup::ShowKeyboard(kb)) => self.render_bot_keyboard(kb),
            Some(ReplyMarkup::RemoveKeyboard(_)) | None => self.clear_bot_keyboard(),
            Some(_) => {}
        }
    }

    pub(super) fn clear_bot_keyboard(&self) {
        let imp = self.imp();
        while let Some(child) = imp.bot_keyboard_box.first_child() {
            imp.bot_keyboard_box.remove(&child);
        }
        imp.bot_keyboard_box.set_visible(false);
        imp.bot_keyboard_toggle_button.set_visible(false);
        imp.bot_keyboard_toggle_button.set_active(false);
        imp.message_entry
            .set_placeholder_text(Some(&gettext("Message")));
    }

    pub(super) fn render_bot_keyboard(&self, kb: &tdlib::types::ReplyMarkupShowKeyboard) {
        let imp = self.imp();
        while let Some(child) = imp.bot_keyboard_box.first_child() {
            imp.bot_keyboard_box.remove(&child);
        }
        let one_time = kb.one_time;
        let mut added_rows = 0usize;
        for row in &kb.rows {
            if row.is_empty() {
                continue;
            }
            let row_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            row_box.set_homogeneous(true);
            row_box.set_hexpand(true);
            row_box.set_margin_start(8);
            row_box.set_margin_end(8);
            row_box.set_margin_top(2);
            row_box.set_margin_bottom(2);
            for button in row {
                let btn = gtk::Button::with_label(&button.text);
                btn.set_hexpand(true);
                btn.add_css_class("bot-kb-button");
                let btn_text = button.text.clone();
                let btn_type = button.r#type.clone();
                btn.connect_clicked(clone!(@weak self as obj => move |_| {
                    obj.activate_bot_keyboard_button(&btn_text, btn_type.clone(), one_time);
                }));
                row_box.append(&btn);
            }
            imp.bot_keyboard_box.append(&row_box);
            added_rows += 1;
        }
        if !kb.input_field_placeholder.is_empty() {
            imp.message_entry
                .set_placeholder_text(Some(&kb.input_field_placeholder));
        }
        let has_rows = added_rows > 0;
        imp.bot_keyboard_toggle_button.set_visible(has_rows);
        imp.bot_keyboard_toggle_button.set_active(has_rows);
        imp.bot_keyboard_box.set_visible(has_rows);
    }

    pub(super) fn activate_bot_keyboard_button(
        &self,
        text: &str,
        btn_type: tdlib::enums::KeyboardButtonType,
        one_time: bool,
    ) {
        use tdlib::enums::KeyboardButtonType;
        match btn_type {
            KeyboardButtonType::Text => {
                if self.chat().is_none() {
                    utils::show_toast(
                        self,
                        gettext_f("Bot Button: {text}", &[("text", text)]),
                    );
                    return;
                }
                let content = tdlib::enums::InputMessageContent::InputMessageText(
                    tdlib::types::InputMessageText {
                        text: tdlib::types::FormattedText {
                            text: text.to_string(),
                            entities: vec![],
                        },
                        link_preview_options: self.chat().and_then(|c| crate::secret_chat::link_preview_options(&c)),
                        clear_draft: true,
                    },
                );
                if one_time {
                    self.imp().bot_keyboard_box.set_visible(false);
                    self.imp().bot_keyboard_toggle_button.set_active(false);
                }
                utils::spawn(clone!(@weak self as obj => async move {
                    obj.send_input_content(content, None).await;
                }));
            }
            KeyboardButtonType::RequestPhoneNumber => self.confirm_share_own_phone(),
            KeyboardButtonType::RequestLocation => self.show_share_location_dialog(),
            KeyboardButtonType::RequestPoll(_) => self.show_create_poll_dialog(),
            KeyboardButtonType::WebApp(w) => {
                let Some(chat) = self.chat() else {
                    utils::show_toast(self, gettext("Bot Mini App (Demo)"));
                    return;
                };
                let parent = self.root().and_downcast::<gtk::Window>();
                let bot_user_id = self.current_bot_user_id();
                let client_id = chat.session_().client_().id();
                crate::mini_apps::open_keyboard_web_app(
                    parent.as_ref(),
                    bot_user_id,
                    text,
                    &w.url,
                    client_id,
                );
            }
            KeyboardButtonType::RequestUsers(_)
            | KeyboardButtonType::RequestChat(_)
            | KeyboardButtonType::RequestManagedBot(_) => {
                utils::show_toast(self, gettext("This bot request is not supported yet"));
            }
        }
    }

    pub(super) fn confirm_share_own_phone(&self) {
        let Some(chat) = self.chat() else {
            utils::show_toast(self, gettext("Share Phone Number (Demo)"));
            return;
        };
        let Some(parent) = self.root().and_downcast::<gtk::Window>() else {
            return;
        };
        let phone = chat.session_().me_().phone_number();
        utils::spawn(clone!(@weak self as obj => async move {
            let dialog = adw::MessageDialog::new(
                Some(&parent),
                Some(&gettext("Share Phone Number?")),
                Some(&gettext_f(
                    "The bot requested your phone number. Share {phone}?",
                    &[("phone", &phone)],
                )),
            );
            dialog.add_responses(&[("cancel", &gettext("_Cancel")), ("share", &gettext("_Share"))]);
            dialog.set_default_response(Some("cancel"));
            dialog.set_close_response("cancel");
            dialog.set_response_appearance("share", adw::ResponseAppearance::Suggested);
            if dialog.choose_future().await != "share" {
                return;
            }
            let Some(chat) = obj.chat() else {
                return;
            };
            let me = chat.session_().me_();
            let content = tdlib::enums::InputMessageContent::InputMessageContact(
                tdlib::types::InputMessageContact {
                    contact: tdlib::types::Contact {
                        phone_number: me.phone_number(),
                        first_name: me.first_name(),
                        last_name: me.last_name(),
                        vcard: String::new(),
                        user_id: me.id(),
                    },
                },
            );
            obj.send_input_content(content, None).await;
        }));
    }

    pub(super) fn show_bot_commands_popover(&self) {
        if let Some(old) = self.imp().bot_commands_popover.take() {
            old.popdown();
            old.unparent();
        }
        let commands = self.imp().bot_commands.borrow().clone();
        if commands.is_empty() {
            return;
        }

        let popover = gtk::Popover::builder()
            .has_arrow(true)
            .autohide(true)
            .build();
        let list = gtk::Box::new(gtk::Orientation::Vertical, 2);
        list.set_margin_top(6);
        list.set_margin_bottom(6);
        list.set_margin_start(6);
        list.set_margin_end(6);

        for cmd in commands {
            let label_text = if cmd.description.trim().is_empty() {
                format!("/{}", cmd.command)
            } else {
                format!("/{} — {}", cmd.command, cmd.description.trim())
            };
            let label = gtk::Label::new(Some(&label_text));
            label.set_xalign(0.0);
            let btn = gtk::Button::builder().child(&label).build();
            btn.add_css_class("flat");
            let command_text = format!("/{} ", cmd.command);
            btn.connect_clicked(clone!(@weak self as obj, @weak popover => move |_| {
                popover.popdown();
                obj.prefill_text(&command_text);
            }));
            list.append(&btn);
        }

        let sc = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(300)
            .child(&list)
            .build();
        popover.set_child(Some(&sc));
        popover.set_parent(&*self.imp().bot_commands_button);
        popover.connect_closed(clone!(@weak self as obj => move |pop| {
            let matches_curr = obj
                .imp()
                .bot_commands_popover
                .borrow()
                .as_ref()
                .is_some_and(|c| c == pop);
            if matches_curr {
                if let Some(taken) = obj.imp().bot_commands_popover.take() {
                    taken.unparent();
                }
            }
        }));
        self.imp().bot_commands_popover.replace(Some(popover.clone()));
        popover.popup();
    }

    pub(super) fn open_bot_menu_web_app(&self) {
        let Some(menu_button) = self.imp().bot_menu_button.borrow().clone() else {
            utils::show_toast(self, gettext("Mini App (Demo)"));
            return;
        };
        let Some(chat) = self.chat() else {
            utils::show_toast(self, gettext("Mini App (Demo)"));
            return;
        };
        let parent = self.root().and_downcast::<gtk::Window>();
        let client_id = chat.session_().client_().id();
        crate::mini_apps::open_menu_button_web_app(
            parent.as_ref(),
            chat.id(),
            self.current_bot_user_id(),
            &menu_button.text,
            &menu_button.url,
            client_id,
        );
    }

    // Wired into the QA sandbox during integration.
    #[allow(dead_code)]
    pub(crate) fn build_bot_controls_sandbox_preview(
        parent: Option<&gtk::Window>,
    ) -> adw::Window {
        build_bot_controls_sandbox_preview(parent)
    }

    // Wired into the QA sandbox during integration.
    #[allow(dead_code)]
    pub(crate) fn build_create_poll_sandbox_window(
        parent: Option<&gtk::Window>,
    ) -> adw::Window {
        build_create_poll_sandbox_window(parent)
    }
}

pub(super) async fn save_stream_to_file(
    stream: gio::InputStream,
    path: impl AsRef<std::path::Path>,
) -> Result<(), glib::Error> {
    let file = gio::File::for_path(path);
    let file_stream = file
        .replace_future(
            None,
            false,
            gio::FileCreateFlags::REPLACE_DESTINATION,
            glib::Priority::DEFAULT,
        )
        .await?;

    file_stream
        .splice_future(
            &stream,
            gio::OutputStreamSpliceFlags::CLOSE_SOURCE | gio::OutputStreamSpliceFlags::CLOSE_TARGET,
            glib::Priority::DEFAULT,
        )
        .await?;

    Ok(())
}


pub(super) fn parse_coordinates_from_text(raw: &str) -> Option<(f64, f64)> {
    utils::parse_lat_lon_pair(raw)
}

/// A text draft replying to `reply_to_message_id` (`0` = no reply).
fn text_draft(
    reply_to_message_id: i64,
    text: tdlib::types::FormattedText,
    link_preview_options: Option<tdlib::types::LinkPreviewOptions>,
) -> tdlib::types::DraftMessage {
    tdlib::types::DraftMessage {
        reply_to: utils::reply_to_message(reply_to_message_id),
        date: glib::DateTime::now_local().unwrap().to_unix() as i32,
        content: tdlib::enums::DraftMessageContent::Text(tdlib::types::DraftMessageContentText {
            text,
            link_preview_options,
        }),
        effect_id: 0,
        suggested_post_info: None,
    }
}
