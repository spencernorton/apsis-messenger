use gettextrs::gettext;
use glib::clone;
use glib::subclass::InitializingObject;
use glib::Properties;
use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::CompositeTemplate;

use crate::i18n::gettext_f;
use crate::model;
use crate::utils;

mod imp {
    use super::*;

    #[derive(Debug, Default, CompositeTemplate, Properties)]
    #[template(resource = "/com/norvitech/apsis-messenger/ui/login/email_address.ui")]
    #[properties(wrapper_type = super::EmailAddress)]
    pub(crate) struct EmailAddress {
        #[property(get, set)]
        pub(super) model: glib::WeakRef<model::ClientStateAuthEmailAddress>,
        #[template_child]
        pub(super) input_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub(super) entry_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub(super) next_button_stack: TemplateChild<gtk::Stack>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for EmailAddress {
        const NAME: &'static str = "ApsisLoginEmailAddress";
        type Type = super::EmailAddress;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
            klass.bind_template_callbacks();

            klass.install_action_async(
                "login.email-address.next",
                None,
                |widget, _, _| async move {
                    widget.next().await;
                },
            );
        }

        fn instance_init(obj: &InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for EmailAddress {
        fn properties() -> &'static [glib::ParamSpec] {
            Self::derived_properties()
        }
        fn set_property(&self, id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
            self.derived_set_property(id, value, pspec)
        }
        fn property(&self, id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            self.derived_property(id, pspec)
        }

        fn constructed(&self) {
            self.parent_constructed();
            self.entry_row
                .update_property(&[gtk::accessible::Property::Label(&gettext(
                    "Email address for the login code",
                ))]);
        }

        fn dispose(&self) {
            if let Some(child) = self.obj().first_child() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for EmailAddress {
        fn root(&self) {
            self.parent_root();
            self.obj().focus_entry_row();
        }
    }

    #[gtk::template_callbacks]
    impl EmailAddress {
        #[template_callback]
        fn on_entry_row_activated(&self) {
            self.obj()
                .activate_action("login.email-address.next", None)
                .unwrap();
        }
    }
}

glib::wrapper! {
    pub(crate) struct EmailAddress(ObjectSubclass<imp::EmailAddress>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl From<&model::ClientStateAuthEmailAddress> for EmailAddress {
    fn from(model: &model::ClientStateAuthEmailAddress) -> Self {
        glib::Object::builder().property("model", model).build()
    }
}

impl EmailAddress {
    pub(crate) async fn next(&self) {
        let Some(model) = self.model() else {
            return;
        };

        self.freeze(true);

        if let Err(e) = model
            .send_email_address(self.imp().entry_row.text().into())
            .await
        {
            utils::show_toast(
                self,
                gettext_f(
                    "Failed to set the email address: {error}",
                    &[("error", &e.message)],
                ),
            );

            self.focus_entry_row();
        }

        self.freeze(false);
    }

    pub(crate) fn focus_entry_row(&self) {
        glib::idle_add_local_once(clone!(#[weak(rename_to = obj)] self, move || {
            obj.imp().entry_row.grab_focus();
        }));
    }

    fn freeze(&self, freeze: bool) {
        let imp = self.imp();

        imp.input_box.set_sensitive(!freeze);
        imp.next_button_stack
            .set_visible_child_name(if freeze { "spinner" } else { "label" });

        self.action_set_enabled("login.email-address.next", !freeze);
    }
}
