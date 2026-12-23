mod album;
pub(crate) mod audio;
mod base;
mod bubble;
mod document;
mod indicators;
mod inline_thread;
mod label;
pub(crate) mod link_preview;
mod location;
mod media_picture;
mod photo;
mod poll;
mod reply;
mod sticker;
mod text;
mod venue;
mod video;

use std::cell::Cell;
use std::cell::RefCell;
use std::collections::HashSet;
use std::path::Path;
use std::rc::Rc;
use std::sync::OnceLock;

use adw::prelude::*;
use gettextrs::gettext;
use glib::clone;
use gtk::gdk;
use gtk::gio;
use gtk::glib;
use gtk::subclass::prelude::*;
use gtk::CompositeTemplate;

pub(crate) use self::album::MessageAlbum;
pub(crate) use self::audio::MessageAudio;
pub(crate) use self::base::MessageBase;
pub(crate) use self::base::MessageBaseExt;
pub(crate) use self::base::MessageBaseImpl;
pub(crate) use self::bubble::draw_chamfer_surface;
pub(crate) use self::bubble::draw_prism_specular_rim;
pub(crate) use self::bubble::toggle_message_reaction;
pub(crate) use self::bubble::MessageBubble;
pub(crate) use self::document::MessageDocument;
pub(crate) use self::document::StatusIndicator as MessageDocumentStatusIndicator;
pub(crate) use self::indicators::MessageIndicators;
pub(crate) use self::inline_thread::InlineThread;
#[cfg(feature = "qa")]
pub(crate) use self::inline_thread::QaThreadReply;
pub(crate) use self::label::MessageLabel;
pub(crate) use self::link_preview::LinkPreview;
pub(crate) use self::location::MessageLocation;
pub(crate) use self::media_picture::MediaKind;
pub(crate) use self::media_picture::MediaPicture;
pub(crate) use self::photo::MessagePhoto;
pub(crate) use self::poll::MessagePoll;
pub(crate) use self::reply::MessageReply;
pub(crate) use self::sticker::MessageSticker;
pub(crate) use self::text::MessageText;
pub(crate) use self::venue::MessageVenue;
pub(crate) use self::video::MessageVideo;
use crate::i18n::gettext_f;
use crate::model;
use crate::strings;
use crate::ui;
use crate::utils;

/// Sender photos beside group messages (Telegram mobile proportions; was 32).
const AVATAR_SIZE: i32 = 42;
const SPACING: i32 = 8;
/// Telegram's own strings, accepted in every chat. Also the number of cells in the
/// message menu's reaction strip.
const DEFAULT_QUICK_REACTIONS: &[&str] = &["👍", "❤", "🔥", "🥰", "👏", "😁", "🎉"];

thread_local! {
    /// TDLib's last emoji reactions and the (client id, chat id) they are for.
    static LAST_REACTIONS: RefCell<Option<((i32, i64), Vec<String>)>> = const { RefCell::new(None) };
    /// The open menu's emoji and the message's reactions, which its grid is built from.
    static SHOWN_REACTIONS: RefCell<(Vec<String>, Vec<tdlib::types::MessageReaction>)> =
        RefCell::default();
    /// Active TDLib session for the open reaction strip/grid so cells can hydrate
    /// live Telegram `select_animation` Lottie stickers; `None` in headless QA.
    static ACTIVE_MENU_SESSION: RefCell<Option<glib::WeakRef<model::ClientStateSession>>> =
        const { RefCell::new(None) };
}

mod imp {
    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/norvitech/apsis-messenger/ui/session/content/message_row/mod.ui")]
    pub(crate) struct Row {
        /// A `model::Message` or `SponsoredMessage`
        pub(super) message: RefCell<Option<glib::Object>>,
        pub(super) content_handler_id: RefCell<Option<glib::SignalHandlerId>>,
        pub(super) pinned_handler_id: RefCell<Option<glib::SignalHandlerId>>,
        pub(super) properties_handler:
            RefCell<Option<(glib::WeakRef<model::Message>, glib::SignalHandlerId)>>,
        pub(super) main_row: RefCell<Option<gtk::Box>>,
        pub(super) inline_thread: RefCell<Option<InlineThread>>,
        pub(super) content: RefCell<Option<gtk::Widget>>,
        pub(super) avatar: RefCell<Option<ui::Avatar>>,
        pub(super) select_check: RefCell<Option<gtk::CheckButton>>,
        pub(super) updating_check: Cell<bool>,
        pub(super) grouped_with_older: Cell<bool>,
        pub(super) grouped_with_newer: Cell<bool>,
        pub(super) has_avatar_slot: Cell<bool>,
        pub(super) is_outgoing_row: Cell<bool>,
        pub(super) theme_listener_id: Cell<Option<u64>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Row {
        const NAME: &'static str = "ApsisMessageRow";
        type Type = super::Row;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
            klass.bind_template_instance_callbacks();

            klass.install_action("message-row.reply", None, move |widget, _, _| {
                widget.reply()
            });
            klass.install_action(
                "message-row.react-with",
                Some(glib::VariantTy::STRING),
                move |widget, _, emoji| {
                    if let Some(emoji) = emoji.and_then(|e| e.get::<String>()) {
                        widget.react_with(emoji);
                    }
                },
            );
            klass.install_action("message-row.forward", None, move |widget, _, _| {
                widget.forward_message()
            });
            klass.install_action("message-row.edit", None, move |widget, _, _| widget.edit());
            klass.install_action("message-row.copy-text", None, move |widget, _, _| {
                widget.copy_text()
            });
            klass.install_action("message-row.copy-markdown", None, move |widget, _, _| {
                widget.copy_markdown_quote()
            });
            klass.install_action("message-row.select-text", None, move |widget, _, _| {
                widget.show_select_text_window()
            });
            klass.install_action_async(
                "message-row.translate",
                None,
                |widget, _, _| async move {
                    widget.translate_message().await;
                },
            );
            klass.install_action_async(
                "message-row.copy-link",
                None,
                |widget, _, _| async move {
                    widget.copy_message_link().await;
                },
            );
            klass.install_action_async(
                "message-row.export-vcard",
                None,
                |widget, _, _| async move {
                    widget.export_contact_vcard().await;
                },
            );
            klass.install_action_async(
                "message-row.open",
                None,
                |widget, _, _| async move {
                    widget.open_media().await;
                },
            );
            klass.install_action_async(
                "message-row.save-file",
                None,
                |widget, _, _| async move {
                    widget.save_file().await;
                },
            );
            klass.install_action_async(
                "message-row.pin",
                None,
                |widget, _, _| async move {
                    widget.set_pinned(true).await;
                },
            );
            klass.install_action_async(
                "message-row.unpin",
                None,
                |widget, _, _| async move {
                    widget.set_pinned(false).await;
                },
            );
            klass.install_action("message-row.revoke-delete", None, move |widget, _, _| {
                widget.show_delete_dialog(true)
            });
            klass.install_action("message-row.delete", None, move |widget, _, _| {
                widget.show_delete_dialog(false)
            });
            klass.install_action("message-row.select-message", None, move |widget, _, _| {
                widget.enter_batch_selection();
            });
            klass.install_action_async(
                "message-row.transcribe",
                None,
                |widget, _, _| async move {
                    // Its own `let`: the row may get other content while this waits.
                    let audio = widget
                        .imp()
                        .content
                        .borrow()
                        .as_ref()
                        .and_then(|w| w.downcast_ref::<ui::MessageAudio>())
                        .cloned();
                    if let Some(audio) = audio {
                        audio.transcribe_now().await;
                    }
                },
            );
            klass.install_action_async(
                "message-row.view-read-receipts",
                None,
                |widget, _, _| async move {
                    widget.show_read_receipts_window().await;
                },
            );
            klass.install_action("message-row.view-thread", None, move |widget, _, _| {
                widget.expand_inline_thread();
            });
            klass.install_action("message-row.view-profile", None, move |widget, _, _| {
                widget.open_sender_profile();
            });
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for Row {
        fn properties() -> &'static [glib::ParamSpec] {
            static PROPERTIES: OnceLock<Vec<glib::ParamSpec>> = OnceLock::new();
            PROPERTIES.get_or_init(|| {
                vec![
                    glib::ParamSpecObject::builder::<glib::Object>("message")
                        .explicit_notify()
                        .build(),
                    glib::ParamSpecBoolean::builder("grouped-with-older")
                        .explicit_notify()
                        .build(),
                    glib::ParamSpecBoolean::builder("grouped-with-newer")
                        .explicit_notify()
                        .build(),
                ]
            })
        }

        fn set_property(&self, _id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
            let obj = self.obj();

            match pspec.name() {
                "message" => obj.set_message(value.get().unwrap()),
                "grouped-with-older" => obj.set_grouped_with_older(value.get().unwrap()),
                "grouped-with-newer" => obj.set_grouped_with_newer(value.get().unwrap()),
                _ => unimplemented!(),
            }
        }

        fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            let obj = self.obj();

            match pspec.name() {
                "message" => obj.message().to_value(),
                "grouped-with-older" => obj.grouped_with_older().to_value(),
                "grouped-with-newer" => obj.grouped_with_newer().to_value(),
                _ => unimplemented!(),
            }
        }

        fn dispose(&self) {
            if let Some(old_message) = self
                .message
                .borrow()
                .as_ref()
                .and_then(|m| m.downcast_ref::<model::Message>())
            {
                if let Some(handler_id) = self.content_handler_id.take() {
                    old_message.disconnect(handler_id);
                }
                if let Some(handler_id) = self.pinned_handler_id.take() {
                    old_message.disconnect(handler_id);
                }
            }
            self.obj().disconnect_properties_handler();
            self.obj().disconnect_theme_listener();

            if let Some(main_row) = self.main_row.take() {
                main_row.unparent();
            }
            if let Some(inline_thread) = self.inline_thread.take() {
                inline_thread.unparent();
            }
            self.select_check.replace(None);
            self.avatar.replace(None);
            self.content.replace(None);
        }
    }

    impl WidgetImpl for Row {
        fn root(&self) {
            self.parent_root();
            let obj = self.obj();
            obj.connect_theme_listener();
            obj.sync_bubble_style_layout();
        }

        fn unroot(&self) {
            self.obj().disconnect_theme_listener();
            self.parent_unroot();
        }

        fn map(&self) {
            self.parent_map();
            self.obj().sync_selection_ui();
            self.obj().sync_bubble_style_layout();
        }
    }
}

glib::wrapper! {
    pub(crate) struct Row(ObjectSubclass<imp::Row>)
        @extends gtk::Widget;
}

#[gtk::template_callbacks]
impl Row {
    pub(crate) fn new_grouped(
        message: &glib::Object,
        grouped_with_older: bool,
        grouped_with_newer: bool,
    ) -> Self {
        let layout_manager = gtk::BoxLayout::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(0)
            .build();
        glib::Object::builder()
            .property("layout-manager", layout_manager)
            .property("grouped-with-older", grouped_with_older)
            .property("grouped-with-newer", grouped_with_newer)
            .property("message", message)
            .build()
    }

    fn ensure_main_row(&self) -> gtk::Box {
        let imp = self.imp();
        if let Some(row) = imp.main_row.borrow().clone() {
            return row;
        }
        let main_row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(SPACING)
            .build();
        main_row.insert_after(self, gtk::Widget::NONE);
        imp.main_row.replace(Some(main_row.clone()));

        let inline_thread = InlineThread::new();
        inline_thread.insert_after(self, Some(&main_row));
        imp.inline_thread.replace(Some(inline_thread));
        main_row
    }

    fn expand_inline_thread(&self) {
        let _ = self.ensure_main_row();
        if let Some(inline_thread) = self.imp().inline_thread.borrow().as_ref() {
            inline_thread.expand_and_focus();
        }
    }

    fn open_sender_profile(&self) {
        let Some(message) = self.lead_message() else {
            return;
        };
        let chat = message.chat_();
        let session = chat.session_();
        // In a 1:1 DM or Saved Messages, opening the sender's profile resolves
        // to the sender (or the chat itself for DMs).
        let sender = message.sender();
        ui::ChatInfoWindow::open_sender_profile(self, &session, &sender);
    }

    fn sync_inline_thread(&self) {
        let _ = self.ensure_main_row();
        let imp = self.imp();
        let indent = if imp.has_avatar_slot.get() {
            AVATAR_SIZE + SPACING
        } else {
            0
        };
        let is_outgoing = imp.is_outgoing_row.get();
        if let Some(inline_thread) = imp.inline_thread.borrow().as_ref() {
            let lead = self.lead_message();
            inline_thread.set_message(lead.as_ref(), indent, is_outgoing);
        }
    }

    #[template_callback]
    fn on_released(&self, n_press: i32, _x: f64, _y: f64) {
        if let Some(history) = self
            .ancestor(ui::ChatHistory::static_type())
            .and_downcast::<ui::ChatHistory>()
        {
            if history.is_selection_mode() {
                if n_press == 1 {
                    let ids = self.all_row_message_ids();
                    history.toggle_messages_selected(&ids);
                    self.sync_selection_ui();
                }
                return;
            }
        }
        if n_press == 2 && self.can_reply_to_message() {
            self.reply();
        }
    }

    fn disconnect_properties_handler(&self) {
        if let Some((message, handler)) = self.imp().properties_handler.take() {
            if let Some(message) = message.upgrade() {
                message.disconnect(handler);
            }
        }
    }

    pub(crate) fn lead_message(&self) -> Option<model::Message> {
        let obj = self.imp().message.borrow().clone()?;
        if let Ok(m) = obj.clone().downcast::<model::Message>() {
            Some(m)
        } else if let Ok(item) = obj.downcast::<model::ChatHistoryItem>() {
            item.message().cloned()
        } else {
            None
        }
    }

    /// Every message this row shows (an album's photos, or the one message).
    pub(crate) fn row_messages(&self) -> Vec<model::Message> {
        let Some(obj) = self.imp().message.borrow().clone() else {
            return vec![];
        };
        if let Ok(m) = obj.clone().downcast::<model::Message>() {
            vec![m]
        } else if let Ok(item) = obj.downcast::<model::ChatHistoryItem>() {
            match item.album_messages() {
                Some(messages) => messages.to_vec(),
                None => item.message().cloned().into_iter().collect(),
            }
        } else {
            vec![]
        }
    }

    pub(crate) fn all_row_message_ids(&self) -> Vec<i64> {
        let Some(obj) = self.imp().message.borrow().clone() else {
            return vec![];
        };
        if let Ok(m) = obj.clone().downcast::<model::Message>() {
            vec![m.id()]
        } else if let Ok(item) = obj.downcast::<model::ChatHistoryItem>() {
            item.all_message_ids()
        } else {
            vec![]
        }
    }

    pub(crate) fn sync_selection_ui(&self) {
        let imp = self.imp();
        let in_sel_mode = self
            .ancestor(ui::ChatHistory::static_type())
            .and_downcast::<ui::ChatHistory>()
            .map(|h| {
                let ids = self.all_row_message_ids();
                let checked = !ids.is_empty() && ids.iter().all(|id| h.is_message_selected(*id));
                (h.is_selection_mode() && !ids.is_empty(), checked)
            });

        match in_sel_mode {
            Some((true, checked)) => {
                let check = {
                    let mut borrow = imp.select_check.borrow_mut();
                    if let Some(existing) = borrow.clone() {
                        existing
                    } else {
                        let cb = gtk::CheckButton::new();
                        cb.set_valign(gtk::Align::Center);
                        cb.add_css_class("selection-mode");
                        let main_row = self.ensure_main_row();
                        main_row.prepend(&cb);
                        cb.connect_toggled(clone!(#[weak(rename_to = row)] self, move |btn| {
                            if row.imp().updating_check.get() {
                                return;
                            }
                            if let Some(history) = row
                                .ancestor(ui::ChatHistory::static_type())
                                .and_downcast::<ui::ChatHistory>()
                            {
                                let ids = row.all_row_message_ids();
                                history.set_messages_selected(&ids, btn.is_active());
                            }
                        }));
                        *borrow = Some(cb.clone());
                        cb
                    }
                };
                imp.updating_check.set(true);
                check.set_active(checked);
                imp.updating_check.set(false);
                check.set_visible(true);
            }
            _ => {
                if let Some(cb) = imp.select_check.borrow().as_ref() {
                    cb.set_visible(false);
                }
            }
        }
    }

    fn enter_batch_selection(&self) {
        let ids = self.all_row_message_ids();
        if ids.is_empty() {
            return;
        }
        if let Some(history) = self
            .ancestor(ui::ChatHistory::static_type())
            .and_downcast::<ui::ChatHistory>()
        {
            history.enter_selection_with(&ids);
        }
    }

    fn reply(&self) {
        if let Some(message) = self.lead_message() {
            self.activate_action("chat-history.reply", Some(&message.id().to_variant()))
                .unwrap();
        }
    }

    fn edit(&self) {
        if let Ok(message) = self.message().downcast::<model::Message>() {
            self.activate_action("chat-history.edit", Some(&message.id().to_variant()))
                .unwrap();
        }
    }

    /// Plain text worth copying for this message, if any (message text
    /// or a media caption). Upstream #517.
    fn copyable_text(&self) -> Option<String> {
        use tdlib::enums::MessageContent::*;
        if let Ok(item) = self.message().downcast::<model::ChatHistoryItem>() {
            if let Some(album_msgs) = item.album_messages() {
                for m in album_msgs {
                    let c = match m.content().0 {
                        MessagePhoto(p) => p.caption.text,
                        MessageVideo(v) => v.caption.text,
                        _ => String::new(),
                    };
                    if !c.trim().is_empty() {
                        return Some(c);
                    }
                }
                return None;
            }
        }
        let message = self.lead_message()?;
        let text = match message.content().0 {
            MessageText(content) => content.text.text,
            MessageAnimatedEmoji(content) => content.emoji,
            MessagePhoto(content) => content.caption.text,
            MessageDocument(content) => content.caption.text,
            MessageAudio(content) => content.caption.text,
            MessageVoiceNote(content) => content.caption.text,
            MessageAnimation(content) => content.caption.text,
            MessageVideo(content) => content.caption.text,
            MessagePoll(content) => content.poll.question.text,
            _ => return None,
        };
        (!text.trim().is_empty()).then_some(text)
    }

    /// [`Self::copyable_text`] when it may leave the app: not in a chat that restricts
    /// saving content and not of a self-destructing message.
    fn exportable_text(&self) -> Option<String> {
        let message = self.lead_message()?;
        if !utils::message_text_may_leave_app(&message) {
            return None;
        }
        self.copyable_text()
    }

    fn copy_text(&self) {
        if let Some(text) = self.exportable_text() {
            self.clipboard().set_text(&text);
            utils::show_toast(self, gettext("Copied to clipboard"));
        }
    }

    fn copy_markdown_quote(&self) {
        let Ok(message) = self.message().downcast::<model::Message>() else {
            return;
        };
        let Some(text) = self.exportable_text() else {
            return;
        };
        let sender = strings::message_sender(&message.sender(), true);
        let ts = glib::DateTime::from_unix_utc(message.date().into())
            .and_then(|t| t.to_local())
            .and_then(|t| t.format("%Y-%m-%d %H:%M"))
            .map(|s| s.to_string())
            .unwrap_or_default();
        let mut out = format!("> **{sender}** ({ts})\n");
        for line in text.lines() {
            out.push_str("> ");
            out.push_str(line);
            out.push('\n');
        }
        self.clipboard().set_text(out.trim_end());
        utils::show_toast(self, gettext("Copied Markdown quote"));
    }

    async fn translate_message(&self) {
        let Some(window) = self.root().and_downcast::<gtk::Window>() else {
            return;
        };
        let Ok(message) = self.message().downcast::<model::Message>() else {
            return;
        };
        if !crate::secret_chat::allow_cloud_translate(&message.chat_()) {
            utils::show_toast(
                &window,
                gettext("Cloud translation is disabled in E2EE Secret Chats to protect privacy"),
            );
            return;
        }
        // The translation window shows the original in a selectable view with a copy
        // button: not for text that may not leave the app.
        let Some(raw_text) = self.exportable_text() else {
            return;
        };
        let target_lang = utils::setting_string("translate-language", "en");
        let target_lang = if target_lang.trim().is_empty() {
            "en".to_string()
        } else {
            target_lang.trim().to_string()
        };
        let client_id = message.chat_().session_().client_().id();
        let req_text = tdlib::types::FormattedText {
            text: raw_text.clone(),
            entities: vec![],
        };

        match tdlib::functions::translate_text(req_text, target_lang.clone(), String::new(), client_id).await {
            Ok(tdlib::enums::FormattedText::FormattedText(translated)) => {
                let dialog = adw::Window::builder()
                    .title(gettext_f("Translated ({lang})", &[("lang", &target_lang)]))
                    .modal(true)
                    .transient_for(&window)
                    .default_width(460)
                    .default_height(320)
                    .build();
                crate::theme::mark_reading_surface(&dialog);
                let toolbar_view = adw::ToolbarView::new();
                let header = adw::HeaderBar::new();
                let copy_btn = gtk::Button::builder()
                    .label(gettext("_Copy Translation"))
                    .use_underline(true)
                    .build();
                copy_btn.add_css_class("suggested-action");
                let tr_copy = translated.text.clone();
                copy_btn.connect_clicked(clone!(#[weak] dialog, #[weak] window, move |_| {
                    dialog.clipboard().set_text(&tr_copy);
                    utils::show_toast(&window, gettext("Translation copied"));
                    dialog.close();
                }));
                header.pack_start(&copy_btn);
                toolbar_view.add_top_bar(&header);

                let display = format!(
                    "{}\n\n—\n{}",
                    translated.text,
                    raw_text
                );
                let buffer = gtk::TextBuffer::builder().text(&display).build();
                let tv = gtk::TextView::builder()
                    .buffer(&buffer)
                    .editable(false)
                    .wrap_mode(gtk::WrapMode::WordChar)
                    .top_margin(12)
                    .bottom_margin(12)
                    .left_margin(12)
                    .right_margin(12)
                    .build();
                let sc = gtk::ScrolledWindow::builder()
                    .hscrollbar_policy(gtk::PolicyType::Never)
                    .vexpand(true)
                    .child(&tv)
                    .build();
                toolbar_view.set_content(Some(&sc));
                dialog.set_content(Some(&toolbar_view));
                let key_ctrl = gtk::EventControllerKey::new();
                key_ctrl.connect_key_pressed(clone!(#[weak] dialog, #[upgrade_or] glib::Propagation::Proceed, move |_, key, _, _| {
                    if key == gdk::Key::Escape {
                        dialog.close();
                        return glib::Propagation::Stop;
                    }
                    glib::Propagation::Proceed
                }));
                dialog.add_controller(key_ctrl);
                dialog.present();
            }
            Err(e) => {
                utils::show_toast(
                    &window,
                    gettext_f("Translation failed: {error}", &[("error", &e.message)]),
                );
            }
        }
    }

    async fn copy_message_link(&self) {
        let Ok(message) = self.message().downcast::<model::Message>() else {
            return;
        };
        let chat = message.chat_();
        let client_id = chat.session_().client_().id();
        match tdlib::functions::get_message_link(
            chat.id(),
            message.id(),
            0,
            0,
            String::new(),
            false,
            false,
            client_id,
        )
        .await
        {
            Ok(tdlib::enums::MessageLink::MessageLink(info)) => {
                self.clipboard().set_text(&info.link);
                utils::show_toast(self, gettext("Message link copied"));
            }
            Err(e) => {
                utils::show_toast(
                    self,
                    gettext_f("No link available: {error}", &[("error", &e.message)]),
                );
            }
        }
    }

    async fn export_contact_vcard(&self) {
        let Some(window) = self.root().and_downcast::<gtk::Window>() else {
            return;
        };
        let Ok(message) = self.message().downcast::<model::Message>() else {
            return;
        };
        if !utils::message_text_may_leave_app(&message) {
            utils::show_toast(&window, gettext("This chat does not allow saving its messages"));
            return;
        }
        let tdlib::enums::MessageContent::MessageContact(data) = message.content().0 else {
            return;
        };
        let contact = data.contact;
        let full_name = format!("{} {}", contact.first_name, contact.last_name)
            .trim()
            .to_string();
        // Fields are escaped (RFC 6350), so a name with a comma, semicolon or line break
        // cannot add or split properties; a vCard sent along is parsed and rebuilt the same way.
        let vcard = match crate::contacts::parse_vcard(&contact.vcard) {
            Ok(parsed) if !contact.vcard.trim().is_empty() => {
                crate::contacts::format_vcard(&contact, &parsed.email, &parsed.org)
            }
            _ => crate::contacts::format_vcard(&contact, "", ""),
        };
        let safe_stem: String = (if full_name.is_empty() { "contact" } else { &full_name })
            .chars()
            .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
            .collect();
        let dialog = gtk::FileDialog::builder()
            .title(gettext("Export Contact vCard"))
            .initial_name(format!("{safe_stem}.vcf"))
            .build();
        if let Ok(dest) = dialog.save_future(Some(&window)).await {
            // The portal dialog outlives the lock screen; don't act on its result. The chat
            // may also have started restricting saving content meanwhile.
            if crate::ui::app_is_locked() || !utils::message_text_may_leave_app(&message) {
                return;
            }
            if let Some(path) = dest.path() {
                let bytes = vcard.into_bytes();
                let res = gio::spawn_blocking(move || utils::write_private_file(&path, &bytes))
                    .await
                    .unwrap_or_else(|_| Err("Background write task failed".to_string()));
                match res {
                    Ok(()) => utils::show_toast(&window, gettext("Contact vCard exported (0600)")),
                    Err(e) => utils::show_toast(
                        &window,
                        gettext_f("Failed to save vCard: {error}", &[("error", &e)]),
                    ),
                }
            }
        }
    }

    fn react_with(&self, emoji: String) {
        let Some(message) = self.lead_message() else {
            return;
        };
        let is_chosen = is_chosen_emoji(&message.interaction_info().reactions().0, &emoji);
        let reaction_type =
            tdlib::enums::ReactionType::Emoji(tdlib::types::ReactionTypeEmoji { emoji });
        if !is_chosen {
            if let Some(bubble) = self.find_bubble() {
                bubble.play_reaction_burst(&reaction_type, None);
            }
        }
        toggle_message_reaction(&message, reaction_type, is_chosen);
    }

    /// Fills the message menu's reaction strip for this row before the menu
    /// opens, from TDLib's last answer for this chat, then corrects it when TDLib answers.
    pub(crate) fn prepare_reaction_strip(&self, strip: &gtk::Box) {
        // What may be done with the message changes without any update of it (permissions,
        // time limits): ask again as the menu opens; the actions follow the answer.
        for message in self.row_messages() {
            message.refresh_properties();
        }
        self.update_actions();
        let message = self.lead_message().filter(|m| {
            m.sending_state().is_none()
                && !matches!(m.chat_().chat_type(), model::ChatType::Secret(_))
        });
        let Some(message) = message else {
            ACTIVE_MENU_SESSION.set(None);
            Self::fill_reaction_strip(strip, &[], &[]);
            return;
        };
        let chat = message.chat_();
        let session = chat.session_();
        crate::emoji_reactions::prewarm_default_reactions(&session);
        ACTIVE_MENU_SESSION.set(Some(session.downgrade()));
        let key = (session.client_().id(), chat.id());
        let shown = remembered_reactions(key);
        Self::fill_reaction_strip(strip, &shown, &message.interaction_info().reactions().0);

        let msg_id = message.id();
        utils::spawn(clone!(#[weak(rename_to = obj)] self, #[weak] strip, async move {
            let Ok(tdlib::enums::AvailableReactions::AvailableReactions(avail)) =
                tdlib::functions::get_message_available_reactions(key.1, msg_id, 8, key.0).await
            else {
                return;
            };
            let emojis = quick_reaction_emojis(avail);
            LAST_REACTIONS.set(Some((key, emojis.clone())));
            // The menu may have closed or moved to another message meanwhile.
            let menu_row = strip
                .ancestor(gtk::Popover::static_type())
                .and_then(|menu| menu.parent())
                .and_then(|parent| parent.ancestor(Row::static_type()));
            // The open menu, not the strip: a strip filled empty is hidden, yet must be filled again.
            let menu_open = strip
                .ancestor(gtk::Popover::static_type())
                .is_some_and(|menu| menu.is_mapped());
            if emojis == shown
                || !menu_open
                || menu_row.as_ref() != Some(obj.upcast_ref())
                || obj.lead_message() != Some(message.clone())
            {
                return;
            }
            Self::fill_reaction_strip(&strip, &emojis, &message.interaction_info().reactions().0);
        }));
    }

    /// The reactions at the top of the message menu: a strip of cells and,
    /// behind its last button, a grid of the rest the chat offers. The
    /// grid takes the place of the menu's items at the menu's own size, so
    /// nothing moves under the pointer, whichever side of it the menu opened on.
    pub(crate) fn reaction_strip() -> gtk::Box {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        for emoji in DEFAULT_QUICK_REACTIONS {
            row.append(&Self::reaction_cell(emoji));
        }
        let more = gtk::Button::from_icon_name("pan-down-symbolic");
        more.add_css_class("flat");
        more.add_css_class("reaction-strip-more");
        more.set_tooltip_text(Some(&gettext("More reactions")));
        more.update_property(&[gtk::accessible::Property::Label(&gettext("More reactions"))]);
        more.update_state(&[gtk::accessible::State::Expanded(Some(false))]);
        row.append(&more);

        // A column under each strip cell and one under the button, so the two line up.
        let grid = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .homogeneous(true)
            .min_children_per_line(DEFAULT_QUICK_REACTIONS.len() as u32 + 1)
            .max_children_per_line(DEFAULT_QUICK_REACTIONS.len() as u32 + 1)
            .halign(gtk::Align::Start)
            .valign(gtk::Align::Start)
            .build();
        // At the grid's edge the arrow keys go on to the rest of the menu. The stop keeps the
        // default handler, which runs last, from ringing the bell and keeping them.
        grid.connect_keynav_failed(|grid, _| {
            grid.stop_signal_emission_by_name("keynav-failed");
            glib::Propagation::Proceed
        });
        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .visible(false)
            .child(&grid)
            .build();

        let strip = gtk::Box::new(gtk::Orientation::Vertical, 0);
        strip.add_css_class("reaction-strip");
        strip.append(&row);
        strip.append(&scroller);

        // While open: the menu page held at its size and the items hidden around the strip.
        let expanded = Rc::new(RefCell::new(None::<(Option<gtk::Widget>, Vec<gtk::Widget>)>));
        let set_expanded = Rc::new(clone!(#[weak] strip, #[weak] more, #[weak] scroller, #[weak] grid, #[strong] expanded, move |open: bool| {
            let mut state = expanded.borrow_mut();
            if open == state.is_some() {
                return;
            }
            if open {
                Self::fill_reaction_grid(&grid);
                let page = strip.ancestor(gtk::Popover::static_type()).and_then(|menu| {
                    strip
                        .ancestor(gtk::Stack::static_type())
                        .filter(|stack| stack.is_ancestor(&menu))
                        .and_downcast::<gtk::Stack>()
                        .and_then(|stack| stack.visible_child())
                });
                let mut hidden = Vec::new();
                if let Some(page) = &page {
                    // Natural sizes count the page's CSS padding, as a size request does;
                    // `width()` and `height()` leave it out. A request leaves out widget margins.
                    let natural = |o| page.measure(o, -1).1;
                    let width = natural(gtk::Orientation::Horizontal);
                    let height = natural(gtk::Orientation::Vertical);
                    page.set_size_request(width - page.margin_start() - page.margin_end(), -1);
                    let mut widget = strip.clone().upcast::<gtk::Widget>();
                    while &widget != page {
                        let Some(parent) = widget.parent() else {
                            break;
                        };
                        let mut sibling = parent.first_child();
                        while let Some(other) = sibling {
                            sibling = other.next_sibling();
                            if other != widget && other.is_visible() {
                                other.set_visible(false);
                                hidden.push(other);
                            }
                        }
                        widget = parent;
                    }
                    // The grid takes the height the hidden items leave, so the menu keeps its size.
                    let vacated = height - natural(gtk::Orientation::Vertical);
                    scroller.set_min_content_height(vacated.max(3 * 32));
                }
                scroller.set_visible(true);
                *state = Some((page, hidden));
            } else if let Some((page, hidden)) = state.take() {
                // Focus left on a hidden cell would come back with the menu and skip its items.
                if scroller.focus_child().is_some() {
                    more.grab_focus();
                }
                scroller.set_visible(false);
                for widget in hidden {
                    widget.set_visible(true);
                }
                if let Some(page) = page {
                    page.set_size_request(-1, -1);
                }
            }
            more.set_icon_name(if open { "pan-up-symbolic" } else { "pan-down-symbolic" });
            more.update_state(&[gtk::accessible::State::Expanded(Some(open))]);
        }));
        more.connect_clicked(clone!(#[strong] set_expanded, #[strong] expanded, move |_| {
            let open = expanded.borrow().is_none();
            set_expanded(open);
        }));
        // The menu opens collapsed, with all its items.
        strip.connect_unmap(move |_| {
            set_expanded(false);
            ACTIVE_MENU_SESSION.set(None);
        });
        strip
    }

    /// A reaction button that reacts through `message-row.react-with` and closes the menu.
    fn reaction_cell(emoji: &str) -> gtk::Button {
        let cell = gtk::Button::with_label(&reaction_label(emoji));
        cell.add_css_class("flat");
        cell.add_css_class("reaction-strip-cell");
        // The target goes first: a string action seen without one logs a type-mismatch warning.
        cell.set_action_target_value(Some(&emoji.to_variant()));
        cell.set_action_name(Some("message-row.react-with"));
        cell.connect_clicked(|cell| {
            if let Some(menu) = cell
                .ancestor(gtk::Popover::static_type())
                .and_downcast::<gtk::Popover>()
            {
                menu.popdown();
            }
        });
        // Replay Telegram's Lottie `select_animation` whenever the pointer hovers this cell.
        let motion = gtk::EventControllerMotion::new();
        motion.connect_enter(clone!(#[weak] cell, move |_, _, _| {
            if let Some(sticker) = cell.child().and_downcast::<ui::Sticker>() {
                sticker.play_animation();
            }
        }));
        cell.add_controller(motion);
        cell
    }

    fn hydrate_reaction_cell_animation(
        cell: &gtk::Button,
        emoji: &str,
        session: model::ClientStateSession,
    ) {
        if !ui::motion::animations_enabled() {
            return;
        }
        let client_id = session.client_().id();
        let expected_target = emoji.to_variant();
        let emoji_owned = emoji.to_string();

        let install = |cell: &gtk::Button,
                       rx: tdlib::types::EmojiReaction,
                       session: model::ClientStateSession,
                       emoji_str: &str| {
            let sticker = ui::Sticker::new();
            sticker.set_inline();
            sticker.set_longer_side_size(26);
            sticker.set_size_request(26, 26);
            sticker.set_halign(gtk::Align::Center);
            sticker.set_valign(gtk::Align::Center);
            let fallback = gtk::Label::new(Some(&reaction_label(emoji_str)));
            sticker.update_sticker_with_fallback(
                rx.select_animation,
                false,
                session,
                Some(fallback.upcast()),
            );
            cell.set_child(Some(&sticker));
        };

        if let Some(rx) = crate::emoji_reactions::cached_emoji_reaction(client_id, emoji) {
            install(cell, rx, session, emoji);
            return;
        }

        utils::spawn(clone!(#[weak] cell, #[weak] session, async move {
            let Some(rx) = crate::emoji_reactions::fetch_emoji_reaction(client_id, &emoji_owned).await else {
                return;
            };
            if cell.action_target_value().as_ref() != Some(&expected_target) {
                return;
            }
            install(&cell, rx, session, &emoji_owned);
        }));
    }

    /// Points a reaction cell at `emoji`, tinted when the message has it chosen.
    fn set_reaction_cell(
        cell: &gtk::Button,
        emoji: &str,
        reactions: &[tdlib::types::MessageReaction],
    ) {
        cell.set_label(&reaction_label(emoji));
        cell.set_action_target_value(Some(&emoji.to_variant()));
        cell.update_property(&[gtk::accessible::Property::Label(&gettext_f(
            "React with {emoji}",
            &[("emoji", emoji)],
        ))]);
        if is_chosen_emoji(reactions, emoji) {
            cell.add_css_class("chosen");
        } else {
            cell.remove_css_class("chosen");
        }
        let live_session = ACTIVE_MENU_SESSION
            .with_borrow(|weak| weak.as_ref().and_then(glib::WeakRef::upgrade));
        if let Some(session) = live_session {
            Self::hydrate_reaction_cell_animation(cell, emoji, session);
        }
    }

    /// Shows the first of `emojis` in the strip's cells, hiding the cells left
    /// over and the whole strip when there is nothing to show. The rest wait
    /// for the grid.
    pub(crate) fn fill_reaction_strip(
        strip: &gtk::Box,
        emojis: &[String],
        reactions: &[tdlib::types::MessageReaction],
    ) {
        SHOWN_REACTIONS.set((emojis.to_vec(), reactions.to_vec()));
        let row = strip.first_child();
        let mut emojis_left = emojis.iter();
        let mut next = row.as_ref().and_then(|row| row.first_child());
        while let Some(cell) = next.and_downcast::<gtk::Button>() {
            next = cell.next_sibling();
            if !cell.has_css_class("reaction-strip-cell") {
                continue;
            }
            let Some(emoji) = emojis_left.next() else {
                cell.set_visible(false);
                continue;
            };
            Self::set_reaction_cell(&cell, emoji, reactions);
            cell.set_visible(true);
        }
        if let Some(more) = row.and_then(|row| row.last_child()) {
            // Before TDLib's first answer for a chat the strip shows the defaults, and the answer
            // usually brings the button: its place is kept then, so the open menu keeps its width.
            let needed = emojis.len() > DEFAULT_QUICK_REACTIONS.len();
            more.set_visible(needed || emojis.iter().eq(DEFAULT_QUICK_REACTIONS));
            more.set_opacity(if needed { 1.0 } else { 0.0 });
            more.set_can_target(needed);
            more.set_focusable(needed);
            more.update_state(&[gtk::accessible::State::Hidden(!needed)]);
        }
        strip.set_visible(!emojis.is_empty());
    }

    /// Builds the grid's cells when the shown list differs from theirs, then tints them.
    /// The grid goes on from the strip's cells, so no reaction shows twice.
    fn fill_reaction_grid(grid: &gtk::FlowBox) {
        let (shown, reactions) = SHOWN_REACTIONS.with_borrow(Clone::clone);
        let emojis = shown.get(DEFAULT_QUICK_REACTIONS.len()..).unwrap_or_default();
        let cells = || {
            (0..)
                .map_while(|i| grid.child_at_index(i))
                .filter_map(|child| child.child().and_downcast::<gtk::Button>())
        };
        let built = cells().map(|cell| cell.action_target_value());
        if !built.eq(emojis.iter().map(|emoji| Some(emoji.to_variant()))) {
            grid.remove_all();
            for emoji in emojis {
                let cell = Self::reaction_cell(emoji);
                grid.insert(&cell, -1);
                // Tab and the arrow keys go from cell to cell, not through their wrappers.
                if let Some(child) = cell.parent() {
                    child.set_focusable(false);
                }
            }
        }
        for (cell, emoji) in cells().zip(emojis) {
            Self::set_reaction_cell(&cell, emoji, &reactions);
        }
    }

    fn forward_message(&self) {
        let Some(window) = self.root().and_downcast::<gtk::Window>() else {
            return;
        };
        let Some(lead) = self.lead_message() else {
            return;
        };
        let ids = self.all_row_message_ids();
        let chat = lead.chat_();
        if !crate::secret_chat::can_forward_from_chat(&chat) {
            utils::show_toast(
                &window,
                gettext("Forwarding messages out of an E2EE Secret Chat is blocked"),
            );
            return;
        }
        ui::ForwardWindow::new_batch(&window, &chat.session_(), chat.id(), ids).present();
    }

    fn show_select_text_window(&self) {
        let Some(window) = self.root().and_downcast::<gtk::Window>() else {
            return;
        };
        let Some(text) = self.exportable_text() else {
            return;
        };

        let dialog = adw::Window::builder()
            .title(gettext("Select Text"))
            .modal(true)
            .transient_for(&window)
            .default_width(440)
            .default_height(300)
            .build();
        crate::theme::mark_reading_surface(&dialog);

        let toolbar_view = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();

        let copy_all_btn = gtk::Button::builder()
            .label(gettext("_Copy All"))
            .use_underline(true)
            .build();
        copy_all_btn.add_css_class("suggested-action");
        let full_text = text.clone();
        copy_all_btn.connect_clicked(clone!(#[weak] dialog, #[weak] window, move |_| {
            dialog.clipboard().set_text(&full_text);
            utils::show_toast(&window, gettext("Copied to clipboard"));
            dialog.close();
        }));
        header.pack_start(&copy_all_btn);
        toolbar_view.add_top_bar(&header);

        let buffer = gtk::TextBuffer::builder().text(&text).build();
        let text_view = gtk::TextView::builder()
            .buffer(&buffer)
            .editable(false)
            .cursor_visible(true)
            .wrap_mode(gtk::WrapMode::WordChar)
            .top_margin(12)
            .bottom_margin(12)
            .left_margin(12)
            .right_margin(12)
            .build();

        let scrolled = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&text_view)
            .build();
        toolbar_view.set_content(Some(&scrolled));
        dialog.set_content(Some(&toolbar_view));

        let key_ctrl = gtk::EventControllerKey::new();
        key_ctrl.connect_key_pressed(clone!(#[weak] dialog, #[upgrade_or] glib::Propagation::Proceed, move |_, key, _, _| {
            if key == gdk::Key::Escape {
                dialog.close();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        }));
        dialog.add_controller(key_ctrl);

        dialog.present();
    }

    async fn set_pinned(&self, pin: bool) {
        let Ok(message) = self.message().downcast::<model::Message>() else {
            return;
        };
        let chat = message.chat_();
        let chat_id = chat.id();
        let msg_id = message.id();
        let client_id = chat.session_().client_().id();

        let res = if pin {
            tdlib::functions::pin_chat_message(chat_id, msg_id, false, false, client_id).await
        } else {
            tdlib::functions::unpin_chat_message(chat_id, msg_id, client_id).await
        };

        match res {
            Ok(()) => {
                chat.emit_by_name::<()>("pinned-message-changed", &[]);
                let toast = if pin {
                    gettext("Message pinned")
                } else {
                    gettext("Message unpinned")
                };
                utils::show_toast(self, toast);
            }
            Err(e) => {
                utils::show_toast(
                    self,
                    gettext_f(
                        "Failed to update pinned message: {error}",
                        &[("error", &e.message)],
                    ),
                );
            }
        }
    }

    async fn show_read_receipts_window(&self) {
        let Some(window) = self.root().and_downcast::<gtk::Window>() else {
            return;
        };
        let Some(message) = self.lead_message() else {
            return;
        };
        let chat = message.chat_();
        let session = chat.session_();
        let client_id = session.client_().id();

        match tdlib::functions::get_message_viewers(chat.id(), message.id(), client_id).await {
            Ok(tdlib::enums::MessageViewers::MessageViewers(data)) => {
                let dialog = adw::Window::builder()
                    .title(format!("Seen By ({})", data.viewers.len()))
                    .modal(true)
                    .transient_for(&window)
                    .default_width(380)
                    .default_height(420)
                    .build();
                crate::theme::mark_reading_surface(&dialog);
                let tv = adw::ToolbarView::new();
                tv.add_top_bar(&adw::HeaderBar::new());

                let list = gtk::ListBox::builder()
                    .selection_mode(gtk::SelectionMode::None)
                    .margin_top(12)
                    .margin_bottom(12)
                    .margin_start(12)
                    .margin_end(12)
                    .build();
                list.add_css_class("boxed-list");

                if data.viewers.is_empty() {
                    let empty = adw::ActionRow::builder()
                        .title(gettext("No read receipts recorded yet"))
                        .build();
                    list.append(&empty);
                } else {
                    for viewer in data.viewers {
                        let name = session
                            .try_user(viewer.user_id)
                            .map(|u| strings::user_display_name(&u, true))
                            .unwrap_or_else(|| format!("User #{}", viewer.user_id));
                        let viewed_at = glib::DateTime::from_unix_utc(viewer.view_date.into())
                            .and_then(|t| t.to_local())
                            .and_then(|t| t.format("%b %e, %H:%M"))
                            .map(|s| s.to_string())
                            .unwrap_or_default();
                        let row = adw::ActionRow::builder()
                            .title(utils::escape(&name))
                            .subtitle(format!("Seen {viewed_at}"))
                            .activatable(true)
                            .build();
                        if let Some(u) = session.try_user(viewer.user_id) {
                            let av = ui::Avatar::new();
                            av.set_size(32);
                            av.set_item(Some(u.upcast()));
                            row.add_prefix(&av);
                        }
                        let uid = viewer.user_id;
                        row.connect_activated(clone!(#[weak(rename_to = row_self)] self, #[weak] dialog, move |_| {
                            dialog.close();
                            if let Some(sess_ui) = row_self
                                .ancestor(ui::Session::static_type())
                                .and_downcast::<ui::Session>()
                            {
                                sess_ui.select_chat(uid);
                            }
                        }));
                        list.append(&row);
                    }
                }

                let sc = gtk::ScrolledWindow::builder()
                    .hscrollbar_policy(gtk::PolicyType::Never)
                    .vexpand(true)
                    .child(&list)
                    .build();
                tv.set_content(Some(&sc));
                dialog.set_content(Some(&tv));
                let key_ctrl = gtk::EventControllerKey::new();
                key_ctrl.connect_key_pressed(clone!(#[weak] dialog, #[upgrade_or] glib::Propagation::Proceed, move |_, key, _, _| {
                    if key == gdk::Key::Escape {
                        dialog.close();
                        return glib::Propagation::Stop;
                    }
                    glib::Propagation::Proceed
                }));
                dialog.add_controller(key_ctrl);
                dialog.present();
            }
            Err(e) => {
                utils::show_toast(
                    self,
                    gettext_f("Could not load viewers: {error}", &[("error", &e.message)]),
                );
            }
        }
    }

    fn show_delete_dialog(&self, revoke: bool) {
        let Some(window) = self.root().and_then(|root| root.downcast::<gtk::Window>().ok()) else {
            return;
        };

        let message = if revoke {
            gettext("Do you want to delete this message for <b>everyone</b>?")
        } else {
            gettext("Do you want to delete this message?")
        };

        let dialog = adw::MessageDialog::builder()
            .heading(gettext("Confirm Message Deletion"))
            .body_use_markup(true)
            .body(message)
            .transient_for(&window)
            .build();

        dialog.add_responses(&[("no", &gettext("_No")), ("yes", &gettext("_Yes"))]);
        dialog.set_default_response(Some("no"));
        dialog.set_response_appearance("yes", adw::ResponseAppearance::Destructive);

        dialog.choose(
            gio::Cancellable::NONE,
            clone!(#[weak(rename_to = obj)] self, move |response| {
                if response == "yes" {
                    if let Some(lead) = obj.lead_message() {
                        let ids = obj.all_row_message_ids();
                        let chat = lead.chat_();
                        let chat_id = chat.id();
                        let client_id = chat.session_().client_().id();
                        utils::spawn(clone!(#[weak] obj, async move {
                            if let Err(e) =
                                ui::ChatHistory::delete_messages_chunked(chat_id, ids, revoke, client_id).await
                            {
                                log::warn!("Error deleting message(s) (revoke = {}): {:?}", revoke, e);
                                utils::show_toast(
                                    &obj,
                                    gettext_f("Couldn't delete the message: {error}", &[("error", &e.message)]),
                                );
                            }
                        }));
                    }
                }
            }));
    }

    pub(crate) fn grouped_with_older(&self) -> bool {
        self.imp().grouped_with_older.get()
    }

    pub(crate) fn set_grouped_with_older(&self, grouped: bool) {
        if self.imp().grouped_with_older.replace(grouped) != grouped {
            self.sync_grouping_ui();
            self.notify("grouped-with-older");
            if let Some(msg) = self.imp().message.borrow().clone() {
                self.update_content(msg);
            }
        }
    }

    /// Rebinds the row to `message` with its cluster position, building the content once
    /// (setting the grouping first would rebuild the previous message's content).
    pub(crate) fn set_grouping_and_message(
        &self,
        grouped_with_older: bool,
        grouped_with_newer: bool,
        message: glib::Object,
    ) {
        let imp = self.imp();
        if imp.message.borrow().as_ref() == Some(&message) {
            self.set_grouped_with_older(grouped_with_older);
            self.set_grouped_with_newer(grouped_with_newer);
            return;
        }
        let older_changed = imp.grouped_with_older.replace(grouped_with_older) != grouped_with_older;
        let newer_changed = imp.grouped_with_newer.replace(grouped_with_newer) != grouped_with_newer;
        if older_changed || newer_changed {
            self.sync_grouping_ui();
            if older_changed {
                self.notify("grouped-with-older");
            }
            if newer_changed {
                self.notify("grouped-with-newer");
            }
        }
        self.set_message(message);
    }

    pub(crate) fn grouped_with_newer(&self) -> bool {
        self.imp().grouped_with_newer.get()
    }

    pub(crate) fn set_grouped_with_newer(&self, grouped: bool) {
        if self.imp().grouped_with_newer.replace(grouped) != grouped {
            self.sync_grouping_ui();
            self.notify("grouped-with-newer");
        }
    }

    fn sync_grouping_ui(&self) {
        let older = self.grouped_with_older();
        let newer = self.grouped_with_newer();
        if older {
            self.add_css_class("grouped-with-older");
        } else {
            self.remove_css_class("grouped-with-older");
        }
        if newer {
            self.add_css_class("grouped-with-newer");
        } else {
            self.remove_css_class("grouped-with-newer");
        }
        self.sync_bubble_style_layout();
    }

    fn connect_theme_listener(&self) {
        self.disconnect_theme_listener();
        let weak = self.downgrade();
        let id = crate::theme::subscribe_theme_changes(Box::new(move || {
            if let Some(row) = weak.upgrade() {
                row.sync_bubble_style_layout();
            }
        }));
        self.imp().theme_listener_id.set(Some(id));
    }

    fn disconnect_theme_listener(&self) {
        if let Some(id) = self.imp().theme_listener_id.take() {
            crate::theme::unsubscribe_theme_changes(id);
        }
    }

    fn sync_bubble_style_layout(&self) {
        let style = crate::theme::current_bubble_style();
        let imp = self.imp();

        if let Some(content) = imp.content.borrow().as_ref() {
            let align_end = imp.is_outgoing_row.get() && !style.left_aligns_outgoing();
            content.set_halign(if align_end {
                gtk::Align::End
            } else {
                gtk::Align::Start
            });
        }

        // In consecutive clusters, standard styles show the avatar at the bottom
        // of the last message, while Top-Notch & Open Stream pin it to line 1 of
        // the first message while preserving the 32 px slot width.
        if let Some(avatar) = imp.avatar.borrow().as_ref() {
            let top_avatar = style.uses_top_avatar();
            avatar.set_valign(if top_avatar {
                gtk::Align::Start
            } else {
                gtk::Align::End
            });
            let hide_avatar = if top_avatar {
                self.grouped_with_older()
            } else {
                self.grouped_with_newer()
            };
            avatar.set_opacity(if hide_avatar { 0.0 } else { 1.0 });
            avatar.set_can_target(!hide_avatar);
        }

        if let Some(bubble) = self.find_bubble() {
            bubble.queue_draw();
        }
    }

    fn find_bubble(&self) -> Option<ui::MessageBubble> {
        let content = self.imp().content.borrow();
        let content = content.as_ref()?;
        if let Ok(b) = content.clone().downcast::<ui::MessageBubble>() {
            return Some(b);
        }
        let mut child = content.first_child();
        while let Some(c) = child {
            if let Ok(b) = c.clone().downcast::<ui::MessageBubble>() {
                return Some(b);
            }
            child = c.next_sibling();
        }
        None
    }

    /// The bubble, or the whole content of a message without one (a sticker).
    fn bubble_or_content(&self) -> Option<gtk::Widget> {
        self.find_bubble()
            .map(Cast::upcast)
            .or_else(|| self.imp().content.borrow().clone())
    }

    pub(crate) fn pulse_bubble(&self, class: &'static str, ms: u64) {
        if let Some(target) = self.bubble_or_content() {
            ui::motion::pulse_css_class(&target, class, ms);
        }
    }

    /// Marks the message a jump led to, also without animations.
    pub(crate) fn trigger_jump_highlight(&self) {
        if let Some(target) = self.bubble_or_content() {
            ui::motion::hold_css_class(&target, "jump-highlight", 1020);
        }
    }

    pub(crate) fn message(&self) -> glib::Object {
        self.imp().message.borrow().clone().unwrap()
    }

    pub(crate) fn set_message(&self, message: glib::Object) {
        let imp = self.imp();

        if imp.message.borrow().as_ref() == Some(&message) {
            return;
        }
        // The mark of a jump belongs to the message, not to the row that shows another one now.
        if let Some(target) = self.bubble_or_content() {
            target.remove_css_class("jump-highlight");
        }

        if let Some(old_message) = imp
            .message
            .borrow()
            .as_ref()
            .and_then(|m| m.downcast_ref::<model::Message>())
        {
            if let Some(handler_id) = imp.content_handler_id.take() {
                old_message.disconnect(handler_id);
            }
            if let Some(handler_id) = imp.pinned_handler_id.take() {
                old_message.disconnect(handler_id);
            }
        }

        let main_row = self.ensure_main_row();
        imp.has_avatar_slot.set(false);
        if let Some(message) = message.downcast_ref::<model::Message>() {
            crate::emoji_reactions::prewarm_default_reactions(&message.chat_().session_());
            let show_avatar = if message.is_outgoing() {
                false
            } else if message.chat_().is_own_chat() {
                message.forward_info().is_some()
            } else {
                match message.chat_().chat_type() {
                    model::ChatType::BasicGroup(_) => true,
                    model::ChatType::Supergroup(supergroup) => !supergroup.is_channel(),
                    _ => false,
                }
            };
            imp.has_avatar_slot.set(show_avatar);

            if show_avatar {
                let avatar = {
                    let mut avatar_borrow = imp.avatar.borrow_mut();
                    if let Some(avatar) = avatar_borrow.clone() {
                        avatar
                    } else {
                        let avatar = ui::Avatar::new();
                        avatar.set_size(AVATAR_SIZE);
                        avatar.set_valign(gtk::Align::End);
                        avatar.set_cursor_from_name(Some("pointer"));
                        avatar.set_tooltip_text(Some(&gettext("View Profile")));

                        let lclick = gtk::GestureClick::builder().button(1).build();
                        lclick.connect_released(clone!(#[weak(rename_to = row)] self, move |gesture, _, _, _| {
                            gesture.set_state(gtk::EventSequenceState::Claimed);
                            row.open_sender_profile();
                        }));
                        avatar.add_controller(lclick);

                        let rclick = gtk::GestureClick::builder().button(3).build();
                        rclick.connect_released(clone!(#[weak(rename_to = row)] self, #[weak] avatar, move |gesture, _, x, y| {
                            gesture.set_state(gtk::EventSequenceState::Claimed);
                            if let Some(msg) = row.lead_message() {
                                let session = msg.chat_().session_();
                                let sender = msg.sender();
                                ui::ChatInfoWindow::show_sender_context_menu(
                                    &avatar, x, y, &session, &sender,
                                );
                            }
                        }));
                        avatar.add_controller(rclick);

                        // Insert right after select_check if present, else at the beginning of main_row
                        let after_check = imp.select_check.borrow().clone();
                        main_row.insert_child_after(&avatar, after_check.as_ref());

                        *avatar_borrow = Some(avatar.clone());
                        avatar
                    }
                };

                if message.chat_().is_own_chat() {
                    if let Some(forward_info) = message.forward_info() {
                    match forward_info.origin() {
                        model::MessageForwardOrigin::User(user) => {
                            avatar.set_custom_text(None);
                            avatar.set_item(Some(user.upcast()));
                        }
                        model::MessageForwardOrigin::Chat { chat, .. }
                        | model::MessageForwardOrigin::Channel { chat, .. } => {
                            avatar.set_custom_text(None);
                            avatar.set_item(Some(chat.upcast()));
                        }
                        model::MessageForwardOrigin::HiddenUser { sender_name }
                        | model::MessageForwardOrigin::MessageImport { sender_name } => {
                            avatar.set_item(None);
                            avatar.set_custom_text(Some(&sender_name));
                        }
                    }
                    }
                } else {
                    let avatar_item = match message.sender() {
                        model::MessageSender::User(user) => user.upcast(),
                        model::MessageSender::Chat(chat) => chat.upcast(),
                    };
                    avatar.set_custom_text(None);
                    avatar.set_item(Some(avatar_item));
                }
            } else {
                if let Some(avatar) = imp.avatar.borrow().as_ref() {
                    main_row.remove(avatar);
                }
                imp.avatar.replace(None);
            }
        } else {
            if let Some(avatar) = imp.avatar.borrow().as_ref() {
                main_row.remove(avatar);
            }
            imp.avatar.replace(None);
        }

        self.update_content(message.clone());

        if let Some(msg) = message.downcast_ref::<model::Message>() {
            let handler_id = msg.connect_content_notify(clone!(#[weak(rename_to = obj)] self, move |m| {
                obj.update_content(m.clone().upcast());
                obj.update_actions();
            }));
            imp.content_handler_id.replace(Some(handler_id));

            let pin_handler = msg.connect_is_pinned_notify(clone!(#[weak(rename_to = obj)] self, move |_| {
                obj.update_actions();
            }));
            imp.pinned_handler_id.replace(Some(pin_handler));
        }

        imp.message.replace(Some(message));

        self.disconnect_properties_handler();
        if let Some(lead) = self.lead_message() {
            let handler = lead.connect_properties_loaded_notify(clone!(#[weak(rename_to = obj)] self, move |_| {
                obj.update_actions();
                obj.sync_inline_thread();
            }));
            imp.properties_handler.replace(Some((lead.downgrade(), handler)));
        }

        // TODO: Update actions when needed (e.g. chat permissions change)
        self.update_actions();
        self.sync_selection_ui();
        self.sync_grouping_ui();
        self.sync_inline_thread();

        self.notify("message");
    }

    pub(crate) fn can_reply_to_message(&self) -> bool {
        if let Some(message) = self.lead_message() {
            can_send_messages_in_chat(&message.chat_())
        } else {
            false
        }
    }

    fn can_edit_message(&self) -> bool {
        if let Some(message) = self.message().downcast_ref::<model::Message>() {
            use tdlib::enums::MessageContent::*;
            let is_editable_content = matches!(
                message.content().0,
                MessageText(_)
                    | MessageAnimatedEmoji(_)
                    | MessagePhoto(_)
                    | MessageVideo(_)
                    | MessageDocument(_)
                    | MessageAudio(_)
                    | MessageVoiceNote(_)
                    | MessageAnimation(_)
            );

            is_editable_content
                && message.can_be_edited()
                && can_send_messages_in_chat(&message.chat_())
        } else {
            false
        }
    }

    fn update_actions(&self) {
        self.action_set_enabled("message-row.reply", self.can_reply_to_message());
        self.action_set_enabled("message-row.edit", self.can_edit_message());
        let has_copyable = self.copyable_text().is_some();
        // Text of a chat that restricts saving content, or of a self-destructing message,
        // stays in the app (as in Telegram's own apps). The translation window can copy and
        // select, so it follows the same rule; automatic translation in the bubble does not.
        let may_copy = has_copyable && self.exportable_text().is_some();
        self.action_set_enabled("message-row.copy-text", may_copy);
        self.action_set_enabled("message-row.copy-markdown", may_copy);
        self.action_set_enabled("message-row.select-text", may_copy);
        self.action_set_enabled("message-row.translate", may_copy);
        // Protected (no-save) and self-destructing media can be viewed in the app but never
        // leave it: no Save As, no external app.
        let media = self.saveable_media();
        let may_export = self
            .message()
            .downcast_ref::<model::Message>()
            .is_some_and(utils::media_may_leave_app);
        self.action_set_enabled(
            "message-row.open",
            media.as_ref().is_some_and(|(_, _, in_viewer)| *in_viewer || may_export),
        );
        self.action_set_enabled("message-row.save-file", media.is_some() && may_export);

        if let Some(message) = self.lead_message() {
            let chat = message.chat_();
            let is_sent = message.sending_state().is_none();
            let is_contact = matches!(message.content().0, tdlib::enums::MessageContent::MessageContact(_));
            let is_transcribable = matches!(
                message.content().0,
                tdlib::enums::MessageContent::MessageVoiceNote(_)
                    | tdlib::enums::MessageContent::MessageAudio(_)
                    | tdlib::enums::MessageContent::MessageVideoNote(_)
            );
            let can_link = is_sent && matches!(chat.chat_type(), model::ChatType::Supergroup(_));
            self.action_set_enabled("message-row.select-message", is_sent);
            self.action_set_enabled("message-row.transcribe", is_transcribable);
            self.action_set_enabled(
                "message-row.view-read-receipts",
                is_sent && message.is_outgoing() && message.can_get_viewers(),
            );
            // A post of a channel has a thread only where the channel has comments.
            let is_group = match chat.chat_type() {
                model::ChatType::BasicGroup(_) => true,
                model::ChatType::Supergroup(group) => !group.is_channel(),
                _ => false,
            };
            self.action_set_enabled(
                "message-row.view-thread",
                is_sent && (message.can_get_message_thread() || is_group),
            );
            self.action_set_enabled("message-row.view-profile", true);
            self.action_set_enabled("message-row.export-vcard", is_contact);
            self.action_set_enabled("message-row.copy-link", can_link);
            self.action_set_enabled(
                "message-row.forward",
                is_sent && message.can_be_forwarded(),
            );
            let can_pin = is_sent && chat.can_pin_messages();
            self.action_set_enabled("message-row.pin", can_pin && !message.is_pinned());
            self.action_set_enabled("message-row.unpin", can_pin && message.is_pinned());
            // An album is deleted as a whole.
            let row_messages = self.row_messages();
            self.action_set_enabled(
                "message-row.delete",
                row_messages.iter().all(|m| m.can_be_deleted_only_for_self()),
            );
            self.action_set_enabled(
                "message-row.revoke-delete",
                row_messages.iter().all(|m| m.can_be_deleted_for_all_users()),
            );
        } else {
            self.action_set_enabled("message-row.select-message", false);
            self.action_set_enabled("message-row.transcribe", false);
            self.action_set_enabled("message-row.view-read-receipts", false);
            self.action_set_enabled("message-row.view-thread", false);
            self.action_set_enabled("message-row.view-profile", false);
            self.action_set_enabled("message-row.export-vcard", false);
            self.action_set_enabled("message-row.copy-link", false);
            self.action_set_enabled("message-row.forward", false);
            self.action_set_enabled("message-row.pin", false);
            self.action_set_enabled("message-row.unpin", false);
            self.action_set_enabled("message-row.delete", false);
            self.action_set_enabled("message-row.revoke-delete", false);
        }
    }

    fn saveable_media(&self) -> Option<(tdlib::types::File, String, bool)> {
        use tdlib::enums::MessageContent::*;
        let message = self.message().downcast::<model::Message>().ok()?;
        let id = message.id();

        match message.content().0 {
            MessagePhoto(data) => {
                let best = data.photo.sizes.last()?.clone();
                Some((best.photo, format!("photo_{id}.jpg"), true))
            }
            MessageVideo(data) => {
                let name = non_empty_name(data.video.file_name, || format!("video_{id}.mp4"));
                Some((data.video.video, name, true))
            }
            MessageAnimation(data) => {
                let name =
                    non_empty_name(data.animation.file_name, || format!("animation_{id}.mp4"));
                Some((data.animation.animation, name, true))
            }
            MessageVideoNote(data) => {
                Some((data.video_note.video, format!("video_note_{id}.mp4"), true))
            }
            MessageVoiceNote(data) => {
                Some((data.voice_note.voice, format!("voice_{id}.ogg"), false))
            }
            MessageAudio(data) => {
                let name = non_empty_name(data.audio.file_name, || format!("audio_{id}.mp3"));
                Some((data.audio.audio, name, false))
            }
            MessageDocument(data) => {
                let name = non_empty_name(data.document.file_name, || format!("document_{id}"));
                Some((data.document.document, name, false))
            }
            _ => None,
        }
    }

    async fn open_media(&self) {
        let Ok(message) = self.message().downcast::<model::Message>() else {
            return;
        };
        let Some((file, _, opens_in_viewer)) = self.saveable_media() else {
            return;
        };

        if !opens_in_viewer && !utils::media_may_leave_app_now(&message).await {
            utils::show_toast(self, gettext("This content is protected and cannot be opened outside the app"));
            return;
        }

        if opens_in_viewer {
            if let Some(window) = self.root().and_downcast::<gtk::Window>() {
                let viewer = ui::MediaViewerWindow::new(&window, &message);
                if let Some(video) = self
                    .imp()
                    .content
                    .borrow()
                    .as_ref()
                    .and_then(|c| c.downcast_ref::<ui::MessageVideo>())
                {
                    video.pause_for(&viewer);
                }
                viewer.present();
            }
            return;
        }

        let session = message.chat_().session_();
        let path = if file.local.is_downloading_completed
            && !file.local.path.is_empty()
            && Path::new(&file.local.path).exists()
        {
            file.local.path
        } else {
            match session.download_file(file.id).await {
                Ok(downloaded) => downloaded.local.path,
                Err(e) => {
                    utils::show_toast(
                        self,
                        gettext_f("Failed to download file: {error}", &[("error", &e.message)]),
                    );
                    return;
                }
            }
        };
        // Protection may have been turned on, or the app locked, while the file downloaded.
        if crate::ui::app_is_locked() {
            return;
        }
        if !utils::media_may_leave_app_now(&message).await {
            utils::show_toast(self, gettext("This content is protected and cannot be opened outside the app"));
            return;
        }
        if crate::ui::app_is_locked() {
            return;
        }

        utils::open_local_file(self, &path);
    }

    async fn save_file(&self) {
        let Some(window) = self.root().and_downcast::<gtk::Window>() else {
            return;
        };
        let Ok(message) = self.message().downcast::<model::Message>() else {
            return;
        };
        let Some((file, suggested_name, _)) = self.saveable_media() else {
            return;
        };
        if !utils::media_may_leave_app_now(&message).await {
            utils::show_toast(&window, gettext("This content is protected and cannot be saved"));
            return;
        }
        let session = message.chat_().session_();

        let dialog = gtk::FileDialog::builder()
            .title(gettext("Save File As"))
            .initial_name(suggested_name)
            .build();

        let Ok(dest_file) = dialog.save_future(Some(&window)).await else {
            return;
        };
        if crate::ui::app_is_locked() {
            return;
        }
        // Permissions may have changed while the destination dialog was open.
        if !utils::media_may_leave_app_now(&message).await {
            utils::show_toast(&window, gettext("This content is protected and cannot be saved"));
            return;
        }

        let src_path = if file.local.is_downloading_completed
            && !file.local.path.is_empty()
            && Path::new(&file.local.path).exists()
        {
            file.local.path
        } else {
            match session.download_file(file.id).await {
                Ok(downloaded) => downloaded.local.path,
                Err(e) => {
                    utils::show_toast(
                        &window,
                        gettext_f("Failed to download file: {error}", &[("error", &e.message)]),
                    );
                    return;
                }
            }
        };
        // Protection may have been turned on, or the app locked, while the file downloaded.
        if crate::ui::app_is_locked() {
            return;
        }
        if !utils::media_may_leave_app_now(&message).await {
            utils::show_toast(&window, gettext("This content is protected and cannot be saved"));
            return;
        }
        if crate::ui::app_is_locked() {
            return;
        }

        let src_file = gio::File::for_path(&src_path);
        match src_file
            .copy_future(
                &dest_file,
                gio::FileCopyFlags::OVERWRITE,
                glib::Priority::DEFAULT,
            )
            .0
            .await
        {
            Ok(()) => {
                let saved_name = dest_file
                    .basename()
                    .and_then(|b| b.to_str().map(str::to_owned))
                    .unwrap_or_else(|| gettext("file"));
                utils::show_toast(&window, gettext_f("Saved {name}", &[("name", &saved_name)]));
            }
            Err(e) => {
                utils::show_toast(
                    &window,
                    gettext_f("Failed to save file: {error}", &[("error", &e.to_string())]),
                );
            }
        }
    }

    fn update_content(&self, message: glib::Object) {
        use tdlib::enums::MessageContent::*;

        let is_outgoing = if let Some(message_) = message.downcast_ref::<model::Message>() {
            // Do not mark channel messages as outgoing
            let is_outgoing = match message_.chat_().chat_type() {
                model::ChatType::Supergroup(data) if data.is_channel() => false,
                _ => message_.is_outgoing(),
            };

            match message_.content().0 {
                MessageAnimation(_) | MessageVideo(_) => {
                    self.update_specific_content::<_, ui::MessageVideo>(message_);
                }
                MessageAudio(_) | MessageVoiceNote(_) | MessageVideoNote(_) => {
                    self.update_specific_content::<_, ui::MessageAudio>(message_);
                }
                MessageAnimatedEmoji(data)
                    if data.animated_emoji.sticker.is_some() => {
                    self.update_specific_content::<_, ui::MessageSticker>(message_);
                }
                MessageDice(data)
                    if data.final_state.is_some() || data.initial_state.is_some() => {
                    self.update_specific_content::<_, ui::MessageSticker>(message_);
                }
                MessageLocation(_) | MessageLiveLocation(_) => {
                    self.update_specific_content::<_, ui::MessageLocation>(message_);
                }
                MessagePhoto(_) => {
                    self.update_specific_content::<_, ui::MessagePhoto>(message_);
                }
                MessageSticker(_) => {
                    self.update_specific_content::<_, ui::MessageSticker>(message_);
                }
                MessageDocument(_) => {
                    self.update_specific_content::<_, ui::MessageDocument>(message_);
                }
                MessageVenue(_) => {
                    self.update_specific_content::<_, ui::MessageVenue>(message_);
                }
                MessagePoll(_) => {
                    self.update_specific_content::<_, ui::MessagePoll>(message_);
                }
                _ => {
                    self.update_specific_content::<_, ui::MessageText>(&message);
                }
            }

            is_outgoing
        } else if let Some(album_item) = message.downcast_ref::<model::ChatHistoryItem>() {
            let is_outgoing = album_item
                .message()
                .map(|m| match m.chat_().chat_type() {
                    model::ChatType::Supergroup(sg) if sg.is_channel() => false,
                    _ => m.is_outgoing(),
                })
                .unwrap_or(false);
            self.update_specific_content::<_, ui::MessageAlbum>(album_item);
            is_outgoing
        } else {
            self.update_specific_content::<_, ui::MessageText>(&message);
            false
        };

        let imp = self.imp();
        imp.is_outgoing_row.set(is_outgoing);
        self.sync_bubble_style_layout();
    }

    fn update_specific_content<M, B>(&self, message: &M)
    where
        B: MessageBaseExt<Message = M>,
    {
        let main_row = self.ensure_main_row();
        let mut content_ref = self.imp().content.borrow_mut();
        match content_ref.as_ref().and_then(|c| c.downcast_ref::<B>()) {
            Some(content) => {
                content.set_message(message);
            }
            None => {
                if let Some(old_content) = &*content_ref {
                    main_row.remove(old_content);
                }

                let content = B::new(message);
                content.set_hexpand(true);
                content.set_valign(gtk::Align::Start);

                main_row.append(&content);

                *content_ref = Some(content.upcast());
            }
        }
    }
}

fn non_empty_name(raw: String, fallback: impl FnOnce() -> String) -> String {
    // The name is only ever a suggestion for a save dialog.
    let safe = utils::sanitize_file_name_for_save(&raw);
    if raw.trim().is_empty() || safe == "file" {
        fallback()
    } else {
        safe
    }
}

/// The emoji reactions TDLib offers: top, then recent, then popular, without
/// duplicates or ones that need Premium.
fn quick_reaction_emojis(avail: tdlib::types::AvailableReactions) -> Vec<String> {
    let mut seen = HashSet::new();
    avail
        .top_reactions
        .into_iter()
        .chain(avail.recent_reactions)
        .chain(avail.popular_reactions)
        .filter(|item| !item.needs_premium)
        .filter_map(|item| match item.r#type {
            tdlib::enums::ReactionType::Emoji(e) => Some(e.emoji),
            tdlib::enums::ReactionType::CustomEmoji(_) | tdlib::enums::ReactionType::Paid => None,
        })
        .filter(|emoji| seen.insert(emoji.clone()))
        .collect()
}

/// TDLib's last emoji reactions for (client id, chat id), or the defaults for another chat.
fn remembered_reactions(key: (i32, i64)) -> Vec<String> {
    LAST_REACTIONS.with_borrow(|last| match last {
        Some((last_key, emojis)) if *last_key == key => emojis.clone(),
        _ => DEFAULT_QUICK_REACTIONS
            .iter()
            .map(|e| e.to_string())
            .collect(),
    })
}

/// TDLib's emoji for display only: a lone symbol such as "❤" gets U+FE0F, or it
/// draws as a black text glyph. Telegram itself only accepts the bare string.
fn reaction_label(emoji: &str) -> String {
    let mut chars = emoji.chars();
    match (chars.next(), chars.next()) {
        (Some(symbol), None) => format!("{symbol}\u{fe0f}"),
        _ => emoji.to_string(),
    }
}

fn is_chosen_emoji(reactions: &[tdlib::types::MessageReaction], emoji: &str) -> bool {
    reactions.iter().any(|r| {
        r.is_chosen
            && matches!(&r.r#type, tdlib::enums::ReactionType::Emoji(e) if e.emoji == emoji)
    })
}

fn can_send_messages_in_chat(chat: &model::Chat) -> bool {
    ui::can_forward_to_chat(chat)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn available(emojis: &[(&str, bool)]) -> Vec<tdlib::types::AvailableReaction> {
        emojis
            .iter()
            .map(|(emoji, needs_premium)| tdlib::types::AvailableReaction {
                r#type: tdlib::enums::ReactionType::Emoji(tdlib::types::ReactionTypeEmoji {
                    emoji: emoji.to_string(),
                }),
                needs_premium: *needs_premium,
            })
            .collect()
    }

    #[test]
    fn quick_reactions_keep_order_without_duplicates_or_premium() {
        let avail = tdlib::types::AvailableReactions {
            top_reactions: available(&[("👍", false), ("❤️", true)]),
            recent_reactions: available(&[("👍", false), ("🔥", false)]),
            popular_reactions: available(&[
                ("🎉", false),
                ("😂", false),
                ("😮", false),
                ("😢", false),
                ("🙏", false),
                ("👏", false),
            ]),
            ..Default::default()
        };
        assert_eq!(
            quick_reaction_emojis(avail),
            ["👍", "🔥", "🎉", "😂", "😮", "😢", "🙏", "👏"]
        );
        assert!(quick_reaction_emojis(Default::default()).is_empty());
    }

    #[test]
    fn reactions_are_remembered_for_one_chat() {
        assert_eq!(remembered_reactions((1, 10)), DEFAULT_QUICK_REACTIONS);
        LAST_REACTIONS.set(Some(((1, 10), vec![])));
        assert!(remembered_reactions((1, 10)).is_empty());
        assert_eq!(remembered_reactions((2, 10)), DEFAULT_QUICK_REACTIONS);
        assert_eq!(remembered_reactions((1, 11)), DEFAULT_QUICK_REACTIONS);
    }

    #[test]
    fn reaction_labels_ask_for_the_emoji_glyph() {
        assert_eq!(reaction_label("❤"), "❤\u{fe0f}");
        assert_eq!(reaction_label("❤\u{fe0f}"), "❤\u{fe0f}");
        assert_eq!(reaction_label("❤\u{200d}🔥"), "❤\u{200d}🔥");
    }

    #[test]
    fn chosen_emoji_needs_the_chosen_flag() {
        let reaction = |emoji: &str, is_chosen| tdlib::types::MessageReaction {
            r#type: tdlib::enums::ReactionType::Emoji(tdlib::types::ReactionTypeEmoji {
                emoji: emoji.into(),
            }),
            total_count: 1,
            is_chosen,
            used_sender_id: None,
            recent_sender_ids: vec![],
        };
        let reactions = [reaction("👍", true), reaction("🔥", false)];
        assert!(is_chosen_emoji(&reactions, "👍"));
        assert!(!is_chosen_emoji(&reactions, "🔥"));
        assert!(!is_chosen_emoji(&reactions, "🎉"));
    }
}
