use std::cell::Cell;
use std::cell::RefCell;
use std::sync::OnceLock;

use gettextrs::gettext;
use glib::clone;
use glib::closure;
use gtk::gdk;
use gtk::gio;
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
    #[template(resource = "/com/norvitech/apsis-messenger/ui/session/content/message_row/photo.ui")]
    pub(crate) struct MessagePhoto {
        pub(super) binding: RefCell<Option<gtk::ExpressionWatch>>,
        pub(super) handler_id: RefCell<Option<glib::SignalHandlerId>>,
        pub(super) message: glib::WeakRef<model::Message>,
        /// Bumped whenever the shown photo changes, so a late download or decode of the photo
        /// this (recycled) row showed before is dropped.
        pub(super) load_seq: Cell<u64>,
        /// The user tapped a spoiler open; reset when the row is bound to another message.
        pub(super) revealed: Cell<bool>,
        #[template_child]
        pub(super) message_bubble: TemplateChild<ui::MessageBubble>,
        #[template_child]
        pub(super) picture: TemplateChild<ui::MediaPicture>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for MessagePhoto {
        const NAME: &'static str = "ApsisMessagePhoto";
        type Type = super::MessagePhoto;
        type ParentType = ui::MessageBase;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for MessagePhoto {
        fn properties() -> &'static [glib::ParamSpec] {
            static PROPERTIES: OnceLock<Vec<glib::ParamSpec>> = OnceLock::new();
            PROPERTIES.get_or_init(|| {
                vec![glib::ParamSpecObject::builder::<model::Message>("message")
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
            obj.connect_scale_factor_notify(|obj| {
                if let Some(message) = obj.imp().message.upgrade() {
                    obj.update_photo(&message);
                }
            });

            let click = gtk::GestureClick::builder().button(1).build();
            click.connect_released(clone!(#[weak] obj, move |gesture, n_press, _, _| {
                if n_press == 1 {
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                    // A spoiler first unveils in place; everything else opens the viewer.
                    if obj.imp().picture.has_css_class("concealed")
                        && obj.imp().message.upgrade().and_then(|m| utils::media_concealment(&m))
                            == Some(utils::MediaConcealment::Spoiler)
                    {
                        obj.imp().revealed.set(true);
                        if let Some(message) = obj.imp().message.upgrade() {
                            obj.update_photo(&message);
                        }
                        return;
                    }
                    if let (Some(window), Some(message)) = (
                        obj.root().and_downcast::<gtk::Window>(),
                        obj.imp().message.upgrade(),
                    ) {
                        ui::MediaViewerWindow::new(&window, &message).present();
                    }
                }
            }));
            self.picture.add_controller(click);
        }
    }

    impl WidgetImpl for MessagePhoto {}
    impl ui::MessageBaseImpl for MessagePhoto {}
}

glib::wrapper! {
    pub(crate) struct MessagePhoto(ObjectSubclass<imp::MessagePhoto>)
        @extends gtk::Widget, ui::MessageBase;
}

impl ui::MessageBaseExt for MessagePhoto {
    type Message = model::Message;

    fn set_message(&self, message: &Self::Message) {
        let imp = self.imp();

        let old_message = imp.message.upgrade();
        if old_message.as_ref() == Some(message) {
            return;
        }

        if let Some(binding) = imp.binding.take() {
            binding.unwatch();
        }

        if let Some(old_message) = old_message {
            let handler_id = imp.handler_id.take().unwrap();
            old_message.disconnect(handler_id);
        }

        imp.message.set(Some(message));
        imp.revealed.set(false);

        imp.message_bubble.update_from_message(message, false);

        // Setup caption expression
        let caption_binding = model::Message::this_expression("content")
            .chain_closure::<String>(closure!(
                |_: model::Message, content: model::BoxedMessageContent| {
                    if let tdlib::enums::MessageContent::MessagePhoto(data) = content.0 {
                        utils::parse_formatted_text(data.caption)
                    } else {
                        String::new()
                    }
                }
            ))
            .bind(&*imp.message_bubble, "label", Some(message));
        imp.binding.replace(Some(caption_binding));

        // Load photo
        let handler_id =
            message.connect_content_notify(clone!(#[weak(rename_to = obj)] self, move |message| {
                obj.update_photo(message);
            }));
        imp.handler_id.replace(Some(handler_id));
        self.update_photo(message);

        self.notify("message");
    }
}

impl MessagePhoto {
    fn next_seq(&self) -> u64 {
        let imp = self.imp();
        let next = imp.load_seq.get().wrapping_add(1);
        imp.load_seq.set(next);
        next
    }

    fn update_photo(&self, message: &model::Message) {
        if let tdlib::enums::MessageContent::MessagePhoto(mut data) = message.content().0 {
            if data.photo.sizes.is_empty() {
                return;
            }
            let imp = self.imp();
            let seq = self.next_seq();
            // Choose a crisp photo size for desktop viewing: prefer "y" (up to 1280px)
            // at 1× scale so tall text-heavy phone screenshots stay legible inline,
            // and "w" / largest on HiDPI displays.
            // See https://core.telegram.org/api/files#image-thumbnail-types.
            let Some(photo_size) = (if self.scale_factor() > 2 {
                data.photo.sizes.pop()
            } else {
                let (preferred, fallback) = if self.scale_factor() > 1 {
                    ("w", "y")
                } else {
                    ("y", "x")
                };

                match data
                    .photo
                    .sizes
                    .iter()
                    .position(|s| s.r#type == preferred)
                    .or_else(|| data.photo.sizes.iter().position(|s| s.r#type == fallback))
                {
                    Some(pos) => Some(data.photo.sizes.swap_remove(pos)),
                    None => data.photo.sizes.pop(),
                }
            }) else {
                return;
            };

            imp.picture.set_media_dimensions(
                super::MediaKind::Photo,
                photo_size.width,
                photo_size.height,
            );

            let minithumbnail = data.photo.minithumbnail.and_then(|m| {
                gdk::Texture::from_bytes(&glib::Bytes::from_owned(glib::base64_decode(&m.data))).ok()
            });

            // Spoiler, view-once and timed photos are never downloaded or shown in the clear
            // in the history: a blurred minithumbnail stands in until the user opens them.
            let concealment = match utils::media_concealment(message) {
                Some(utils::MediaConcealment::Spoiler) if imp.revealed.get() => None,
                other => other,
            };
            if let Some(concealment) = concealment {
                imp.picture.set_paintable(minithumbnail.as_ref());
                imp.picture.set_concealed(Some(&match concealment {
                    utils::MediaConcealment::Spoiler => gettext("Spoiler — tap to reveal"),
                    utils::MediaConcealment::SelfDestruct => gettext("Tap to view"),
                }));
                return;
            }
            imp.picture.set_concealed(None);

            if photo_size.photo.local.is_downloading_completed
                && !photo_size.photo.local.path.is_empty()
                && std::path::Path::new(&photo_size.photo.local.path).exists()
            {
                self.load_photo(photo_size.photo.local.path, seq);
            } else {
                imp.picture.set_paintable(minithumbnail.as_ref());

                // A spoiler the user opened is theirs to see even over the size limit.
                let expected = photo_size.photo.size.max(photo_size.photo.expected_size);
                if imp.revealed.get() || utils::should_auto_download_photo(expected) {
                    let file_id = photo_size.photo.id;
                    let session = message.chat_().session_();
                    utils::spawn(clone!(#[weak(rename_to = obj)] self, #[weak] session, async move {
                        obj.download_photo(file_id, &session, seq).await;
                    }));
                }
            }
        }
    }

    async fn download_photo(&self, file_id: i32, session: &model::ClientStateSession, seq: u64) {
        match session.download_file(file_id).await {
            Ok(file) => {
                // The row may show another photo by now (list recycling).
                if self.imp().load_seq.get() == seq {
                    self.load_photo(file.local.path, seq);
                }
            }
            Err(e) => {
                log::warn!("Failed to download a photo: {e:?}");
            }
        }
    }

    fn load_photo(&self, path: String, seq: u64) {
        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            let Ok(result) = gio::spawn_blocking(move || utils::decode_image_from_path(&path))
                .await
            else {
                log::warn!("Photo decode worker panicked");
                return;
            };

            // The row may have been recycled for another message while decoding, or the
            // message may be gone from the history.
            if obj.imp().load_seq.get() != seq {
                return;
            }
            match result {
                Ok(texture) => {
                    obj.imp().picture.set_paintable(Some(&texture));
                }
                Err(e) => {
                    log::warn!("Error decoding a photo: {e:?}");
                }
            }
        }));
    }
}
