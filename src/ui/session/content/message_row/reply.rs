use std::cell::Cell;
use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::hash::Hash;
use std::hash::Hasher;
use std::path::Path;

use gettextrs::gettext;
use glib::clone;
use glib::ParamSpec;
use glib::Properties;
use glib::Value;
use gtk::gdk;
use gtk::gio;
use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::CompositeTemplate;

use crate::model;
use crate::strings;
use crate::utils;

const SENDER_COLOR_CLASSES: &[&str] = &[
    "sender-text-red",
    "sender-text-orange",
    "sender-text-violet",
    "sender-text-green",
    "sender-text-cyan",
    "sender-text-blue",
    "sender-text-pink",
];

fn sender_color_class_for_key(key: u64) -> &'static str {
    SENDER_COLOR_CLASSES[(key as usize) % SENDER_COLOR_CLASSES.len()]
}

fn hash_str(text: &str) -> u64 {
    let mut h = DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

/// Normalizes a `TextQuote` snippet for single-line reply preview display.
fn quote_preview_text(quote: Option<&tdlib::types::TextQuote>) -> Option<String> {
    let raw = quote?.text.text.trim();
    if raw.is_empty() {
        return None;
    }
    let single_line = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    (!single_line.is_empty()).then_some(single_line)
}

/// Extracts `(minithumbnail, optional static thumbnail file)` from a `MessageContent`
/// for the 32x32 rounded reply preview thumbnail.
fn extract_reply_thumbnail(
    content: &tdlib::enums::MessageContent,
) -> (Option<tdlib::types::Minithumbnail>, Option<tdlib::types::File>) {
    use tdlib::enums::MessageContent::*;
    let static_thumb = |thumb: &Option<tdlib::types::Thumbnail>| -> Option<tdlib::types::File> {
        let t = thumb.as_ref()?;
        matches!(
            t.format,
            tdlib::enums::ThumbnailFormat::Jpeg
                | tdlib::enums::ThumbnailFormat::Png
                | tdlib::enums::ThumbnailFormat::Webp
                | tdlib::enums::ThumbnailFormat::Gif
        )
        .then(|| t.file.clone())
    };
    match content {
        MessagePhoto(data) => {
            let best = data.photo.sizes.first().map(|s| s.photo.clone());
            (data.photo.minithumbnail.clone(), best)
        }
        MessageVideo(data) => (
            data.video.minithumbnail.clone(),
            static_thumb(&data.video.thumbnail),
        ),
        MessageAnimation(data) => (
            data.animation.minithumbnail.clone(),
            static_thumb(&data.animation.thumbnail),
        ),
        MessageVideoNote(data) => (
            data.video_note.minithumbnail.clone(),
            static_thumb(&data.video_note.thumbnail),
        ),
        MessageSticker(data) => {
            let file = static_thumb(&data.sticker.thumbnail).or_else(|| {
                matches!(data.sticker.format, tdlib::enums::StickerFormat::Webp)
                    .then(|| data.sticker.sticker.clone())
            });
            (None, file)
        }
        MessageDocument(data) => (
            data.document.minithumbnail.clone(),
            static_thumb(&data.document.thumbnail),
        ),
        MessageAudio(data) => (
            data.audio.album_cover_minithumbnail.clone(),
            static_thumb(&data.audio.album_cover_thumbnail),
        ),
        _ => (None, None),
    }
}

/// Plain-text preview summary for `reply_to.content` when the original message could
/// not be fetched (cross-chat or deleted reply).
fn content_fallback_preview(content: &tdlib::enums::MessageContent) -> String {
    use tdlib::enums::MessageContent::*;
    match content {
        MessageText(data) => data.text.text.clone(),
        MessagePhoto(data) => {
            if data.caption.text.is_empty() {
                gettext("Photo")
            } else {
                format!("{} {}", gettext("Photo"), data.caption.text)
            }
        }
        MessageVideo(data) => {
            if data.caption.text.is_empty() {
                gettext("Video")
            } else {
                format!("{} {}", gettext("Video"), data.caption.text)
            }
        }
        MessageAnimation(data) => {
            if data.caption.text.is_empty() {
                gettext("GIF")
            } else {
                format!("{} {}", gettext("GIF"), data.caption.text)
            }
        }
        MessageSticker(data) => {
            if data.sticker.emoji.is_empty() {
                gettext("Sticker")
            } else {
                format!("{} {}", data.sticker.emoji, gettext("Sticker"))
            }
        }
        MessageVoiceNote(data) => {
            if data.caption.text.is_empty() {
                gettext("Voice message")
            } else {
                data.caption.text.clone()
            }
        }
        MessageVideoNote(_) => gettext("Video Message"),
        MessageAnimatedEmoji(data) => data.emoji.clone(),
        other => strings::message_content_summary(other)
            .unwrap_or_else(|| gettext("Message")),
    }
}

mod imp {
    use super::*;

    #[derive(Debug, Default, Properties, CompositeTemplate)]
    #[properties(wrapper_type = super::MessageReply)]
    #[template(resource = "/com/norvitech/apsis-messenger/ui/session/content/message_row/reply.ui")]
    pub(crate) struct MessageReply {
        pub(super) sender_color_class: RefCell<Option<String>>,
        pub(super) bindings: RefCell<Vec<gtk::ExpressionWatch>>,
        pub(super) target_message_id: Cell<i64>,
        pub(super) thumb_load_seq: Cell<u64>,

        #[property(get, set, construct_only)]
        pub(super) message: glib::WeakRef<model::Message>,

        #[template_child]
        pub(super) separator: TemplateChild<gtk::Separator>,
        #[template_child]
        pub(super) reply_thumb: TemplateChild<gtk::Image>,
        #[template_child]
        pub(super) labels_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub(super) sender_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub(super) message_label: TemplateChild<gtk::Label>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for MessageReply {
        const NAME: &'static str = "ApsisMessageReply";
        type Type = super::MessageReply;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            Self::bind_template(klass);
            klass.set_css_name("messagereply");
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for MessageReply {
        fn properties() -> &'static [ParamSpec] {
            Self::derived_properties()
        }

        fn set_property(&self, id: usize, value: &Value, pspec: &ParamSpec) {
            self.derived_set_property(id, value, pspec)
        }

        fn property(&self, id: usize, pspec: &ParamSpec) -> Value {
            self.derived_property(id, pspec)
        }

        fn constructed(&self) {
            self.parent_constructed();
            self.message_label.set_label(&gettext("Loading…"));

            let obj = self.obj();
            let click = gtk::GestureClick::builder().button(1).build();
            click.connect_released(clone!(#[weak] obj, move |gesture, n_press, _, _| {
                if n_press == 1 {
                    let target_id = obj.imp().target_message_id.get();
                    if target_id != 0 {
                        gesture.set_state(gtk::EventSequenceState::Claimed);
                        let _ = obj.activate_action(
                            "chat-history.scroll-to-message",
                            Some(&target_id.to_variant()),
                        );
                    }
                }
            }));
            obj.add_controller(click);

            if self.message.upgrade().is_some() {
                utils::spawn(clone!(#[weak] obj, async move {
                    obj.load_replied_message().await;
                }));
            }
        }

        fn dispose(&self) {
            self.thumb_load_seq
                .set(self.thumb_load_seq.get().wrapping_add(1));
            let mut bindings = self.bindings.borrow_mut();
            while let Some(binding) = bindings.pop() {
                binding.unwatch();
            }
            drop(bindings);
            utils::unparent_children(&*self.obj());
        }
    }

    impl WidgetImpl for MessageReply {}
}

glib::wrapper! {
    pub(crate) struct MessageReply(ObjectSubclass<imp::MessageReply>)
        @extends gtk::Widget;
}

impl MessageReply {
    pub(crate) fn new(message: &model::Message) -> Self {
        glib::Object::builder().property("message", message).build()
    }

    /// QA seam: builds a static preview reply card without TDLib to verify tinted quote
    /// styling, sender accent bar, and 32x32 thumbnail layout in the sandbox.
    #[cfg(feature = "qa")]
    pub(crate) fn qa_preview(
        sender: &str,
        text: &str,
        color_key: u64,
        thumb: Option<&gdk::Texture>,
    ) -> Self {
        let obj: Self = glib::Object::new();
        obj.apply_sender_color_key(color_key);
        let imp = obj.imp();
        imp.sender_label.set_label(sender);
        imp.sender_label.set_visible(!sender.is_empty());
        imp.message_label.set_label(text);
        if let Some(tex) = thumb {
            imp.reply_thumb.set_paintable(Some(tex));
            imp.reply_thumb.set_visible(true);
        }
        obj
    }

    #[cfg(feature = "qa")]
    pub(crate) fn qa_has_thumbnail(&self) -> bool {
        self.imp().reply_thumb.is_visible() && self.imp().reply_thumb.paintable().is_some()
    }

    #[cfg(feature = "qa")]
    pub(crate) fn qa_thumb_size(&self) -> (i32, i32) {
        let thumb = &*self.imp().reply_thumb;
        (thumb.width(), thumb.height())
    }

    #[cfg(feature = "qa")]
    pub(crate) fn qa_sender_color_class(&self) -> Option<String> {
        self.imp().sender_color_class.borrow().clone()
    }

    fn apply_sender_color_key(&self, key: u64) {
        let imp = self.imp();
        let mut sender_color_class = imp.sender_color_class.borrow_mut();
        if let Some(old) = sender_color_class.as_ref() {
            self.remove_css_class(old);
        }
        let color_class = sender_color_class_for_key(key);
        self.add_css_class(color_class);
        *sender_color_class = Some(color_class.to_string());
    }

    async fn load_replied_message(&self) {
        let imp = self.imp();

        let Some(message) = self.message() else {
            return;
        };
        let session = message.chat_().session_();

        let Some(reply_to) = message.reply_to() else {
            return;
        };

        match reply_to.0 {
            tdlib::enums::MessageReplyTo::Message(reply_to) => {
                let quote_text = quote_preview_text(reply_to.quote.as_ref());
                if reply_to.message_id != 0
                    && (reply_to.chat_id == 0 || reply_to.chat_id == message.chat_().id())
                {
                    imp.target_message_id.set(reply_to.message_id);
                }

                let fetched = if reply_to.message_id != 0 {
                    let chat = if reply_to.chat_id != 0 {
                        session.fetch_chat(reply_to.chat_id).await.ok()
                    } else {
                        Some(message.chat_())
                    };
                    match chat {
                        Some(chat) => chat.fetch_message(reply_to.message_id).await.ok(),
                        None => None,
                    }
                } else {
                    None
                };

                if let Some(replied_msg) = fetched {
                    // A topic root is the thread itself, not a reply target (as in official clients).
                    if hides_reply_header(&replied_msg.content().0) {
                        self.set_visible(false);
                        return;
                    }
                    self.update_from_message(&replied_msg, quote_text.as_deref());
                } else {
                    self.update_from_external_or_deleted(
                        &session,
                        reply_to.origin.as_ref(),
                        reply_to.content.as_ref(),
                        quote_text.as_deref(),
                    );
                }
            }
            tdlib::enums::MessageReplyTo::Story(story) => {
                let poster_name = session
                    .try_chat(story.story_poster_chat_id)
                    .map(|c| c.title())
                    .unwrap_or_default();
                let key = if story.story_poster_chat_id != 0 {
                    story.story_poster_chat_id.unsigned_abs()
                } else {
                    hash_str("story")
                };
                self.apply_sender_color_key(key);
                if !poster_name.is_empty() {
                    imp.sender_label.set_label(&poster_name);
                    imp.sender_label.set_visible(true);
                }
                imp.message_label.set_label(&gettext("Story"));
            }
        };
    }

    pub(crate) fn set_max_char_width(&self, n_chars: i32) {
        self.imp().message_label.set_max_width_chars(n_chars);
        self.imp().sender_label.set_max_width_chars(n_chars);
    }

    fn update_from_message(&self, replied_message: &model::Message, quote_text: Option<&str>) {
        let imp = self.imp();
        let mut bindings = imp.bindings.borrow_mut();
        while let Some(binding) = bindings.pop() {
            binding.unwatch();
        }

        let show_sender = !matches!(
            replied_message.chat_().chat_type(),
            model::ChatType::Supergroup(data) if data.is_channel()
        );
        let color_key = match replied_message.sender() {
            model::MessageSender::User(user) => user.id().unsigned_abs(),
            model::MessageSender::Chat(chat) => chat.id().unsigned_abs(),
        };
        // Apply original sender's tint on BOTH incoming and outgoing bubbles.
        self.apply_sender_color_key(color_key);

        if show_sender {
            let sender_name_expression = replied_message.sender_name_expression();
            let sender_binding =
                sender_name_expression.bind(&*imp.sender_label, "label", glib::Object::NONE);
            bindings.push(sender_binding);
            imp.sender_label.set_visible(true);
        } else {
            let title = replied_message.chat_().title();
            if !title.is_empty() {
                imp.sender_label.set_label(&title);
                imp.sender_label.set_visible(true);
            }
        }

        let content = replied_message.content().0;
        let preview = match quote_text {
            Some(q) => q.to_string(),
            None => strings::message_content(replied_message),
        };
        imp.message_label.set_label(&preview);

        let session = replied_message.chat_().session_();
        self.apply_content_thumbnail(&content, &session, utils::media_concealment(replied_message));
    }

    fn update_from_external_or_deleted(
        &self,
        session: &model::ClientStateSession,
        origin: Option<&tdlib::enums::MessageOrigin>,
        content: Option<&tdlib::enums::MessageContent>,
        quote_text: Option<&str>,
    ) {
        let imp = self.imp();
        let origin_info: Option<(String, u64)> = origin.and_then(|o| match o {
            tdlib::enums::MessageOrigin::User(u) => {
                let name = session
                    .try_user(u.sender_user_id)
                    .map(|user| strings::user_display_name(&user, true))
                    .unwrap_or_else(|| gettext("User"));
                Some((name, u.sender_user_id.unsigned_abs()))
            }
            tdlib::enums::MessageOrigin::HiddenUser(u) if !u.sender_name.trim().is_empty() => {
                let name = u.sender_name.trim().to_string();
                let key = hash_str(&name);
                Some((name, key))
            }
            tdlib::enums::MessageOrigin::Chat(c) => {
                let name = session
                    .try_chat(c.sender_chat_id)
                    .map(|ch| ch.title())
                    .filter(|s| !s.is_empty())
                    .or_else(|| (!c.author_signature.trim().is_empty()).then(|| c.author_signature.clone()))
                    .unwrap_or_else(|| gettext("Chat"));
                Some((name, c.sender_chat_id.unsigned_abs()))
            }
            tdlib::enums::MessageOrigin::Channel(c) => {
                let name = session
                    .try_chat(c.chat_id)
                    .map(|ch| ch.title())
                    .filter(|s| !s.is_empty())
                    .or_else(|| (!c.author_signature.trim().is_empty()).then(|| c.author_signature.clone()))
                    .unwrap_or_else(|| gettext("Channel"));
                Some((name, c.chat_id.unsigned_abs()))
            }
            _ => None,
        });

        if let Some((sender_name, key)) = origin_info {
            self.apply_sender_color_key(key);
            imp.sender_label.set_label(&sender_name);
            imp.sender_label.set_visible(true);
        } else {
            self.apply_sender_color_key(hash_str("deleted"));
        }

        if let Some(q) = quote_text {
            imp.message_label.set_label(q);
        } else if let Some(content) = content {
            imp.message_label
                .set_label(&content_fallback_preview(content));
        } else {
            imp.message_label.set_label(&gettext("Deleted message"));
        }

        if let Some(content) = content {
            self.apply_content_thumbnail(content, session, utils::content_concealment(content));
        }
    }

    fn apply_content_thumbnail(
        &self,
        content: &tdlib::enums::MessageContent,
        session: &model::ClientStateSession,
        concealment: Option<utils::MediaConcealment>,
    ) {
        let imp = self.imp();
        let seq = imp.thumb_load_seq.get().wrapping_add(1);
        imp.thumb_load_seq.set(seq);
        imp.reply_thumb.set_paintable(gdk::Paintable::NONE);
        imp.reply_thumb.set_visible(false);

        // Hidden media stays hidden in a quote of it: a spoiler shows only its blurred
        // minithumbnail, view-once media nothing, and neither is downloaded from here.
        if concealment == Some(utils::MediaConcealment::SelfDestruct) {
            return;
        }
        let (minithumb, file) = extract_reply_thumbnail(content);
        let file = if concealment.is_some() { None } else { file };
        if let Some(mini) = minithumb {
            let decoded = glib::base64_decode(&mini.data);
            if let Some(tex) = decode_square_thumb_bytes(&decoded) {
                imp.reply_thumb.set_paintable(Some(&tex));
                imp.reply_thumb.set_visible(true);
            }
        }
        let Some(file) = file else {
            return;
        };
        if file.local.is_downloading_completed
            && !file.local.path.is_empty()
            && Path::new(&file.local.path).exists()
        {
            self.decode_thumb_path(file.local.path, seq);
        } else {
            let file_id = file.id;
            let weak_obj = self.downgrade();
            let weak_session = session.downgrade();
            utils::spawn(async move {
                let Some(session) = weak_session.upgrade() else {
                    return;
                };
                if let Ok(downloaded) = session.download_file(file_id).await {
                    let Some(obj) = weak_obj.upgrade() else {
                        return;
                    };
                    if obj.imp().thumb_load_seq.get() == seq
                        && !downloaded.local.path.is_empty()
                    {
                        obj.decode_thumb_path(downloaded.local.path, seq);
                    }
                }
            });
        }
    }

    fn decode_thumb_path(&self, path: String, seq: u64) {
        let weak_obj = self.downgrade();
        utils::spawn(async move {
            if let Ok(Some(texture)) =
                gio::spawn_blocking(move || decode_square_thumb_path(&path)).await
            {
                let Some(obj) = weak_obj.upgrade() else {
                    return;
                };
                let imp = obj.imp();
                if imp.thumb_load_seq.get() == seq {
                    imp.reply_thumb.set_paintable(Some(&texture));
                    imp.reply_thumb.set_visible(true);
                }
            }
        });
    }
}


fn square_thumb_texture(img: image::DynamicImage) -> gdk::MemoryTexture {
    // Render a 64x64 center-cropped square (2x crisp on HiDPI inside the 32px GtkImage).
    let rgba = img
        .resize_to_fill(64, 64, image::imageops::FilterType::Triangle)
        .into_rgba8();
    let (w, h) = rgba.dimensions();
    gdk::MemoryTexture::new(
        w as i32,
        h as i32,
        gdk::MemoryFormat::R8g8b8a8,
        &glib::Bytes::from_owned(rgba.into_raw()),
        (w * 4) as usize,
    )
}

fn decode_square_thumb_bytes(bytes: &[u8]) -> Option<gdk::MemoryTexture> {
    image::load_from_memory(bytes).ok().map(square_thumb_texture)
}

fn decode_square_thumb_path(path: &str) -> Option<gdk::MemoryTexture> {
    image::ImageReader::open(path)
        .ok()?
        .decode()
        .ok()
        .map(square_thumb_texture)
}

fn hides_reply_header(content: &tdlib::enums::MessageContent) -> bool {
    matches!(
        content,
        tdlib::enums::MessageContent::MessageForumTopicCreated(_)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use tdlib::enums::MessageContent as C;

    #[test]
    fn only_topic_root_hides_header() {
        assert!(hides_reply_header(&C::MessageForumTopicCreated(
            Default::default()
        )));
        assert!(!hides_reply_header(&C::MessageUnsupported));
    }

    #[test]
    fn quote_preview_normalizes_whitespace_and_ignores_empty() {
        let empty = tdlib::types::TextQuote {
            text: tdlib::types::FormattedText {
                text: "   \n\t ".into(),
                entities: vec![],
            },
            position: 0,
            is_manual: true,
            ..Default::default()
        };
        assert_eq!(quote_preview_text(Some(&empty)), None);

        let quoted = tdlib::types::TextQuote {
            text: tdlib::types::FormattedText {
                text: "  Hello\n   world! ".into(),
                entities: vec![],
            },
            position: 3,
            is_manual: true,
            ..Default::default()
        };
        assert_eq!(
            quote_preview_text(Some(&quoted)).as_deref(),
            Some("Hello world!")
        );
    }

    #[test]
    fn content_fallback_preview_handles_text_and_media() {
        let txt = C::MessageText(tdlib::types::MessageText {
            text: tdlib::types::FormattedText {
                text: "Cross-chat note".into(),
                entities: vec![],
            },
            link_preview: None,
            link_preview_options: None,
        });
        assert_eq!(content_fallback_preview(&txt), "Cross-chat note");
        let photo = C::MessagePhoto(tdlib::types::MessagePhoto {
            photo: tdlib::types::Photo {
                has_stickers: false,
                minithumbnail: None,
                sizes: vec![],
            },
            video: None,
            caption: tdlib::types::FormattedText {
                text: String::new(),
                entities: vec![],
            },
            show_caption_above_media: false,
            has_spoiler: false,
            is_secret: false,
        });
        assert!(!content_fallback_preview(&photo).is_empty());
    }

    #[test]
    fn sender_color_class_is_deterministic_and_valid() {
        let c1 = sender_color_class_for_key(42);
        let c2 = sender_color_class_for_key(42);
        assert_eq!(c1, c2);
        assert!(SENDER_COLOR_CLASSES.contains(&c1));
    }
}
