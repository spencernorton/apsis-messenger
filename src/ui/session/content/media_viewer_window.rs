use std::cell::Cell;
use std::cell::RefCell;
use std::path::Path;

use adw::subclass::prelude::*;
use gettextrs::gettext;
use glib::clone;
use gtk::gdk;
use gtk::gio;
use gtk::glib;
use gtk::prelude::*;
use gtk::CompositeTemplate;

use crate::i18n::gettext_f;
use crate::model;
use crate::strings;
use crate::utils;

mod imp {
    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/norvitech/apsis-messenger/ui/session/content/media_viewer_window.ui")]
    pub(crate) struct MediaViewerWindow {
        pub(super) message: glib::WeakRef<model::Message>,
        pub(super) file_id: Cell<i32>,
        pub(super) local_path: RefCell<Option<String>>,
        pub(super) suggested_name: RefCell<String>,
        pub(super) zoom: Cell<f64>,
        pub(super) intrinsic_size: Cell<(i32, i32)>,
        pub(super) photo_load_seq: Cell<u64>,
        pub(super) is_photo: Cell<bool>,
        pub(super) is_animation: Cell<bool>,
        #[template_child]
        pub(super) toast_overlay: TemplateChild<adw::ToastOverlay>,
        #[template_child]
        pub(super) window_title: TemplateChild<adw::WindowTitle>,
        #[template_child]
        pub(super) zoom_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub(super) zoom_reset_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) content_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub(super) loading_spinner: TemplateChild<gtk::Spinner>,
        #[template_child]
        pub(super) loading_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub(super) photo_scroller: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub(super) photo_picture: TemplateChild<gtk::Picture>,
        #[template_child]
        pub(super) video_player: TemplateChild<gtk::Video>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for MediaViewerWindow {
        const NAME: &'static str = "ApsisMediaViewerWindow";
        type Type = super::MediaViewerWindow;
        type ParentType = adw::Window;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
            klass.bind_template_callbacks();

            klass.install_action("media-viewer.zoom-in", None, |widget, _, _| {
                widget.adjust_zoom(1.25);
            });
            klass.install_action("media-viewer.zoom-out", None, |widget, _, _| {
                widget.adjust_zoom(0.8);
            });
            klass.install_action("media-viewer.zoom-reset", None, |widget, _, _| {
                widget.reset_zoom();
            });
            klass.install_action_async(
                "media-viewer.save-as",
                None,
                |widget, _, _| async move {
                    widget.save_as().await;
                },
            );
            klass.install_action_async(
                "media-viewer.open-external",
                None,
                |widget, _, _| async move {
                    widget.open_external().await;
                },
            );
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for MediaViewerWindow {
        fn constructed(&self) {
            self.parent_constructed();
            self.zoom.set(1.0);
            let obj = self.obj();
            crate::theme::mark_reading_surface(&*obj);
            obj.action_set_enabled("media-viewer.save-as", false);
            obj.action_set_enabled("media-viewer.open-external", false);
        }

        fn dispose(&self) {
            self.obj().stop_playback();
        }
    }

    impl WidgetImpl for MediaViewerWindow {}

    impl WindowImpl for MediaViewerWindow {
        fn close_request(&self) -> glib::Propagation {
            self.obj().stop_playback();
            self.parent_close_request()
        }
    }

    impl AdwWindowImpl for MediaViewerWindow {}

    #[gtk::template_callbacks]
    impl MediaViewerWindow {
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

            if self.is_photo.get() && mods == gdk::ModifierType::CONTROL_MASK {
                match key {
                    gdk::Key::plus | gdk::Key::equal | gdk::Key::KP_Add => {
                        self.obj().adjust_zoom(1.25);
                        return glib::Propagation::Stop;
                    }
                    gdk::Key::minus | gdk::Key::KP_Subtract => {
                        self.obj().adjust_zoom(0.8);
                        return glib::Propagation::Stop;
                    }
                    gdk::Key::_0 | gdk::Key::KP_0 => {
                        self.obj().reset_zoom();
                        return glib::Propagation::Stop;
                    }
                    _ => {}
                }
            }

            glib::Propagation::Proceed
        }
    }
}

glib::wrapper! {
    pub(crate) struct MediaViewerWindow(ObjectSubclass<imp::MediaViewerWindow>)
        @extends gtk::Widget, gtk::Window, adw::Window;
}

impl MediaViewerWindow {
    pub(crate) fn new(parent: &gtk::Window, message: &model::Message) -> Self {
        let obj: Self = glib::Object::builder()
            .property("transient-for", parent)
            .build();

        obj.bind_message(message);
        obj
    }

    fn stop_playback(&self) {
        let imp = self.imp();
        if let Some(stream) = imp.video_player.media_stream() {
            stream.pause();
            if let Ok(media_file) = stream.downcast::<gtk::MediaFile>() {
                media_file.clear();
            }
        }
        imp.video_player.set_media_stream(gtk::MediaStream::NONE);
        imp.loading_spinner.set_spinning(false);
    }

    fn bind_message(&self, message: &model::Message) {
        use tdlib::enums::MessageContent::*;
        let imp = self.imp();
        imp.message.set(Some(message));
        // The viewer only opens on an explicit user action, which starts a self-destruct timer.
        utils::report_content_opened(message);

        let sender = strings::message_sender(&message.sender(), true);
        let subtitle = glib::DateTime::from_unix_local(i64::from(message.date()))
            .and_then(|dt| dt.format("%x %H:%M"))
            .map(|s| s.to_string())
            .unwrap_or_default();
        imp.window_title.set_title(&sender);
        imp.window_title.set_subtitle(&subtitle);

        let (file, is_photo, is_animation, suggested_name, preview_path) = match message.content().0
        {
            MessagePhoto(data) => {
                let Some(best) = data.photo.sizes.last().cloned() else {
                    return;
                };
                imp.intrinsic_size
                    .set((best.width.max(1), best.height.max(1)));
                let fallback = data
                    .photo
                    .sizes
                    .iter()
                    .rev()
                    .find(|s| {
                        s.photo.local.is_downloading_completed
                            && !s.photo.local.path.is_empty()
                            && Path::new(&s.photo.local.path).exists()
                    })
                    .map(|s| s.photo.local.path.clone());
                (
                    best.photo,
                    true,
                    false,
                    format!("photo_{}.jpg", message.id()),
                    fallback,
                )
            }
            MessageVideo(data) => {
                let name = if !data.video.file_name.trim().is_empty() {
                    data.video.file_name
                } else {
                    format!("video_{}.mp4", message.id())
                };
                (data.video.video, false, false, name, None)
            }
            MessageAnimation(data) => {
                let name = if !data.animation.file_name.trim().is_empty() {
                    data.animation.file_name
                } else {
                    format!("animation_{}.mp4", message.id())
                };
                (data.animation.animation, false, true, name, None)
            }
            MessageVideoNote(data) => (
                data.video_note.video,
                false,
                false,
                format!("video_note_{}.mp4", message.id()),
                None,
            ),
            _ => return,
        };

        imp.is_photo.set(is_photo);
        imp.is_animation.set(is_animation);
        imp.zoom_box.set_visible(is_photo);
        imp.file_id.set(file.id);
        imp.suggested_name.replace(suggested_name);

        if file.local.is_downloading_completed
            && !file.local.path.is_empty()
            && Path::new(&file.local.path).exists()
        {
            self.on_file_ready(&file.local.path);
            return;
        }

        if let Some(preview) = preview_path {
            self.load_photo_path(&preview, false);
        } else {
            imp.loading_spinner.set_spinning(true);
            imp.content_stack.set_visible_child_name("loading");
            imp.loading_label.set_label(&gettext("Downloading…"));
        }

        let session = message.chat_().session_();
        let file_id = file.id;
        session.download_file_with_updates(
            file_id,
            clone!(#[weak(rename_to = obj)] self, move |updated| {
                let imp = obj.imp();
                let total = updated.size.max(updated.expected_size).max(1) as f64;
                let pct = ((updated.local.downloaded_size as f64 / total) * 100.0)
                    .clamp(0.0, 100.0) as u32;
                imp.loading_label.set_label(&gettext_f(
                    "Downloading {percent}%…",
                    &[("percent", &pct.to_string())],
                ));

                if updated.local.is_downloading_completed
                    && !updated.local.path.is_empty()
                    && Path::new(&updated.local.path).exists()
                {
                    obj.on_file_ready(&updated.local.path);
                } else if !updated.local.is_downloading_active {
                    imp.loading_spinner.set_spinning(false);
                    imp.loading_label.set_label(&gettext("Download failed"));
                }
            }),
        );
    }

    fn on_file_ready(&self, path: &str) {
        let imp = self.imp();
        imp.loading_spinner.set_spinning(false);
        imp.local_path.replace(Some(path.to_string()));
        let may_export = imp
            .message
            .upgrade()
            .is_some_and(|m| utils::media_may_leave_app(&m));
        self.action_set_enabled("media-viewer.save-as", may_export);
        self.action_set_enabled("media-viewer.open-external", may_export);

        if imp.is_photo.get() {
            self.load_photo_path(path, true);
        } else {
            let media = if imp.is_animation.get() {
                let media = utils::new_silent_media_file(path);
                utils::loop_media(&media);
                media
            } else {
                utils::new_audible_media_file(path)
            };
            imp.video_player.set_media_stream(Some(&media));
            imp.content_stack.set_visible_child_name("video");
            media.play();
        }
    }

    fn load_photo_path(&self, path: &str, update_intrinsic: bool) {
        let seq = self.imp().photo_load_seq.get().wrapping_add(1);
        self.imp().photo_load_seq.set(seq);
        let path_owned = path.to_string();
        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            if let Ok(Ok(texture)) =
                gio::spawn_blocking(move || utils::decode_image_shared(&path_owned)).await
            {
                let imp = obj.imp();
                if imp.photo_load_seq.get() != seq {
                    return;
                }
                if update_intrinsic {
                    imp.intrinsic_size.set((
                        texture.intrinsic_width().max(1),
                        texture.intrinsic_height().max(1),
                    ));
                }
                imp.photo_picture.set_paintable(Some(&texture));
                imp.content_stack.set_visible_child_name("photo");
                obj.apply_zoom();
            }
        }));
    }

    fn adjust_zoom(&self, factor: f64) {
        let next = (self.imp().zoom.get() * factor).clamp(0.25, 6.0);
        self.imp().zoom.set(next);
        self.apply_zoom();
    }

    fn reset_zoom(&self) {
        self.imp().zoom.set(1.0);
        self.apply_zoom();
    }

    fn apply_zoom(&self) {
        let imp = self.imp();
        let zoom = imp.zoom.get();
        if (zoom - 1.0).abs() < 0.01 {
            imp.photo_picture.set_size_request(-1, -1);
            imp.photo_picture.set_halign(gtk::Align::Fill);
            imp.photo_picture.set_valign(gtk::Align::Fill);
            imp.zoom_reset_button.set_label(&gettext("Fit"));
        } else {
            let (w, h) = imp.intrinsic_size.get();
            imp.photo_picture
                .set_size_request((w as f64 * zoom) as i32, (h as f64 * zoom) as i32);
            imp.photo_picture.set_halign(gtk::Align::Center);
            imp.photo_picture.set_valign(gtk::Align::Center);
            imp.zoom_reset_button
                .set_label(&format!("{}%", (zoom * 100.0).round() as i32));
        }
    }

    async fn save_as(&self) {
        let Some(src_path) = self.imp().local_path.borrow().clone() else {
            return;
        };
        if !self.export_allowed_now().await {
            return;
        }
        let initial_name =
            crate::utils::sanitize_file_name_for_save(&self.imp().suggested_name.borrow());
        let dialog = gtk::FileDialog::builder()
            .title(gettext("Save Media As"))
            .initial_name(initial_name)
            .build();

        if let Ok(dest_file) = dialog.save_future(Some(self)).await {
            // The portal dialog outlives the lock screen; don't act on its result.
            if crate::ui::app_is_locked() {
                return;
            }
            // Permissions may have changed while the destination dialog was open, and the
            // lock may have come on while TDLib answered.
            if crate::ui::app_is_locked()
                || !self.export_allowed_now().await
                || crate::ui::app_is_locked()
            {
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
                    self.imp().toast_overlay.add_toast(adw::Toast::new(&gettext_f(
                        "Saved {name}",
                        &[("name", &saved_name)],
                    )));
                }
                Err(e) => {
                    self.imp().toast_overlay.add_toast(adw::Toast::new(&gettext_f(
                        "Failed to save file: {error}",
                        &[("error", &e.to_string())],
                    )));
                }
            }
        }
    }

    async fn open_external(&self) {
        let Some(path) = self.imp().local_path.borrow().clone() else {
            return;
        };
        if !self.export_allowed_now().await || crate::ui::app_is_locked() {
            return;
        }
        utils::open_local_file(self, &path);
    }

    /// Current permission from TDLib, not the value cached when the message loaded.
    /// Tells the user when the media is protected.
    async fn export_allowed_now(&self) -> bool {
        let message = self.imp().message.upgrade();
        let allowed = match message {
            Some(m) => utils::media_may_leave_app_now(&m).await,
            None => false,
        };
        if !allowed {
            self.imp().toast_overlay.add_toast(adw::Toast::new(&gettext(
                "This content is protected and cannot be saved or opened outside the app",
            )));
        }
        allowed
    }
}
