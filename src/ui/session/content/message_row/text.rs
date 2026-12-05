use std::cell::RefCell;
use std::sync::OnceLock;

use gettextrs::gettext;
use glib::clone;
use glib::closure;
use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::CompositeTemplate;

use crate::model;
use crate::ui;
use crate::ui::MessageBaseExt;
use crate::utils;

mod imp {
    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/norvitech/apsis-messenger/ui/session/content/message_row/text.ui")]
    pub(crate) struct MessageText {
        pub(super) bindings: RefCell<Vec<gtk::ExpressionWatch>>,
        pub(super) message: glib::WeakRef<glib::Object>,
        #[template_child]
        pub(super) message_bubble: TemplateChild<ui::MessageBubble>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for MessageText {
        const NAME: &'static str = "ApsisMessageText";
        type Type = super::MessageText;
        type ParentType = ui::MessageBase;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for MessageText {
        fn properties() -> &'static [glib::ParamSpec] {
            static PROPERTIES: OnceLock<Vec<glib::ParamSpec>> = OnceLock::new();
            PROPERTIES.get_or_init(|| {
                vec![glib::ParamSpecObject::builder::<glib::Object>("message")
                    .explicit_notify()
                    .build()]
            })
        }

        fn set_property(&self, _id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
            let obj = self.obj();

            match pspec.name() {
                "message" => obj.set_message(value.get().unwrap()),
                _ => unimplemented!(),
            }
        }

        fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            match pspec.name() {
                "message" => self.message.upgrade().to_value(),
                _ => unimplemented!(),
            }
        }
        fn constructed(&self) {
            self.parent_constructed();
            let bubble = self.message_bubble.get();
            let click = gtk::GestureClick::builder().button(1).build();
            click.connect_released(clone!(#[weak] bubble, move |_, n_press, _, _| {
                if n_press == 1 && bubble.has_css_class("emoji-only") {
                    bubble.remove_css_class("anim-emoji-tap");
                    bubble.add_css_class("anim-emoji-tap");
                    let weak = bubble.downgrade();
                    glib::timeout_add_local_once(std::time::Duration::from_millis(260), move || {
                        if let Some(b) = weak.upgrade() {
                            b.remove_css_class("anim-emoji-tap");
                        }
                    });
                }
            }));
            self.message_bubble.add_controller(click);
        }
    }

    impl WidgetImpl for MessageText {}
    impl ui::MessageBaseImpl for MessageText {}
}

glib::wrapper! {
    pub(crate) struct MessageText(ObjectSubclass<imp::MessageText>)
        @extends gtk::Widget, ui::MessageBase;
}

impl ui::MessageBaseExt for MessageText {
    type Message = glib::Object;

    fn set_message(&self, message: &Self::Message) {
        let imp = self.imp();

        if imp.message.upgrade().as_ref() == Some(message) {
            return;
        }

        let mut bindings = imp.bindings.borrow_mut();

        while let Some(binding) = bindings.pop() {
            binding.unwatch();
        }

        if let Some(message) = message.downcast_ref::<model::Message>() {
            imp.message_bubble.update_from_message(message, false);

            // One to three emoji and nothing else are drawn large without a
            // bubble, as in Telegram; a reply or a forward keeps the bubble
            // for its header. Kept current when the message is edited.
            let plain = message.reply_to().is_none() && message.forward_info().is_none();
            let bubble = imp.message_bubble.get();
            let apply = move |message: &model::Message, bubble: &ui::MessageBubble| {
                let content = message.content().0;
                let has_preview = matches!(
                    &content,
                    tdlib::enums::MessageContent::MessageText(mt) if mt.link_preview.is_some()
                );
                if plain && !has_preview && utils::is_emoji_only_content(&content) {
                    bubble.add_css_class("emoji-only");
                } else {
                    bubble.remove_css_class("emoji-only");
                }
                if let tdlib::enums::MessageContent::MessageText(ref mt) = content {
                    if let Some(ref preview) = mt.link_preview {
                        let card = ui::LinkPreview::new_from_tdlib(preview, &message.chat_().session_());
                        bubble.set_link_preview(Some(card.upcast_ref()));
                    } else {
                        bubble.set_link_preview(None);
                    }
                } else {
                    bubble.set_link_preview(None);
                }
            };
            apply(message, &bubble);
            let watch = model::Message::this_expression("content").watch(
                Some(message),
                clone!(#[weak] message, #[weak] bubble, move || apply(&message, &bubble)),
            );
            bindings.push(watch);

            // Shared contacts get the rich contact card (with Message /
            // Add Contact / Copy Phone / Save .vcf actions) in the
            // bubble prefix instead of plain text.
            let contact_card = match &message.content().0 {
                tdlib::enums::MessageContent::MessageContact(mc) => {
                    let client_id = message.chat_().session_().client_().id();
                    let weak_self = self.downgrade();
                    let on_open: Box<dyn Fn(i64)> = Box::new(move |user_id| {
                        let Some(obj) = weak_self.upgrade() else {
                            return;
                        };
                        let Some(win) = obj
                            .root()
                            .and_downcast::<gtk::Window>()
                            .and_then(|w| w.downcast::<ui::Window>().ok())
                        else {
                            return;
                        };
                        utils::spawn(clone!(#[weak] win, async move {
                            let _ = tdlib::functions::create_private_chat(
                                user_id,
                                false,
                                client_id,
                            )
                            .await;
                            win.select_chat(client_id, user_id);
                        }));
                    });
                    let weak_message = message.downgrade();
                    let may_leave_app: std::rc::Rc<dyn Fn() -> bool> = std::rc::Rc::new(move || {
                        weak_message
                            .upgrade()
                            .is_some_and(|m| utils::message_text_may_leave_app(&m))
                    });
                    let card = crate::contacts::build_contact_card_widget(
                        &mc.contact,
                        Some(client_id),
                        Some(on_open),
                        Some(may_leave_app),
                    );
                    card.set_hexpand(true);
                    Some(card)
                }
                _ => None,
            };

            if let Some(card) = contact_card {
                imp.message_bubble.set_prefix(Some(card.upcast_ref()));
                imp.message_bubble.set_label(String::new());
                imp.message.set(Some(message.upcast_ref()));
                self.notify("message");
                return;
            }
            imp.message_bubble.set_prefix(None);

            // Set content label expression
            let text_binding = model::Message::this_expression("content")
                .chain_closure::<String>(closure!(
                    |msg: model::Message, content: model::BoxedMessageContent| {
                        let base = format_message_content_text(content.0.clone());
                        if !msg.is_outgoing() {
                            if let tdlib::enums::MessageContent::MessageText(ref mt) = content.0 {
                                let chat_id = msg.chat_().id();
                                if crate::secret_chat::allow_cloud_translate(&msg.chat_()) && crate::auto_translate::is_chat_auto_translate_enabled(chat_id) {
                                    let lang = utils::setting_string("translate-language", "en");
                                    if let Some(cached) = crate::auto_translate::cached_translation(
                                        chat_id,
                                        msg.id(),
                                        &lang,
                                        &mt.text.text,
                                    ) {
                                        if cached.trim() != mt.text.text.trim() {
                                            return format!(
                                                "{base}\n\n<span alpha=\"72%\"><i>🌐 {} ({}):</i></span>\n{}",
                                                utils::escape(&gettext("Auto-translated")),
                                                utils::escape(&lang.to_ascii_uppercase()),
                                                utils::escape(&cached)
                                            );
                                        }
                                    }
                                }
                            }
                        }
                        base
                    }
                ))
                .bind(&*imp.message_bubble, "label", Some(message));
            bindings.push(text_binding);

            if !message.is_outgoing() {
                if let tdlib::enums::MessageContent::MessageText(mt) = message.content().0 {
                    let chat_id = message.chat_().id();
                    let msg_id = message.id();
                    if crate::secret_chat::allow_cloud_translate(&message.chat_())
                        && crate::auto_translate::is_chat_auto_translate_enabled(chat_id)
                        && !crate::auto_translate::should_skip_translation(&mt.text.text)
                    {
                        let lang = utils::setting_string("translate-language", "en");
                        if crate::auto_translate::cached_translation(chat_id, msg_id, &lang, &mt.text.text).is_none() {
                          if let Some(inflight) = crate::auto_translate::begin_inflight(chat_id, msg_id, &lang, &mt.text.text) {
                            let client_id = message.chat_().session_().client_().id();
                            let formatted = mt.text.clone();
                            let original_plain = mt.text.text.clone();
                            let bubble = imp.message_bubble.get();
                            utils::spawn(clone!(#[weak(rename_to = obj)] self, #[weak] bubble, #[weak] message, async move {
                                // Released when this request ends or its row is gone.
                                let _inflight = inflight;
                                let request = crate::auto_translate::TranslationTarget {
                                    client_id,
                                    chat_id,
                                    message_id: msg_id,
                                    source_text: original_plain.clone(),
                                    target_lang: lang.clone(),
                                };
                                // What the row displays right now, if it is still this message.
                                let current = |obj: &Self| {
                                    let cur = obj.imp().message.upgrade().and_downcast::<model::Message>()?;
                                    let source_text = match cur.content().0 {
                                        tdlib::enums::MessageContent::MessageText(mt) => mt.text.text,
                                        _ => return None,
                                    };
                                    Some(crate::auto_translate::TranslationTarget {
                                        client_id: cur.chat_().session_().client_().id(),
                                        chat_id: cur.chat_().id(),
                                        message_id: cur.id(),
                                        source_text,
                                        target_lang: utils::setting_string("translate-language", "en"),
                                    })
                                };
                                // Excess requests wait here and start as slots free.
                                let _slot = _inflight.slot().await;
                                // Auto-translate may have been switched off for the chat (or
                                // cloud translation disallowed) while this one waited.
                                let still_wanted = || {
                                    crate::auto_translate::is_chat_auto_translate_enabled(chat_id)
                                        && crate::secret_chat::allow_cloud_translate(&message.chat_())
                                };
                                if !still_wanted()
                                    || !current(&obj).is_some_and(|cur| request.still_applies_to(&cur))
                                {
                                    return;
                                }
                                let res = tdlib::functions::translate_text(
                                    formatted,
                                    lang.clone(),
                                    String::new(),
                                    client_id,
                                )
                                .await;
                                match res {
                                    Ok(tdlib::enums::FormattedText::FormattedText(tr)) => {
                                        let translated = tr.text.trim().to_string();
                                        crate::auto_translate::store_translation(
                                            chat_id,
                                            msg_id,
                                            &lang,
                                            &original_plain,
                                            translated.clone(),
                                        );
                                        if !translated.is_empty()
                                            && translated != original_plain.trim()
                                            && still_wanted()
                                            && current(&obj).is_some_and(|cur| request.still_applies_to(&cur))
                                        {
                                            let base = format_message_content_text(message.content().0);
                                            bubble.set_label(format!(
                                                "{base}\n\n<span alpha=\"72%\"><i>🌐 {} ({}):</i></span>\n{}",
                                                utils::escape(&gettext("Auto-translated")),
                                                utils::escape(&lang.to_ascii_uppercase()),
                                                utils::escape(&translated)
                                            ));
                                        }
                                    }
                                    Err(_) => {}
                                }
                            }));
                          }
                        }
                    }
                }
            }
        } else if let Some(sponsored_message) = message.downcast_ref::<model::SponsoredMessage>() {
            imp.message_bubble.remove_css_class("emoji-only");
            imp.message_bubble.set_prefix(None);
            imp.message_bubble
                .update_from_sponsored_message(sponsored_message);

            // Set content label expression
            let text_binding = model::SponsoredMessage::this_expression("content")
                .chain_closure::<String>(closure!(
                    |_: model::SponsoredMessage, content: model::BoxedMessageContent| {
                        format_message_content_text(content.0)
                    }
                ))
                .bind(&*imp.message_bubble, "label", Some(sponsored_message));
            bindings.push(text_binding);
        } else {
            unreachable!("Unexpected message type: {:?}", message);
        }

        imp.message.set(Some(message));
        self.notify("message");
    }
}

fn format_duration(total_seconds: i32) -> String {
    let seconds = total_seconds.max(0);
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

fn format_message_content_text(content: tdlib::enums::MessageContent) -> String {
    use tdlib::enums::MessageContent::*;
    match content {
        MessageText(content) if content.text.entities.is_empty() => {
            utils::jumbo_emoji_markup(&content.text.text)
                .unwrap_or_else(|| utils::parse_formatted_text(content.text))
        }
        MessageText(content) => utils::parse_formatted_text(content.text),
        // Only reached when TDLib sent no sticker for the emoji.
        MessageAnimatedEmoji(content) => {
            utils::jumbo_emoji_markup(&content.emoji)
                .unwrap_or_else(|| utils::escape(&content.emoji))
        }
        // Informative read-only rendering for types without a dedicated
        // row widget yet (upstream tracking issue #450). Playback and
        // interaction remain follow-up work; never show these as a
        // bare "unsupported" placeholder.
        MessagePoll(content) => {
            let poll = content.poll;
            let mut out = format!("<b>{}</b>", utils::escape(&poll.question.text));
            for option in &poll.options {
                let chosen = if option.is_chosen { " ✓" } else { "" };
                out.push_str(&format!(
                    "\n• {} — {}% ({}){}",
                    utils::escape(&option.text.text),
                    option.vote_percentage,
                    option.voter_count,
                    chosen
                ));
            }
            out.push_str(&format!(
                "\n<i>{}</i>",
                utils::escape(&crate::i18n::ngettext_f(
                    "{n} vote",
                    "{n} votes",
                    poll.total_voter_count.max(0) as u32,
                    &[("n", &poll.total_voter_count.to_string())],
                ))
            ));
            out
        }
        MessageVoiceNote(content) => format!(
            "🎤 {} ({})",
            utils::escape(&gettext("Voice message")),
            format_duration(content.voice_note.duration)
        ),
        MessageVideoNote(content) => format!(
            "📹 {} ({})",
            utils::escape(&gettext("Video message")),
            format_duration(content.video_note.duration)
        ),
        MessageAudio(content) => {
            let audio = content.audio;
            let title = if !audio.title.is_empty() {
                audio.title
            } else if !audio.file_name.is_empty() {
                crate::utils::sanitize_file_name_for_display(&audio.file_name)
            } else {
                gettext("Audio file")
            };
            let performer = if audio.performer.is_empty() {
                String::new()
            } else {
                format!(" — {}", utils::escape(&audio.performer))
            };
            format!(
                "🎵 {}{} ({})",
                utils::escape(&title),
                performer,
                format_duration(audio.duration)
            )
        }
        MessageContact(content) => {
            let contact = content.contact;
            let name = format!("{} {}", contact.first_name, contact.last_name)
                .trim()
                .to_owned();
            let phone = crate::contacts::format_phone_display(&contact.phone_number);
            let parsed = if contact.vcard.trim().is_empty() {
                None
            } else {
                crate::contacts::parse_vcard(&contact.vcard).ok()
            };

            if name.is_empty() && phone.is_empty() {
                format!("👤 {}", utils::escape(&gettext("Contact")))
            } else {
                let display_name = if name.is_empty() {
                    gettext("Contact")
                } else {
                    name
                };
                let mut lines = vec![format!("👤 <b>{}</b>", utils::escape(&display_name))];
                if !phone.is_empty() {
                    lines.push(utils::escape(&phone));
                }
                if let Some(parsed) = parsed {
                    let mut details: Vec<String> = Vec::new();
                    if !parsed.org.is_empty() {
                        details.push(parsed.org);
                    }
                    if !parsed.email.is_empty() {
                        details.push(parsed.email);
                    }
                    if !details.is_empty() {
                        lines.push(format!(
                            "<span alpha=\"72%\">{}</span>",
                            utils::escape(&details.join(" · "))
                        ));
                    }
                }
                lines.join("\n")
            }
        }
        MessageDice(content) => {
            let emoji = utils::escape(&content.emoji);
            if content.value > 0 {
                format!("{} {}", emoji, content.value)
            } else {
                emoji
            }
        }
        other => format!(
            "<i>{}</i>",
            utils::escape(
                &crate::strings::message_content_summary(&other)
                    .unwrap_or_else(|| gettext("This message is unsupported"))
            )
        ),
    }
}
