use std::cell::RefCell;

use glib::clone;
use glib::Properties;
use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::CompositeTemplate;

use crate::model;
use crate::types::ChatId;
use crate::types::ClientId;
use crate::ui;
use crate::utils;
use crate::APPLICATION_OPTS;

mod imp {
    use super::*;

    #[derive(Debug, Default, Properties, CompositeTemplate)]
    #[properties(wrapper_type = super::ClientManagerView)]
    #[template(resource = "/com/norvitech/apsis-messenger/ui/client_manager_view.ui")]
    pub(crate) struct ClientManagerView {
        pub(super) settings: utils::ApsisSettings,
        #[property(get, nullable)]
        pub(super) client_manager: model::ClientManager,
        /// The client from `client_manager` we currently show to the user
        #[property(get, set = Self::set_active_client, explicit_notify)]
        pub(super) active_client: glib::WeakRef<model::Client>,
        #[property(get)]
        pub(super) last_used_session: RefCell<Option<String>>,
        pub(super) pending_uris: RefCell<Vec<String>>,
        #[template_child]
        pub(super) animated_bin: TemplateChild<ui::AnimatedBin>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ClientManagerView {
        const NAME: &'static str = "ApsisClientManagerView";
        type Type = super::ClientManagerView;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
            klass.bind_template_callbacks();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for ClientManagerView {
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

            let obj = &*self.obj();

            self.client_manager
                .connect_client_removed(clone!(#[weak] obj, move |_, client| {
                    ui::CallWindow::close_for_removed(client);
                    if Some(client) == obj.active_client().as_ref() {
                        if let Some(window) = obj
                            .root()
                            .and_downcast::<gtk::Window>()
                            .and_downcast::<ui::Window>()
                        {
                            window.close_account_windows();
                        }
                        obj.restore_last_session()
                    }
                }));

            self.client_manager
                .connect_client_logged_in(clone!(#[weak] obj, move |_, client| {
                    if Some(client) == obj.active_client().as_ref() {
                        glib::idle_add_local_once(clone!(#[weak] obj, move || {
                            let pending = obj.imp().pending_uris.take();
                            // Through the window, so the passcode lock also holds these.
                            let window = obj
                                .root()
                                .and_downcast::<gtk::Window>()
                                .and_downcast::<ui::Window>();
                            for uri in pending {
                                match &window {
                                    Some(window) => window.open_uri(&uri),
                                    None => obj.open_uri(&uri),
                                }
                            }
                        }));
                    }
                }));

            if self.client_manager.is_started() {
                obj.restore_last_session();
            }
        }

        fn dispose(&self) {
            self.animated_bin.unparent();
        }
    }

    impl WidgetImpl for ClientManagerView {}

    #[gtk::template_callbacks]
    impl ClientManagerView {
        fn set_active_client(&self, client: &model::Client) {
            let obj = &*self.obj();

            let old_active_client = obj.active_client();
            if old_active_client.as_ref() == Some(client) {
                return;
            }

            if let Some(client) = old_active_client {
                client.set_active(false);
                utils::spawn(async move {
                    client.set_online(false).await;
                });
            }

            self.active_client.set(Some(client));
            obj.notify_active_client();
        }

        #[template_callback]
        fn on_notify_active_client(&self) {
            let obj = &*self.obj();

            let client = obj.active_client().unwrap();

            client.set_active(true);
            obj.set_active_client_online();

            if client.is_logged_in() {
                if let Err(e) = self.settings.set_string(
                    "last-used-session",
                    &client.database_info().0.directory_base_name,
                ) {
                    log::warn!("Could not save setting 'last-used-session': {e}");
                }
            }

            self.animated_bin.set_child(&ui::ClientView::from(&client));
        }
    }
}

glib::wrapper! {
    pub(crate) struct ClientManagerView(ObjectSubclass<imp::ClientManagerView>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl ClientManagerView {
    pub(crate) fn start_with_credentials(&self) {
        self.client_manager().ensure_started();
        self.restore_last_session();
    }

    pub(crate) fn add_new_client(&self, use_test_dc: bool) {
        self.set_active_client(self.client_manager().add_new_client(use_test_dc));
    }

    fn restore_last_session(&self) {
        let imp = self.imp();

        let active_client = imp.client_manager.first_client().and_then(|first_client| {
            let directory_base_name = imp.settings.string("last-used-session");
            imp.client_manager
                .client_by_directory_base_name(directory_base_name.as_str())
                .or(Some(first_client))
        });

        match active_client {
            Some(client) => self.set_active_client(&client),
            None => self.add_new_client(APPLICATION_OPTS.get().unwrap().test_dc),
        }
    }

    /// Sets the online status for the active logged in client. This will be called from the
    /// application `Window` when its active state has changed.
    pub(crate) fn set_active_client_online(&self) {
        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            if let Some(client) = obj.active_client() {
                let win = obj.root().and_downcast::<gtk::Window>();
                let locked = win
                    .as_ref()
                    .and_then(|w| w.downcast_ref::<ui::Window>())
                    .is_some_and(ui::Window::is_locked);
                let is_active = win.is_some_and(|w| w.is_active()) && !locked;
                client.set_online(is_active).await;
            }
        }));
    }

    pub(crate) fn select_chat(&self, client_id: ClientId, chat_id: ChatId) {
        if self.active_client().map(|c| c.id()) != Some(client_id) {
            let Some(client) = self.client_manager().client(client_id) else {
                return;
            };
            self.set_active_client(&client);
        }

        if let Some(session) = find_session_for_client(self.upcast_ref(), client_id) {
            session.select_chat(chat_id);
        }
    }

    pub(crate) fn open_uri(&self, uri: &str) {
        if let Some(client) = self.active_client() {
            if let Some(session) = find_session_for_client(self.upcast_ref(), client.id()) {
                session.open_uri(uri);
                return;
            }
        }
        self.imp().pending_uris.borrow_mut().push(uri.to_string());
    }

    #[cfg(feature = "qa")]
    pub(crate) fn qa_take_pending_uris(&self) -> Vec<String> {
        self.imp().pending_uris.take()
    }
}

fn find_session_for_client(widget: &gtk::Widget, client_id: ClientId) -> Option<ui::Session> {
    for child in utils::ChildIter::from(widget) {
        if let Some(session) = child.downcast_ref::<ui::Session>() {
            if session.model().map(|m| m.client_().id()) == Some(client_id) {
                return Some(session.clone());
            }
        }
        if let Some(session) = find_session_for_client(&child, client_id) {
            return Some(session);
        }
    }
    None
}
