use std::cell::Cell;
use std::cell::OnceCell;
use std::cell::RefCell;
use std::sync::OnceLock;

use adw::subclass::prelude::*;
use glib::clone;
use gtk::gdk;
use gtk::glib;
use gtk::prelude::*;
use gtk::CompositeTemplate;

use crate::model;
use crate::strings;
use crate::utils;

mod imp {
    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/norvitech/apsis-messenger/ui/components/avatar.ui")]
    pub(crate) struct Avatar {
        /// A `Chat` or `User`
        pub(super) item: RefCell<Option<glib::Object>>,
        /// Bumped whenever the picture is chosen anew; a download that ends later is not for it.
        pub(super) load_seq: Cell<u64>,
        pub(super) user_signal_group: OnceCell<glib::SignalGroup>,
        pub(super) chat_signal_group: OnceCell<glib::SignalGroup>,
        #[template_child]
        pub(super) avatar: TemplateChild<adw::Avatar>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Avatar {
        const NAME: &'static str = "ApsisAvatar";
        type Type = super::Avatar;
        type ParentType = adw::Bin;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
            klass.set_css_name("avatar");
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for Avatar {
        fn properties() -> &'static [glib::ParamSpec] {
            static PROPERTIES: OnceLock<Vec<glib::ParamSpec>> = OnceLock::new();
            PROPERTIES.get_or_init(|| {
                vec![
                    glib::ParamSpecObject::builder::<glib::Object>("item")
                        .explicit_notify()
                        .build(),
                    glib::ParamSpecString::builder("custom-text")
                        .explicit_notify()
                        .build(),
                    glib::ParamSpecInt::builder("size")
                        .explicit_notify()
                        .build(),
                ]
            })
        }

        fn set_property(&self, _id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
            let obj = self.obj();

            match pspec.name() {
                "item" => obj.set_item(value.get().unwrap()),
                "custom-text" => obj.set_custom_text(value.get().unwrap()),
                "size" => obj.set_size(value.get().unwrap()),
                _ => unimplemented!(),
            }
        }

        fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            let obj = self.obj();

            match pspec.name() {
                "item" => obj.item().to_value(),
                "custom-text" => obj.custom_text().to_value(),
                "size" => obj.size().to_value(),
                _ => unimplemented!(),
            }
        }

        fn constructed(&self) {
            self.parent_constructed();
            self.obj().create_signal_groups();
        }
    }

    impl WidgetImpl for Avatar {}
    impl BinImpl for Avatar {}
}

glib::wrapper! {
    pub(crate) struct Avatar(ObjectSubclass<imp::Avatar>)
        @extends gtk::Widget, adw::Bin;
}

impl Default for Avatar {
    fn default() -> Self {
        Self::new()
    }
}

impl Avatar {
    pub(crate) fn new() -> Self {
        glib::Object::new()
    }

    fn create_signal_groups(&self) {
        let imp = self.imp();

        let user_signal_group = glib::SignalGroup::new::<model::User>();
        user_signal_group.connect_notify_local(
            Some("type"),
            clone!(#[weak(rename_to = obj)] self, move |_, _| {
                obj.update_display_name();
                obj.update_avatar();
            }),
        );
        user_signal_group.connect_notify_local(
            Some("first-name"),
            clone!(#[weak(rename_to = obj)] self, move |_, _| {
                obj.update_display_name();
            }),
        );
        user_signal_group.connect_notify_local(
            Some("last-name"),
            clone!(#[weak(rename_to = obj)] self, move |_, _| {
                obj.update_display_name();
            }),
        );
        user_signal_group.connect_notify_local(
            Some("avatar"),
            clone!(#[weak(rename_to = obj)] self, move|_, _| {
                obj.update_avatar();
            }),
        );
        imp.user_signal_group.set(user_signal_group).unwrap();

        let chat_signal_group = glib::SignalGroup::new::<model::Chat>();
        chat_signal_group.connect_notify_local(
            Some("title"),
            clone!(#[weak(rename_to = obj)] self, move |_, _| {
                obj.update_display_name()
            }),
        );
        chat_signal_group.connect_notify_local(
            Some("avatar"),
            clone!(#[weak(rename_to = obj)] self, move|_, _| {
                obj.update_avatar();
            }),
        );

        imp.chat_signal_group.set(chat_signal_group).unwrap();
    }

    fn load_image(&self, avatar: Option<model::Avatar>, session: model::ClientStateSession) {
        let Some(avatar) = avatar else {
            return;
        };
        let (file_id, path) = {
            let file = avatar.0.borrow();
            let done = file.local.is_downloading_completed && !file.local.path.is_empty();
            (file.id, done.then(|| file.local.path.clone()))
        };
        // Fails when the file was cleared from the cache since: it is fetched again then.
        if let Some(Ok(texture)) = path.map(|path| utils::texture_from_filename_shared(&path)) {
            self.imp().avatar.set_custom_image(Some(&texture));
            return;
        }

        let seq = self.imp().load_seq.get();
        let obj = self.downgrade();
        utils::spawn(clone!(#[weak] session, async move {
            let file = match session.download_file(file_id).await {
                Ok(file) => file,
                Err(e) => {
                    log::warn!("Failed to download an avatar: {e:?}");
                    return;
                }
            };
            let texture = utils::texture_from_filename_shared(&file.local.path);
            if let Err(e) = &texture {
                log::warn!("Failed to decode downloaded avatar '{}': {e}", file.local.path);
            }
            avatar.0.replace(file);
            // The row may show someone else by now.
            if let Some(obj) = obj.upgrade().filter(|obj| obj.imp().load_seq.get() == seq) {
                obj.imp().avatar.set_custom_image(texture.ok().as_ref());
            }
        }));
    }

    fn update_avatar(&self) {
        let imp = self.imp();

        imp.load_seq.set(imp.load_seq.get().wrapping_add(1));
        imp.avatar.set_custom_image(gdk::Paintable::NONE);
        imp.avatar.set_icon_name(None);
        imp.avatar.set_show_initials(true);

        if let Some(item) = self.item() {
            if let Some(user) = item.downcast_ref::<model::User>() {
                if user.user_type().0 == tdlib::enums::UserType::Deleted {
                    imp.avatar.set_icon_name(Some("ghost-symbolic"));
                    imp.avatar.set_show_initials(false);
                } else {
                    self.load_image(user.avatar(), user.session_());
                }
            } else if let Some(chat) = item.downcast_ref::<model::Chat>() {
                if chat.is_own_chat() {
                    imp.avatar.set_icon_name(Some("user-bookmarks-symbolic"));
                    imp.avatar.set_show_initials(false);
                } else {
                    self.load_image(chat.avatar(), chat.session_());
                }
            }
        }
    }

    fn update_display_name(&self) {
        let imp = self.imp();

        if let Some(item) = self.item() {
            if let Some(user) = item.downcast_ref::<model::User>() {
                imp.avatar
                    .set_text(Some(&strings::user_display_name(user, true)));
            } else if let Some(chat) = item.downcast_ref::<model::Chat>() {
                if chat.is_own_chat() {
                    imp.avatar.set_text(Some("-"));
                } else {
                    imp.avatar.set_text(Some(chat.title().as_ref()));
                };
            }
        }
    }

    pub(crate) fn item(&self) -> Option<glib::Object> {
        self.imp().item.borrow().clone()
    }

    pub(crate) fn set_item(&self, item: Option<glib::Object>) {
        let imp = self.imp();

        imp.chat_signal_group.get().unwrap().set_target(
            item.as_ref()
                .and_then(|item| item.downcast_ref::<model::Chat>()),
        );
        imp.user_signal_group.get().unwrap().set_target(
            item.as_ref()
                .and_then(|item| item.downcast_ref::<model::User>()),
        );

        imp.item.replace(item);

        self.update_display_name();
        self.update_avatar();

        self.notify("item");
    }

    pub(crate) fn custom_text(&self) -> Option<String> {
        self.imp().avatar.text().map(Into::into)
    }

    pub(crate) fn set_custom_text(&self, text: Option<&str>) {
        self.imp().avatar.set_text(text);
        self.notify("custom-text");
    }

    pub(crate) fn size(&self) -> i32 {
        self.imp().avatar.size()
    }

    pub(crate) fn set_size(&self, size: i32) {
        self.imp().avatar.set_size(size);
        self.notify("size");
    }
}
