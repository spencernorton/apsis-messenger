use std::cell::Cell;
use std::cell::RefCell;
use std::time::Instant;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::gettext;
use glib::clone;
use gtk::gdk;
use gtk::gio;
use gtk::glib;
use gtk::CompositeTemplate;

use crate::config;
use crate::model;
use crate::security;
use crate::strings;
use crate::types::ChatId;
use crate::types::ClientId;
use crate::ui;
use crate::utils;
use crate::Application;
use crate::APPLICATION_OPTS;

mod imp {
    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/norvitech/apsis-messenger/ui/window.ui")]
    pub(crate) struct Window {
        pub(super) settings: utils::PaperPlaneSettings,
        pub(super) is_locked: Cell<bool>,
        /// The last link that arrived while locked; opened after unlock.
        pub(super) held_uri: RefCell<Option<String>>,
        pub(super) last_activity: Cell<Option<Instant>>,
        pub(super) last_sent_online: Cell<Option<bool>>,
        #[template_child]
        pub(super) toast_overlay: TemplateChild<adw::ToastOverlay>,
        #[template_child]
        pub(super) main_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub(super) client_manager_view: TemplateChild<ui::ClientManagerView>,
        #[template_child]
        pub(super) api_open_portal_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) api_id_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub(super) api_hash_row: TemplateChild<adw::PasswordEntryRow>,
        #[template_child]
        pub(super) api_setup_error_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub(super) api_save_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) lock_entry_row: TemplateChild<adw::PasswordEntryRow>,
        #[template_child]
        pub(super) lock_error_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub(super) unlock_button: TemplateChild<gtk::Button>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Window {
        const NAME: &'static str = "PaplWindow";
        type Type = super::Window;
        type ParentType = adw::ApplicationWindow;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
            klass.bind_template_callbacks();

            klass.add_binding_action(
                gdk::Key::l,
                gdk::ModifierType::CONTROL_MASK,
                "win.lock-app",
            );
            klass.install_action("win.lock-app", None, move |widget, _, _| {
                widget.request_manual_lock();
            });
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for Window {
        fn constructed(&self) {
            self.parent_constructed();

            let obj = &*self.obj();
            self.last_activity.set(Some(Instant::now()));

            if self
                .settings
                .settings_schema()
                .is_some_and(|s| s.has_key("run-in-background"))
            {
                self.settings
                    .bind("run-in-background", obj, "hide-on-close")
                    .get_only()
                    .build();
            } else {
                obj.set_hide_on_close(true);
            }

            let client_manager = obj.client_manager_view().client_manager();
            client_manager.connect_update_notification_group(
                clone!(@weak obj => move |_, notification_group, session| {
                    obj.handle_notifications(notification_group, session);
                }),
            );

            for session in client_manager.sessions() {
                obj.watch_session_unread(&session);
            }
            client_manager.connect_client_logged_in(clone!(@weak obj => move |_, client| {
                if let Some(session) = client.state().and_downcast::<model::ClientStateSession>() {
                    obj.watch_session_unread(&session);
                }
                obj.update_launcher_badge();
            }));
            client_manager.connect_client_removed(clone!(@weak obj => move |_, _| {
                obj.update_launcher_badge();
            }));
            obj.update_launcher_badge();

            if config::PROFILE == "Devel" {
                obj.add_css_class("devel");
            }

            if utils::has_setting_key(&self.settings, "norvi-glass") {
                let effective_glass = if self.settings.user_value("norvi-glass").is_some() {
                    self.settings.boolean("norvi-glass")
                } else {
                    self.settings.boolean("norvi-glass") && desktop_glass_available()
                };
                if effective_glass {
                    obj.add_css_class("norvi-glass");
                }
                self.settings.connect_changed(
                    Some("norvi-glass"),
                    clone!(@weak obj => move |s, _| {
                        let enable = if s.user_value("norvi-glass").is_some() {
                            s.boolean("norvi-glass")
                        } else {
                            s.boolean("norvi-glass") && desktop_glass_available()
                        };
                        if enable {
                            obj.add_css_class("norvi-glass");
                        } else {
                            obj.remove_css_class("norvi-glass");
                        }
                    }),
                );
            } else if desktop_glass_available() {
                obj.add_css_class("norvi-glass");
            }

            self.api_open_portal_button
                .connect_clicked(clone!(@weak obj => move |_| {
                    utils::open_external_uri(&obj, "https://my.telegram.org/apps");
                }));
            self.api_save_button
                .connect_clicked(clone!(@weak obj => move |_| {
                    obj.submit_api_setup();
                }));
            self.api_hash_row
                .connect_entry_activated(clone!(@weak obj => move |_| {
                    obj.submit_api_setup();
                }));
            self.api_id_row
                .connect_entry_activated(clone!(@weak obj => move |_| {
                    obj.imp().api_hash_row.grab_focus();
                }));

            self.unlock_button
                .connect_clicked(clone!(@weak obj => move |_| {
                    obj.attempt_unlock();
                }));
            self.lock_entry_row
                .connect_entry_activated(clone!(@weak obj => move |_| {
                    obj.attempt_unlock();
                }));
            self.lock_entry_row.update_property(&[gtk::accessible::Property::Label(
                &gettext("Passcode to unlock Apsis Messenger"),
            )]);
            self.unlock_button.update_property(&[gtk::accessible::Property::Label(
                &gettext("Unlock Apsis Messenger"),
            )]);

            // Track desktop pointer/keyboard/scroll activity for #53 (auto-offline) and #62 (auto-lock)
            let motion_ctrl = gtk::EventControllerMotion::new();
            motion_ctrl.set_propagation_phase(gtk::PropagationPhase::Capture);
            motion_ctrl.connect_motion(clone!(@weak obj => move |_, _, _| {
                obj.note_user_activity();
            }));
            obj.add_controller(motion_ctrl);

            let key_act = gtk::EventControllerKey::new();
            key_act.set_propagation_phase(gtk::PropagationPhase::Capture);
            key_act.connect_key_pressed(clone!(@weak obj => @default-return glib::Propagation::Proceed, move |_, _, _, _| {
                obj.note_user_activity();
                glib::Propagation::Proceed
            }));
            obj.add_controller(key_act);

            let scroll_act = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
            scroll_act.set_propagation_phase(gtk::PropagationPhase::Capture);
            scroll_act.connect_scroll(clone!(@weak obj => @default-return glib::Propagation::Proceed, move |_, _, _| {
                obj.note_user_activity();
                glib::Propagation::Proceed
            }));
            obj.add_controller(scroll_act);

            // Show first-run Telegram API credentials screen when none are configured yet,
            // otherwise engage passcode lock on startup if configured (skipped in QA/smoke).
            let is_isolated_qa = APPLICATION_OPTS
                .get()
                .is_some_and(|o| o.smoke_test || o.qa_sandbox_dir.is_some() || o.showcase_dir.is_some());
            if !is_isolated_qa && !crate::api_credentials::is_configured() {
                self.main_stack.set_visible_child_name("api-setup");
                self.api_id_row.grab_focus();
            } else if !is_isolated_qa && security::is_passcode_configured() {
                obj.engage_lock();
            }

            // Periodic 10-second supervisor for #53 (30s inactivity -> offline) and #62 (idle auto-lock)
            glib::timeout_add_seconds_local(
                10,
                clone!(@weak obj => @default-return glib::ControlFlow::Break, move || {
                    obj.tick_activity_supervisor();
                    glib::ControlFlow::Continue
                }),
            );

            obj.load_window_size();
        }
    }

    impl WidgetImpl for Window {}

    impl WindowImpl for Window {
        fn close_request(&self) -> glib::Propagation {
            if let Err(err) = self.obj().save_window_size() {
                log::warn!("Failed to save window state, {}", &err);
            }

            self.parent_close_request()
        }
    }

    impl ApplicationWindowImpl for Window {}
    impl AdwApplicationWindowImpl for Window {}

    #[gtk::template_callbacks]
    impl Window {
        #[template_callback]
        fn on_key_pressed(
            &self,
            key: gdk::Key,
            _: u32,
            modifier: gdk::ModifierType,
            _: &gtk::EventControllerKey,
        ) -> glib::Propagation {
            if key == gdk::Key::w && modifier == gdk::ModifierType::CONTROL_MASK {
                self.obj().close();
            }

            glib::Propagation::Proceed
        }

        #[template_callback]
        fn on_notify_is_active(&self) {
            let obj = self.obj();
            if obj.is_active() {
                obj.note_user_activity();
            }
            obj.sync_online_presence();
        }
    }
}

glib::wrapper! {
    pub(crate) struct Window(ObjectSubclass<imp::Window>)
        @extends gtk::Widget, gtk::Window, gtk::ApplicationWindow, adw::ApplicationWindow;
}

impl Window {
    pub(crate) fn new(app: &Application) -> Self {
        glib::Object::builder().property("application", app).build()
    }

    /// Reliably restores a hidden (`hide-on-close`) or minimized main window and
    /// raises it to the foreground on both Wayland and X11.
    pub(crate) fn present_and_focus(&self) {
        if !self.is_visible() {
            self.set_visible(true);
        }
        self.unminimize();
        self.present();
    }

    pub(crate) fn is_locked(&self) -> bool {
        self.imp().is_locked.get()
    }

    pub(crate) fn request_manual_lock(&self) {
        if security::is_passcode_configured() {
            self.engage_lock();
        } else {
            self.imp().toast_overlay.add_toast(adw::Toast::new(&gettext(
                "Configure a passcode first in Preferences → Privacy",
            )));
        }
    }

    pub(crate) fn engage_lock(&self) {
        let imp = self.imp();
        if imp.is_locked.replace(true) {
            return;
        }
        imp.lock_entry_row.set_text("");
        imp.lock_error_label.set_visible(false);
        imp.main_stack.set_visible_child_name("locked");
        self.sync_online_presence();
        glib::idle_add_local_once(clone!(@weak self as obj => move || {
            obj.imp().lock_entry_row.grab_focus();
        }));
    }

    pub(crate) fn qa_try_unlock_with(&self, passcode: &str) {
        self.imp().lock_entry_row.set_text(passcode);
        self.attempt_unlock();
    }

    fn attempt_unlock(&self) {
        let imp = self.imp();
        let entered = imp.lock_entry_row.text().to_string();
        let Some(record) = security::configured_passcode_record() else {
            imp.is_locked.set(false);
            imp.main_stack.set_visible_child_name("unlocked");
            self.sync_online_presence();
            self.open_held_uri();
            return;
        };

        if security::verify_passcode(&entered, &record) {
            imp.lock_entry_row.set_text("");
            imp.lock_error_label.set_visible(false);
            imp.is_locked.set(false);
            imp.last_activity.set(Some(Instant::now()));
            imp.main_stack.set_visible_child_name("unlocked");
            self.sync_online_presence();
            self.open_held_uri();
        } else {
            imp.lock_entry_row.set_text("");
            imp.lock_error_label
                .set_label(&gettext("Incorrect passcode — please try again"));
            imp.lock_error_label.set_visible(true);
            imp.lock_entry_row.grab_focus();
        }
    }

    fn note_user_activity(&self) {
        let imp = self.imp();
        imp.last_activity.set(Some(Instant::now()));
        if self.is_active() && !self.is_locked() && imp.last_sent_online.get() != Some(true) {
            self.sync_online_presence();
        }
    }

    fn tick_activity_supervisor(&self) {
        let idle_secs = self
            .imp()
            .last_activity
            .get()
            .map(|t| t.elapsed().as_secs())
            .unwrap_or(0);

        // #62 Auto-lock on idle when configured
        if !self.is_locked() && security::is_passcode_configured() {
            let auto_mins = utils::setting_int("auto-lock-minutes", 0);
            if auto_mins > 0 && idle_secs >= (auto_mins as u64) * 60 {
                self.engage_lock();
                return;
            }
        }

        // #53 Transition status to offline after 30s of pointer/keyboard inactivity
        self.sync_online_presence();
    }

    pub(crate) fn sync_online_presence(&self) {
        let imp = self.imp();
        let idle_secs = imp
            .last_activity
            .get()
            .map(|t| t.elapsed().as_secs())
            .unwrap_or(0);
        let auto_offline = utils::setting_bool("auto-offline-idle", true);
        let ghost = utils::setting_bool("ghost-mode", false);
        let desired_online = self.is_active()
            && !self.is_locked()
            && !ghost
            && (!auto_offline || idle_secs < 30);

        if imp.last_sent_online.get() == Some(desired_online) {
            return;
        }
        imp.last_sent_online.set(Some(desired_online));

        if let Some(client) = self.client_manager_view().active_client() {
            utils::spawn(async move {
                client.set_online(desired_online).await;
            });
        }
    }

    pub(crate) fn select_chat(&self, client_id: ClientId, chat_id: ChatId) {
        self.client_manager_view().select_chat(client_id, chat_id);
    }

    pub(crate) fn mark_chat_read(&self, client_id: ClientId, chat_id: ChatId) {
        if let Some(client) = self.client_manager_view().client_manager().client(client_id) {
            if let Some(session) = client.state().and_downcast::<model::ClientStateSession>() {
                if let Some(chat) = session.try_chat(chat_id) {
                    utils::spawn(async move {
                        if let Err(e) = chat.mark_as_read().await {
                            log::warn!("Failed to mark chat read from notification: {e:?}");
                        }
                    });
                }
            }
        }
    }

    /// Links never act behind the lock: like Telegram Desktop, keep the last one and open
    /// it after unlock, so no join, proxy or Mini App dialog shows over the lock page.
    pub(crate) fn open_uri(&self, uri: &str) {
        let imp = self.imp();
        if self.is_locked() {
            imp.held_uri.replace(Some(uri.to_string()));
            imp.toast_overlay.add_toast(adw::Toast::new(&gettext(
                "Unlock Messenger to open the link",
            )));
            return;
        }
        self.client_manager_view().open_uri(uri);
    }

    fn open_held_uri(&self) {
        if let Some(uri) = self.imp().held_uri.take() {
            self.client_manager_view().open_uri(&uri);
        }
    }

    pub(crate) fn qa_held_uri(&self) -> Option<String> {
        self.imp().held_uri.borrow().clone()
    }

    fn watch_session_unread(&self, session: &model::ClientStateSession) {
        session.main_chat_list().connect_unread_unmuted_message_count_notify(
            clone!(@weak self as obj => move |_| {
                obj.update_launcher_badge();
            }),
        );
    }

    fn update_launcher_badge(&self) {
        let total_unread: i64 = self
            .client_manager_view()
            .client_manager()
            .sessions()
            .iter()
            .map(|s| i64::from(s.main_chat_list().unread_unmuted_message_count().max(0)))
            .sum();

        utils::spawn(async move {
            if let Ok(conn) = gio::bus_get_future(gio::BusType::Session).await {
                let mut props = std::collections::HashMap::<&str, glib::Variant>::new();
                props.insert("count", total_unread.to_variant());
                props.insert("count-visible", (total_unread > 0).to_variant());
                let app_uri = format!("application://{}.desktop", config::APP_ID);
                let params = (app_uri.as_str(), props).to_variant();
                let _ = conn.emit_signal(
                    None,
                    "/com/canonical/unity/launcherentry/messenger",
                    "com.canonical.Unity.LauncherEntry",
                    "Update",
                    Some(&params),
                );
            }
        });
    }

    pub(crate) fn client_manager_view(&self) -> &ui::ClientManagerView {
        &self.imp().client_manager_view
    }

    fn handle_notifications(
        &self,
        notification_group: model::BoxedUpdateNotificationGroup,
        session: &model::ClientStateSession,
    ) {
        let app = self.application().unwrap();

        let Some(chat) = session.try_chat(notification_group.0.chat_id) else {
            return;
        };

        let locked = self.is_locked();

        for notification in notification_group.0.added_notifications {
            let notification_id = notification.id;

            if locked {
                let redacted = gio::Notification::new(&gettext("Messenger"));
                redacted.set_body(Some(&gettext("Locked — unlock Messenger to read message")));
                app.send_notification(Some(&notification_id.to_string()), &redacted);
                continue;
            }

            let notification = match notification.r#type {
                tdlib::enums::NotificationType::NewMessage(data) => {
                    let message = model::Message::new(&chat, data.message);
                    let mut body = strings::message_content(&message);

                    if matches!(chat.chat_type(), model::ChatType::BasicGroup(_))
                        || matches!(chat.chat_type(), model::ChatType::Supergroup(s) if !s.is_channel())
                    {
                        let sender_name = strings::message_sender(&message.sender(), true);
                        body.insert_str(0, &(sender_name + ": "));
                    }

                    let notification = gio::Notification::new(&chat.title());
                    notification.set_body(Some(&body));

                    Some(notification)
                }
                tdlib::enums::NotificationType::NewCall(_) => {
                    let body = gettext("Incoming call");
                    let notification = gio::Notification::new(&chat.title());
                    notification.set_body(Some(&body));

                    Some(notification)
                }
                _ => None,
            };

            if let Some(notification) = notification {
                let target = (session.client_().id(), chat.id()).to_variant();
                notification.set_default_action_and_target_value("app.select-chat", Some(&target));
                notification.add_button_with_target_value(
                    &gettext("Mark as Read"),
                    "app.mark-chat-read",
                    Some(&(session.client_().id(), chat.id(), notification_id).to_variant()),
                );

                if let Some(avatar) = chat.avatar() {
                    let avatar_file = &avatar.0;
                    if avatar_file.local.is_downloading_completed
                        && !avatar_file.local.path.is_empty()
                        && std::path::Path::new(&avatar_file.local.path).exists()
                    {
                        if let Ok(texture) = gdk::Texture::from_filename(&avatar_file.local.path) {
                            notification.set_icon(&texture);
                        }
                        app.send_notification(Some(&notification_id.to_string()), &notification);
                    } else {
                        app.send_notification(Some(&notification_id.to_string()), &notification);

                        let file_id = avatar_file.id;
                        utils::spawn(
                            clone!(@weak session, @weak app => async move {
                                match session.download_file(file_id).await {
                                    Ok(file) => {
                                        if let Ok(texture) =
                                            gdk::Texture::from_filename(&file.local.path)
                                        {
                                            notification.set_icon(&texture);

                                            app.send_notification(
                                                Some(&notification_id.to_string()),
                                                &notification,
                                            );
                                        }
                                    }
                                    Err(e) => {
                                        log::warn!("Failed to download an avatar: {e:?}");
                                    }
                                }
                            }),
                        );
                    }
                } else {
                    app.send_notification(Some(&notification_id.to_string()), &notification);
                }
            }
        }

        for notification_id in notification_group.0.removed_notification_ids {
            app.withdraw_notification(&notification_id.to_string());
        }
    }

    fn save_window_size(&self) -> Result<(), glib::BoolError> {
        let imp = self.imp();

        let (width, height) = self.default_size();
        imp.settings.set_int("window-width", width)?;
        imp.settings.set_int("window-height", height)?;

        imp.settings
            .set_boolean("is-maximized", self.is_maximized())?;

        Ok(())
    }

    fn load_window_size(&self) {
        let imp = self.imp();

        let width = imp.settings.int("window-width");
        let height = imp.settings.int("window-height");
        self.set_default_size(width, height);

        let is_maximized = imp.settings.boolean("is-maximized");
        if is_maximized {
            self.maximize();
        }
    }

    fn submit_api_setup(&self) {
        let imp = self.imp();
        let id_raw = imp.api_id_row.text();
        let hash_raw = imp.api_hash_row.text();

        match crate::api_credentials::validate_credentials(&id_raw, &hash_raw) {
            Ok((id, hash)) => match crate::api_credentials::save_user_credentials(id, &hash) {
                Ok(_) => {
                    imp.api_setup_error_label.set_visible(false);
                    imp.api_id_row.set_text("");
                    imp.api_hash_row.set_text("");
                    imp.client_manager_view.start_with_credentials();
                    imp.main_stack.set_visible_child_name("unlocked");
                    utils::show_toast(self, gettext("Telegram API credentials saved"));
                }
                Err(e) => {
                    imp.api_setup_error_label.set_label(&e);
                    imp.api_setup_error_label.set_visible(true);
                }
            },
            Err(e) => {
                imp.api_setup_error_label.set_label(&e);
                imp.api_setup_error_label.set_visible(true);
            }
        }
    }

    pub(crate) fn qa_show_api_setup(&self, show: bool) {
        self.imp()
            .main_stack
            .set_visible_child_name(if show { "api-setup" } else { "unlocked" });
    }
}

/// Returns true when the desktop provides compositor glass blur (e.g.
/// `norvi-window-glass` or user GTK4 window glass CSS), so stock Ubuntu
/// desktops get crisp opaque Adwaita chrome unless the user explicitly enables glass.
fn desktop_glass_available() -> bool {
    if std::path::Path::new("/usr/lib/x86_64-linux-gnu/norvi-window-glass").is_dir() {
        return true;
    }
    let user_css = glib::user_config_dir().join("gtk-4.0").join("gtk.css");
    if let Ok(text) = std::fs::read_to_string(user_css) {
        if text.contains("window.background.csd") && text.contains("alpha(@window_bg_color") {
            return true;
        }
    }
    false
}
