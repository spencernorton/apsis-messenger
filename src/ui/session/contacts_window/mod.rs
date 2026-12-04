mod row;

use std::cell::OnceCell;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::OnceLock;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::gettext;
use glib::clone;
use glib::subclass::Signal;
use gtk::gio;
use gtk::glib;
use gtk::CompositeTemplate;

pub(crate) use self::row::Row;
use crate::contacts;
use crate::i18n::gettext_f;
use crate::model;
use crate::strings;
use crate::ui;
use crate::utils;

mod imp {
    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/norvitech/apsis-messenger/ui/session/contacts_window/mod.ui")]

    pub(crate) struct ContactsWindow {
        pub(super) session: OnceCell<ui::Session>,
        pub(super) contacts: RefCell<Option<gio::ListStore>>,
        pub(super) search_text: Rc<RefCell<String>>,
        pub(super) search_filter: RefCell<Option<gtk::CustomFilter>>,
        #[template_child]
        pub(super) sort_model: TemplateChild<gtk::SortListModel>,
        #[template_child]
        pub(super) filter_model: TemplateChild<gtk::FilterListModel>,
        #[template_child]
        pub(super) selection_model: TemplateChild<gtk::SingleSelection>,
        #[template_child]
        pub(super) list_view: TemplateChild<gtk::ListView>,
        #[template_child]
        pub(super) search_entry: TemplateChild<gtk::SearchEntry>,
        #[template_child]
        pub(super) add_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) refresh_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) remove_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) toast_overlay: TemplateChild<adw::ToastOverlay>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ContactsWindow {
        const NAME: &'static str = "ApsisContactsWindow";
        type Type = super::ContactsWindow;
        /// An in-window dialog: it animates in and becomes a bottom sheet on narrow windows.
        type ParentType = adw::Dialog;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
            klass.bind_template_callbacks();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for ContactsWindow {
        fn signals() -> &'static [Signal] {
            static SIGNALS: OnceLock<Vec<Signal>> = OnceLock::new();
            SIGNALS.get_or_init(|| {
                vec![Signal::builder("contact-activated")
                    .param_types([i64::static_type()])
                    .build()]
            })
        }

        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            crate::theme::mark_reading_surface(&*obj);

            let search_text = self.search_text.clone();
            let filter = gtk::CustomFilter::new(move |object| {
                let Some(user) = object.downcast_ref::<model::User>() else {
                    return false;
                };
                let query = search_text.borrow().trim().to_ascii_lowercase();
                if query.is_empty() {
                    return true;
                }
                let name = strings::user_display_name(user, true).to_ascii_lowercase();
                let username = user.username().to_ascii_lowercase();
                let username_at = format!("@{username}");
                let phone = user.phone_number().to_ascii_lowercase();
                let phone_digits: String =
                    phone.chars().filter(|c| c.is_ascii_digit()).collect();
                let query_digits: String =
                    query.chars().filter(|c| c.is_ascii_digit()).collect();
                name.contains(&query)
                    || username.contains(&query)
                    || username_at.contains(&query)
                    || phone.contains(&query)
                    || (!query_digits.is_empty() && phone_digits.contains(&query_digits))
            });
            self.filter_model.set_filter(Some(&filter));
            self.filter_model.set_incremental(true);
            self.sort_model.set_incremental(true);
            self.search_filter.replace(Some(filter));

            self.search_entry.connect_search_changed(clone!(@weak obj => move |entry| {
                let imp = obj.imp();
                *imp.search_text.borrow_mut() = entry.text().to_string();
                let filter = imp.search_filter.borrow().clone();
                if let Some(filter) = filter {
                    filter.changed(gtk::FilterChange::Different);
                }
            }));

            self.add_button
                .connect_clicked(clone!(@weak obj => move |_| {
                    obj.show_add_contact_dialog();
                }));
            self.refresh_button
                .connect_clicked(clone!(@weak obj => move |_| {
                    obj.refresh_contacts();
                }));
            self.remove_button
                .connect_clicked(clone!(@weak obj => move |_| {
                    obj.remove_selected_contact();
                }));
        }
    }

    impl WidgetImpl for ContactsWindow {}
    impl AdwDialogImpl for ContactsWindow {}

    #[gtk::template_callbacks]
    impl ContactsWindow {
        #[template_callback]
        fn list_activate(&self, pos: u32) {
            let obj = self.obj();
            let Some(user) = self
                .list_view
                .model()
                .and_then(|model| model.item(pos))
                .and_downcast::<model::User>()
            else {
                return;
            };

            obj.emit_by_name::<()>("contact-activated", &[&user.id()]);
            obj.close();
        }

        #[template_callback]
        fn user_display_name(user: &model::User) -> String {
            strings::user_display_name(user, true)
        }
    }
}

glib::wrapper! {
    pub(crate) struct ContactsWindow(ObjectSubclass<imp::ContactsWindow>)
        @extends gtk::Widget, adw::Dialog;
}

impl ContactsWindow {
    /// Shown with `present(Some(parent))`.
    pub(crate) fn new(session: ui::Session) -> Self {
        let obj: Self = glib::Object::new();

        obj.imp().session.set(session).unwrap();

        utils::spawn(clone!(@weak obj => async move {
            obj.fetch_contacts().await;
        }));

        obj
    }

    /// The contacts the picker shows, once `getContacts` answered (QA).
    pub(crate) fn loaded_contacts(&self) -> Option<gio::ListStore> {
        self.imp().contacts.borrow().clone()
    }

    fn model_session(&self) -> Option<model::ClientStateSession> {
        self.imp().session.get().and_then(|s| s.model())
    }

    /// Reloads the contact list; false when it could not be loaded.
    async fn fetch_contacts(&self) -> bool {
        let Some(session) = self.model_session() else {
            return false;
        };

        match session.fetch_contacts().await {
            Ok(users) => {
                let list = gio::ListStore::new::<model::User>();
                list.splice(0, 0, &users);

                self.imp().filter_model.set_model(Some(&list));
                self.imp().contacts.replace(Some(list));
                true
            }
            Err(e) => {
                log::warn!("Error fetching contacts: {:?}", e);
                false
            }
        }
    }

    fn refresh_contacts(&self) {
        utils::spawn(clone!(@weak self as obj => async move {
            let ok = obj.fetch_contacts().await;
            obj.imp().toast_overlay.add_toast(adw::Toast::new(&if ok {
                gettext("Contacts refreshed")
            } else {
                gettext("Could not refresh contacts")
            }));
        }));
    }

    fn remove_selected_contact(&self) {
        let imp = self.imp();
        let Some(user) = imp
            .selection_model
            .selected_item()
            .and_downcast::<model::User>()
        else {
            imp.toast_overlay
                .add_toast(adw::Toast::new(&gettext("Select a contact first")));
            return;
        };

        let Some(session) = self.model_session() else {
            return;
        };
        let client_id = session.client_().id();
        let user_id = user.id();
        let user_name = strings::user_display_name(&user, true);

        let dialog = adw::MessageDialog::builder()
            .heading(gettext("Remove Contact?"))
            .body(gettext_f(
                "{name} will be removed from your Telegram contacts.",
                &[("name", &user_name)],
            ))
            .build();
        dialog.set_transient_for(self.host_window().as_ref());
        dialog.add_responses(&[
            ("cancel", &gettext("_Cancel")),
            ("remove", &gettext("_Remove")),
        ]);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        dialog.set_response_appearance("remove", adw::ResponseAppearance::Destructive);

        dialog.choose(
            gio::Cancellable::NONE,
            clone!(@weak self as obj => move |response| {
                if response != "remove" {
                    return;
                }
                utils::spawn(clone!(@weak obj => async move {
                    match tdlib::functions::remove_contacts(vec![user_id], client_id).await {
                        Ok(()) => {
                            if let Some(list) = obj.imp().contacts.borrow().as_ref() {
                                for index in 0..list.n_items() {
                                    let is_target = list
                                        .item(index)
                                        .and_downcast::<model::User>()
                                        .is_some_and(|item| item.id() == user_id);
                                    if is_target {
                                        list.remove(index);
                                        break;
                                    }
                                }
                            }
                            obj.imp()
                                .toast_overlay
                                .add_toast(adw::Toast::new(&gettext("Contact removed")));
                        }
                        Err(e) => {
                            obj.imp().toast_overlay.add_toast(adw::Toast::new(&gettext_f(
                                "Could not remove contact: {error}",
                                &[("error", &e.message)],
                            )));
                        }
                    }
                }));
            }),
        );
    }

    fn show_add_contact_dialog(&self) {
        let Some(session) = self.model_session() else {
            return;
        };
        let client_id = session.client_().id();

        let dialog = adw::Window::builder()
            .title(gettext("Add Contact"))
            .modal(true)
            .default_width(420)
            .build();
        dialog.set_transient_for(self.host_window().as_ref());

        let toast_overlay = adw::ToastOverlay::new();
        let toolbar_view = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();

        let add_content = adw::ButtonContent::builder()
            .icon_name("list-add-symbolic")
            .label(gettext("Add"))
            .build();
        let add_button = gtk::Button::builder().child(&add_content).build();
        add_button.add_css_class("suggested-action");
        header.pack_end(&add_button);
        toolbar_view.add_top_bar(&header);

        let form = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(10)
            .margin_top(12)
            .margin_bottom(16)
            .margin_start(16)
            .margin_end(16)
            .build();

        let group = adw::PreferencesGroup::new();
        let first_row = adw::EntryRow::builder().title(gettext("First Name")).build();
        let last_row = adw::EntryRow::builder().title(gettext("Last Name")).build();
        let phone_row = adw::EntryRow::builder().title(gettext("Phone Number")).build();
        group.add(&first_row);
        group.add(&last_row);
        group.add(&phone_row);
        form.append(&group);

        let import_content = adw::ButtonContent::builder()
            .icon_name("document-open-symbolic")
            .label(gettext("Import .vcf…"))
            .build();
        let import_button = gtk::Button::builder().child(&import_content).build();
        import_button.add_css_class("pill");
        import_button.set_halign(gtk::Align::Start);
        form.append(&import_button);

        toolbar_view.set_content(Some(&form));
        toast_overlay.set_child(Some(&toolbar_view));
        dialog.set_content(Some(&toast_overlay));

        import_button.connect_clicked(clone!(
            @weak dialog,
            @weak toast_overlay,
            @weak first_row,
            @weak last_row,
            @weak phone_row => move |_| {
                utils::spawn(clone!(
                    @weak dialog,
                    @weak toast_overlay,
                    @weak first_row,
                    @weak last_row,
                    @weak phone_row => async move {
                        let file_dialog = gtk::FileDialog::builder()
                            .title(gettext("Import Contact (.vcf)"))
                            .modal(true)
                            .build();
                        let filter = gtk::FileFilter::new();
                        filter.set_name(Some(&gettext("vCard Files")));
                        filter.add_pattern("*.vcf");
                        filter.add_mime_type("text/vcard");
                        filter.add_mime_type("text/x-vcard");
                        let filters = gio::ListStore::new::<gtk::FileFilter>();
                        filters.append(&filter);
                        file_dialog.set_filters(Some(&filters));
                        file_dialog.set_default_filter(Some(&filter));

                        let Ok(file) = file_dialog.open_future(Some(&dialog)).await else {
                            return;
                        };
                        let Some(path) = file.path() else {
                            return;
                        };
                        let parsed_res = gio::spawn_blocking(move || {
                            std::fs::read_to_string(&path)
                                .map_err(|e| e.to_string())
                                .and_then(|text| contacts::parse_vcard(&text))
                        })
                        .await
                        .unwrap_or_else(|_| Err("vCard import worker failed".to_string()));
                        match parsed_res {
                            Ok(parsed) => {
                                first_row.set_text(&parsed.first_name);
                                last_row.set_text(&parsed.last_name);
                                phone_row.set_text(&parsed.phone);
                                toast_overlay.add_toast(adw::Toast::new(&gettext("Contact imported")));
                            }
                            Err(error) => {
                                toast_overlay.add_toast(adw::Toast::new(&gettext_f(
                                    "Could not import contact: {error}",
                                    &[("error", &error)],
                                )));
                            }
                        }
                    }
                ));
            }
        ));

        add_button.connect_clicked(clone!(
            @weak self as obj,
            @weak dialog,
            @weak toast_overlay,
            @weak first_row,
            @weak last_row,
            @weak phone_row => move |_| {
                let first_name = first_row.text().trim().to_string();
                let last_name = last_row.text().trim().to_string();
                let phone_number = phone_row.text().trim().to_string();
                if first_name.is_empty() || phone_number.is_empty() {
                    toast_overlay.add_toast(adw::Toast::new(&gettext(
                        "First name and phone number are required",
                    )));
                    return;
                }

                let contact = tdlib::types::Contact {
                    phone_number,
                    first_name,
                    last_name,
                    vcard: String::new(),
                    user_id: 0,
                };

                dialog.close();
                utils::spawn(clone!(@weak obj => async move {
                    match crate::contacts::add_contact(contact, client_id).await {
                        Ok(_) => {
                            obj.fetch_contacts().await;
                            obj.imp()
                                .toast_overlay
                                .add_toast(adw::Toast::new(&gettext("Contact added")));
                        }
                        Err(e) => {
                            obj.imp().toast_overlay.add_toast(adw::Toast::new(&gettext_f(
                                "Could not add contact: {error}",
                                &[("error", &e.message)],
                            )));
                        }
                    }
                }));
            }
        ));

        let key_controller = gtk::EventControllerKey::new();
        key_controller.connect_key_pressed(clone!(
            @weak dialog => @default-return glib::Propagation::Proceed,
            move |_, key, _, _| {
                if key == gtk::gdk::Key::Escape {
                    dialog.close();
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            }
        ));
        dialog.add_controller(key_controller);
        dialog.present();
        first_row.grab_focus();
    }

    /// Used to pick someone to write to (New Message, New Secret Chat): only the list,
    /// search and refresh; managing contacts stays in the Contacts dialog.
    pub(crate) fn set_picker(&self, title: &str) {
        let imp = self.imp();
        self.set_title(title);
        imp.add_button.set_visible(false);
        imp.remove_button.set_visible(false);
    }

    /// The window this dialog is shown in (nested windows are transient for it).
    fn host_window(&self) -> Option<gtk::Window> {
        self.root().and_downcast::<gtk::Window>()
    }

    pub(crate) fn connect_contact_activated<F: Fn(&Self, i64) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("contact-activated", true, move |values| {
            let obj = values[0].get().unwrap();
            let user_id = values[1].get().unwrap();
            f(obj, user_id);
            None
        })
    }
}
