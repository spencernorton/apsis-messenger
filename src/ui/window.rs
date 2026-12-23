use std::cell::Cell;
use std::cell::RefCell;
use std::collections::HashMap;
use std::collections::HashSet;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::time::Duration;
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
use crate::i18n::gettext_f;
use crate::model;
use crate::security;
use crate::strings;
use crate::types::ChatId;
use crate::types::ClientId;
use crate::ui;
use crate::utils;
use crate::Application;
use crate::APPLICATION_OPTS;

/// Whether the passcode lock is engaged. Mirrors `Window::is_locked` for code that has no
/// window at hand (notifications built by the session model).
static APP_LOCKED: AtomicBool = AtomicBool::new(false);

/// Whether the passcode lock is engaged.
pub(crate) fn app_is_locked() -> bool {
    APP_LOCKED.load(Ordering::Relaxed)
}

/// How long unlock attempts are refused after `failed` wrong passcodes in a row:
/// nothing for the first two, then 5 s doubling up to 15 minutes.
fn unlock_backoff(failed: u32) -> Duration {
    if failed < 3 {
        return Duration::ZERO;
    }
    Duration::from_secs((5u64 << (failed - 3).min(8)).min(15 * 60))
}

/// The desktop notification id of a TDLib notification. Notification ids count per
/// account, so the account is part of it.
fn notification_key(database_directory: &str, notification_id: i32) -> String {
    format!("{database_directory}-{notification_id}")
}

/// The desktop notification id older versions used: the bare TDLib notification id.
/// Such notifications may still be on the desktop after an upgrade.
fn legacy_notification_key(notification_id: i32) -> String {
    notification_id.to_string()
}

/// Whether `idle_micros` of inactivity has reached the auto-lock timeout of
/// `auto_lock_minutes` (0 or less: never).
fn auto_lock_due(idle_micros: i64, auto_lock_minutes: i64) -> bool {
    auto_lock_minutes > 0
        && idle_micros >= auto_lock_minutes.saturating_mul(60).saturating_mul(1_000_000)
}

/// How long the window stays hidden before freed memory is returned to the system.
const HIDDEN_TRIM_DELAY_SECS: u32 = 30;
/// Interval of further trims while the window stays hidden.
const HIDDEN_TRIM_REPEAT_SECS: u32 = 300;

/// Activity this soon after the previous one only refreshes the activity time.
const ACTIVITY_COALESCE_MICROS: i64 = 1_000_000;

/// Whether activity at `now` follows the previous activity (at `last`) closely enough to skip
/// the lock and presence checks. A clock that went backwards does not count as close.
fn activity_coalesced(now: i64, last: i64) -> bool {
    (0..ACTIVITY_COALESCE_MICROS).contains(&now.saturating_sub(last))
}

thread_local! {
    /// Desktop notification ids of incoming calls that are ringing. The session model sends
    /// them, so the window cannot see them in `shown_notifications`; the lock replaces them.
    static CALL_NOTIFICATIONS: RefCell<HashSet<String>> = RefCell::new(HashSet::new());
}

/// Remembers a ringing call's notification so that locking can redact it.
pub(crate) fn track_call_notification(id: &str) {
    CALL_NOTIFICATIONS.with(|set| {
        set.borrow_mut().insert(id.to_owned());
    });
}

/// Forgets a call notification that was withdrawn.
pub(crate) fn untrack_call_notification(id: &str) {
    CALL_NOTIFICATIONS.with(|set| {
        set.borrow_mut().remove(id);
    });
}

mod imp {
    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/norvitech/apsis-messenger/ui/window.ui")]
    pub(crate) struct Window {
        pub(super) settings: utils::ApsisSettings,
        pub(super) is_locked: Cell<bool>,
        /// The last link that arrived while locked; opened after unlock.
        pub(super) held_uri: RefCell<Option<String>>,
        /// Wall-clock time (microseconds, `glib::real_time`) of the last activity in any of
        /// our windows. Wall-clock, unlike a monotonic clock, keeps running while suspended.
        pub(super) last_activity: Cell<i64>,
        /// The online state last sent for each client.
        pub(super) last_sent_online: RefCell<HashMap<ClientId, bool>>,
        /// Wrong passcodes in a row, and until when attempts are refused.
        pub(super) failed_unlocks: Cell<u32>,
        pub(super) unlock_refused_until: Cell<Option<Instant>>,
        /// Desktop notifications shown and not yet removed, by `notification_key`.
        pub(super) shown_notifications: RefCell<HashSet<String>>,
        /// Windows hidden by the lock; shown again on unlock.
        pub(super) hidden_by_lock: RefCell<Vec<glib::WeakRef<gtk::Window>>>,
        /// Pending return of freed memory once the window has stayed hidden (`trim_when_hidden`).
        pub(super) trim_timer: RefCell<Option<glib::SourceId>>,
        /// The unread count last sent to the launcher.
        pub(super) last_badge: Cell<Option<i64>>,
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
        const NAME: &'static str = "ApsisWindow";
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
            self.last_activity.set(glib::real_time());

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
            obj.connect_visible_notify(|obj| obj.trim_when_hidden(HIDDEN_TRIM_DELAY_SECS));
            // A `--background` start never shows the window, so no visibility change starts it.
            obj.trim_when_hidden(HIDDEN_TRIM_DELAY_SECS);

            let client_manager = obj.client_manager_view().client_manager();
            client_manager.connect_update_notification_group(
                clone!(#[weak] obj, move |_, notification_group, session| {
                    obj.handle_notifications(notification_group, session);
                }),
            );

            client_manager.connect_active_notifications(
                clone!(#[weak] obj, move |_, notification_ids, session| {
                    obj.handle_active_notifications(notification_ids, session);
                }),
            );

            for session in client_manager.sessions() {
                obj.watch_session_unread(&session);
            }
            client_manager.connect_client_logged_in(clone!(#[weak] obj, move |_, client| {
                if let Some(session) = client.state().and_downcast::<model::ClientStateSession>() {
                    obj.watch_session_unread(&session);
                }
                obj.update_launcher_badge();
            }));
            client_manager.connect_client_removed(clone!(#[weak] obj, move |_, _| {
                obj.update_launcher_badge();
            }));
            obj.update_launcher_badge();

            // The online state is per client: re-send it after switching accounts.
            obj.client_manager_view()
                .connect_active_client_notify(clone!(#[weak] obj, move |_| {
                    obj.imp().last_sent_online.borrow_mut().clear();
                    obj.sync_online_presence();
                }));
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
                    clone!(#[weak] obj, move |s, _| {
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
                .connect_clicked(clone!(#[weak] obj, move |_| {
                    utils::open_external_uri(&obj, "https://my.telegram.org/apps");
                }));
            self.api_save_button
                .connect_clicked(clone!(#[weak] obj, move |_| {
                    obj.submit_api_setup();
                }));
            self.api_hash_row
                .connect_entry_activated(clone!(#[weak] obj, move |_| {
                    obj.submit_api_setup();
                }));
            self.api_id_row
                .connect_entry_activated(clone!(#[weak] obj, move |_| {
                    obj.imp().api_hash_row.grab_focus();
                }));

            self.unlock_button
                .connect_clicked(clone!(#[weak] obj, move |_| {
                    obj.attempt_unlock();
                }));
            self.lock_entry_row
                .connect_entry_activated(clone!(#[weak] obj, move |_| {
                    obj.attempt_unlock();
                }));
            self.lock_entry_row.update_property(&[gtk::accessible::Property::Label(
                &gettext("Passcode to unlock Apsis Messenger"),
            )]);
            self.unlock_button.update_property(&[gtk::accessible::Property::Label(
                &gettext("Unlock Apsis Messenger"),
            )]);

            // Track desktop pointer/keyboard/scroll activity for #53 (auto-offline) and #62
            // (auto-lock), in every window of the application.
            obj.watch_activity(obj.upcast_ref::<gtk::Window>());
            obj.watch_toplevels();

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
                clone!(#[weak] obj, #[upgrade_or] glib::ControlFlow::Break, move || {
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
            let obj = self.obj();
            if let Err(err) = obj.save_window_size() {
                log::warn!("Failed to save window state, {}", &err);
            }

            // Without run-in-background, closing the window ends the application: take the
            // same road as Quit so TDLib is shut down properly first.
            if !obj.hides_on_close() {
                if let Some(app) = obj.application().and_downcast::<Application>() {
                    if !app.is_quitting() {
                        app.activate_action("quit", None);
                        return glib::Propagation::Stop;
                    }
                }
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
            self.show_toast(&gettext("Configure a passcode first in Preferences → Privacy"));
        }
    }

    pub(crate) fn show_toast(&self, title: &str) {
        self.imp().toast_overlay.add_toast(utils::toast(title));
    }

    pub(crate) fn engage_lock(&self) {
        let imp = self.imp();
        if imp.is_locked.replace(true) {
            return;
        }
        APP_LOCKED.store(true, Ordering::Relaxed);
        crate::ai_local::clear_transcripts();
        imp.lock_entry_row.set_text("");
        imp.lock_error_label.set_visible(false);
        // No crossfade: it stops with the window's frames, and until it ends the chat stays
        // mapped, with a recording that runs in it.
        imp.main_stack
            .set_visible_child_full("locked", gtk::StackTransitionType::None);
        utils::pause_audible();
        self.hide_other_windows();
        self.close_embedded_dialogs();
        self.withdraw_shown_notifications();
        self.sync_online_presence();
        glib::idle_add_local_once(clone!(#[weak(rename_to = obj)] self, move || {
            obj.imp().lock_entry_row.grab_focus();
        }));
    }

    /// Leaves the locked state (after a correct passcode, or when none is set any more).
    fn release_lock(&self) {
        let imp = self.imp();
        imp.lock_entry_row.set_text("");
        imp.lock_error_label.set_visible(false);
        imp.is_locked.set(false);
        APP_LOCKED.store(false, Ordering::Relaxed);
        imp.failed_unlocks.set(0);
        imp.unlock_refused_until.set(None);
        security::clear_unlock_throttle();
        imp.last_activity.set(glib::real_time());
        imp.main_stack.set_visible_child_name(if crate::api_credentials::is_configured() {
            "unlocked"
        } else {
            "api-setup"
        });
        self.show_windows_hidden_by_lock();
        self.sync_online_presence();
        self.open_held_uri();
    }

    /// Shows `window` when the lock is released instead of now (a window that would
    /// otherwise appear over the lock, such as an incoming call's).
    pub(crate) fn hold_until_unlock(&self, window: &gtk::Window) {
        let mut hidden = self.imp().hidden_by_lock.borrow_mut();
        if !hidden.iter().any(|held| held.upgrade().as_ref() == Some(window)) {
            hidden.push(window.downgrade());
        }
    }

    /// Hides every window but this one, so nothing of the session stays visible
    /// (media viewer, chat info, stories, calls, contacts, preferences, mini apps).
    fn hide_other_windows(&self) {
        let mut hidden = self.imp().hidden_by_lock.borrow_mut();
        hidden.clear();
        for window in self.other_toplevels() {
            if window.is_visible() {
                hidden.push(window.downgrade());
                window.set_visible(false);
            }
        }
    }

    /// Closes the dialogs presented over this window (contacts, confirmations, pickers):
    /// they sit above the page stack and would stay usable behind the lock.
    fn close_embedded_dialogs(&self) {
        let dialogs = self.dialogs();
        let open: Vec<adw::Dialog> = (0..dialogs.n_items())
            .filter_map(|index| dialogs.item(index).and_downcast::<adw::Dialog>())
            .collect();
        for dialog in open {
            dialog.force_close();
        }
    }

    /// Closes what is still open of the account on screen when that account ends: its data is
    /// gone. Calls end on their own.
    pub(crate) fn close_account_windows(&self) {
        self.close_embedded_dialogs();
        for window in self.other_toplevels() {
            if !window.is::<ui::CallWindow>() {
                window.close();
            }
        }
    }

    fn show_windows_hidden_by_lock(&self) {
        let hidden = self.imp().hidden_by_lock.take();
        // A window closed meanwhile (a call that ended) is no longer a toplevel: not revived.
        let open = gtk::Window::list_toplevels();
        for window in hidden.into_iter().filter_map(|weak| weak.upgrade()) {
            if open.iter().any(|toplevel| toplevel == window.upcast_ref::<gtk::Widget>()) {
                window.present();
            }
        }
    }

    fn other_toplevels(&self) -> Vec<gtk::Window> {
        gtk::Window::list_toplevels()
            .into_iter()
            .filter_map(|toplevel| toplevel.downcast::<gtk::Window>().ok())
            .filter(|window| window != self.upcast_ref::<gtk::Window>())
            .collect()
    }

    /// Keeps windows from showing while the lock is engaged: a window opened by an
    /// event (a call, a story) is hidden as soon as it appears. Also tracks activity in
    /// each window.
    fn watch_toplevels(&self) {
        // A dialog presented over this window while locked is closed at once.
        self.dialogs().connect_items_changed(clone!(#[weak(rename_to = obj)] self, move |_, _, _, added| {
            if added > 0 && obj.is_locked() {
                glib::idle_add_local_once(clone!(#[weak] obj, move || {
                    if obj.is_locked() {
                        obj.close_embedded_dialogs();
                    }
                }));
            }
        }));
        let toplevels = gtk::Window::toplevels();
        let watch = clone!(#[weak(rename_to = obj)] self, move |window: &gtk::Window| {
            if window == obj.upcast_ref::<gtk::Window>() {
                return;
            }
            obj.watch_activity(window);
            window.connect_map(clone!(#[weak] obj, move |window| {
                if obj.is_locked() {
                    let window = window.clone();
                    glib::idle_add_local_once(clone!(#[weak] obj, move || {
                        if app_is_locked() {
                            window.set_visible(false);
                            // Back on unlock, like the windows the lock hid.
                            obj.hold_until_unlock(&window);
                        }
                    }));
                }
            }));
        });
        for toplevel in self.other_toplevels() {
            watch(&toplevel);
        }
        toplevels.connect_items_changed(move |toplevels, position, _, added| {
            for index in position..position + added {
                if let Some(window) = toplevels.item(index).and_downcast::<gtk::Window>() {
                    watch(&window);
                }
            }
        });
    }

    /// Records pointer, keyboard and scroll activity in `window` (see `note_user_activity`).
    fn watch_activity(&self, window: &gtk::Window) {
        let motion_ctrl = gtk::EventControllerMotion::new();
        motion_ctrl.set_propagation_phase(gtk::PropagationPhase::Capture);
        motion_ctrl.connect_motion(clone!(#[weak(rename_to = obj)] self, move |_, _, _| {
            obj.note_user_activity();
        }));
        window.add_controller(motion_ctrl);

        let key_act = gtk::EventControllerKey::new();
        key_act.set_propagation_phase(gtk::PropagationPhase::Capture);
        key_act.connect_key_pressed(clone!(#[weak(rename_to = obj)] self, #[upgrade_or] glib::Propagation::Proceed, move |_, _, _, _| {
            obj.note_user_activity();
            glib::Propagation::Proceed
        }));
        window.add_controller(key_act);

        let scroll_act = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
        scroll_act.set_propagation_phase(gtk::PropagationPhase::Capture);
        scroll_act.connect_scroll(clone!(#[weak(rename_to = obj)] self, #[upgrade_or] glib::Propagation::Proceed, move |_, _, _| {
            obj.note_user_activity();
            glib::Propagation::Proceed
        }));
        window.add_controller(scroll_act);

        window.connect_is_active_notify(clone!(#[weak(rename_to = obj)] self, move |window| {
            if window.is_active() {
                obj.note_user_activity();
            }
            obj.sync_online_presence();
        }));
    }

    /// Whether any window of the application has the focus.
    fn any_window_active(&self) -> bool {
        self.is_active() || self.other_toplevels().iter().any(|window| window.is_active())
    }

    /// Removes the desktop notifications shown so far: their text must not stay on the
    /// desktop behind the lock.
    fn withdraw_shown_notifications(&self) {
        let Some(app) = self.application() else {
            return;
        };
        for key in self.imp().shown_notifications.take() {
            app.withdraw_notification(&key);
        }
        // Ringing calls: replace the caller's name with a redacted notification.
        let calls: Vec<String> = CALL_NOTIFICATIONS.with(|set| set.borrow().iter().cloned().collect());
        for key in calls {
            let redacted = gio::Notification::new(&gettext("Incoming Call"));
            redacted.set_body(Some(&gettext(
                "Locked — unlock Apsis Messenger to see who is calling",
            )));
            redacted.set_priority(gio::NotificationPriority::Urgent);
            app.send_notification(Some(&key), &redacted);
        }
    }

    #[cfg(feature = "qa")]
    pub(crate) fn qa_try_unlock_with(&self, passcode: &str) {
        self.imp().lock_entry_row.set_text(passcode);
        self.attempt_unlock();
    }

    fn attempt_unlock(&self) {
        let imp = self.imp();

        // Failures and a refusal from before a restart still count.
        let mut stored = security::load_unlock_throttle();
        let now_secs = glib::real_time() / 1_000_000;
        // A deadline further away than the longest refusal (the clock went back) is cut once
        // and written back, so it cannot keep pushing the refusal out on every attempt.
        if stored.refused_until.saturating_sub(now_secs) > security::MAX_UNLOCK_REFUSAL_SECS {
            stored.refused_until = now_secs + security::MAX_UNLOCK_REFUSAL_SECS;
            security::store_unlock_throttle(&stored);
        }
        if stored.failed > imp.failed_unlocks.get() {
            imp.failed_unlocks.set(stored.failed);
        }
        let stored_remaining = stored.remaining_secs(now_secs);
        if stored_remaining > 0 {
            let until = Instant::now() + Duration::from_secs(stored_remaining as u64);
            if imp.unlock_refused_until.get().map_or(true, |current| current < until) {
                imp.unlock_refused_until.set(Some(until));
            }
        }

        if let Some(until) = imp.unlock_refused_until.get() {
            let remaining = until.saturating_duration_since(Instant::now());
            if !remaining.is_zero() {
                imp.lock_entry_row.set_text("");
                imp.lock_error_label.set_label(&gettext_f(
                    "Too many attempts — try again in {seconds} s",
                    &[("seconds", &(remaining.as_secs() + 1).to_string())],
                ));
                imp.lock_error_label.set_visible(true);
                return;
            }
        }

        let entered = imp.lock_entry_row.text().to_string();
        let Some(record) = security::configured_passcode_record() else {
            self.release_lock();
            return;
        };

        if security::verify_passcode(&entered, &record) {
            self.release_lock();
        } else {
            let failed = imp.failed_unlocks.get().saturating_add(1);
            imp.failed_unlocks.set(failed);
            let delay = unlock_backoff(failed);
            imp.unlock_refused_until
                .set((!delay.is_zero()).then(|| Instant::now() + delay));
            security::store_unlock_throttle(&security::UnlockThrottle {
                failed,
                refused_until: now_secs.saturating_add(delay.as_secs() as i64),
            });

            imp.lock_entry_row.set_text("");
            imp.lock_error_label
                .set_label(&gettext("Incorrect passcode — please try again"));
            imp.lock_error_label.set_visible(true);
            imp.lock_entry_row.grab_focus();
        }
    }

    /// Engages the lock when the inactivity deadline has passed. Returns whether it did.
    /// Must run before `last_activity` is refreshed: input after a long suspend would
    /// otherwise erase an expired deadline.
    fn lock_if_idle_too_long(&self) -> bool {
        if self.is_locked() || !security::is_passcode_configured() {
            return false;
        }
        let idle_micros = glib::real_time().saturating_sub(self.imp().last_activity.get());
        if auto_lock_due(idle_micros, utils::setting_int("auto-lock-minutes", 0) as i64) {
            self.engage_lock();
            return true;
        }
        false
    }

    fn note_user_activity(&self) {
        let imp = self.imp();
        // Pointer motion arrives hundreds of times a second. Within a second of the last
        // activity no deadline can have passed (auto-lock counts whole minutes, presence
        // 30 seconds) and presence was settled by that activity, so only the time moves.
        let now = glib::real_time();
        if activity_coalesced(now, imp.last_activity.get()) {
            imp.last_activity.set(now);
            return;
        }
        if self.lock_if_idle_too_long() {
            return;
        }
        imp.last_activity.set(now);
        if self.any_window_active() && !self.is_locked() && !self.last_sent_online_is(true) {
            self.sync_online_presence();
        }
    }

    /// Once the window has stayed hidden for a while (running in the background), returns
    /// the memory its chats and pictures freed to the system. The allocator keeps freed
    /// pages for reuse; nothing in use is touched, and showing the window cancels it.
    /// Repeats while hidden: TDLib and the network threads keep allocating in the background.
    fn trim_when_hidden(&self, delay_secs: u32) {
        if let Some(source) = self.imp().trim_timer.take() {
            source.remove();
        }
        if self.is_visible() {
            return;
        }
        let source = glib::timeout_add_seconds_local_once(
            delay_secs,
            clone!(#[weak(rename_to = obj)] self, move || {
                obj.imp().trim_timer.take();
                if obj.is_visible() {
                    return;
                }
                // malloc_trim walks every arena under its lock: off the main thread.
                let _ = std::thread::Builder::new()
                    .name("messenger-trim".into())
                    .spawn(|| {
                        // SAFETY: malloc_trim only returns free heap pages to the kernel.
                        unsafe { libc::malloc_trim(0) };
                    });
                obj.trim_when_hidden(HIDDEN_TRIM_REPEAT_SECS);
            }),
        );
        self.imp().trim_timer.replace(Some(source));
    }

    /// Seconds since the last activity; suspend time counts.
    fn idle_secs(&self) -> u64 {
        let idle_micros = glib::real_time().saturating_sub(self.imp().last_activity.get());
        (idle_micros.max(0) / 1_000_000) as u64
    }

    fn last_sent_online_is(&self, online: bool) -> bool {
        let Some(client) = self.client_manager_view().active_client() else {
            return false;
        };
        self.imp().last_sent_online.borrow().get(&client.id()) == Some(&online)
    }

    fn tick_activity_supervisor(&self) {
        // #62 Auto-lock on idle when configured
        if self.lock_if_idle_too_long() {
            return;
        }

        // #53 Transition status to offline after 30s of pointer/keyboard inactivity
        self.sync_online_presence();
    }

    pub(crate) fn sync_online_presence(&self) {
        let imp = self.imp();
        let idle_secs = self.idle_secs();
        let auto_offline = utils::setting_bool("auto-offline-idle", true);
        let desired_online = self.any_window_active()
            && !self.is_locked()
            && (!auto_offline || idle_secs < 30);

        let Some(client) = self.client_manager_view().active_client() else {
            return;
        };
        if imp.last_sent_online.borrow().get(&client.id()) == Some(&desired_online) {
            return;
        }
        imp.last_sent_online
            .borrow_mut()
            .insert(client.id(), desired_online);

        utils::spawn(async move {
            client.set_online(desired_online).await;
        });
    }

    pub(crate) fn select_chat(&self, client_id: ClientId, chat_id: ChatId) {
        self.client_manager_view().select_chat(client_id, chat_id);
    }

    /// Handles the notification button "Mark as Read". Does nothing while locked: it would
    /// act on the account without the passcode.
    pub(crate) fn handle_mark_read_action(
        &self,
        client_id: ClientId,
        chat_id: ChatId,
        notification_id: i32,
    ) {
        if self.is_locked() {
            return;
        }
        self.withdraw_notification_of(client_id, notification_id);
        self.mark_chat_read(client_id, chat_id);
    }

    fn withdraw_notification_of(&self, client_id: ClientId, notification_id: i32) {
        let Some(client) = self.client_manager_view().client_manager().client(client_id) else {
            return;
        };
        let key = notification_key(&client.database_info().0.directory_base_name, notification_id);
        self.imp().shown_notifications.borrow_mut().remove(&key);
        if let Some(app) = self.application() {
            app.withdraw_notification(&key);
        }
    }

    pub(crate) fn mark_chat_read(&self, client_id: ClientId, chat_id: ChatId) {
        if self.is_locked() {
            return;
        }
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
            self.show_toast(&gettext("Unlock Messenger to open the link"));
            return;
        }
        self.client_manager_view().open_uri(uri);
    }

    fn open_held_uri(&self) {
        if let Some(uri) = self.imp().held_uri.take() {
            self.client_manager_view().open_uri(&uri);
        }
    }

    #[cfg(feature = "qa")]
    pub(crate) fn qa_held_uri(&self) -> Option<String> {
        self.imp().held_uri.borrow().clone()
    }

    fn watch_session_unread(&self, session: &model::ClientStateSession) {
        session.main_chat_list().connect_unread_unmuted_message_count_notify(
            clone!(#[weak(rename_to = obj)] self, move |_| {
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
        // The count is notified for every unread update, also when the total stays the
        // same; the dock only needs to hear about a change.
        if self.imp().last_badge.replace(Some(total_unread)) == Some(total_unread) {
            return;
        }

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
        let Some(app) = self.application() else {
            return;
        };

        let Some(chat) = session.try_chat(notification_group.0.chat_id) else {
            return;
        };

        let locked = self.is_locked();
        let database_directory = session.client_().database_info().0.directory_base_name;

        for notification in notification_group.0.added_notifications {
            let notification_id = notification.id;
            let key = notification_key(&database_directory, notification_id);

            if locked {
                let redacted = gio::Notification::new(&gettext("Apsis Messenger"));
                let body = if matches!(notification.r#type, tdlib::enums::NotificationType::NewCall(_)) {
                    gettext("Incoming call — unlock Apsis Messenger to answer")
                } else {
                    gettext("Locked — unlock Apsis Messenger to read the message")
                };
                redacted.set_body(Some(&body));
                self.imp().shown_notifications.borrow_mut().insert(key.clone());
                app.send_notification(Some(&key), &redacted);
                continue;
            }

            let notification = match notification.r#type {
                tdlib::enums::NotificationType::NewMessage(data) => {
                    let show_preview = data.show_preview;
                    let message = model::Message::new(&chat, data.message);
                    // The notification daemon keeps what it is given: a secret chat's
                    // decrypted text, or a message meant to vanish, is not handed to it.
                    let mut body = if !show_preview
                        || crate::secret_chat::is_secret_chat(&chat)
                        || message.has_timed_self_destruct()
                    {
                        gettext("New message")
                    } else {
                        strings::message_content(&message)
                    };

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

                self.imp().shown_notifications.borrow_mut().insert(key.clone());

                if let Some(avatar) = chat.avatar() {
                    let avatar_file = avatar.0.borrow().clone();
                    if avatar_file.local.is_downloading_completed
                        && !avatar_file.local.path.is_empty()
                        && std::path::Path::new(&avatar_file.local.path).exists()
                    {
                        if let Ok(texture) = utils::texture_from_filename_shared(&avatar_file.local.path) {
                            notification.set_icon(&texture);
                        }
                        app.send_notification(Some(&key), &notification);
                    } else {
                        app.send_notification(Some(&key), &notification);

                        let file_id = avatar_file.id;
                        utils::spawn(
                            clone!(#[weak] session, #[weak] app, #[weak(rename_to = obj)] self, async move {
                                match session.download_file(file_id).await {
                                    Ok(file) => {
                                        // The lock may have engaged, or the notification been
                                        // removed, while the avatar was downloading: do not
                                        // bring its text back.
                                        if app_is_locked()
                                            || !obj.imp().shown_notifications.borrow().contains(&key)
                                        {
                                            return;
                                        }
                                        if let Ok(texture) =
                                            utils::texture_from_filename_shared(&file.local.path)
                                        {
                                            notification.set_icon(&texture);

                                            app.send_notification(Some(&key), &notification);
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
                    app.send_notification(Some(&key), &notification);
                }
            }
        }

        for notification_id in notification_group.0.removed_notification_ids {
            let key = notification_key(&database_directory, notification_id);
            self.imp().shown_notifications.borrow_mut().remove(&key);
            app.withdraw_notification(&key);
            app.withdraw_notification(&legacy_notification_key(notification_id));
        }
    }

    /// TDLib's list of notifications that were active when the application last ran.
    /// They may still be on the desktop: remember them so that later removals reach
    /// them, and take down any that carry message text if the app starts locked.
    fn handle_active_notifications(
        &self,
        notification_ids: Vec<String>,
        session: &model::ClientStateSession,
    ) {
        let database_directory = session.client_().database_info().0.directory_base_name;
        let locked = self.is_locked();
        for id in notification_ids {
            let Ok(id) = id.parse::<i32>() else {
                continue;
            };
            let key = notification_key(&database_directory, id);
            let legacy = legacy_notification_key(id);
            if locked {
                if let Some(app) = self.application() {
                    app.withdraw_notification(&key);
                    app.withdraw_notification(&legacy);
                }
            } else {
                let mut shown = self.imp().shown_notifications.borrow_mut();
                shown.insert(key);
                // Older versions used the bare id: the lock and removals must reach those too.
                shown.insert(legacy);
            }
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
                    // Setup is the first thing shown on a fresh start, which skipped the
                    // lock: engage it now when a passcode exists.
                    if security::is_passcode_configured() {
                        self.engage_lock();
                    } else {
                        imp.main_stack.set_visible_child_name("unlocked");
                        self.show_toast(&gettext("Telegram API credentials saved"));
                    }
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

    #[cfg(feature = "qa")]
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_wrong_passcodes_cost_nothing() {
        assert_eq!(unlock_backoff(0), Duration::ZERO);
        assert_eq!(unlock_backoff(1), Duration::ZERO);
        assert_eq!(unlock_backoff(2), Duration::ZERO);
    }

    #[test]
    fn the_back_off_doubles_and_is_capped() {
        assert_eq!(unlock_backoff(3), Duration::from_secs(5));
        assert_eq!(unlock_backoff(4), Duration::from_secs(10));
        assert_eq!(unlock_backoff(5), Duration::from_secs(20));
        assert_eq!(unlock_backoff(30), Duration::from_secs(15 * 60));
        assert_eq!(unlock_backoff(u32::MAX), Duration::from_secs(15 * 60));
    }

    #[test]
    fn notification_keys_differ_per_account() {
        assert_ne!(notification_key("db1", 7), notification_key("db2", 7));
        assert_eq!(notification_key("db1", 7), notification_key("db1", 7));
    }

    #[test]
    fn legacy_notification_keys_are_the_bare_id() {
        assert_eq!(legacy_notification_key(7), "7");
        assert_ne!(legacy_notification_key(7), notification_key("db1", 7));
    }

    #[test]
    fn auto_lock_deadline() {
        let minute = 60 * 1_000_000;
        assert!(!auto_lock_due(100 * minute, 0));
        assert!(!auto_lock_due(100 * minute, -5));
        assert!(!auto_lock_due(5 * minute - 1, 5));
        assert!(auto_lock_due(5 * minute, 5));
        assert!(auto_lock_due(i64::MAX, 5));
        assert!(!auto_lock_due(i64::MAX, 0));
    }

    #[test]
    fn activity_coalescing_never_hides_a_deadline() {
        let second = 1_000_000;
        let t = 1_800_000_000 * second;
        // A burst of pointer motion only moves the activity time.
        assert!(activity_coalesced(t, t));
        assert!(activity_coalesced(t + second - 1, t));
        // A second or more after the last activity, the lock and presence checks run, so
        // the shortest auto-lock (one minute) can never pass unchecked.
        assert!(!activity_coalesced(t + second, t));
        assert!(!activity_coalesced(t + 60 * second, t));
        assert!(!auto_lock_due(second - 1, 1));
        // A clock that went backwards (suspend, time change) is checked.
        assert!(!activity_coalesced(t - 1, t));
        assert!(!activity_coalesced(i64::MIN, i64::MAX));
    }

    #[test]
    fn call_notification_tracking() {
        track_call_notification("call-1");
        track_call_notification("call-1");
        assert_eq!(CALL_NOTIFICATIONS.with(|s| s.borrow().len()), 1);
        untrack_call_notification("call-1");
        assert!(CALL_NOTIFICATIONS.with(|s| s.borrow().is_empty()));
    }
}
