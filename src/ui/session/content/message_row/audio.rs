use std::cell::Cell;
use std::cell::RefCell;
use std::path::Path;
use std::sync::OnceLock;

use gettextrs::gettext;
use glib::clone;
use gtk::gio;
use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::CompositeTemplate;

use crate::ai_local;
use crate::i18n::gettext_f;
use crate::model;
use crate::ui;
use crate::ui::MessageBaseExt;
use crate::utils;

const WAVEFORM_BARS: usize = 44;

mod imp {
    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/norvitech/apsis-messenger/ui/session/content/message_row/audio.ui")]
    pub(crate) struct MessageAudio {
        pub(super) handler_id: RefCell<Option<glib::SignalHandlerId>>,
        /// The chat's "restricts saving content" watch, so a transcript on screen goes
        /// when protection comes on.
        pub(super) protection_handler: RefCell<Option<(glib::WeakRef<model::Chat>, glib::SignalHandlerId)>>,
        pub(super) message: glib::WeakRef<model::Message>,
        pub(super) media_file: RefCell<Option<gtk::MediaFile>>,
        pub(super) local_path: RefCell<Option<String>>,
        pub(super) waveform_bars: RefCell<Vec<f64>>,
        pub(super) progress_fraction: Cell<f64>,
        pub(super) file_id: Cell<i32>,
        pub(super) transcript_key: RefCell<Option<ai_local::TranscriptKey>>,
        pub(super) duration_secs: Cell<i32>,
        pub(super) is_downloading: Cell<bool>,
        pub(super) is_transcribing: Cell<bool>,
        pub(super) play_when_downloaded: Cell<bool>,
        pub(super) updating_scale: Cell<bool>,
        pub(super) load_seq: Cell<u64>,
        #[template_child]
        pub(super) message_bubble: TemplateChild<ui::MessageBubble>,
        #[template_child]
        pub(super) play_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) play_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub(super) play_icon: TemplateChild<gtk::Image>,
        #[template_child]
        pub(super) download_spinner: TemplateChild<gtk::Spinner>,
        #[template_child]
        pub(super) title_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub(super) transcribe_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) open_video_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) waveform_area: TemplateChild<gtk::DrawingArea>,
        #[template_child]
        pub(super) seek_scale: TemplateChild<gtk::Scale>,
        #[template_child]
        pub(super) time_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub(super) transcript_revealer: TemplateChild<gtk::Revealer>,
        #[template_child]
        pub(super) transcript_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub(super) copy_transcript_button: TemplateChild<gtk::Button>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for MessageAudio {
        const NAME: &'static str = "ApsisMessageAudio";
        type Type = super::MessageAudio;
        type ParentType = ui::MessageBase;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for MessageAudio {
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

            let obj = self.obj();

            self.play_button
                .connect_clicked(clone!(#[weak] obj, move |_| {
                    obj.toggle_playback();
                }));

            self.transcribe_button
                .connect_clicked(clone!(#[weak] obj, move |_| {
                    if obj.imp().transcript_revealer.reveals_child() && !obj.imp().is_transcribing.get() {
                        obj.imp().transcript_revealer.set_reveal_child(false);
                        return;
                    }
                    let is_secret = obj
                        .imp()
                        .message
                        .upgrade()
                        .is_some_and(|m| crate::secret_chat::is_secret_chat(&m.chat_()));
                    if is_secret {
                        let parent = obj.root().and_downcast::<gtk::Window>();
                        let weak_obj = obj.downgrade();
                        ui::helpers::show_confirm_dialog(
                            parent.as_ref(),
                            &gettext("Transcribe Secret Chat Audio Locally?"),
                            &gettext("This sends decrypted audio to your configured local GPU speech-to-text endpoint on localhost/LAN. Proceed only if you trust the local ASR host."),
                            &gettext("Transcribe Locally"),
                            false,
                            move || {
                                if let Some(obj) = weak_obj.upgrade() {
                                    utils::spawn(async move {
                                        obj.transcribe_now().await;
                                    });
                                }
                            },
                        );
                    } else {
                        utils::spawn(clone!(#[weak] obj, async move {
                            obj.transcribe_now().await;
                        }));
                    }
                }));

            self.copy_transcript_button
                .connect_clicked(clone!(#[weak] obj, move |_| {
                    if !obj.transcript_may_leave_app() {
                        utils::show_toast(&obj, gettext("This chat does not allow copying its messages"));
                        return;
                    }
                    let txt = obj.imp().transcript_label.label();
                    if !txt.trim().is_empty() {
                        obj.clipboard().set_text(&txt);
                        utils::show_toast(&obj, gettext("Transcript copied"));
                    }
                }));

            self.open_video_button
                .connect_clicked(clone!(#[weak] obj, move |_| {
                    if let (Some(window), Some(message)) = (
                        obj.root().and_downcast::<gtk::Window>(),
                        obj.imp().message.upgrade(),
                    ) {
                        ui::MediaViewerWindow::new(&window, &message).present();
                    }
                }));

            self.waveform_area.set_draw_func(clone!(#[weak] obj, move |_, cr, width, height| {
                let imp = obj.imp();
                let bars = imp.waveform_bars.borrow();
                if bars.is_empty() || width <= 4 || height <= 4 {
                    return;
                }
                let n = bars.len();
                let frac = imp.progress_fraction.get().clamp(0.0, 1.0);
                let step = width as f64 / n as f64;
                let bar_w = (step * 0.62).clamp(2.0, 4.5);
                let radius = bar_w * 0.5;

                for (i, &h_norm) in bars.iter().enumerate() {
                    let x = i as f64 * step + (step - bar_w) * 0.5;
                    let bar_h = (h_norm * (height as f64 - 2.0)).max(3.0);
                    let y = (height as f64 - bar_h) * 0.5;
                    let played = (i as f64 / n as f64) <= frac && frac > 0.0;

                    if played {
                        cr.set_source_rgba(0.21, 0.52, 0.89, 0.96);
                    } else {
                        cr.set_source_rgba(0.50, 0.54, 0.60, 0.42);
                    }
                    use std::{f64 as fp};
                    cr.new_sub_path();
                    cr.arc(x + bar_w - radius, y + radius, radius, -fp::consts::FRAC_PI_2, 0.0);
                    cr.arc(x + bar_w - radius, y + bar_h - radius, radius, 0.0, fp::consts::FRAC_PI_2);
                    cr.arc(x + radius, y + bar_h - radius, radius, fp::consts::FRAC_PI_2, fp::consts::PI);
                    cr.arc(x + radius, y + radius, radius, fp::consts::PI, 3.0 * fp::consts::FRAC_PI_2);
                    cr.close_path();
                    let _ = cr.fill();
                }
            }));

            let wave_click = gtk::GestureClick::builder().button(1).build();
            wave_click.connect_released(clone!(#[weak] obj, move |gesture, _, x, _| {
                let imp = obj.imp();
                let w = imp.waveform_area.width() as f64;
                if w > 1.0 {
                    let frac = (x / w).clamp(0.0, 1.0);
                    if let Some(media) = imp.media_file.borrow().clone() {
                        let total_us = if media.duration() > 0 {
                            media.duration()
                        } else {
                            i64::from(imp.duration_secs.get().max(1)) * 1_000_000
                        };
                        media.seek((frac * total_us as f64) as i64);
                        imp.progress_fraction.set(frac);
                        imp.waveform_area.queue_draw();
                        gesture.set_state(gtk::EventSequenceState::Claimed);
                    }
                }
            }));
            self.waveform_area.add_controller(wave_click);

            self.seek_scale
                .connect_value_changed(clone!(#[weak] obj, move |scale| {
                    let imp = obj.imp();
                    if imp.updating_scale.get() {
                        return;
                    }
                    let media = imp.media_file.borrow().clone();
                    if let Some(media) = media {
                        let total_us = if media.duration() > 0 {
                            media.duration()
                        } else {
                            i64::from(imp.duration_secs.get().max(1)) * 1_000_000
                        };
                        let frac = scale.value().clamp(0.0, 1.0);
                        let target_us = (frac * total_us as f64) as i64;
                        media.seek(target_us);
                        imp.progress_fraction.set(frac);
                        imp.waveform_area.queue_draw();
                    }
                }));
        }

        fn dispose(&self) {
            self.obj().stop_and_clear_media();
            if let Some(old_message) = self.message.upgrade() {
                if let Some(handler_id) = self.handler_id.take() {
                    old_message.disconnect(handler_id);
                }
            }
            if let Some((chat, handler)) = self.protection_handler.take() {
                if let Some(chat) = chat.upgrade() {
                    chat.disconnect(handler);
                }
            }
        }
    }

    impl WidgetImpl for MessageAudio {
        fn root(&self) {
            self.parent_root();
            if self.file_id.get() == 0 {
                if let Some(message) = self.message.upgrade() {
                    self.obj().update_audio(&message);
                }
            }
        }

        fn unroot(&self) {
            self.obj().stop_and_clear_media();
            self.parent_unroot();
        }
    }

    impl ui::MessageBaseImpl for MessageAudio {}
}

glib::wrapper! {
    pub(crate) struct MessageAudio(ObjectSubclass<imp::MessageAudio>)
        @extends gtk::Widget, ui::MessageBase;
}

impl ui::MessageBaseExt for MessageAudio {
    type Message = model::Message;

    fn set_message(&self, message: &Self::Message) {
        let imp = self.imp();

        let old_message = imp.message.upgrade();
        if old_message.as_ref() == Some(message) {
            return;
        }

        self.stop_and_clear_media();

        if let Some(old_message) = old_message {
            if let Some(handler_id) = imp.handler_id.take() {
                old_message.disconnect(handler_id);
            }
        }

        if let Some((chat, handler)) = imp.protection_handler.take() {
            if let Some(chat) = chat.upgrade() {
                chat.disconnect(handler);
            }
        }

        imp.message.set(Some(message));
        imp.message_bubble.update_from_message(message, false);

        let chat = message.chat_();
        let protection = chat.connect_has_protected_content_notify(clone!(#[weak(rename_to = obj)] self, move |_| {
            if !obj.transcript_may_leave_app() {
                let imp = obj.imp();
                imp.transcript_label.set_selectable(false);
                imp.transcript_label.set_label("");
                imp.transcript_revealer.set_reveal_child(false);
                imp.copy_transcript_button.set_visible(false);
            }
        }));
        imp.protection_handler.replace(Some((chat.downgrade(), protection)));

        let handler_id =
            message.connect_content_notify(clone!(#[weak(rename_to = obj)] self, move |message| {
                obj.update_audio(message);
                obj.imp().message_bubble.rebuild_inline_keyboard(message);
            }));
        imp.handler_id.replace(Some(handler_id));

        self.update_audio(message);
        self.notify("message");
    }
}

impl MessageAudio {
    fn stop_and_clear_media(&self) {
        let imp = self.imp();
        imp.load_seq.set(imp.load_seq.get().wrapping_add(1));
        if let Some(media) = imp.media_file.take() {
            media.pause();
            media.clear();
        }
        imp.file_id.set(0);
        imp.is_downloading.set(false);
        imp.is_transcribing.set(false);
        imp.play_when_downloaded.set(false);
        imp.progress_fraction.set(0.0);
        imp.download_spinner.set_spinning(false);
        imp.play_stack.set_visible_child_name("icon");
        imp.play_icon.set_icon_name(Some("media-playback-start-symbolic"));
        imp.transcribe_button.set_sensitive(true);
        imp.transcribe_button.set_label("→A");
        imp.updating_scale.set(true);
        imp.seek_scale.set_value(0.0);
        imp.updating_scale.set(false);
    }

    fn update_audio(&self, message: &model::Message) {
        use tdlib::enums::MessageContent::*;
        let imp = self.imp();

        let (title, caption, duration, file, is_video_note, waveform_opt) = match message.content().0 {
            MessageVoiceNote(data) => (
                gettext("Voice message"),
                utils::parse_formatted_text(data.caption),
                data.voice_note.duration,
                data.voice_note.voice,
                false,
                Some(data.voice_note.waveform),
            ),
            MessageAudio(data) => {
                let title = match (
                    data.audio.title.trim().is_empty(),
                    data.audio.performer.trim().is_empty(),
                ) {
                    (false, false) => {
                        format!("{} — {}", data.audio.performer.trim(), data.audio.title.trim())
                    }
                    (false, true) => data.audio.title,
                    (true, false) => data.audio.performer,
                    (true, true) => {
                        if !data.audio.file_name.trim().is_empty() {
                            crate::utils::sanitize_file_name_for_display(&data.audio.file_name)
                        } else {
                            gettext("Audio file")
                        }
                    }
                };
                (
                    title,
                    utils::parse_formatted_text(data.caption),
                    data.audio.duration,
                    data.audio.audio,
                    false,
                    None,
                )
            }
            MessageVideoNote(data) => (
                gettext("Video message"),
                String::new(),
                data.video_note.duration,
                data.video_note.video,
                true,
                Some(String::new()),
            ),
            _ => return,
        };

        if imp.file_id.get() != 0 && imp.file_id.get() != file.id {
            self.stop_and_clear_media();
        }

        imp.title_label.set_label(&title);
        imp.open_video_button.set_visible(is_video_note);
        imp.message_bubble.set_label(caption);
        imp.duration_secs.set(duration.max(0));
        imp.file_id.set(file.id);
        let transcript_key = imp.message.upgrade().and_then(|m| {
            let chat = m.chat_();
            if crate::secret_chat::is_secret_chat(&chat) {
                return None;
            }
            ai_local::TranscriptKey::new(
                chat.session_().client_().id(),
                &file.remote.unique_id,
                chat.id(),
                m.id(),
            )
        });
        imp.transcript_key.replace(transcript_key);

        if let Some(wf) = waveform_opt {
            imp.waveform_bars
                .replace(ai_local::decode_5bit_waveform(&wf, WAVEFORM_BARS));
            imp.waveform_area.set_visible(true);
            imp.seek_scale.set_visible(false);
            imp.waveform_area.queue_draw();
        } else {
            imp.waveform_area.set_visible(false);
            imp.seek_scale.set_visible(true);
        }

        let cached = imp
            .transcript_key
            .borrow()
            .as_ref()
            .and_then(ai_local::cached_transcript);
        // A transcript made before the chat restricted saving content is not shown again.
        if let Some(cached) = cached.filter(|_| self.transcript_may_leave_app()) {
            imp.transcript_label.set_selectable(true);
            imp.transcript_label.set_label(&cached);
            imp.transcript_revealer.set_reveal_child(true);
            imp.copy_transcript_button.set_visible(true);
        } else {
            imp.transcript_label.set_label("");
            imp.transcript_revealer.set_reveal_child(false);
        }

        if file.local.is_downloading_completed
            && !file.local.path.is_empty()
            && Path::new(&file.local.path).exists()
        {
            imp.local_path.replace(Some(file.local.path));
            if imp.media_file.borrow().is_none() {
                imp.seek_scale.set_sensitive(false);
                imp.time_label.set_label(&format!(
                    "0:00 / {}",
                    format_duration(i64::from(duration.max(0)))
                ));
            }
        } else {
            imp.local_path.replace(None);
            imp.seek_scale.set_sensitive(false);
            let size = file.size.max(file.expected_size).max(0) as u64;
            let dur_str = format_duration(i64::from(duration.max(0)));
            if size > 0 {
                imp.time_label
                    .set_label(&format!("{dur_str}  ({})", glib::format_size(size)));
            } else {
                imp.time_label.set_label(&dur_str);
            }
        }
    }

    /// Jumps to `seconds` in the loaded media (a media timestamp link). Returns
    /// false when nothing is loaded to seek in yet.
    pub(crate) fn seek_to_secs(&self, seconds: i32) -> bool {
        let imp = self.imp();
        let Some(media) = imp.media_file.borrow().clone() else {
            return false;
        };
        let total_us = if media.duration() > 0 {
            media.duration()
        } else {
            i64::from(imp.duration_secs.get().max(1)) * 1_000_000
        };
        let target_us = (i64::from(seconds.max(0)) * 1_000_000).min(total_us);
        media.seek(target_us);
        imp.progress_fraction.set(target_us as f64 / total_us.max(1) as f64);
        imp.waveform_area.queue_draw();
        true
    }

    /// Whether this voice note's audio may go to the speech-to-text host and its transcript
    /// be shown or copied: not in a chat that restricts saving content, not for a message
    /// that destroys itself.
    fn transcript_may_leave_app(&self) -> bool {
        self.imp()
            .message
            .upgrade()
            .is_some_and(|message| utils::message_text_may_leave_app(&message))
    }

    pub(crate) async fn transcribe_now(&self) {
        let imp = self.imp();
        if imp.is_transcribing.get() {
            return;
        }
        let file_id = imp.file_id.get();
        if file_id == 0 {
            return;
        }
        // Sending the audio to the speech-to-text host takes it out of the app, and a
        // transcript can be copied: not for a chat that restricts saving content, and a
        // view-once note is not opened this way.
        if !self.transcript_may_leave_app() {
            imp.transcript_label.set_selectable(false);
            imp.transcript_label.set_label(&gettext(
                "This voice message cannot be transcribed: the chat restricts saving content or the message destroys itself",
            ));
            imp.copy_transcript_button.set_visible(false);
            imp.transcript_revealer.set_reveal_child(true);
            return;
        }
        if let Some(cached) = imp
            .transcript_key
            .borrow()
            .as_ref()
            .and_then(ai_local::cached_transcript)
        {
            imp.transcript_label.set_label(&cached);
            imp.copy_transcript_button.set_visible(true);
            imp.transcript_revealer.set_reveal_child(true);
            return;
        }

        let Some(message) = imp.message.upgrade() else {
            return;
        };

        imp.is_transcribing.set(true);
        imp.transcribe_button.set_sensitive(false);
        imp.transcribe_button.set_label("…");
        imp.transcript_label
            .set_label(&gettext("Transcribing locally on GPU…"));
        imp.copy_transcript_button.set_visible(false);
        imp.transcript_revealer.set_reveal_child(true);

        // Its own `let`: a borrow in the head of an `if let` lasts through the `else`, which
        // writes `local_path`.
        let existing = imp
            .local_path
            .borrow()
            .clone()
            .filter(|p| Path::new(p).exists());
        let local_path = if let Some(existing) = existing {
            existing
        } else {
            let session = message.chat_().session_();
            let downloaded = session.download_file(file_id).await;
            // The row shows another message by now, with its own file and its own buttons.
            if imp.file_id.get() != file_id {
                return;
            }
            match downloaded {
                Ok(downloaded)
                    if !downloaded.local.path.is_empty()
                        && Path::new(&downloaded.local.path).exists() =>
                {
                    imp.local_path.replace(Some(downloaded.local.path.clone()));
                    downloaded.local.path
                }
                Ok(_) => {
                    imp.is_transcribing.set(false);
                    imp.transcribe_button.set_sensitive(true);
                    imp.transcribe_button.set_label("→A");
                    imp.transcript_label
                        .set_label(&gettext("Download incomplete; try again."));
                    return;
                }
                Err(e) => {
                    imp.is_transcribing.set(false);
                    imp.transcribe_button.set_sensitive(true);
                    imp.transcribe_button.set_label("→A");
                    imp.transcript_label.set_label(&gettext_f(
                        "Failed to download audio: {error}",
                        &[("error", &e.message)],
                    ));
                    return;
                }
            }
        };

        // Protection may have come on while the audio downloaded.
        if !self.transcript_may_leave_app() {
            imp.is_transcribing.set(false);
            imp.transcribe_button.set_sensitive(true);
            imp.transcribe_button.set_label("→A");
            imp.transcript_label.set_label(&gettext(
                "This voice message cannot be transcribed: the chat restricts saving content or the message destroys itself",
            ));
            imp.copy_transcript_button.set_visible(false);
            return;
        }

        let endpoint = utils::setting_string(
            "local-asr-url",
            "http://127.0.0.1:9000/v1/audio/transcriptions",
        );
        let lang = utils::setting_string("local-asr-language", "");

        let res = gio::spawn_blocking(move || {
            ai_local::transcribe_audio_file_blocking(&local_path, &endpoint, &lang)
        })
        .await
        .unwrap_or_else(|_| Err("Background transcription worker panicked".to_string()));

        if imp.file_id.get() != file_id {
            return;
        }
        imp.is_transcribing.set(false);
        imp.transcribe_button.set_sensitive(true);
        imp.transcribe_button.set_label("→A");

        match res {
            Ok(text) => {
                // Secret-chat transcripts have no key and stay on the widget only.
                let key = imp.transcript_key.borrow().clone();
                if let Some(key) = key {
                    ai_local::store_transcript(key, text.clone());
                }
                imp.transcript_label.set_label(&text);
                imp.copy_transcript_button.set_visible(true);
                imp.transcript_revealer.set_reveal_child(true);
            }
            Err(err) => {
                imp.transcript_label
                    .set_label(&format!("⚠ {err}"));
                imp.copy_transcript_button.set_visible(false);
                imp.transcript_revealer.set_reveal_child(true);
            }
        }
    }

    fn toggle_playback(&self) {
        let imp = self.imp();
        // Pressing play is the explicit open that starts a self-destruct timer.
        if let Some(message) = imp.message.upgrade() {
            utils::report_content_opened(&message);
        }

        if let Some(media) = imp.media_file.borrow().clone() {
            if media.is_playing() {
                media.pause();
            } else {
                if media.is_ended() {
                    media.seek(0);
                }
                media.play();
            }
            return;
        }

        if let Some(path) = imp.local_path.borrow().clone() {
            if Path::new(&path).exists() {
                let media = self.attach_media_file(&path);
                media.play();
                return;
            }
        }

        if imp.is_downloading.get() {
            if let Some(message) = imp.message.upgrade() {
                message
                    .chat_()
                    .session_()
                    .cancel_download_file(imp.file_id.get());
            }
            imp.is_downloading.set(false);
            imp.play_when_downloaded.set(false);
            imp.download_spinner.set_spinning(false);
            imp.play_stack.set_visible_child_name("icon");
            return;
        }

        let Some(message) = imp.message.upgrade() else {
            return;
        };
        let file_id = imp.file_id.get();
        if file_id == 0 {
            return;
        }
        let expected_seq = imp.load_seq.get().wrapping_add(1);
        imp.load_seq.set(expected_seq);

        imp.is_downloading.set(true);
        imp.play_when_downloaded.set(true);
        imp.download_spinner.set_spinning(true);
        imp.play_stack.set_visible_child_name("loading");

        let session = message.chat_().session_();
        session.download_file_with_updates(
            file_id,
            clone!(#[weak(rename_to = obj)] self, move |file| {
                if obj.imp().load_seq.get() != expected_seq || obj.root().is_none() {
                    return;
                }
                let imp = obj.imp();
                let total = file.size.max(file.expected_size).max(1) as f64;
                let pct = ((file.local.downloaded_size as f64 / total) * 100.0)
                    .clamp(0.0, 100.0) as u32;

                if file.local.is_downloading_completed
                    && !file.local.path.is_empty()
                    && Path::new(&file.local.path).exists()
                {
                    let should_play = imp.play_when_downloaded.replace(false);
                    imp.is_downloading.set(false);
                    imp.download_spinner.set_spinning(false);
                    imp.play_stack.set_visible_child_name("icon");
                    imp.local_path.replace(Some(file.local.path.clone()));
                    let media = obj.attach_media_file(&file.local.path);
                    if should_play {
                        media.play();
                    }
                } else if !file.local.is_downloading_active {
                    imp.is_downloading.set(false);
                    imp.play_when_downloaded.set(false);
                    imp.download_spinner.set_spinning(false);
                    imp.play_stack.set_visible_child_name("icon");
                } else {
                    let dur_str = format_duration(i64::from(imp.duration_secs.get().max(0)));
                    imp.time_label.set_label(&format!("{pct}% / {dur_str}"));
                }
            }),
        );
    }

    fn attach_media_file(&self, path: &str) -> gtk::MediaFile {
        let imp = self.imp();
        if let Some(old) = imp.media_file.take() {
            old.pause();
            old.clear();
        }
        let media = utils::new_audible_media_file(path);
        media.set_loop(false);

        imp.seek_scale.set_sensitive(true);

        media.connect_playing_notify(clone!(#[weak(rename_to = obj)] self, move |m| {
            let icon = if m.is_playing() {
                "media-playback-pause-symbolic"
            } else {
                "media-playback-start-symbolic"
            };
            obj.imp().play_icon.set_icon_name(Some(icon));
        }));

        media.connect_ended_notify(clone!(#[weak(rename_to = obj)] self, move |m| {
            if m.is_ended() {
                let imp = obj.imp();
                imp.play_icon.set_icon_name(Some("media-playback-start-symbolic"));
                imp.updating_scale.set(true);
                imp.seek_scale.set_value(0.0);
                imp.updating_scale.set(false);
                imp.progress_fraction.set(0.0);
                imp.waveform_area.queue_draw();
                let total_secs = if m.duration() > 0 {
                    m.duration() / 1_000_000
                } else {
                    i64::from(imp.duration_secs.get().max(0))
                };
                imp.time_label
                    .set_label(&format!("0:00 / {}", format_duration(total_secs)));
            }
        }));

        media.connect_timestamp_notify(clone!(#[weak(rename_to = obj)] self, move |m| {
            let imp = obj.imp();
            let total_us = if m.duration() > 0 {
                m.duration()
            } else {
                i64::from(imp.duration_secs.get().max(1)) * 1_000_000
            };
            let current_us = m.timestamp().clamp(0, total_us);
            let frac = if total_us > 0 {
                (current_us as f64 / total_us as f64).clamp(0.0, 1.0)
            } else {
                0.0
            };
            imp.updating_scale.set(true);
            imp.seek_scale.set_value(frac);
            imp.updating_scale.set(false);
            imp.progress_fraction.set(frac);
            imp.waveform_area.queue_draw();
            imp.time_label.set_label(&format!(
                "{} / {}",
                format_duration(current_us / 1_000_000),
                format_duration(total_us / 1_000_000)
            ));
        }));

        imp.media_file.replace(Some(media.clone()));
        media
    }
}

pub(crate) fn format_duration(total_seconds: i64) -> String {
    let secs = total_seconds.max(0);
    let hours = secs / 3600;
    let minutes = (secs % 3600) / 60;
    let seconds = secs % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}
