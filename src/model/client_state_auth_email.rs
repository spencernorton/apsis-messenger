use std::cell::RefCell;

use glib::prelude::*;
use glib::subclass::prelude::*;
use glib::Properties;
use gtk::glib;

use crate::model;

mod imp {
    use super::*;

    #[derive(Debug, Default, Properties)]
    #[properties(wrapper_type = super::ClientStateAuthEmailAddress)]
    pub(crate) struct ClientStateAuthEmailAddress {
        #[property(get, set, construct_only)]
        pub(super) auth: glib::WeakRef<model::ClientStateAuth>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ClientStateAuthEmailAddress {
        const NAME: &'static str = "ClientStateAuthEmailAddress";
        type Type = super::ClientStateAuthEmailAddress;
    }

    impl ObjectImpl for ClientStateAuthEmailAddress {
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

mod imp_code {
    use super::*;

    #[derive(Debug, Default, Properties)]
    #[properties(wrapper_type = super::ClientStateAuthEmailCode)]
    pub(crate) struct ClientStateAuthEmailCode {
        #[property(get, set, construct_only)]
        pub(super) auth: glib::WeakRef<model::ClientStateAuth>,
        #[property(get, set, construct)]
        pub(super) data: RefCell<Option<model::BoxedAuthorizationStateWaitEmailCode>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ClientStateAuthEmailCode {
        const NAME: &'static str = "ClientStateAuthEmailCode";
        type Type = super::ClientStateAuthEmailCode;
    }

    impl ObjectImpl for ClientStateAuthEmailCode {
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
    /// The login step asking for the email address TDLib wants to send a code to.
    pub(crate) struct ClientStateAuthEmailAddress(ObjectSubclass<imp::ClientStateAuthEmailAddress>);
}

impl From<&model::ClientStateAuth> for ClientStateAuthEmailAddress {
    fn from(auth: &model::ClientStateAuth) -> Self {
        glib::Object::builder().property("auth", auth).build()
    }
}

impl ClientStateAuthEmailAddress {
    pub(crate) fn auth_(&self) -> model::ClientStateAuth {
        self.auth().unwrap()
    }

    pub(crate) async fn send_email_address(
        &self,
        email_address: String,
    ) -> Result<(), tdlib::types::Error> {
        let email_address = email_address.trim().to_owned();
        if email_address.is_empty() {
            return Err(tdlib::types::Error {
                code: 400,
                message: "EMAIL_INVALID".into(),
            });
        }

        match tdlib::functions::set_authentication_email_address(
            email_address,
            self.auth_().client_().id(),
        )
        .await
        {
            Ok(()) => Ok(()),
            Err(e) => {
                log::error!("Failed to set the login email address: {e:?}");
                Err(e)
            }
        }
    }
}

glib::wrapper! {
    /// The login step asking for the code TDLib sent to the user's email address.
    pub(crate) struct ClientStateAuthEmailCode(ObjectSubclass<imp_code::ClientStateAuthEmailCode>);
}

impl ClientStateAuthEmailCode {
    pub(crate) fn new(
        auth: &model::ClientStateAuth,
        data: tdlib::types::AuthorizationStateWaitEmailCode,
    ) -> Self {
        glib::Object::builder()
            .property("auth", auth)
            .property("data", model::BoxedAuthorizationStateWaitEmailCode(data))
            .build()
    }

    pub(crate) fn auth_(&self) -> model::ClientStateAuth {
        self.auth().unwrap()
    }

    pub(crate) async fn send_code(&self, code: String) -> Result<(), tdlib::types::Error> {
        match tdlib::functions::check_authentication_email_code(
            tdlib::enums::EmailAddressAuthentication::Code(
                tdlib::types::EmailAddressAuthenticationCode {
                    code: code.trim().to_owned(),
                },
            ),
            self.auth_().client_().id(),
        )
        .await
        {
            Ok(()) => Ok(()),
            Err(e) => {
                log::error!("Failed to check the email login code: {e:?}");
                Err(e)
            }
        }
    }

    pub(crate) async fn resend_code(&self) -> Result<(), tdlib::types::Error> {
        match tdlib::functions::resend_authentication_code(None, self.auth_().client_().id()).await
        {
            Ok(()) => Ok(()),
            Err(e) => {
                log::error!("Failed to resend the email login code: {e:?}");
                Err(e)
            }
        }
    }
}
