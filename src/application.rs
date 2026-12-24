use std::cell::Cell;
use std::cell::RefCell;
use std::time::Duration;

use adw::subclass::prelude::*;
use gettextrs::gettext;
use glib::clone;
use gtk::gio;
use gtk::glib;
use gtk::prelude::*;

use crate::ai_local;
use crate::config;
use crate::model;
use crate::ui;
use crate::APPLICATION_OPTS;

mod imp {
    use super::*;

    #[derive(Debug, Default)]
    pub(crate) struct Application {
        pub(super) window: RefCell<glib::WeakRef<ui::Window>>,
        pub(super) background_launch_handled: Cell<bool>,
        pub(super) smoke_test_started: Cell<bool>,
        pub(super) quit_in_progress: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Application {
        const NAME: &'static str = "ApsisApplication";
        type Type = super::Application;
        type ParentType = adw::Application;
    }

    impl ObjectImpl for Application {}

    impl ApplicationImpl for Application {
        fn activate(&self) {
            log::debug!("GtkApplication<Application>::activate");

            let obj = self.obj();
            let already_created = self.window.borrow().upgrade().is_some();
            let window = obj.ensure_main_window();

            #[cfg(feature = "qa")]
            if let Some(showcase_dir) = APPLICATION_OPTS
                .get()
                .and_then(|opts| opts.showcase_dir.clone())
            {
                window.present();
                crate::qa_sandbox::run_showcase_screenshots(&obj, &window, showcase_dir);
                return;
            }

            #[cfg(feature = "qa")]
            if let Some(qa_dir) = APPLICATION_OPTS
                .get()
                .and_then(|opts| opts.qa_sandbox_dir.clone())
            {
                window.present();
                crate::qa_sandbox::run_qa_sandbox(&obj, &window, qa_dir);
                return;
            }

            if APPLICATION_OPTS.get().is_some_and(|opts| opts.smoke_test) {
                window.present();
                obj.run_smoke_test(&window);
                return;
            }

            let start_hidden = !already_created
                && !self.background_launch_handled.replace(true)
                && APPLICATION_OPTS.get().is_some_and(|opts| opts.background);

            if !start_hidden {
                window.present_and_focus();
            }
        }

        fn open(&self, files: &[gio::File], _hint: &str) {
            log::debug!("GtkApplication<Application>::open ({} files)", files.len());

            let obj = self.obj();
            self.background_launch_handled.set(true);
            let window = obj.ensure_main_window();
            window.present_and_focus();

            for file in files {
                let uri = file.uri();
                window.open_uri(&uri);
            }
        }

        fn startup(&self) {
            log::debug!("GtkApplication<Application>::startup");

            log::info!("Apsis Messenger ({})", config::APP_ID);
            log::info!("Version: {} ({})", config::VERSION, config::PROFILE);
            log::info!("Datadir: {}", config::PKGDATADIR);

            self.parent_startup();

            let obj = self.obj();

            // Set icons for shell
            gtk::Window::set_default_icon_name(config::APP_ID);
            // GTK looks only in the icon set that the desktop names. The Snap has none but GNOME's own,
            // so on Ubuntu ("Yaru") about half of the icons would be missing.
            if crate::utils::in_snap() {
                if let Some(settings) = gtk::Settings::default() {
                    settings.set_gtk_icon_theme_name(Some("Adwaita"));
                }
            }

            obj.setup_gactions();
            obj.setup_accels();
            obj.load_color_scheme();
            crate::theme::install_global_theme_manager();
            // Decoder ranks are applied on first need (`hw_accel::ensure_applied`), not here.
        }
    }

    impl GtkApplicationImpl for Application {}
    impl AdwApplicationImpl for Application {}
}

glib::wrapper! {
    pub(crate) struct Application(ObjectSubclass<imp::Application>)
        @extends gio::Application, gtk::Application, adw::Application,
        @implements gio::ActionMap, gio::ActionGroup;
}

impl Default for Application {
    fn default() -> Self {
        Self::new()
    }
}

impl Application {
    pub(crate) fn new() -> Self {
        glib::Object::builder()
            .property("application-id", config::APP_ID)
            .property("flags", gio::ApplicationFlags::HANDLES_OPEN)
            .property("resource-base-path", "/com/norvitech/apsis-messenger/")
            .build()
    }

    /// Whether Quit has been requested: the main window may then really close.
    pub(crate) fn is_quitting(&self) -> bool {
        self.imp().quit_in_progress.get()
    }

    fn ensure_main_window(&self) -> ui::Window {
        if let Some(window) = self.imp().window.borrow().upgrade() {
            return window;
        }

        let window = ui::Window::new(self);
        self.imp().window.borrow_mut().set(Some(&window));
        // Decoder ranks need the GPU's name (a GL context) and GStreamer's registry. They are
        // set a little after the window first shows: GTK has GL by then, and the first frames,
        // focus and input go first. Media opened sooner sets them itself (`ensure_applied`).
        window.connect_map(|_| {
            glib::timeout_add_local_once(
                std::time::Duration::from_secs(3),
                crate::hw_accel::ensure_applied,
            );
        });
        window
    }

    fn main_window(&self) -> ui::Window {
        self.ensure_main_window()
    }

    fn run_smoke_test(&self, window: &ui::Window) {
        if self.imp().smoke_test_started.replace(true) {
            return;
        }

        // Instantiate composite session/chat/message templates offscreen so
        // GTK/Blueprint property mismatches (e.g. GtkListView.reversed in
        // ApsisChatHistory) fail immediately even without a logged-in account.
        let content = ui::Content::new();
        let album: ui::MessageAlbum = glib::Object::new();
        let audio: ui::MessageAudio = glib::Object::new();
        let video: ui::MessageVideo = glib::Object::new();
        let poll: ui::MessagePoll = glib::Object::new();
        crate::security::self_test();
        let calls_probe = crate::calls::run_self_test().expect("native calls self-test failed");
        log::info!("Calls self-test passed: {calls_probe}");
        assert!(
            crate::proxy_links::parse_proxy_uri("tg://socks?server=127.0.0.1&port=1080").is_some()
        );
        assert_eq!(
            crate::media_probe::classify_media_path("clip.mp4"),
            crate::media_probe::MediaKind::Video
        );
        assert!(crate::theme::export_theme_json().contains("bubble-radius"));
        assert!(crate::sticker_sets::parse_sticker_set_uri("https://t.me/addstickers/Animals").is_some());
        assert!(crate::auto_translate::should_skip_translation("12345"));
        assert!(crate::media_editor::PhotoEditSpec::default().is_identity());
        assert_eq!(crate::snippets::normalize_trigger("/BRB"), Some("brb".to_string()));
        let prefs: ui::PreferencesWindow = glib::Object::new();
        let stories_shell = ui::stories_window::build_stories_shell(None);
        let login_phone: ui::LoginPhoneNumber = glib::Object::new();
        let login_email_address: ui::LoginEmailAddress = glib::Object::new();
        let login_email_code: ui::LoginEmailCode = glib::Object::new();
        let login_unsupported: ui::LoginUnsupported = glib::Object::new();
        let msg_label: ui::MessageLabel = glib::Object::new();
        msg_label.set_label("Smoke test measure cache verification".to_string());
        let m1 = msg_label.measure(gtk::Orientation::Horizontal, -1);
        let m2 = msg_label.measure(gtk::Orientation::Horizontal, -1);
        assert_eq!(m1, m2);
        let _menu =
            gtk::Builder::from_resource("/com/norvitech/apsis-messenger/ui/session/content/message_menu.ui");
        let _shortcuts =
            gtk::Builder::from_resource("/com/norvitech/apsis-messenger/gtk/help-overlay.ui");
        let wf = ai_local::encode_waveform_from_levels(&[-20.0; 64]);
        let bars = ai_local::decode_5bit_waveform(&wf, 44);
        assert_eq!(bars.len(), 44);
        let qr = qrcode_generator::to_image_from_str(
            "https://t.me/telegram",
            qrcode_generator::QrCodeEcc::Medium,
            128,
        )
        .expect("QR generation failed");
        assert!(!qr.is_empty());
        stories_shell.destroy();
        prefs.destroy();
        drop((content, album, audio, video, poll, login_phone, msg_label));
        drop((login_email_address, login_email_code, login_unsupported));

        let ticks = Cell::new(0u32);
        glib::timeout_add_local(
            Duration::from_millis(100),
            clone!(#[weak(rename_to = app)] self, #[weak] window, #[upgrade_or] glib::ControlFlow::Break, move || {
                let auth_ready = window
                    .client_manager_view()
                    .active_client()
                    .and_then(|client| client.state())
                    .is_some_and(|state| {
                        state
                            .downcast_ref::<model::ClientStateAuth>()
                            .and_then(model::ClientStateAuth::state)
                            .is_some()
                            || state.is::<model::ClientStateSession>()
                    });

                if auth_ready {
                    let cm = window.client_manager_view().client_manager();
                    crate::utils::spawn(clone!(#[weak] app, #[weak] window, #[strong] cm, async move {
                        cm.shutdown().await;
                        println!("SMOKE_OK: templates instantiated and TDLib auth state reached");
                        window.set_hide_on_close(false);
                        window.close();
                        app.quit();
                    }));
                    return glib::ControlFlow::Break;
                }

                let elapsed = ticks.get() + 1;
                ticks.set(elapsed);
                if elapsed >= 200 {
                    eprintln!("SMOKE_FAIL: timed out waiting for TDLib auth state");
                    std::process::exit(1);
                }

                glib::ControlFlow::Continue
            }),
        );
    }

    fn setup_gactions(&self) {
        // Quit
        let action_quit = gio::SimpleAction::new("quit", None);
        action_quit.connect_activate(clone!(#[weak(rename_to = app)] self, move |_, _| {
            if app.imp().quit_in_progress.replace(true) {
                return;
            }
            crate::tor_sidecar::abort_bootstrapping();
            crate::proxy_bridge::shutdown_active_bridge();
            let window = app.imp().window.borrow().upgrade();
            if let Some(window) = window {
                // Hide immediately so Quit feels instant while TDLib flushes.
                window.set_hide_on_close(false);
                window.set_visible(false);
                let cm = window.client_manager_view().client_manager();
                let finished = std::rc::Rc::new(Cell::new(false));
                let finished_watchdog = finished.clone();
                // The watchdog must outlast the slowest orderly shutdown of all accounts.
                let watchdog = model::shutdown_budget(cm.n_items() as usize) + Duration::from_secs(2);
                glib::timeout_add_local_once(
                    watchdog,
                    clone!(#[weak] app, #[weak] window, move || {
                        if !finished_watchdog.replace(true) {
                            log::warn!(
                                "Timed out waiting for TDLib shutdown; forcing clean exit"
                            );
                            window.close();
                            app.quit();
                        }
                    }),
                );
                crate::utils::spawn(clone!(#[weak] app, #[weak] window, #[strong] cm, async move {
                    // TDLib drops a call without telling the other side when it closes.
                    if let Some(told) = crate::ui::CallWindow::hang_up_running() {
                        let _ = glib::future_with_timeout(Duration::from_secs(1), told).await;
                    }
                    cm.shutdown().await;
                    if !finished.replace(true) {
                        window.close();
                        app.quit();
                    }
                }));
            } else {
                app.quit();
            }
        }));
        self.add_action(&action_quit);

        // About
        let action_about = gio::SimpleAction::new("about", None);
        action_about.connect_activate(clone!(#[weak(rename_to = app)] self, move |_, _| {
            app.show_about_dialog();
        }));
        self.add_action(&action_about);

        // Select chat
        let action_select_chat =
            gio::SimpleAction::new("select-chat", Some(glib::VariantTy::new("(ix)").unwrap()));
        action_select_chat.connect_activate(clone!(#[weak(rename_to = app)] self, move |_, data| {
            if let Some((client_id, chat_id)) = data.and_then(|v| v.get()) {
                let window = app.main_window();
                window.present_and_focus();
                // Any session-bus peer can call this: behind the lock nothing changes.
                if !window.is_locked() {
                    window.select_chat(client_id, chat_id);
                }
            }
        }));
        self.add_action(&action_select_chat);

        // Mark chat read directly from desktop notification banner (PR #332)
        let action_mark_read =
            gio::SimpleAction::new("mark-chat-read", Some(glib::VariantTy::new("(ixi)").unwrap()));
        action_mark_read.connect_activate(clone!(#[weak(rename_to = app)] self, move |_, data| {
            if let Some((client_id, chat_id, notification_id)) =
                data.and_then(|v| v.get::<(i32, i64, i32)>())
            {
                // Ignored while locked; withdraws the notification otherwise.
                app.main_window()
                    .handle_mark_read_action(client_id, chat_id, notification_id);
            }
        }));
        self.add_action(&action_mark_read);

        // New login on production server
        let action_new_login_production_server =
            gio::SimpleAction::new("new-login-production-server", None);
        action_new_login_production_server.connect_activate(
            clone!(#[weak(rename_to = app)] self, move |_, _| {
                if !app.main_window().is_locked() {
                    app.main_window().client_manager_view().add_new_client(false);
                }
            }),
        );
        self.add_action(&action_new_login_production_server);

        // New login on test server
        let action_new_login_test_server = gio::SimpleAction::new("new-login-test-server", None);
        action_new_login_test_server.connect_activate(clone!(#[weak(rename_to = app)] self, move |_, _| {
            if !app.main_window().is_locked() {
                app.main_window().client_manager_view().add_new_client(true);
            }
        }));
        self.add_action(&action_new_login_test_server);
    }

    // Sets up keyboard shortcuts
    fn setup_accels(&self) {
        self.set_accels_for_action("app.quit", &["<primary>q"]);
    }

    fn load_color_scheme(&self) {
        let style_manager = adw::StyleManager::default();
        let settings = gio::Settings::new(config::APP_ID);
        match settings.string("color-scheme").as_ref() {
            "light" => style_manager.set_color_scheme(adw::ColorScheme::ForceLight),
            "dark" => style_manager.set_color_scheme(adw::ColorScheme::ForceDark),
            _ => style_manager.set_color_scheme(adw::ColorScheme::PreferLight),
        }
    }

    fn show_about_dialog(&self) {
        let about = adw::AboutWindow::builder()
            .transient_for(&self.main_window())
            .application_name("Apsis Messenger")
            .application_icon(config::APP_ID)
            .version(config::VERSION)
            .website("https://norvitech.com/apsis-messenger/")
            .issue_url("https://github.com/spencernorton/apsis-messenger/issues")
            .support_url("https://github.com/spencernorton/apsis-messenger/discussions")
            .developer_name("NorviTech")
            .copyright("© 2026 Spencer Norton\n© 2021–2024 Marco Melorio and contributors")
            .license_type(gtk::License::Gpl30)
            .developers([
                "Spencer Norton https://github.com/spencernorton",
                "Marco Melorio (original author) https://github.com/melix99",
                "Marcus Behrendt https://github.com/marhkb",
                "Karol Lademan https://github.com/karl0d",
                "Yuri Izmer https://github.com/yuraiz",
            ])
            .build();
        crate::theme::mark_reading_surface(&about);

        about.add_legal_section(
            "Maps",
            Some(&gettext(
                "<span size=\"small\">Map data by \
                <a href=\"https://www.openstreetmap.org\">OpenStreetMap</a> \
                and contributors</span>",
            )),
            gtk::License::Custom,
            Some(&gettext(
                "OpenStreetMap® is open data, licensed under the \
                <a href=\"https://opendatacommons.org/licenses/odbl\">\
                Open Data Commons Open Database License </a> (ODbL) by the \
                <a href=\"https://osmfoundation.org\">OpenStreetMap Foundation</a> (OSMF).",
            )),
        );

        about.present();
    }
}
