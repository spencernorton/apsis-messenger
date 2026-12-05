use gettextrs::gettext;
use glib::clone;
use glib::closure;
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
    #[template(resource = "/com/norvitech/apsis-messenger/ui/login/email_code.ui")]
    #[properties(wrapper_type = super::EmailCode)]
    pub(crate) struct EmailCode {
        #[property(get, set)]
        pub(super) model: glib::WeakRef<model::ClientStateAuthEmailCode>,
        #[template_child]
        pub(super) status_page: TemplateChild<adw::StatusPage>,
        #[template_child]
        pub(super) input_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub(super) entry_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub(super) next_button_stack: TemplateChild<gtk::Stack>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for EmailCode {
        const NAME: &'static str = "ApsisLoginEmailCode";
        type Type = super::EmailCode;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
            klass.bind_template_callbacks();

            klass.install_action_async("login.email-code.next", None, |widget, _, _| async move {
                widget.next().await;
            });

            klass.install_action_async(
                "login.email-code.resend",
                None,
                |widget, _, _| async move {
                    widget.resend().await;
                },
            );
        }

        fn instance_init(obj: &InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for EmailCode {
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
                    "Email verification code",
                ))]);
            self.setup_expressions();
        }

        fn dispose(&self) {
            if let Some(child) = self.obj().first_child() {
                child.unparent();
            }
        }
    }

    impl WidgetImpl for EmailCode {
        fn root(&self) {
            self.parent_root();
            self.obj().focus_entry_row();
        }
    }

    #[gtk::template_callbacks]
    impl EmailCode {
        #[template_callback]
        fn on_entry_row_activated(&self) {
            self.obj()
                .activate_action("login.email-code.next", None)
                .unwrap();
        }

        fn setup_expressions(&self) {
            let obj = &*self.obj();

            let model_expr = <Self as ObjectSubclass>::Type::this_expression("model");
            model_expr
                .chain_property::<model::ClientStateAuthEmailCode>("data")
                .chain_closure::<String>(closure!(
                    |_: <Self as ObjectSubclass>::Type,
                     data: Option<model::BoxedAuthorizationStateWaitEmailCode>| {
                        data.map(|data| {
                            gettext_f(
                                "The code was sent to {email}.",
                                &[("email", &data.0.code_info.email_address_pattern)],
                            )
                        })
                        .unwrap_or_default()
                    }
                ))
                .bind(&self.status_page.get(), "description", Some(obj));
        }
    }
}

glib::wrapper! {
    pub(crate) struct EmailCode(ObjectSubclass<imp::EmailCode>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl From<&model::ClientStateAuthEmailCode> for EmailCode {
    fn from(model: &model::ClientStateAuthEmailCode) -> Self {
        glib::Object::builder().property("model", model).build()
    }
}

impl EmailCode {
    pub(crate) async fn next(&self) {
        let Some(model) = self.model() else {
            return;
        };

        self.freeze(true);

        if let Err(e) = model.send_code(self.imp().entry_row.text().into()).await {
            utils::show_toast(
                self,
                gettext_f("Failed to authenticate: {error}", &[("error", &e.message)]),
            );

            self.focus_entry_row();
        }

        self.freeze(false);
    }

    pub(crate) async fn resend(&self) {
        let Some(model) = self.model() else {
            return;
        };

        match model.resend_code().await {
            Ok(()) => utils::show_toast(self, gettext("A new code was sent")),
            Err(e) => utils::show_toast(
                self,
                gettext_f(
                    "Failed to resend auth code: {error}",
                    &[("error", &e.message)],
                ),
            ),
        }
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

        self.action_set_enabled("login.email-code.next", !freeze);
        self.action_set_enabled("login.email-code.resend", !freeze);
    }
}
