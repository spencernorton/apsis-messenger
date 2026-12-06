mod file_status;
mod status_indicator;

use std::cell::RefCell;
use std::sync::OnceLock;

use file_status::FileStatus;
use gettextrs::gettext;
use glib::clone;
use gtk::gdk;
use gtk::gio;
use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::CompositeTemplate;

pub(crate) use self::status_indicator::StatusIndicator;
use crate::model;
use crate::ui;
use crate::ui::MessageBaseExt;
use crate::utils;

mod imp {
    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/norvitech/apsis-messenger/ui/session/content/message_row/document/mod.ui")]
    pub(crate) struct MessageDocument {
        pub(super) bindings: RefCell<Vec<gtk::ExpressionWatch>>,
        pub(super) handler_id: RefCell<Option<glib::SignalHandlerId>>,
        pub(super) status_handler_id: RefCell<Option<glib::SignalHandlerId>>,
        pub(super) message: glib::WeakRef<model::Message>,
        #[template_child]
        pub(super) message_bubble: TemplateChild<ui::MessageBubble>,
        #[template_child]
        pub(super) file_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub(super) click: TemplateChild<gtk::GestureClick>,
        #[template_child]
        pub(super) file_thumbnail_picture: TemplateChild<gtk::Picture>,
        #[template_child]
        pub(super) status_indicator: TemplateChild<ui::MessageDocumentStatusIndicator>,
        #[template_child]
        pub(super) file_name_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub(super) file_size_label: TemplateChild<gtk::Label>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for MessageDocument {
        const NAME: &'static str = "ApsisMessageDocument";
        type Type = super::MessageDocument;
        type ParentType = ui::MessageBase;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for MessageDocument {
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
    }

    impl WidgetImpl for MessageDocument {}
    impl ui::MessageBaseImpl for MessageDocument {}
}

glib::wrapper! {
    pub(crate) struct MessageDocument(ObjectSubclass<imp::MessageDocument>)
        @extends gtk::Widget, ui::MessageBase;
}

impl ui::MessageBaseExt for MessageDocument {
    type Message = model::Message;

    fn set_message(&self, message: &Self::Message) {
        let imp = self.imp();

        let old_message = imp.message.upgrade();
        if old_message.as_ref() == Some(message) {
            return;
        }

        if let Some(old_message) = old_message {
            if let Some(handler_id) = imp.handler_id.take() {
                old_message.disconnect(handler_id);
            }
        }

        let mut bindings = imp.bindings.borrow_mut();

        while let Some(binding) = bindings.pop() {
            binding.unwatch();
        }

        imp.message_bubble.update_from_message(message, false);

        let handler_id =
            message.connect_content_notify(clone!(#[weak(rename_to = obj)] self, move |message| {
                obj.update_document(message);
            }));
        imp.handler_id.replace(Some(handler_id));
        self.update_document(message);

        imp.message.set(Some(message));
        self.notify("message");
    }
}

impl MessageDocument {
    /// The id of the document file this row shows now.
    fn shown_file_id(&self) -> Option<i32> {
        let message = self.imp().message.upgrade()?;
        match message.content().0 {
            tdlib::enums::MessageContent::MessageDocument(data) => Some(data.document.document.id),
            _ => None,
        }
    }

    fn update_document(&self, message: &model::Message) {
        if let tdlib::enums::MessageContent::MessageDocument(data) = message.content().0 {
            let imp = self.imp();

            let message_text = utils::parse_formatted_text(data.caption);
            imp.message_bubble.set_label(message_text);

            imp.file_name_label
                .set_label(&utils::sanitize_file_name_for_display(&data.document.file_name));

            let session = message.chat_().session_();

            self.try_load_thumbnail(message);
            self.update_status(data.document.document, session);
        }
    }

    fn update_status(
        &self,
        file: tdlib::types::File,
        session: model::ClientStateSession,
    ) -> FileStatus {
        let status = FileStatus::from(&file);

        let size = file.size.max(file.expected_size) as u64;

        self.update_size_label(status, size);
        self.update_button(file, session, status);

        status
    }

    fn update_button(
        &self,
        file: tdlib::types::File,
        session: model::ClientStateSession,
        status: FileStatus,
    ) {
        let imp = self.imp();
        let click = &*imp.click;
        let file_id = file.id;

        imp.status_indicator.set_status(status);
        let handler_id = match status {
            FileStatus::Downloading(_) | FileStatus::Uploading(_) => {
                return;
            }
            FileStatus::CanBeDownloaded => {
                // Download file
                click.connect_released(clone!(#[weak(rename_to = obj)] self, #[weak] session, move |click, _, _, _| {
                    let message = obj.imp().message.upgrade().map(|message| message.downgrade());
                    session.download_file_with_updates(file_id, clone!(#[weak] obj, #[weak] session, move |file| {
                        // TDLib sends no content update for a finished download: keep the
                        // finished file on the message, or a later bind offers it again.
                        if file.local.is_downloading_completed {
                            if let Some(message) = message.as_ref().and_then(|m| m.upgrade()) {
                                message.update_document_file(&file);
                            }
                        }
                        // A recycled row may show another message by now.
                        if obj.shown_file_id() == Some(file.id) {
                            obj.update_status(file, session);
                        }
                    }));

                    let imp = obj.imp();

                    imp.status_indicator.set_status(FileStatus::Downloading(0.0));
                    let handler_id = click.connect_released(clone!(#[weak] session, move |_, _, _, _| {
                        session.cancel_download_file(file_id);
                    }));
                    if let Some(handler_id) = imp.status_handler_id.replace(Some(handler_id)) {
                        click.disconnect(handler_id);
                    }
                }))
            }
            FileStatus::Downloaded => {
                // Open file
                if imp.file_thumbnail_picture.paintable().is_some() || imp.file_thumbnail_picture.file().is_some() {
                    imp.status_indicator.set_visible(false);
                }
                let path = file.local.path.clone();
                click.connect_released(clone!(#[weak(rename_to = obj)] self, move |_, _, _, _| {
                    // Protected content may be downloaded for viewing but never handed to
                    // another app; the permission is asked for afresh on every open.
                    let path = path.clone();
                    utils::spawn(clone!(#[weak] obj, async move {
                        let message = obj.imp().message.upgrade();
                        let allowed = match message {
                            Some(m) => utils::media_may_leave_app_now(&m).await,
                            None => false,
                        };
                        if allowed && !crate::ui::app_is_locked() {
                            utils::open_local_file(&obj, &path);
                        } else {
                            utils::show_toast(&obj, gettext("This content is protected and cannot be opened outside the app"));
                        }
                    }));
                }))
            }
        };

        if let Some(handler_id) = imp.status_handler_id.replace(Some(handler_id)) {
            click.disconnect(handler_id);
        }
    }

    fn update_size_label(&self, status: FileStatus, size: u64) {
        let size_label = &self.imp().file_size_label;

        match status {
            FileStatus::Downloading(progress) | FileStatus::Uploading(progress) => {
                let downloaded = glib::format_size((size as f64 * progress) as u64);
                let full_size = glib::format_size(size);

                size_label.set_label(&format!("{downloaded} / {full_size}"));
            }
            FileStatus::CanBeDownloaded | FileStatus::Downloaded => {
                size_label.set_label(&glib::format_size(size));
            }
        }
    }

    fn try_load_thumbnail(&self, message: &model::Message) {
        if let tdlib::enums::MessageContent::MessageDocument(data) = message.content().0 {
            let imp = self.imp();
            if let Some(thumbnail) = data.document.thumbnail {
                imp.status_indicator.set_masked(false);
                imp.file_thumbnail_picture.set_visible(true);
                imp.file_box.add_css_class("with-thumbnail");
                if thumbnail.file.local.is_downloading_completed
                    && !thumbnail.file.local.path.is_empty()
                    && std::path::Path::new(&thumbnail.file.local.path).exists()
                {
                    self.set_decoded_thumbnail(thumbnail.file.local.path);
                } else {
                    if let Some(minithumbnail) = data.document.minithumbnail {
                        if let Ok(minithumbnail) = gdk::Texture::from_bytes(
                            &glib::Bytes::from_owned(glib::base64_decode(&minithumbnail.data)),
                        ) {
                            imp.file_thumbnail_picture
                                .set_paintable(Some(&minithumbnail));
                        }
                    }

                    let session = message.chat_().session_();
                    utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
                        if let Ok(file) = session.download_file(thumbnail.file.id).await
                        {
                            obj.set_decoded_thumbnail(file.local.path);
                        }
                    }));
                }
            } else {
                imp.status_indicator.set_masked(true);
                imp.file_thumbnail_picture.set_visible(false);
                imp.file_thumbnail_picture
                    .set_paintable(gdk::Paintable::NONE);
            }
        }
    }

    fn set_decoded_thumbnail(&self, path: String) {
        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            let path_for_decode = path.clone();
            let decoded = gio::spawn_blocking(move || utils::decode_image_shared(&path_for_decode))
                .await
                .ok()
                .and_then(Result::ok);
            if let Some(texture) = decoded {
                obj.imp().file_thumbnail_picture.set_paintable(Some(&texture));
            } else if obj.imp().file_thumbnail_picture.paintable().is_none() {
                // No GTK fallback loader: it ignores the decode limits.
                obj.imp().file_thumbnail_picture.set_visible(false);
            }
        }));
    }
}
