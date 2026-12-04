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
    #[template(resource = "/com/norvitech/apsis-messenger/ui/login/unsupported.ui")]
    #[properties(wrapper_type = super::Unsupported)]
    pub(crate) struct Unsupported {
        #[property(get, set)]
        pub(super) model: glib::WeakRef<model::ClientStateAuthUnsupported>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Unsupported {
        const NAME: &'static str = "ApsisLoginUnsupported";
        type Type = super::Unsupported;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();

            klass.install_action_async(
                "login.unsupported.log-out",
                None,
                |widget, _, _| async move {
                    widget.log_out().await;
                },
            );
        }

        fn instance_init(obj: &InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for Unsupported {
        fn properties() -> &'static [glib::ParamSpec] {
            Self::derived_properties()
        }
        fn set_property(&self, id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
            self.derived_set_property(id, value, pspec)
        }
        fn property(&self, id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            self.derived_property(id, pspec)
        }

        fn dispose(&self) {
            if let Some(child) = self.obj().first_child() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for Unsupported {}
}

glib::wrapper! {
    pub(crate) struct Unsupported(ObjectSubclass<imp::Unsupported>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl From<&model::ClientStateAuthUnsupported> for Unsupported {
    fn from(model: &model::ClientStateAuthUnsupported) -> Self {
        glib::Object::builder().property("model", model).build()
    }
}

impl Unsupported {
    async fn log_out(&self) {
        let Some(model) = self.model() else {
            return;
        };

        self.action_set_enabled("login.unsupported.log-out", false);
        if let Err(e) = model.log_out().await {
            utils::show_toast(
                self,
                gettext_f("Failed to log out: {error}", &[("error", &e.message)]),
            );
            self.action_set_enabled("login.unsupported.log-out", true);
        }
        // On success the client is removed once TDLib has closed it.
    }
}
