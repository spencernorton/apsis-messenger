use glib::prelude::*;
use glib::subclass::prelude::*;
use glib::Properties;
use gtk::glib;

use crate::model;

mod imp {
    use super::*;

    #[derive(Debug, Default, Properties)]
    #[properties(wrapper_type = super::ClientStateAuthUnsupported)]
    pub(crate) struct ClientStateAuthUnsupported {
        #[property(get, set, construct_only)]
        pub(super) auth: glib::WeakRef<model::ClientStateAuth>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ClientStateAuthUnsupported {
        const NAME: &'static str = "ClientStateAuthUnsupported";
        type Type = super::ClientStateAuthUnsupported;
    }

    impl ObjectImpl for ClientStateAuthUnsupported {
        fn properties() -> &'static [glib::ParamSpec] {
            Self::derived_properties()
        }
        fn set_property(&self, id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
            self.derived_set_property(id, value, pspec)
        }
        fn property(&self, id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            self.derived_property(id, pspec)
        }
    }
}

glib::wrapper! {
    /// A login step this client cannot complete.
    pub(crate) struct ClientStateAuthUnsupported(ObjectSubclass<imp::ClientStateAuthUnsupported>);
}

impl From<&model::ClientStateAuth> for ClientStateAuthUnsupported {
    fn from(auth: &model::ClientStateAuth) -> Self {
        glib::Object::builder().property("auth", auth).build()
    }
}

impl ClientStateAuthUnsupported {
    pub(crate) fn auth_(&self) -> model::ClientStateAuth {
        self.auth().unwrap()
    }

    /// Abandons this login: logs the client out so the user can start over.
    pub(crate) async fn log_out(&self) -> Result<(), tdlib::types::Error> {
        self.auth_().client_().log_out().await
    }
}
