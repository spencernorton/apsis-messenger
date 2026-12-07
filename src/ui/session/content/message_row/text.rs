use std::cell::Cell;
use std::cell::RefCell;
use std::sync::OnceLock;

use adw::prelude::*;
use gettextrs::gettext;
use glib::clone;
use glib::closure;
use gtk::gio;
use gtk::glib;
use gtk::subclass::prelude::*;
use gtk::CompositeTemplate;

use crate::model;
use crate::ui;
use crate::ui::MessageBaseExt;
use crate::utils;

thread_local! {
    static SETTINGS: utils::ApsisSettings = utils::ApsisSettings::default();
}

mod imp {
    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/norvitech/apsis-messenger/ui/session/content/message_row/text.ui")]
    pub(crate) struct MessageText {
        pub(super) bindings: RefCell<Vec<gtk::ExpressionWatch>>,
        pub(super) message: glib::WeakRef<glib::Object>,
        pub(super) sponsored_media_file: RefCell<Option<gtk::MediaFile>>,
        pub(super) sponsored_media_overlay: glib::WeakRef<gtk::Overlay>,
        pub(super) sponsored_media_is_animation: Cell<bool>,
        pub(super) sponsored_media_has_thumb: Cell<bool>,
        pub(super) sponsored_media_has_frame: Cell<bool>,
        pub(super) sponsored_settings_handler: RefCell<Option<glib::SignalHandlerId>>,
        pub(super) sponsored_scroll_handlers:
            RefCell<Option<(gtk::Adjustment, Vec<glib::SignalHandlerId>)>>,
        pub(super) sponsored_suspend_handler:
            RefCell<Option<(glib::WeakRef<gtk::Window>, glib::SignalHandlerId)>>,
        pub(super) sponsored_active_handler:
            RefCell<Option<(glib::WeakRef<gtk::Window>, glib::SignalHandlerId)>>,
        pub(super) sponsored_view_check: RefCell<Option<(gtk::gdk::FrameClock, glib::SignalHandlerId)>>,
        pub(super) sponsored_load_seq: Cell<u64>,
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

        fn dispose(&self) {
            self.obj().disconnect_sponsored_listeners();
            self.obj().clear_sponsored_media();
        }
    }

    impl WidgetImpl for MessageText {
        fn map(&self) {
            self.parent_map();
            let obj = self.obj();
            obj.connect_sponsored_listeners();
            obj.queue_sponsored_view_check();
        }

        fn unmap(&self) {
            let obj = self.obj();
            obj.disconnect_sponsored_listeners();
            if let Some(media) = self.sponsored_media_file.borrow().as_ref() {
                media.pause();
            }
            self.parent_unmap();
        }
    }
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
        drop(bindings);

        self.clear_sponsored_media();

        if let Some(message) = message.downcast_ref::<model::Message>() {
            let mut bindings = imp.bindings.borrow_mut();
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
            self.attach_sponsored_media(sponsored_message);

            // Set content label expression
            let disclosure_lines = sponsored_message.disclosure_lines();
            let has_media = sponsored_message.media().is_some();
            let text_binding = model::SponsoredMessage::this_expression("content")
                .chain_closure::<String>(closure!(
                    |_: model::SponsoredMessage, content: model::BoxedMessageContent| {
                        let mut rendered = format_sponsored_content_text(content.0, has_media);
                        for line in &disclosure_lines {
                            if !rendered.is_empty() {
                                rendered.push_str("\n");
                            }
                            rendered.push_str("<span alpha=\"65%\" size=\"smaller\">");
                            rendered.push_str(&utils::escape(line));
                            rendered.push_str("</span>");
                        }
                        rendered
                    }
                ))
                .bind(&*imp.message_bubble, "label", Some(sponsored_message));
            imp.bindings.borrow_mut().push(text_binding);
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

impl MessageText {
    fn disconnect_sponsored_listeners(&self) {
        let imp = self.imp();
        if let Some(handler_id) = imp.sponsored_settings_handler.take() {
            SETTINGS.with(|settings| settings.disconnect(handler_id));
        }
        if let Some((adjustment, handlers)) = imp.sponsored_scroll_handlers.take() {
            for handler in handlers {
                adjustment.disconnect(handler);
            }
        }
        if let Some((window, handler)) = imp.sponsored_suspend_handler.take() {
            if let Some(window) = window.upgrade() {
                window.disconnect(handler);
            }
        }
        if let Some((window, handler)) = imp.sponsored_active_handler.take() {
            if let Some(window) = window.upgrade() {
                window.disconnect(handler);
            }
        }
        if let Some((clock, handler)) = imp.sponsored_view_check.take() {
            clock.disconnect(handler);
        }
    }

    fn queue_sponsored_view_check(&self) {
        let imp = self.imp();
        if imp.sponsored_media_file.borrow().is_none()
            || imp.sponsored_view_check.borrow().is_some()
        {
            return;
        }
        let Some(clock) = self.frame_clock() else {
            glib::idle_add_local_once(clone!(
                #[weak(rename_to = obj)]
                self,
                move || obj.sync_sponsored_video_playback()
            ));
            return;
        };
        let handler = clock.connect_after_paint(clone!(
            #[weak(rename_to = obj)]
            self,
            move |_| {
                if let Some((clock, handler)) = obj.imp().sponsored_view_check.take() {
                    clock.disconnect(handler);
                }
                glib::idle_add_local_once(clone!(
                    #[weak]
                    obj,
                    move || obj.sync_sponsored_video_playback()
                ));
            }
        ));
        imp.sponsored_view_check.replace(Some((clock, handler)));
    }

    fn connect_sponsored_listeners(&self) {
        let imp = self.imp();
        if imp.sponsored_media_file.borrow().is_none() {
            return;
        }
        if imp.sponsored_settings_handler.borrow().is_none() {
            let id = SETTINGS.with(|settings| {
                if utils::has_setting_key(settings, "autoplay-videos") {
                    Some(settings.connect_changed(
                        Some("autoplay-videos"),
                        clone!(
                            #[weak(rename_to = obj)]
                            self,
                            move |_, _| {
                                obj.sync_sponsored_video_playback();
                            }
                        ),
                    ))
                } else {
                    None
                }
            });
            imp.sponsored_settings_handler.replace(id);
        }
        if imp.sponsored_scroll_handlers.borrow().is_none() {
            if let Some(scrolled) = self
                .ancestor(gtk::ScrolledWindow::static_type())
                .and_downcast::<gtk::ScrolledWindow>()
            {
                let adjustment = scrolled.vadjustment();
                let handlers = vec![
                    adjustment.connect_value_changed(clone!(
                        #[weak(rename_to = obj)]
                        self,
                        move |_| obj.queue_sponsored_view_check()
                    )),
                    adjustment.connect_upper_notify(clone!(
                        #[weak(rename_to = obj)]
                        self,
                        move |_| obj.queue_sponsored_view_check()
                    )),
                    adjustment.connect_page_size_notify(clone!(
                        #[weak(rename_to = obj)]
                        self,
                        move |_| obj.queue_sponsored_view_check()
                    )),
                ];
                imp.sponsored_scroll_handlers
                    .replace(Some((adjustment, handlers)));
            }
        }
        if imp.sponsored_suspend_handler.borrow().is_none() {
            if let Some(window) = self.root().and_downcast::<gtk::Window>() {
                let suspend_h = window.connect_suspended_notify(clone!(
                    #[weak(rename_to = obj)]
                    self,
                    move |_| obj.sync_sponsored_video_playback()
                ));
                imp.sponsored_suspend_handler
                    .replace(Some((window.downgrade(), suspend_h)));
                let active_h = window.connect_is_active_notify(clone!(
                    #[weak(rename_to = obj)]
                    self,
                    move |_| obj.sync_sponsored_video_playback()
                ));
                imp.sponsored_active_handler
                    .replace(Some((window.downgrade(), active_h)));
            }
        }
    }

    fn sponsored_in_view(&self) -> bool {
        if !self.is_mapped() {
            return false;
        }
        let Some(scrolled) = self.ancestor(gtk::ScrolledWindow::static_type()) else {
            return true;
        };
        let view = gtk::graphene::Rect::new(
            0.0,
            0.0,
            scrolled.width() as f32,
            scrolled.height() as f32,
        );
        let target: gtk::Widget = self
            .imp()
            .sponsored_media_overlay
            .upgrade()
            .map(Cast::upcast)
            .unwrap_or_else(|| self.imp().message_bubble.get().upcast());
        target
            .compute_bounds(&scrolled)
            .is_some_and(|bounds| bounds.intersection(&view).is_some())
    }

    fn sponsored_window_paused(&self) -> bool {
        self.root()
            .and_downcast::<gtk::Window>()
            .is_some_and(|w| w.is_suspended() || (!w.is_active() && !utils::qa_ignore_window_focus()))
    }

    fn sponsored_should_autoplay(&self) -> bool {
        self.imp().sponsored_media_is_animation.get()
            || utils::setting_bool("autoplay-videos", true)
    }

    fn sync_sponsored_video_playback(&self) {
        let imp = self.imp();
        let Some(media) = imp.sponsored_media_file.borrow().clone() else {
            return;
        };
        if !self.sponsored_in_view() || self.sponsored_window_paused() {
            media.pause();
            return;
        }
        if self.sponsored_should_autoplay() {
            media.play();
        } else if !imp.sponsored_media_has_thumb.get() && !imp.sponsored_media_has_frame.get() {
            // Decode and show one real poster frame when the ad ships without a static thumbnail,
            // then pause immediately on the first painted frame.
            media.play();
        } else {
            media.pause();
        }
    }

    fn clear_sponsored_media(&self) {
        let imp = self.imp();
        self.disconnect_sponsored_listeners();
        imp.sponsored_load_seq
            .set(imp.sponsored_load_seq.get().wrapping_add(1));
        imp.sponsored_media_is_animation.set(false);
        imp.sponsored_media_has_thumb.set(false);
        imp.sponsored_media_has_frame.set(false);
        imp.sponsored_media_overlay.set(None);
        imp.message_bubble.set_prefix(None);
        if let Some(media) = imp.sponsored_media_file.take() {
            media.pause();
            utils::release_player(media, |media| {
                media.pause();
                media.clear();
            });
        }
    }

    fn attach_sponsored_media(&self, sponsored_message: &model::SponsoredMessage) {
        let Some(media) = sponsored_message.media().cloned() else {
            return;
        };
        let imp = self.imp();
        let seq = imp.sponsored_load_seq.get().wrapping_add(1);
        imp.sponsored_load_seq.set(seq);

        let picture = glib::Object::new::<ui::MediaPicture>();
        let kind = match media.kind {
            model::SponsoredMediaKind::Photo => super::MediaKind::Photo,
            model::SponsoredMediaKind::Video | model::SponsoredMediaKind::Animation => {
                super::MediaKind::Video
            }
        };
        picture.set_media_dimensions(kind, media.width.max(1), media.height.max(1));

        let overlay = gtk::Overlay::new();
        overlay.set_child(Some(&picture));
        overlay.set_overflow(gtk::Overflow::Hidden);
        overlay.add_css_class("media-overlay");

        match media.kind {
            model::SponsoredMediaKind::Photo => {
                let path = media.path.clone();
                utils::spawn(clone!(
                    #[weak(rename_to = obj)]
                    self,
                    #[weak]
                    picture,
                    async move {
                        if let Ok(Ok(texture)) =
                            gio::spawn_blocking(move || utils::decode_image_shared(&path)).await
                        {
                            if obj.imp().sponsored_load_seq.get() == seq {
                                picture.set_paintable(Some(&texture));
                            }
                        }
                    }
                ));
            }
            model::SponsoredMediaKind::Video | model::SponsoredMediaKind::Animation => {
                if let Some(thumb_path) = media.thumbnail_path.clone() {
                    utils::spawn(clone!(
                        #[weak(rename_to = obj)]
                        self,
                        #[weak]
                        picture,
                        async move {
                            if let Ok(Ok(texture)) =
                                gio::spawn_blocking(move || utils::decode_image_shared(&thumb_path))
                                    .await
                            {
                                if obj.imp().sponsored_load_seq.get() == seq
                                    && picture.paintable().is_none()
                                {
                                    picture.set_paintable(Some(&texture));
                                }
                            }
                        }
                    ));
                }

                let is_animation = media.kind == model::SponsoredMediaKind::Animation;
                imp.sponsored_media_is_animation.set(is_animation);
                imp.sponsored_media_has_thumb
                    .set(media.thumbnail_path.is_some());
                imp.sponsored_media_has_frame.set(false);

                let media_file = utils::new_silent_media_file(&media.path);
                utils::loop_media(&media_file);
                media_file.connect_invalidate_contents(clone!(
                    #[weak(rename_to = obj)]
                    self,
                    #[weak]
                    picture,
                    move |mf| {
                        let imp = obj.imp();
                        if imp.sponsored_media_file.borrow().as_ref() == Some(mf) {
                            imp.sponsored_media_has_frame.set(true);
                            picture.set_paintable(Some(mf));
                            if !obj.sponsored_should_autoplay() {
                                mf.pause();
                            }
                        }
                    }
                ));
                imp.sponsored_media_file.replace(Some(media_file));
                if self.is_mapped() {
                    self.connect_sponsored_listeners();
                    self.queue_sponsored_view_check();
                }

                let badge_text = match media.kind {
                    model::SponsoredMediaKind::Animation => "GIF".to_string(),
                    model::SponsoredMediaKind::Video if media.duration_secs > 0 => {
                        format_duration(media.duration_secs)
                    }
                    _ => gettext("Video"),
                };
                let badge = gtk::Label::builder()
                    .label(&badge_text)
                    .halign(gtk::Align::Start)
                    .valign(gtk::Align::Start)
                    .margin_top(6)
                    .margin_start(6)
                    .css_classes(["osd", "media-indicator"])
                    .build();
                overlay.add_overlay(&badge);
            }
        }

        let click = gtk::GestureClick::builder().button(1).build();
        let media_for_click = media.clone();
        click.connect_released(clone!(
            #[weak(rename_to = obj)]
            self,
            #[weak]
            sponsored_message,
            move |gesture, n_press, _, _| {
                if n_press != 1 {
                    return;
                }
                gesture.set_state(gtk::EventSequenceState::Claimed);
                match media_for_click.kind {
                    model::SponsoredMediaKind::Photo => {
                        let sponsor_url = sponsored_message.sponsor_url();
                        if !sponsor_url.trim().is_empty() {
                            let sm = sponsored_message.clone();
                            utils::spawn(async move {
                                sm.click(true, false).await;
                            });
                            let bubble = obj.imp().message_bubble.get();
                            super::bubble::open_inline_url(&bubble, &sponsor_url);
                        }
                    }
                    model::SponsoredMediaKind::Video | model::SponsoredMediaKind::Animation => {
                        obj.present_sponsored_media_viewer(&sponsored_message, &media_for_click);
                    }
                }
            }
        ));
        overlay.add_controller(click);

        imp.sponsored_media_overlay.set(Some(&overlay));
        imp.message_bubble.set_prefix(Some(overlay.upcast_ref()));
    }

    fn present_sponsored_media_viewer(
        &self,
        sponsored_message: &model::SponsoredMessage,
        media: &model::SponsoredMedia,
    ) {
        let Some(parent) = self.root().and_downcast::<gtk::Window>() else {
            return;
        };
        let title = sponsored_message.sponsor_label();
        let dialog = adw::Window::builder()
            .title(if title.trim().is_empty() {
                gettext("Sponsored")
            } else {
                title
            })
            .modal(true)
            .transient_for(&parent)
            .default_width(860)
            .default_height(620)
            .build();
        let toolbar = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();

        let sponsor_url = sponsored_message.sponsor_url();
        if !sponsor_url.trim().is_empty() {
            let btn_label = sponsored_message.button_text();
            let text = if btn_label.trim().is_empty() {
                gettext("Open")
            } else {
                btn_label
            };
            let cta = gtk::Button::with_label(&format!("{text} ↗"));
            cta.add_css_class("suggested-action");
            let bubble = self.imp().message_bubble.get();
            cta.connect_clicked(clone!(
                #[weak]
                bubble,
                #[weak]
                sponsored_message,
                move |_| {
                    let sm = sponsored_message.clone();
                    utils::spawn(async move {
                        sm.click(false, true).await;
                    });
                    super::bubble::open_inline_url(&bubble, &sponsor_url);
                }
            ));
            header.pack_end(&cta);
        }
        toolbar.add_top_bar(&header);

        let media_file = if media.kind == model::SponsoredMediaKind::Animation {
            let mf = utils::new_silent_media_file(&media.path);
            utils::loop_media(&mf);
            mf
        } else {
            utils::new_audible_media_file(&media.path)
        };
        let video = gtk::Video::for_media_stream(Some(&media_file));
        video.set_autoplay(true);
        video.set_hexpand(true);
        video.set_vexpand(true);
        toolbar.set_content(Some(&video));

        let viewer_media = RefCell::new(Some(media_file));
        dialog.connect_close_request(clone!(
            #[weak]
            video,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_| {
                video.set_media_stream(None::<&gtk::MediaStream>);
                if let Some(mf) = viewer_media.borrow_mut().take() {
                    mf.pause();
                    utils::release_player(mf, |m| {
                        m.pause();
                        m.clear();
                    });
                }
                glib::Propagation::Proceed
            }
        ));

        dialog.set_content(Some(&toolbar));
        let key_ctrl = gtk::EventControllerKey::new();
        key_ctrl.connect_key_pressed(clone!(
            #[weak]
            dialog,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, key, _, _| {
                if key == gtk::gdk::Key::Escape {
                    dialog.close();
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            }
        ));
        dialog.add_controller(key_ctrl);
        dialog.present();
    }
}

fn format_sponsored_content_text(
    content: tdlib::enums::MessageContent,
    has_media: bool,
) -> String {
    use tdlib::enums::MessageContent::*;
    match content {
        MessagePhoto(c) if has_media => utils::parse_formatted_text(c.caption),
        MessageVideo(c) if has_media => utils::parse_formatted_text(c.caption),
        MessageAnimation(c) if has_media => utils::parse_formatted_text(c.caption),
        MessagePhoto(c) if !c.caption.text.is_empty() => utils::parse_formatted_text(c.caption),
        MessageVideo(c) if !c.caption.text.is_empty() => utils::parse_formatted_text(c.caption),
        MessageAnimation(c) if !c.caption.text.is_empty() => utils::parse_formatted_text(c.caption),
        other => format_message_content_text(other),
    }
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
