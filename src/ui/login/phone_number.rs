use std::cell::RefCell;

use futures::future;
use glib::clone;
use glib::subclass::InitializingObject;
use glib::Properties;
use gtk::glib;
use adw::prelude::*;
use gettextrs::gettext;
use gtk::subclass::prelude::*;
use gtk::CompositeTemplate;

use crate::i18n::gettext_f;
use crate::model;
use crate::ui;
use crate::utils;

mod imp {
    use super::*;

    #[derive(Debug, Default, CompositeTemplate, Properties)]
    #[template(resource = "/com/norvitech/apsis-messenger/ui/login/phone_number.ui")]
    #[properties(wrapper_type = super::PhoneNumber)]
    pub(crate) struct PhoneNumber {
        pub(super) abort_handle: RefCell<Option<future::AbortHandle>>,
        #[property(get, set)]
        pub(super) model: glib::WeakRef<model::ClientStateAuthPhoneNumber>,
        #[template_child]
        pub(super) input: TemplateChild<ui::PhoneNumberInput>,
        #[template_child]
        pub(super) next_button_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub(super) qr_code_spinner: TemplateChild<gtk::Spinner>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PhoneNumber {
        const NAME: &'static str = "ApsisLoginPhoneNumber";
        type Type = super::PhoneNumber;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
            klass.bind_template_callbacks();

            klass.install_action_async(
                "login.phone-number.exit",
                None,
                |widget, _, _| async move {
                    widget.exit().await;
                },
            );

            klass.install_action_async(
                "login.phone-number.next",
                None,
                |widget, _, _| async move {
                    widget.next().await;
                },
            );

            klass.install_action_async(
                "login.phone-number.use-qr-code",
                None,
                |widget, _, _| async move {
                    widget.request_qr_code().await;
                },
            );
            klass.install_action(
                "login.phone-number.server-settings",
                None,
                move |widget, _, _| {
                    widget.show_server_settings_dialog();
                },
            );
        }

        fn instance_init(obj: &InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for PhoneNumber {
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
            self.setup_expressions();
        }

        fn dispose(&self) {
            utils::unparent_children(&*self.obj());
        }
    }

    impl WidgetImpl for PhoneNumber {
        fn root(&self) {
            self.parent_root();
            self.obj().focus_input();
        }
    }

    #[gtk::template_callbacks]
    impl PhoneNumber {
        #[template_callback]
        fn on_notify_model(&self) {
            let obj = &*self.obj();

            if let Some(model) = obj.model() {
                obj.action_set_enabled(
                    "login.phone-number.exit",
                    !model
                        .auth_()
                        .client_()
                        .client_manager_()
                        .sessions()
                        .is_empty(),
                );

                utils::spawn(clone!(#[weak] obj, #[weak] model, async move {
                    if let Err(e) = model.load_country_codes().await {
                        utils::show_toast(
                            &obj,
                            gettext_f(
                                "Failed to load country codes: {error}",
                                &[("error", &e.message)],
                            ),
                        );
                    } else if let Some(iso) = model.detected_country_code() {
                        obj.imp().input.apply_detected_country_code(&iso);
                    }
                }));
            }
        }

        #[template_callback]
        fn on_input_activated(&self) {
            self.obj()
                .activate_action("login.phone-number.next", None)
                .unwrap();
        }

        fn setup_expressions(&self) {
            let obj = &*self.obj();

            <Self as ObjectSubclass>::Type::this_expression("model")
                .chain_property::<model::ClientStateAuthPhoneNumber>("country-list")
                .bind(&self.input.get(), "model", Some(obj));
        }
    }
}

glib::wrapper! {
    pub(crate) struct PhoneNumber(ObjectSubclass<imp::PhoneNumber>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl From<&model::ClientStateAuthPhoneNumber> for PhoneNumber {
    fn from(model: &model::ClientStateAuthPhoneNumber) -> Self {
        glib::Object::builder().property("model", model).build()
    }
}

impl PhoneNumber {
    pub(crate) fn model_(&self) -> model::ClientStateAuthPhoneNumber {
        self.model().unwrap()
    }

    pub(crate) async fn exit(&self) {
        self.cancel();
        self.log_out(&self.model_().auth_().client_()).await;
    }

    pub(crate) async fn log_out(&self, client: &model::Client) {
        if let Err(e) = client.log_out().await {
            utils::show_toast(
                self,
                gettext_f("Failed to log out: {error}", &[("error", &e.message)]),
            );
        }
    }

    pub(crate) async fn next(&self) {
        let imp = self.imp();

        let model = self.model_();
        let client = model.auth_().client_();

        self.freeze(false, true);

        let abort_registration = self.setup_abort_handle();
        let result = future::Abortable::new(
            model.send_phone_number(imp.input.text().as_str()),
            abort_registration,
        )
        .await;

        if let Ok(result) = result {
            match result {
                model::SendPhoneNumberResult::AlreadyLoggedIn(client_session) => {
                    utils::ancestor::<_, ui::ClientManagerView>(self)
                        .set_active_client(&client_session.client_());

                    self.log_out(&client).await;
                }
                model::SendPhoneNumberResult::Err(e) => {
                    utils::show_toast(
                        self,
                        gettext_f(
                            "Failed to use phone number: {error}",
                            &[("error", &e.message)],
                        ),
                    );

                    self.focus_input();
                }
                model::SendPhoneNumberResult::Ok => {}
            }
        }

        self.freeze(false, false);
    }

    pub(crate) async fn request_qr_code(&self) {
        self.freeze(true, true);

        let abort_registration = self.setup_abort_handle();
        if let Ok(Err(e)) =
            future::Abortable::new(self.model_().request_qr_code(), abort_registration).await
        {
            utils::show_toast(
                self,
                gettext_f(
                    "Failed to request QR code: {error}",
                    &[("error", &e.message)],
                ),
            );
        }

        self.freeze(true, false);
    }
    pub(crate) fn focus_input(&self) {
        glib::idle_add_local_once(clone!(#[weak(rename_to = obj)] self, move || {
            obj.imp().input.select_number_without_calling_code();
        }));
    }


    fn show_server_settings_dialog(&self) {
        let Some(model) = self.model() else {
            return;
        };
        let client = model.auth_().client_();
        let client_id = client.id();
        let on_test_dc = client.database_info().0.use_test_dc;
        let parent_win = self.root().and_downcast::<gtk::Window>();

        let dialog = adw::Window::builder()
            .title(gettext("Connection & Custom Server"))
            .modal(true)
            .default_width(400)
            .build();
        if let Some(ref w) = parent_win {
            dialog.set_transient_for(Some(w));
        }

        let tv = adw::ToolbarView::new();
        let hb = adw::HeaderBar::new();
        let save_btn = gtk::Button::builder()
            .label(gettext("_Apply Endpoint"))
            .use_underline(true)
            .build();
        save_btn.add_css_class("suggested-action");
        hb.pack_end(&save_btn);
        tv.add_top_bar(&hb);

        let vbox = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .margin_top(12)
            .margin_bottom(16)
            .margin_start(16)
            .margin_end(16)
            .build();

        let dc_label = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .label(if on_test_dc {
                gettext("Current session environment: Telegram Test DC")
            } else {
                gettext("Current session environment: Telegram Production DC")
            })
            .build();
        dc_label.add_css_class("caption");
        dc_label.add_css_class("dim-label");
        vbox.append(&dc_label);

        let group = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .build();
        group.add_css_class("boxed-list");

        let type_model = gtk::StringList::new(&["Direct Connection", "SOCKS5 Proxy / Gateway", "HTTP Proxy", "MTProto Server"]);
        let type_row = adw::ComboRow::builder()
            .title(gettext("Connection Mode"))
            .model(&type_model)
            .selected(1)
            .build();
        let host_row = adw::EntryRow::builder()
            .title(gettext("Server Host or IP"))
            .build();
        let port_row = adw::EntryRow::builder()
            .title(gettext("Port"))
            .text("1080")
            .build();
        let user_row = adw::EntryRow::builder()
            .title(gettext("Username or MTProto Secret"))
            .build();
        let pass_row = adw::PasswordEntryRow::builder()
            .title(gettext("Password (optional)"))
            .build();

        group.append(&type_row);
        group.append(&host_row);
        group.append(&port_row);
        group.append(&user_row);
        group.append(&pass_row);
        vbox.append(&group);

        let switch_dc_btn = gtk::Button::builder()
            .label(if on_test_dc {
                gettext("Switch to Production Server")
            } else {
                gettext("Switch to Telegram Test DC")
            })
            .halign(gtk::Align::Center)
            .build();
        switch_dc_btn.add_css_class("pill");
        switch_dc_btn.connect_clicked(clone!(#[weak(rename_to = obj)] self, #[weak] dialog, move |_| {
            dialog.close();
            let cmv = utils::ancestor::<_, ui::ClientManagerView>(&obj);
            cmv.add_new_client(!on_test_dc);
        }));
        vbox.append(&switch_dc_btn);

        save_btn.connect_clicked(clone!(#[weak(rename_to = obj)] self, #[weak] dialog, #[weak] type_row, #[weak] host_row, #[weak] port_row, #[weak] user_row, #[weak] pass_row, move |_| {
                let mode = type_row.selected();
                if mode == 0 {
                    dialog.close();
                    if crate::connection::kill_switch_enabled() {
                        utils::show_toast(&obj, gettext("Direct isn't allowed while Never connect directly is on"));
                        return;
                    }
                    crate::proxy_manager::note_proxy_selection();
                    utils::spawn(clone!(#[weak] obj, async move {
                        let _ = tdlib::functions::disable_proxy(client_id).await;
                        utils::show_toast(&obj, gettext("Switched login to Direct Connection"));
                    }));
                    return;
                }
                let server = host_row.text().trim().to_string();
                let Ok(port) = port_row.text().trim().parse::<i32>() else {
                    utils::show_toast(&obj, gettext("Invalid server port"));
                    return;
                };
                if server.is_empty() || !(1..=65535).contains(&port) {
                    utils::show_toast(&obj, gettext("Enter a valid server host and port"));
                    return;
                }
                let user_or_secret = user_row.text().trim().to_string();
                let password = pass_row.text().to_string();
                let proxy_type = match mode {
                    2 => tdlib::enums::ProxyType::Http(tdlib::types::ProxyTypeHttp {
                        username: user_or_secret,
                        password,
                        http_only: false,
                    }),
                    3 => tdlib::enums::ProxyType::Mtproto(tdlib::types::ProxyTypeMtproto {
                        secret: user_or_secret,
                    }),
                    _ => tdlib::enums::ProxyType::Socks5(tdlib::types::ProxyTypeSocks5 {
                        username: user_or_secret,
                        password,
                    }),
                };
                dialog.close();
                utils::spawn(clone!(#[weak] obj, async move {
                    match crate::proxy_manager::add_proxy(server.clone(), port, true, proxy_type, client_id).await {
                        Ok(_) => utils::show_toast(&obj, format!("Connected via {server}:{port}")),
                        Err(e) => utils::show_toast(&obj, e.message),
                    }
                }));
            }
        ));

        tv.set_content(Some(&vbox));
        dialog.set_content(Some(&tv));
        let key_ctrl = gtk::EventControllerKey::new();
        key_ctrl.connect_key_pressed(clone!(#[weak] dialog, #[upgrade_or] glib::Propagation::Proceed, move |_, key, _, _| {
            if key == gtk::gdk::Key::Escape {
                dialog.close();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        }));
        dialog.add_controller(key_ctrl);
        dialog.present();
    }

    fn freeze(&self, qr: bool, freeze: bool) {
        let imp = self.imp();

        imp.input.set_sensitive(!freeze);
        imp.next_button_stack
            .set_visible_child_name(if !qr && freeze { "spinner" } else { "label" });
        imp.qr_code_spinner.set_spinning(qr && freeze);

        self.action_set_enabled("login.phone-number.next", !freeze);
        self.action_set_enabled("login.phone-number.use-qr-code", !qr || !freeze);
    }

    fn cancel(&self) {
        if let Some(handle) = &*self.imp().abort_handle.borrow() {
            handle.abort();
        }
    }

    fn setup_abort_handle(&self) -> future::AbortRegistration {
        let (abort_handle, abort_registration) = future::AbortHandle::new_pair();
        if let Some(handle) = self.imp().abort_handle.replace(Some(abort_handle)) {
            handle.abort();
        }

        abort_registration
    }
}
