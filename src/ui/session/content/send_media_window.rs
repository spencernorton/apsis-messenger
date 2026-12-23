use std::cell::Cell;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;

use adw::subclass::prelude::*;
use gettextrs::gettext;
use glib::clone;
use glib::subclass::Signal;
use gtk::gdk;
use gtk::gio;
use gtk::glib;
use gtk::prelude::*;
use gtk::CompositeTemplate;

use crate::media_editor;
use crate::media_probe;
use crate::model;
use crate::ui;
use crate::utils;
use crate::video_transcode;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum CompressState {
    #[default]
    Idle,
    Running,
    Done,
    Failed,
}

mod imp {
    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/norvitech/apsis-messenger/ui/session/content/send_media_window.ui")]
    pub(crate) struct SendMediaWindow {
        pub(super) chat: glib::WeakRef<model::Chat>,
        pub(super) paths: RefCell<Vec<String>>,
        pub(super) reply_to: Cell<i64>,
        pub(super) thread_id: Cell<i64>,
        pub(super) video_meta: RefCell<HashMap<String, media_probe::VideoMetadata>>,
        pub(super) photo_edit_spec: Cell<media_editor::PhotoEditSpec>,
        pub(super) edited_photo_path: RefCell<Option<String>>,
        /// Bumped for every preview picture to load; a decode that finishes late is dropped.
        pub(super) texture_seq: Cell<u64>,
        pub(super) edit_seq: Cell<u64>,
        pub(super) photo_edit_running: Cell<bool>,
        pub(super) emoji_chooser: RefCell<Option<gtk::EmojiChooser>>,
        pub(super) video_presets: RefCell<Vec<video_transcode::Preset>>,
        pub(super) video_info: RefCell<Option<video_transcode::SourceInfo>>,
        pub(super) encoder_label: RefCell<String>,
        pub(super) compress_state: Cell<CompressState>,
        pub(super) compress_seq: Cell<u64>,
        pub(super) compress_cancel: RefCell<Option<video_transcode::Cancel>>,
        pub(super) compressed_path: RefCell<Option<String>>,
        /// Handed to TDLib, which reads the file from now on.
        pub(super) sent: Cell<bool>,
        /// Closed before it was sent. A send that waits for a compression keeps the window alive.
        pub(super) closed: Cell<bool>,
        #[template_child]
        pub(super) toast_overlay: TemplateChild<adw::ToastOverlay>,
        #[template_child]
        pub(super) preview_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub(super) picture: TemplateChild<gtk::Picture>,
        #[template_child]
        pub(super) rotate_left_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) rotate_right_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) flip_h_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) crop_combo: TemplateChild<gtk::DropDown>,
        #[template_child]
        pub(super) quality_combo: TemplateChild<gtk::DropDown>,
        #[template_child]
        pub(super) reset_edits_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) video_picture: TemplateChild<gtk::Picture>,
        #[template_child]
        pub(super) video_badge_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub(super) preview_video_button: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub(super) video_preview: TemplateChild<gtk::Video>,
        #[template_child]
        pub(super) video_quality_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub(super) video_quality_combo: TemplateChild<gtk::DropDown>,
        #[template_child]
        pub(super) video_quality_status_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub(super) video_progress_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub(super) video_progress_bar: TemplateChild<gtk::ProgressBar>,
        #[template_child]
        pub(super) video_cancel_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) album_count_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub(super) album_flow: TemplateChild<gtk::FlowBox>,
        #[template_child]
        pub(super) add_more_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) file_name_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub(super) file_size_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub(super) caption_entry: TemplateChild<ui::MessageEntry>,
        #[template_child]
        pub(super) spoiler_check: TemplateChild<gtk::CheckButton>,
        #[template_child]
        pub(super) self_destruct_combo: TemplateChild<gtk::DropDown>,
        #[template_child]
        pub(super) send_split_button: TemplateChild<adw::SplitButton>,
        #[template_child]
        pub(super) send_file_button: TemplateChild<gtk::Button>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for SendMediaWindow {
        const NAME: &'static str = "ApsisSendMediaWindow";
        type Type = super::SendMediaWindow;
        type ParentType = adw::Window;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
            klass.bind_template_callbacks();

            klass.install_action_async(
                "send-media-window.send-message",
                None,
                |widget, _, _| async move {
                    widget.send_message(false).await;
                },
            );
            klass.install_action_async(
                "send-media-window.send-as-file",
                None,
                |widget, _, _| async move {
                    widget.send_message(true).await;
                },
            );
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for SendMediaWindow {
        fn signals() -> &'static [Signal] {
            static SIGNALS: OnceLock<Vec<Signal>> = OnceLock::new();
            SIGNALS.get_or_init(|| vec![Signal::builder("sent").build()])
        }

        fn constructed(&self) {
            self.parent_constructed();

            let obj = self.obj();
            crate::theme::mark_reading_surface(&*obj);

            let crop_model = gtk::StringList::new(&[
                &gettext("Original"),
                &gettext("1:1 Square"),
                &gettext("16:9 Wide"),
                &gettext("4:3 Classic"),
                &gettext("4:5 Portrait"),
            ]);
            self.crop_combo.set_model(Some(&crop_model));
            self.crop_combo.set_selected(0);

            let quality_model = gtk::StringList::new(&[
                &gettext("Original HD"),
                &gettext("1920px High"),
                &gettext("1280px Balanced"),
                &gettext("960px Compact"),
            ]);
            self.quality_combo.set_model(Some(&quality_model));
            self.quality_combo.set_selected(0);

            self.rotate_left_button.connect_clicked(clone!(#[weak] obj, move |_| {
                let mut spec = obj.imp().photo_edit_spec.get();
                spec.rotate(false);
                obj.imp().photo_edit_spec.set(spec);
                obj.apply_current_photo_edits();
            }));
            self.rotate_right_button.connect_clicked(clone!(#[weak] obj, move |_| {
                let mut spec = obj.imp().photo_edit_spec.get();
                spec.rotate(true);
                obj.imp().photo_edit_spec.set(spec);
                obj.apply_current_photo_edits();
            }));
            self.flip_h_button.connect_clicked(clone!(#[weak] obj, move |_| {
                let mut spec = obj.imp().photo_edit_spec.get();
                spec.flip_horizontal = !spec.flip_horizontal;
                obj.imp().photo_edit_spec.set(spec);
                obj.apply_current_photo_edits();
            }));
            self.crop_combo.connect_selected_notify(clone!(#[weak] obj, move |dd| {
                let mut spec = obj.imp().photo_edit_spec.get();
                spec.crop = media_editor::CropRatio::from_index(dd.selected());
                obj.imp().photo_edit_spec.set(spec);
                obj.apply_current_photo_edits();
            }));
            self.quality_combo.connect_selected_notify(clone!(#[weak] obj, move |dd| {
                let mut spec = obj.imp().photo_edit_spec.get();
                spec.quality_preset(dd.selected());
                obj.imp().photo_edit_spec.set(spec);
                obj.apply_current_photo_edits();
            }));
            self.reset_edits_button.connect_clicked(clone!(#[weak] obj, move |_| {
                obj.reset_photo_edits();
            }));

            let sd_model = gtk::StringList::new(&[
                &gettext("Off"),
                &gettext("View Once"),
                &gettext("5 seconds"),
                &gettext("15 seconds"),
                &gettext("30 seconds"),
                &gettext("60 seconds"),
            ]);
            self.self_destruct_combo.set_model(Some(&sd_model));
            self.self_destruct_combo.set_selected(0);
            self.self_destruct_combo
                .set_tooltip_text(Some(&gettext("View-once / timed self-destruct (private chats)")));
            self.spoiler_check
                .set_tooltip_text(Some(&gettext("Blur the preview until the recipient taps it")));

            self.caption_entry
                .connect_activate(clone!(#[weak] obj, move |_| {
                    let only_docs = obj
                        .imp()
                        .paths
                        .borrow()
                        .iter()
                        .all(|p| media_probe::classify_media_path(p) == media_probe::MediaKind::Document);
                    let action = if only_docs && obj.imp().paths.borrow().len() == 1 {
                        "send-media-window.send-as-file"
                    } else {
                        "send-media-window.send-message"
                    };
                    let _ = obj.activate_action(action, None);
                }));

            self.caption_entry
                .connect_emoji_button_press(clone!(#[weak] obj, move |_, button| {
                    obj.show_emoji_chooser(&button);
                }));

            self.preview_video_button
                .connect_toggled(clone!(#[weak] obj, move |btn| {
                    obj.on_preview_video_toggled(btn.is_active());
                }));

            self.video_quality_combo
                .connect_selected_notify(clone!(#[weak] obj, move |dd| {
                    obj.on_video_quality_changed(dd.selected());
                }));
            // Back to Original, which cancels the running job.
            self.video_cancel_button
                .connect_clicked(clone!(#[weak] obj, move |_| {
                    obj.imp().video_quality_combo.set_selected(0);
                }));

            self.add_more_button
                .connect_clicked(clone!(#[weak] obj, move |_| {
                    utils::spawn(clone!(#[weak] obj, async move {
                        obj.add_more_files().await;
                    }));
                }));
        }

        fn dispose(&self) {
            // A job that finishes after this is treated as superseded and cleans up after itself.
            self.compress_seq.set(self.compress_seq.get().wrapping_add(1));
            if let Some(cancel) = self.compress_cancel.take() {
                cancel.cancel();
            }
            // Keep the file once sent: TDLib reads it after the window is gone.
            let compressed = self.compressed_path.take();
            if let Some(path) = compressed.filter(|_| !self.sent.get()) {
                let _ = std::fs::remove_file(path);
            }
            if let Some(emoji_chooser) = self.emoji_chooser.take() {
                emoji_chooser.unparent();
            }
            if let Some(stream) = self.video_preview.media_stream() {
                stream.pause();
                if let Ok(mf) = stream.downcast::<gtk::MediaFile>() {
                    mf.clear();
                }
            }
            self.video_preview.set_media_stream(gtk::MediaStream::NONE);
        }
    }

    impl WidgetImpl for SendMediaWindow {}
    impl WindowImpl for SendMediaWindow {
        fn close_request(&self) -> glib::Propagation {
            if !self.sent.get() {
                self.closed.set(true);
                self.obj().reset_compression();
            }
            self.parent_close_request()
        }
    }
    impl AdwWindowImpl for SendMediaWindow {}

    #[gtk::template_callbacks]
    impl SendMediaWindow {
        #[template_callback]
        fn on_key_pressed(
            &self,
            key: gdk::Key,
            _: u32,
            modifier: gdk::ModifierType,
            _: &gtk::EventControllerKey,
        ) -> glib::Propagation {
            let mods = modifier & gtk::accelerator_get_default_mod_mask();
            if (key == gdk::Key::Escape && mods.is_empty())
                || ((key == gdk::Key::w || key == gdk::Key::W)
                    && mods == gdk::ModifierType::CONTROL_MASK)
            {
                self.obj().close();
                return glib::Propagation::Stop;
            }

            glib::Propagation::Proceed
        }
    }
}

glib::wrapper! {
    pub(crate) struct SendMediaWindow(ObjectSubclass<imp::SendMediaWindow>)
        @extends gtk::Widget, gtk::Window, adw::Window;
}

impl SendMediaWindow {
    #[allow(dead_code)]
    pub(crate) fn new(
        parent: Option<&impl IsA<gtk::Window>>,
        chat: &model::Chat,
        path: String,
        reply_to: i64,
    ) -> Self {
        Self::new_many(parent, chat, vec![path], reply_to, 0)
    }

    pub(crate) fn new_many(
        parent: Option<&impl IsA<gtk::Window>>,
        chat: &model::Chat,
        paths: Vec<String>,
        reply_to: i64,
        message_thread_id: i64,
    ) -> Self {
        let mut builder = glib::Object::builder::<Self>();
        if let Some(p) = parent {
            builder = builder.property("transient-for", p.upcast_ref::<gtk::Window>());
        }
        let obj: Self = builder.build();
        let imp = obj.imp();

        let mut limited: Vec<String> = paths.into_iter().take(10).collect();
        if limited.is_empty() {
            limited.clear();
        }
        imp.paths.replace(limited);
        imp.reply_to.set(reply_to);
        imp.thread_id.set(message_thread_id);
        imp.caption_entry.set_chat(Some(chat.clone()));
        imp.chat.set(Some(chat));

        let is_private_like = matches!(
            chat.chat_type(),
            model::ChatType::Private(_) | model::ChatType::Secret(_)
        );
        imp.self_destruct_combo.set_visible(is_private_like);
        imp.self_destruct_combo.set_sensitive(is_private_like);
        // Spoilers are not supported in secret chats.
        let is_secret = matches!(chat.chat_type(), model::ChatType::Secret(_));
        imp.spoiler_check.set_sensitive(!is_secret);
        if is_secret {
            imp.spoiler_check
                .set_tooltip_text(Some(&gettext("Spoilers are not supported in secret chats")));
        }

        obj.refresh_preview();
        imp.caption_entry.grab_focus();
        obj
    }


    #[cfg(feature = "qa")]
    pub(crate) fn new_sandbox_preview(
        parent: Option<&gtk::Window>,
        paths: Vec<String>,
    ) -> Self {
        let mut builder = glib::Object::builder::<Self>();
        if let Some(p) = parent {
            builder = builder.property("transient-for", p);
        }
        let obj: Self = builder.build();
        let imp = obj.imp();
        imp.paths.replace(paths.into_iter().take(10).collect());
        imp.self_destruct_combo.set_sensitive(true);
        obj.refresh_preview();
        obj
    }

    #[cfg(feature = "qa")]
    pub(crate) fn qa_click_rotate_crop_spoiler(&self) {
        let imp = self.imp();
        imp.rotate_right_button.emit_clicked();
        imp.crop_combo.set_selected(1); // 1:1 Square
        imp.spoiler_check.set_active(true);
        imp.self_destruct_combo.set_selected(1); // View Once
    }

    #[cfg(feature = "qa")]
    pub(crate) fn qa_badge_text(&self) -> String {
        self.imp().video_badge_label.label().to_string()
    }

    #[cfg(feature = "qa")]
    pub(crate) fn qa_has_edited_photo(&self) -> bool {
        self.imp().edited_photo_path.borrow().is_some()
    }

    #[cfg(feature = "qa")]
    pub(crate) fn qa_click_reset_edits(&self) {
        self.imp().reset_edits_button.emit_clicked();
    }

    #[cfg(feature = "qa")]
    pub(crate) fn qa_toggle_video_preview(&self, active: bool) {
        self.imp().preview_video_button.set_active(active);
    }

    pub(crate) fn connect_sent<F: Fn(&Self) + 'static>(&self, f: F) -> glib::SignalHandlerId {
        self.connect_local("sent", true, move |values| {
            let obj = values[0].get::<Self>().expect("sent signal value");
            f(&obj);
            None
        })
    }


    fn next_texture_seq(&self) -> u64 {
        let imp = self.imp();
        let next = imp.texture_seq.get().wrapping_add(1);
        imp.texture_seq.set(next);
        next
    }

    /// Decodes `path` off the main thread and shows it in `picture`, unless another preview
    /// was requested meanwhile (`seq` is no longer current).
    fn show_texture_async(&self, picture: &gtk::Picture, path: &str, seq: u64) {
        let path = path.to_owned();
        utils::spawn(clone!(#[weak(rename_to = obj)] self, #[weak] picture, async move {
            let texture = gio::spawn_blocking(move || gdk::Texture::from_filename(&path).ok())
                .await
                .ok()
                .flatten();
            if obj.imp().texture_seq.get() == seq {
                if let Some(texture) = texture {
                    picture.set_paintable(Some(&texture));
                }
            }
        }));
    }

    /// Drops the edited photo, also one that is still being made; the number of the next edit.
    fn drop_edited_photo(&self) -> u64 {
        let imp = self.imp();
        let seq = imp.edit_seq.get().wrapping_add(1);
        imp.edit_seq.set(seq);
        imp.photo_edit_running.set(false);
        imp.edited_photo_path.replace(None);
        seq
    }

    fn reset_photo_edits(&self) {
        let imp = self.imp();
        self.drop_edited_photo();
        imp.photo_edit_spec.set(media_editor::PhotoEditSpec::default());
        imp.crop_combo.set_selected(0);
        imp.quality_combo.set_selected(0);
        imp.reset_edits_button.set_sensitive(false);
        if let Some(first) = imp.paths.borrow().first().cloned() {
            let seq = self.next_texture_seq();
            self.show_texture_async(&imp.picture, &first, seq);
        }
    }

    fn apply_current_photo_edits(&self) {
        let imp = self.imp();
        let paths = imp.paths.borrow();
        if paths.len() != 1 {
            return;
        }
        let orig_path = paths[0].clone();
        drop(paths);
        if media_probe::classify_media_path(&orig_path) != media_probe::MediaKind::Photo {
            return;
        }
        let edit = self.drop_edited_photo();
        let spec = imp.photo_edit_spec.get();
        if spec.is_identity() {
            imp.reset_edits_button.set_sensitive(false);
            let seq = self.next_texture_seq();
            self.show_texture_async(&imp.picture, &orig_path, seq);
            return;
        }
        imp.reset_edits_button.set_sensitive(true);
        imp.photo_edit_running.set(true);
        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            let res = gio::spawn_blocking(move || {
                media_editor::apply_photo_edits_to_temp(&orig_path, &spec)
            })
            .await;
            if obj.imp().edit_seq.get() != edit {
                return;
            }
            obj.imp().photo_edit_running.set(false);
            match res {
                Ok(Ok((edited_path, _, _))) => {
                    let tex_seq = obj.next_texture_seq();
                    obj.show_texture_async(&obj.imp().picture, &edited_path, tex_seq);
                    obj.imp().edited_photo_path.replace(Some(edited_path));
                }
                Ok(Err(err)) => {
                    obj.imp().toast_overlay.add_toast(utils::toast(&err));
                }
                Err(_) => {}
            }
        }));
    }

    /// Cancels any running job and drops the compressed file.
    fn reset_compression(&self) {
        let imp = self.imp();
        imp.compress_seq.set(imp.compress_seq.get().wrapping_add(1));
        if let Some(cancel) = imp.compress_cancel.take() {
            cancel.cancel();
        }
        if let Some(path) = imp.compressed_path.take() {
            let _ = std::fs::remove_file(path);
        }
        imp.compress_state.set(CompressState::Idle);
        imp.video_progress_box.set_visible(false);
        imp.video_quality_status_label
            .set_label(&imp.encoder_label.borrow());
    }

    fn setup_video_quality(&self, path: String) {
        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            let p = path.clone();
            let probed = gio::spawn_blocking(move || {
                let info = video_transcode::probe_source(Path::new(&p), None)
                    .filter(|info| info.duration > 0.0)?;
                let encoder = video_transcode::available_encoders().first()?.label();
                let size = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
                Some((info, encoder, size))
            })
            .await
            .ok()
            .flatten();
            let imp = obj.imp();
            let still_current = imp.paths.borrow().len() == 1
                && imp.paths.borrow().first() == Some(&path);
            let Some((info, encoder, size)) = probed.filter(|_| still_current) else {
                return;
            };
            let presets: Vec<video_transcode::Preset> = video_transcode::Preset::ALL
                .into_iter()
                .filter(|p| {
                    *p == video_transcode::Preset::Original
                        || video_transcode::worth_compressing(&info, size, *p)
                })
                .collect();
            if presets.len() < 2 {
                if video_transcode::already_compact(&info, size) {
                    imp.video_quality_combo.set_visible(false);
                    imp.video_quality_status_label
                        .set_label(&gettext("Already compact, sending as is"));
                    imp.video_quality_box.set_visible(true);
                }
                return;
            }
            imp.video_quality_combo.set_visible(true);
            let labels: Vec<String> = presets
                .iter()
                .map(|p| {
                    let name = match p {
                        video_transcode::Preset::Original => gettext("Original"),
                        video_transcode::Preset::P1080 => "1080p".to_owned(),
                        video_transcode::Preset::P720 => "720p".to_owned(),
                        video_transcode::Preset::P480 => "480p".to_owned(),
                    };
                    match video_transcode::estimate_bytes(&info, *p) {
                        Some(est) if est < size => {
                            format!("{name} (~{})", glib::format_size(est))
                        }
                        _ => name,
                    }
                })
                .collect();
            let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
            imp.video_presets.replace(presets);
            imp.video_info.replace(Some(info));
            imp.encoder_label.replace(encoder.to_owned());
            imp.video_quality_combo
                .set_model(Some(&gtk::StringList::new(&label_refs)));
            imp.video_quality_combo.set_selected(0);
            imp.video_quality_status_label.set_label(encoder);
            imp.video_quality_box.set_visible(true);
        }));
    }

    fn on_video_quality_changed(&self, index: u32) {
        let imp = self.imp();
        self.reset_compression();
        let preset = imp.video_presets.borrow().get(index as usize).copied();
        let path = imp.paths.borrow().first().cloned();
        let info = imp.video_info.borrow().clone();
        let (Some(preset), Some(path), Some(info)) = (preset, path, info) else {
            return;
        };
        if preset == video_transcode::Preset::Original {
            return;
        }
        // Only ever write into the app's private temp directory, never a shared one.
        let Some(out_dir) = crate::TEMP_DIR.get().cloned() else {
            return;
        };

        let seq = imp.compress_seq.get();
        let cancel = video_transcode::Cancel::default();
        imp.compress_cancel.replace(Some(cancel.clone()));
        imp.compress_state.set(CompressState::Running);
        imp.video_progress_bar.set_fraction(0.0);
        imp.video_progress_box.set_visible(true);
        imp.video_quality_status_label.set_label(&format!(
            "{} · {}",
            gettext("Compressing"),
            imp.encoder_label.borrow()
        ));

        let (tx, rx) = async_channel::unbounded::<f64>();
        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            while let Ok(fraction) = rx.recv().await {
                if obj.imp().compress_seq.get() != seq {
                    break;
                }
                obj.imp().video_progress_bar.set_fraction(fraction);
            }
        }));
        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            let res = gio::spawn_blocking(move || {
                video_transcode::compress(
                    Path::new(&path),
                    &out_dir,
                    &info,
                    preset,
                    &cancel,
                    |f| {
                        let _ = tx.try_send(f);
                    },
                )
            })
            .await;
            obj.finish_compression(seq, res.ok());
        }));
    }

    fn finish_compression(
        &self,
        seq: u64,
        result: Option<Result<video_transcode::Outcome, video_transcode::Error>>,
    ) {
        use video_transcode::Outcome;
        let imp = self.imp();
        if imp.compress_seq.get() != seq {
            // Superseded: discard a file that finished anyway.
            if let Some(Ok(Outcome::Compressed { path, .. })) = result {
                let _ = std::fs::remove_file(path);
            }
            return;
        }
        imp.compress_cancel.replace(None);
        imp.video_progress_box.set_visible(false);
        match result {
            Some(Ok(Outcome::Compressed { path, encoder })) => {
                imp.video_progress_bar.set_fraction(1.0);
                let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                imp.video_quality_status_label.set_label(&format!(
                    "{} · {}",
                    glib::format_size(size),
                    encoder.label()
                ));
                imp.compressed_path
                    .replace(path.to_str().map(str::to_owned));
                imp.compress_state.set(CompressState::Done);
            }
            Some(Ok(Outcome::KeepOriginal)) => {
                imp.compress_state.set(CompressState::Idle);
                imp.video_quality_status_label
                    .set_label(&gettext("Not smaller, sending original"));
            }
            Some(Err(video_transcode::Error::Cancelled)) => {
                imp.compress_state.set(CompressState::Idle);
            }
            other => {
                log::warn!("Video compression failed: {other:?}");
                imp.compress_state.set(CompressState::Failed);
                imp.video_quality_status_label
                    .set_label(&imp.encoder_label.borrow());
                imp.toast_overlay.add_toast(utils::toast(&gettext(
                    "Compression failed, sending the original",
                )));
            }
        }
    }

    #[cfg(feature = "qa")]
    pub(crate) fn qa_video_quality_options(&self) -> Vec<String> {
        let imp = self.imp();
        let Some(model) = imp.video_quality_combo.model().and_downcast::<gtk::StringList>() else {
            return vec![];
        };
        (0..model.n_items())
            .filter_map(|i| model.string(i))
            .map(|s| s.to_string())
            .collect()
    }

    #[cfg(feature = "qa")]
    pub(crate) fn qa_select_video_quality(&self, preset: video_transcode::Preset) -> bool {
        let imp = self.imp();
        let index = imp.video_presets.borrow().iter().position(|p| *p == preset);
        index.is_some_and(|i| {
            imp.video_quality_combo.set_selected(i as u32);
            true
        })
    }

    #[cfg(feature = "qa")]
    pub(crate) fn qa_compress_state(&self) -> &'static str {
        match self.imp().compress_state.get() {
            CompressState::Idle => "idle",
            CompressState::Running => "running",
            CompressState::Done => "done",
            CompressState::Failed => "failed",
        }
    }

    #[cfg(feature = "qa")]
    pub(crate) fn qa_compressed_path(&self) -> Option<String> {
        self.imp().compressed_path.borrow().clone()
    }

    #[cfg(feature = "qa")]
    pub(crate) fn qa_progress_visible(&self) -> bool {
        self.imp().video_progress_box.is_visible()
    }

    #[cfg(feature = "qa")]
    pub(crate) fn qa_quality_combo_visible(&self) -> bool {
        self.imp().video_quality_combo.is_visible()
    }

    #[cfg(feature = "qa")]
    pub(crate) fn qa_quality_status(&self) -> String {
        self.imp().video_quality_status_label.label().to_string()
    }

    fn show_emoji_chooser(&self, parent: &impl IsA<gtk::Widget>) {
        let imp = self.imp();
        let mut emoji_chooser = imp.emoji_chooser.borrow_mut();
        if emoji_chooser.is_none() {
            let chooser = gtk::EmojiChooser::new();
            chooser.set_parent(parent);
            chooser.connect_emoji_picked(clone!(#[weak(rename_to = obj)] self, move |_, emoji| {
                obj.imp().caption_entry.insert_at_cursor(emoji);
            }));
            chooser.connect_hide(clone!(#[weak(rename_to = obj)] self, move |_| {
                obj.imp().caption_entry.grab_focus();
            }));
            *emoji_chooser = Some(chooser);
        }
        if let Some(c) = emoji_chooser.as_ref() {
            c.popup();
        }
    }

    fn on_preview_video_toggled(&self, active: bool) {
        let imp = self.imp();
        if active {
            let Some(path) = imp.paths.borrow().first().cloned() else {
                return;
            };
            if let Some(old) = imp.video_preview.media_stream() {
                old.pause();
                if let Ok(mf) = old.downcast::<gtk::MediaFile>() {
                    mf.clear();
                }
            }
            let media = utils::new_audible_media_file(&path);
            imp.video_preview.set_media_stream(Some(&media));
            imp.video_preview.set_visible(true);
            imp.video_picture.set_visible(false);
            media.play();
        } else {
            if let Some(stream) = imp.video_preview.media_stream() {
                stream.pause();
                if let Ok(mf) = stream.downcast::<gtk::MediaFile>() {
                    mf.clear();
                }
            }
            imp.video_preview.set_media_stream(gtk::MediaStream::NONE);
            imp.video_preview.set_visible(false);
            imp.video_picture.set_visible(true);
        }
    }

    fn refresh_preview(&self) {
        let imp = self.imp();
        self.reset_compression();
        imp.video_quality_box.set_visible(false);
        let paths = imp.paths.borrow().clone();
        if paths.is_empty() {
            self.close();
            return;
        }

        if paths.len() == 1 {
            let path = paths[0].clone();
            match media_probe::classify_media_path(&path) {
                media_probe::MediaKind::Photo => {
                    let seq = self.next_texture_seq();
                    self.show_texture_async(&imp.picture, &path, seq);
                    imp.preview_stack.set_visible_child_name("photo");
                    imp.send_split_button.set_visible(true);
                    imp.send_file_button.set_visible(false);
                    self.set_title(Some(&gettext("Send Image")));
                }
                media_probe::MediaKind::Video => {
                    imp.preview_stack.set_visible_child_name("video");
                    imp.send_split_button.set_visible(true);
                    imp.send_file_button.set_visible(false);
                    imp.preview_video_button.set_active(false);
                    imp.video_preview.set_visible(false);
                    imp.video_picture.set_visible(true);
                    self.set_title(Some(&gettext("Send Video")));
                    imp.video_badge_label.set_label(&gettext("VIDEO"));
                    self.probe_single_video_async(path.clone());
                    self.setup_video_quality(path);
                }
                media_probe::MediaKind::Document => {
                    imp.preview_stack.set_visible_child_name("file");
                    imp.send_split_button.set_visible(false);
                    imp.send_file_button.set_visible(true);
                    self.set_title(Some(&gettext("Send File")));
                    self.set_default_size(440, 420);
                    let file_name = Path::new(&path)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(&path)
                        .to_owned();
                    imp.file_name_label.set_label(&file_name);
                    imp.file_size_label.set_visible(false);
                    let meta_path = path.clone();
                    utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
                        let size_label = gio::spawn_blocking(move || {
                            std::fs::metadata(&meta_path)
                                .map(|m| glib::format_size(m.len()).to_string())
                                .unwrap_or_default()
                        })
                        .await
                        .unwrap_or_default();
                        let imp = obj.imp();
                        imp.file_size_label.set_label(&size_label);
                        imp.file_size_label.set_visible(!size_label.is_empty());
                    }));
                }
            }
        } else {
            imp.preview_stack.set_visible_child_name("album");
            imp.send_split_button.set_visible(true);
            imp.send_file_button.set_visible(false);
            self.set_title(Some(&format!(
                "{} ({})",
                gettext("Send Album"),
                paths.len()
            )));
            imp.album_count_label.set_label(&format!(
                "{} ({} {})",
                gettext("Send Album"),
                paths.len(),
                gettext("items")
            ));
            imp.add_more_button.set_sensitive(paths.len() < 10);
            self.rebuild_album_flow();
            // Probe videos in the background so sending reuses cached metadata.
            for p in paths {
                if media_probe::classify_media_path(&p) == media_probe::MediaKind::Video {
                    self.probe_video_async(p, false);
                }
            }
        }
    }

    fn probe_single_video_async(&self, path: String) {
        self.probe_video_async(path, true);
    }

    fn probe_video_async(&self, path: String, update_single_ui: bool) {
        if self.imp().video_meta.borrow().contains_key(&path) {
            if update_single_ui {
                self.apply_single_video_meta(&path);
            }
            return;
        }
        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            let p = path.clone();
            let meta = gio::spawn_blocking(move || {
                media_probe::probe_video_and_thumbnail(&p)
            })
            .await
            .unwrap_or_default();
            obj.imp().video_meta.borrow_mut().insert(path.clone(), meta);
            if update_single_ui {
                obj.apply_single_video_meta(&path);
            } else if obj.imp().paths.borrow().len() > 1 {
                obj.rebuild_album_flow();
            }
        }));
    }

    fn apply_single_video_meta(&self, path: &str) {
        let imp = self.imp();
        let meta_opt = imp.video_meta.borrow().get(path).cloned();
        if let Some(meta) = meta_opt {
            imp.video_badge_label.set_label(&format!(
                "VIDEO · {} · {}×{}",
                media_probe::format_duration(meta.duration),
                meta.width,
                meta.height
            ));
            if let Some(thumb) = &meta.thumbnail_path {
                let seq = self.next_texture_seq();
                self.show_texture_async(&imp.video_picture, thumb, seq);
            }
        }
    }

    fn rebuild_album_flow(&self) {
        let imp = self.imp();
        while let Some(child) = imp.album_flow.first_child() {
            imp.album_flow.remove(&child);
        }
        let paths = imp.paths.borrow().clone();
        let tex_seq = self.next_texture_seq();
        for (idx, path) in paths.iter().enumerate() {
            let cell = gtk::Box::new(gtk::Orientation::Vertical, 4);
            cell.set_size_request(110, 150);

            let pic = gtk::Picture::new();
            pic.set_size_request(100, 100);
            pic.set_can_shrink(true);
            pic.set_content_fit(gtk::ContentFit::Cover);
            match media_probe::classify_media_path(path) {
                media_probe::MediaKind::Photo => {
                    self.show_texture_async(&pic, path, tex_seq);
                }
                media_probe::MediaKind::Video => {
                    let thumb = imp
                        .video_meta
                        .borrow()
                        .get(path)
                        .and_then(|m| m.thumbnail_path.clone());
                    if let Some(t) = thumb {
                        self.show_texture_async(&pic, &t, tex_seq);
                    }
                }
                media_probe::MediaKind::Document => {}
            }
            cell.append(&pic);

            let kind_label = match media_probe::classify_media_path(path) {
                media_probe::MediaKind::Video => {
                    let dur = imp
                        .video_meta
                        .borrow()
                        .get(path)
                        .map(|m| media_probe::format_duration(m.duration))
                        .unwrap_or_default();
                    if dur.is_empty() || dur == "0:00" {
                        gettext("Video")
                    } else {
                        format!("{} · {dur}", gettext("Video"))
                    }
                }
                media_probe::MediaKind::Photo => gettext("Photo"),
                media_probe::MediaKind::Document => gettext("File"),
            };
            let fname = Path::new(path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(path)
                .to_owned();
            let short: String = fname.chars().take(18).collect();
            let label = gtk::Label::new(Some(&format!("{short}\n{kind_label}")));
            label.set_wrap(true);
            label.set_ellipsize(gtk::pango::EllipsizeMode::End);
            label.add_css_class("caption");
            label.set_tooltip_text(Some(&fname));
            cell.append(&label);

            let remove_btn = gtk::Button::with_label("×");
            remove_btn.add_css_class("flat");
            remove_btn.add_css_class("circular");
            remove_btn.set_tooltip_text(Some(&gettext("Remove from album")));
            remove_btn.set_label("×");
            remove_btn.connect_clicked(clone!(#[weak(rename_to = obj)] self, move |_| {
                {
                    let mut v = obj.imp().paths.borrow_mut();
                    if idx < v.len() {
                        v.remove(idx);
                    }
                }
                if obj.imp().paths.borrow().is_empty() {
                    obj.close();
                } else {
                    obj.refresh_preview();
                }
            }));
            cell.append(&remove_btn);
            imp.album_flow.insert(&cell, -1);
        }
        let n = imp.paths.borrow().len();
        imp.album_count_label.set_label(&format!(
            "{} ({} {})",
            gettext("Send Album"),
            n,
            gettext("items")
        ));
        imp.add_more_button.set_sensitive(n < 10);
    }

    async fn add_more_files(&self) {
        let parent = self.clone();
        let dialog = gtk::FileDialog::new();
        dialog.set_title(&gettext("Add Photos, Videos or Files"));
        let Ok(files) = dialog
            .open_multiple_future(Some(parent.upcast_ref::<gtk::Window>()))
            .await
        else {
            return;
        };
        if crate::ui::app_is_locked() {
            return;
        }
        let mut added = false;
        for i in 0..files.n_items() {
            if self.imp().paths.borrow().len() >= 10 {
                break;
            }
            if let Some(file) = files.item(i).and_downcast::<gio::File>() {
                if let Some(p) = file.path().and_then(|pb| pb.to_str().map(str::to_owned)) {
                    let mut v = self.imp().paths.borrow_mut();
                    if !v.contains(&p) {
                        v.push(p);
                        added = true;
                    }
                }
            }
        }
        if added {
            self.refresh_preview();
        }
    }

    fn selected_self_destruct(
        &self,
    ) -> Option<tdlib::enums::MessageSelfDestructType> {
        use tdlib::enums::MessageSelfDestructType;
        use tdlib::types::MessageSelfDestructTypeTimer;
        match self.imp().self_destruct_combo.selected() {
            1 => Some(MessageSelfDestructType::Immediately),
            2 => Some(MessageSelfDestructType::Timer(MessageSelfDestructTypeTimer {
                self_destruct_time: 5,
            })),
            3 => Some(MessageSelfDestructType::Timer(MessageSelfDestructTypeTimer {
                self_destruct_time: 15,
            })),
            4 => Some(MessageSelfDestructType::Timer(MessageSelfDestructTypeTimer {
                self_destruct_time: 30,
            })),
            5 => Some(MessageSelfDestructType::Timer(MessageSelfDestructTypeTimer {
                self_destruct_time: 60,
            })),
            _ => None,
        }
    }

    async fn ensure_video_meta(&self, path: &str) -> media_probe::VideoMetadata {
        if let Some(m) = self.imp().video_meta.borrow().get(path).cloned() {
            return m;
        }
        let p = path.to_owned();
        let meta = gio::spawn_blocking(move || media_probe::probe_video_and_thumbnail(&p))
            .await
            .unwrap_or_default();
        self.imp()
            .video_meta
            .borrow_mut()
            .insert(path.to_owned(), meta.clone());
        meta
    }

    async fn photo_dimensions(&self, path: &str) -> (i32, i32) {
        let p = path.to_owned();
        gio::spawn_blocking(move || {
            if let Ok((w, h)) = image::image_dimensions(&p) {
                if w > 0 && h > 0 {
                    return (w as i32, h as i32);
                }
            }
            gdk::Texture::from_filename(&p)
                .map(|t| (t.width(), t.height()))
                .unwrap_or((0, 0))
        })
        .await
        .unwrap_or((0, 0))
    }

    async fn send_message(&self, send_as_file: bool) {
        use tdlib::enums::*;
        use tdlib::types::*;

        let imp = self.imp();
        let Some(chat) = imp.chat.upgrade() else {
            self.close();
            return;
        };
        let paths = imp.paths.borrow().clone();
        if paths.is_empty() {
            return;
        }

        self.action_set_enabled("send-media-window.send-message", false);
        self.action_set_enabled("send-media-window.send-as-file", false);

        // Sending waits for a compression or a photo edit that is still running.
        while imp.compress_state.get() == CompressState::Running || imp.photo_edit_running.get() {
            glib::timeout_future(std::time::Duration::from_millis(100)).await;
        }

        let caption = imp.caption_entry.as_markdown().await;
        let has_spoiler = imp.spoiler_check.is_active();

        let kinds: Vec<media_probe::MediaKind> = paths
            .iter()
            .map(|p| media_probe::classify_media_path(p))
            .collect();
        let has_document = kinds.contains(&media_probe::MediaKind::Document);
        // Albums mixing documents with photos/videos are sent as files so
        // TDLib accepts the whole album.
        let effective_send_as_file =
            send_as_file || (paths.len() > 1 && has_document);

        // A finished compression replaces the single video that gets uploaded.
        let mut upload_paths = paths.clone();
        if !effective_send_as_file && upload_paths.len() == 1 {
            if let Some(compressed) = imp.compressed_path.borrow().clone() {
                upload_paths[0] = compressed;
            }
        } else {
            // Sent as a file after all: the compressed copy is not used.
            self.reset_compression();
        }
        // An edited photo replaces the original, also when it goes as a file: what was cut away
        // must not go out. Without a result (the edit failed, and said so) nothing is sent.
        if kinds == [media_probe::MediaKind::Photo] && !imp.photo_edit_spec.get().is_identity() {
            let Some(edited) = imp.edited_photo_path.borrow().clone() else {
                self.action_set_enabled("send-media-window.send-message", true);
                self.action_set_enabled("send-media-window.send-as-file", true);
                return;
            };
            upload_paths[0] = edited;
        }

        // Pre-probe all videos / photo dimensions before building contents.
        let mut video_metas: HashMap<String, media_probe::VideoMetadata> = HashMap::new();
        let mut photo_dims: HashMap<String, (i32, i32)> = HashMap::new();
        for (i, p) in upload_paths.iter().enumerate() {
            match kinds[i] {
                media_probe::MediaKind::Video => {
                    let m = self.ensure_video_meta(p).await;
                    video_metas.insert(p.clone(), m);
                }
                media_probe::MediaKind::Photo if !effective_send_as_file => {
                    photo_dims.insert(p.clone(), self.photo_dimensions(p).await);
                }
                _ => {}
            }
        }

        let mut contents: Vec<InputMessageContent> = Vec::with_capacity(paths.len());
        for (i, path) in upload_paths.iter().enumerate() {
            let item_caption = if i == 0 { caption.clone() } else { None };
            let file = InputFile::Local(InputFileLocal {
                path: path.clone(),
            });
            let content = if effective_send_as_file {
                let thumb = video_metas.get(path).and_then(|m| {
                    m.thumbnail_path.clone().map(|tp| tdlib::types::InputThumbnail {
                        thumbnail: InputFile::Local(InputFileLocal { path: tp }),
                        width: m.thumbnail_width,
                        height: m.thumbnail_height,
                    })
                });
                InputMessageContent::InputMessageDocument(InputMessageDocument {
                    document: tdlib::types::InputDocument {
                        document: file,
                        thumbnail: thumb,
                        disable_content_type_detection: kinds[i]
                            != media_probe::MediaKind::Document,
                    },
                    caption: item_caption,
                })
            } else {
                match kinds[i] {
                    media_probe::MediaKind::Video => {
                        let meta = video_metas
                            .get(path)
                            .cloned()
                            .unwrap_or_default();
                        let thumb = meta.thumbnail_path.clone().map(|tp| tdlib::types::InputThumbnail {
                            thumbnail: InputFile::Local(InputFileLocal { path: tp }),
                            width: meta.thumbnail_width,
                            height: meta.thumbnail_height,
                        });
                        InputMessageContent::InputMessageVideo(InputMessageVideo {
                            video: tdlib::types::InputVideo {
                                video: file,
                                thumbnail: thumb,
                                cover: None,
                                start_timestamp: 0,
                                added_sticker_file_ids: vec![],
                                duration: meta.duration,
                                width: meta.width,
                                height: meta.height,
                                supports_streaming: true,
                            },
                            caption: item_caption,
                            show_caption_above_media: false,
                            self_destruct_type: self.selected_self_destruct(),
                            has_spoiler,
                        })
                    }
                    media_probe::MediaKind::Photo => {
                        let (w, h) = photo_dims.get(path).copied().unwrap_or((0, 0));
                        InputMessageContent::InputMessagePhoto(InputMessagePhoto {
                            photo: tdlib::types::InputPhoto {
                                photo: file,
                                thumbnail: None,
                                video: None,
                                added_sticker_file_ids: vec![],
                                width: w,
                                height: h,
                            },
                            caption: item_caption,
                            show_caption_above_media: false,
                            self_destruct_type: self.selected_self_destruct(),
                            has_spoiler,
                        })
                    }
                    media_probe::MediaKind::Document => {
                        InputMessageContent::InputMessageDocument(InputMessageDocument {
                            document: tdlib::types::InputDocument {
                                document: file,
                                thumbnail: None,
                                disable_content_type_detection: false,
                            },
                            caption: item_caption,
                        })
                    }
                }
            };
            contents.push(content);
        }

        let chat_id = chat.id();
        let client_id = chat.session_().client_().id();
        let thread_id = imp.thread_id.get();
        let reply_id = imp.reply_to.get();
        let reply_to = utils::reply_to_message(reply_id);

        if imp.closed.get() {
            return;
        }
        imp.sent.set(true);
        let result: Result<(), tdlib::types::Error> = if contents.len() == 1 {
            let content = contents.into_iter().next().expect("one content");
            tdlib::functions::send_message(
                chat_id,
                utils::send_topic(thread_id, &reply_to),
                reply_to,
                None,
                content,
                client_id,
            )
            .await
            .map(|_| ())
        } else {
            tdlib::functions::send_message_album(
                chat_id,
                utils::send_topic(thread_id, &reply_to),
                reply_to,
                None,
                contents,
                client_id,
            )
            .await
            .map(|_| ())
        };

        match result {
            Ok(()) => {
                self.emit_by_name::<()>("sent", &[]);
                self.close();
            }
            Err(e) => {
                imp.sent.set(false);
                self.action_set_enabled("send-media-window.send-message", true);
                self.action_set_enabled("send-media-window.send-as-file", true);
                let toast = utils::toast(&e.message);
                toast.set_timeout(3);
                toast.set_priority(adw::ToastPriority::High);
                imp.toast_overlay.add_toast(toast);
            }
        }
    }
}
