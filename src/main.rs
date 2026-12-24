// TODO: This has been added because of the gettext macros. Remove this
// when the macros are either fixed or removed (check #94).
#![allow(clippy::format_push_string)]

mod ai_local;
mod net_guard;
mod api_credentials;
mod application;
mod calls;
mod ui;
#[rustfmt::skip]
#[allow(clippy::all)]
mod config;
mod connection;
mod connection_dialog;
mod package_install;
mod expressions;
mod i18n;
mod media_probe;
mod model;
mod contacts;
mod doctor;
mod emoji_reactions;
mod gif_repos;
mod hw_accel;
mod mini_apps;
mod portal;
mod proxy_links;
mod proxy_bridge;
mod proxy_manager;
mod sandbox_probe;
mod secret_chat;
#[cfg(feature = "qa")]
mod qa_chat;
#[cfg(feature = "qa")]
mod qa_profile;
#[cfg(feature = "qa")]
mod qa_sandbox;
mod sticker_sets;
mod snippets;
mod per_chat_wallpaper;
mod media_editor;
mod video_transcode;
mod auto_translate;
mod security;
mod strings;
mod theme;
mod singbox_sidecar;
mod tor_sidecar;
mod types;
mod unsent_store;
mod utils;

use std::borrow::Cow;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::OnceLock;

use gettextrs::gettext;
use gettextrs::LocaleCategory;
use gtk::gio;
use gtk::glib;
use gtk::prelude::*;

use self::application::Application;

pub(crate) static APPLICATION_OPTS: OnceLock<ApplicationOptions> = OnceLock::new();
pub(crate) static TEMP_DIR: OnceLock<PathBuf> = OnceLock::new();

fn main() -> ! {
    // Two malloc arenas instead of up to eight per core: the app's 60-odd mostly idle threads
    // otherwise each keep freed memory in an arena of their own. Before any thread starts.
    // SAFETY: mallopt only changes allocator tuning; no other thread exists yet.
    unsafe { libc::mallopt(libc::M_ARENA_MAX, 2) };
    // The process that draws animated stickers for the app.
    if std::env::args_os().nth(1).is_some_and(|arg| arg == ui::LottieAnimation::RENDERER_ARG) {
        ui::LottieAnimation::run_renderer();
        std::process::exit(0);
    }
    // First, while no other thread exists: remove_var races with getenv elsewhere.
    let env_api = (take_env("TG_API_ID"), take_env("TG_API_HASH"));
    // Still single-threaded: setlocale reads the environment unsynchronized.
    init_i18n();
    let app = setup_cli(Application::default());

    // Command line handling
    app.connect_handle_local_options(move |app, dict| {
        if dict.contains("version") {
            // Print version ...
            println!("apsis-messenger {}", config::VERSION);
            // ... and exit application.
            return 0;
        }
        if dict.contains("quit") {
            // Before adw::init so dock actions / CLI can cleanly stop a backgrounded
            // instance without initializing GTK or transiently claiming the bus name.
            return quit_running_instance(config::APP_ID, std::time::Duration::from_secs(5));
        }

        let is_isolated_qa = dict.contains("smoke-test")
            || dict.lookup::<String>("qa-sandbox").ok().flatten().is_some()
            || dict.lookup::<String>("showcase-screenshots").ok().flatten().is_some();

        if dict.contains("client-secret") {
            // Command-line arguments are readable by every local user (`/proc/<pid>/cmdline`).
            eprintln!(
                "warning: --client-secret exposes the Telegram API hash to other local users; \
                 prefer TG_API_HASH in the environment or ~/.config/apsis-messenger/api.env"
            );
        }

        let api = api_credentials::resolve_initial(
            (
                dict.lookup("client-id").ok().flatten(),
                dict.lookup("client-secret").ok().flatten(),
            ),
            env_api.clone(),
        );

        if dict.contains("doctor") {
            // Before adw::init so it also runs (and reports) without a display.
            doctor::run(api.map(|opt| opt.map(|c| (c.id, c.source))))
        } else {
            adw::init().expect("Failed to init GTK/libadwaita");
            if dict.contains("hw-probe") {
                return hw_accel::run_probe();
            }
            if dict.contains("sandbox-probe") {
                return sandbox_probe::run();
            }
            ui::init();

            glib::set_application_name("Apsis Messenger");

            let resources_file = std::env::var_os("APSIS_RESOURCES_FILE")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(config::RESOURCES_FILE));
            gio::resources_register(
                &gio::Resource::load(&resources_file).expect("Could not load gresource file"),
            );
            let ui_resources_file = std::env::var_os("APSIS_UI_RESOURCES_FILE")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(config::UI_RESOURCES_FILE));
            gio::resources_register(
                &gio::Resource::load(&ui_resources_file)
                    .expect("Could not load UI gresource file"),
            );

            let log_level = match dict.lookup::<String>("log-level").ok().flatten() {
                Some(level) => log::Level::from_str(&level).unwrap_or(log::Level::Warn),
                // Standard log levels if not specified by user
                None => log::Level::Warn,
            };

            let mut application_opts = ApplicationOptions::default();

            // Calls log their states, signaling and camera at info by default: a call that fails
            // with another app leaves a trace in the journal to read afterwards.
            let filter = if log_level < log::Level::Info {
                format!(
                    "{},apsis_messenger::calls=info,apsis_messenger::ui::session::call_window=info",
                    log_level.as_str()
                )
            } else {
                log_level.as_str().to_string()
            };
            // Configured directly: setting RUST_LOG here would write the environment while
            // GTK's threads may read it.
            pretty_env_logger::formatted_builder()
                .parse_filters(&filter)
                .init();

            if dict.contains("test-dc") {
                application_opts.test_dc = true;
            }

            if dict.contains("background") {
                application_opts.background = true;
            }

            if dict.contains("smoke-test") {
                application_opts.smoke_test = true;
                app.set_flags(app.flags() | gio::ApplicationFlags::NON_UNIQUE);
                if let Some(temp) = TEMP_DIR.get() {
                    application_opts.data_dir = temp.join("smoke-data");
                }
            }

            #[cfg(feature = "qa")]
            if let Ok(Some(qa_dir)) = dict.lookup::<String>("qa-sandbox") {
                application_opts.qa_sandbox_dir = Some(PathBuf::from(qa_dir));
                app.set_flags(app.flags() | gio::ApplicationFlags::NON_UNIQUE);
                if let Some(temp) = TEMP_DIR.get() {
                    application_opts.data_dir = temp.join("qa-sandbox-data");
                }
                // The offline real-data probe reads a snapshot of an account (in a sandbox
                // without network). Never the live data directory: two clients on one key
                // make Telegram invalidate the session.
                if let Some(snapshot) = std::env::var_os("APSIS_QA_DATA_DIR").map(PathBuf::from) {
                    match qa_snapshot_dir(&snapshot) {
                        Ok(dir) => application_opts.data_dir = dir,
                        Err(e) => {
                            eprintln!("APSIS_QA_DATA_DIR refused: {e}");
                            std::process::exit(2);
                        }
                    }
                }
            }

            #[cfg(feature = "qa")]
            if let Ok(Some(showcase_dir)) = dict.lookup::<String>("showcase-screenshots") {
                application_opts.showcase_dir = Some(PathBuf::from(showcase_dir));
                app.set_flags(app.flags() | gio::ApplicationFlags::NON_UNIQUE);
                if let Some(temp) = TEMP_DIR.get() {
                    application_opts.data_dir = temp.join("showcase-data");
                }
            }

            match api {
                Ok(Some(creds)) => {
                    application_opts.client_id = creds.id;
                    application_opts.client_secret = Cow::Owned(creds.hash.clone());
                    api_credentials::set(Some(creds));
                }
                Ok(None) => {
                    api_credentials::set(None);
                    if is_isolated_qa {
                        api_credentials::ensure_sandbox_credentials();
                    }
                }
                Err(e) => {
                    log::error!("{e}");
                    return 1;
                }
            };

            let _ = APPLICATION_OPTS.set(application_opts);

            -1
        }
    });

    // Create temp directory.
    // This value must live during the entire execution of the app.
    let temp_dir = utils::PrivateTempDir::with_prefix("apsis-messenger");
    match &temp_dir {
        Ok(temp_dir) => {
            let _ = TEMP_DIR.set(temp_dir.path().to_path_buf());
        }
        Err(e) => {
            log::warn!("Error creating temp directory: {e:?}");
        }
    }

    let code = app.run();

    // Leave without running exit handlers: the NVIDIA driver's handler
    // (libnvidia-gpucomp) intermittently aborts there, turning a clean quit
    // into a crash. Everything of ours that must finish is done by hand first.
    drop(temp_dir);
    gio::Settings::sync();
    {
        use std::io::Write;
        let _ = std::io::stdout().flush();
        let _ = std::io::stderr().flush();
    }
    extern "C" {
        fn _exit(status: i32) -> !;
    }
    // SAFETY: _exit only ends the process; nothing runs after it.
    unsafe { _exit(code.value()) }
}

/// Global options for the application
#[derive(Debug)]
pub(crate) struct ApplicationOptions {
    pub(crate) data_dir: PathBuf,
    pub(crate) test_dc: bool,
    pub(crate) background: bool,
    pub(crate) smoke_test: bool,
    pub(crate) qa_sandbox_dir: Option<PathBuf>,
    pub(crate) showcase_dir: Option<PathBuf>,
    pub(crate) client_id: i32,
    pub(crate) client_secret: Cow<'static, str>,
}
impl Default for ApplicationOptions {
    fn default() -> Self {
        Self {
            data_dir: glib::user_data_dir().join("apsis-messenger"),
            test_dc: Default::default(),
            background: false,
            smoke_test: false,
            qa_sandbox_dir: None,
            showcase_dir: None,
            client_id: config::TG_API_ID,
            client_secret: Cow::Borrowed(config::TG_API_HASH),
        }
    }
}

/// Locale and translation domain. Must run before any other thread exists: `setlocale`
/// reads the environment without synchronization.
fn init_i18n() {
    // SAFETY: called at the top of `main`, before GLib/GTK or anything else starts a
    // thread, so nothing can modify or read the environment concurrently.
    unsafe {
        gettextrs::setlocale(LocaleCategory::LcAll, "");
    }
    gettextrs::bindtextdomain(config::GETTEXT_PACKAGE, config::LOCALEDIR)
        .expect("Unable to bind the text domain");
    gettextrs::textdomain(config::GETTEXT_PACKAGE).expect("Unable to switch to the text domain");
}

/// Takes a variable out of the environment, so programs Apsis Messenger starts
/// (ffmpeg, ssh, WebKit, a browser for a link) don't inherit it. Empty counts as unset.
fn take_env(name: &str) -> Option<String> {
    let value = std::env::var(name).ok().filter(|v| !v.is_empty());
    std::env::remove_var(name);
    value
}

fn setup_cli<A: IsA<gio::Application>>(app: A) -> A {
    app.add_main_option(
        "version",
        b'v'.into(),
        glib::OptionFlags::NONE,
        glib::OptionArg::None,
        &gettext("Prints application version"),
        None,
    );

    app.add_main_option(
        "log-level",
        b'l'.into(),
        glib::OptionFlags::NONE,
        glib::OptionArg::String,
        &gettext("Specify the minimum log level"),
        Some("error|warn|info|debug|trace"),
    );

    app.add_main_option(
        "client-id",
        b'c'.into(),
        glib::OptionFlags::NONE,
        glib::OptionArg::Int,
        &gettext("Telegram API ID (overrides ~/.config/apsis-messenger/api.env)"),
        None,
    );

    app.add_main_option(
        "client-secret",
        b's'.into(),
        glib::OptionFlags::NONE,
        glib::OptionArg::String,
        &gettext("Telegram API hash (visible to other local users: prefer TG_API_HASH or ~/.config/apsis-messenger/api.env)"),
        None,
    );

    app.add_main_option(
        "test-dc",
        b't'.into(),
        glib::OptionFlags::NONE,
        glib::OptionArg::None,
        &gettext("Whether to use a test data center on first account"),
        None,
    );

    app.add_main_option(
        "background",
        b'b'.into(),
        glib::OptionFlags::NONE,
        glib::OptionArg::None,
        &gettext("Start hidden in the background"),
        None,
    );

    app.add_main_option(
        "quit",
        b'q'.into(),
        glib::OptionFlags::NONE,
        glib::OptionArg::None,
        &gettext("Cleanly quit any running Apsis Messenger instance and exit"),
        None,
    );

    #[cfg(feature = "qa")]
    app.add_main_option(
        "qa-sandbox",
        glib::Char::from(0),
        glib::OptionFlags::NONE,
        glib::OptionArg::String,
        &gettext("Run isolated visual and live WebRTC/media QA sandbox outputting screenshots and JSON report to DIR"),
        Some("DIR"),
    );

    #[cfg(feature = "qa")]
    app.add_main_option(
        "showcase-screenshots",
        glib::Char::from(0),
        glib::OptionFlags::HIDDEN,
        glib::OptionArg::String,
        "Render synthetic store and website showcase screenshots into DIR and exit",
        Some("DIR"),
    );

    app.add_main_option(
        "doctor",
        glib::Char::from(0),
        glib::OptionFlags::NONE,
        glib::OptionArg::None,
        &gettext("Check this computer's setup (GPU, video decoding, calls, credentials) and exit"),
        None,
    );

    app.add_main_option(
        "hw-probe",
        glib::Char::from(0),
        glib::OptionFlags::HIDDEN,
        glib::OptionArg::None,
        "Measure hardware video decoding through gtk::MediaFile and exit",
        None,
    );

    app.add_main_option(
        "sandbox-probe",
        glib::Char::from(0),
        glib::OptionFlags::HIDDEN,
        glib::OptionArg::None,
        "Check WebKit, loopback ports and home-folder access inside this package's confinement and exit",
        None,
    );

    app.add_main_option(
        "smoke-test",
        glib::Char::from(0),
        glib::OptionFlags::NONE,
        glib::OptionArg::None,
        &gettext("Run headless template and TDLib auth smoke test, then exit"),
        None,
    );

    app
}

fn dbus_object_path_for_app_id(app_id: &str) -> String {
    format!("/{}", app_id.replace('.', "/"))
}

fn gtk_action_activate_params(action_name: &str) -> glib::Variant {
    (
        action_name,
        Vec::<glib::Variant>::new(),
        std::collections::HashMap::<String, glib::Variant>::new(),
    )
        .to_variant()
}

fn dbus_name_has_owner(conn: &gio::DBusConnection, name: &str) -> Option<bool> {
    let reply = conn
        .call_sync(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "NameHasOwner",
            Some(&(name,).to_variant()),
            Some(glib::VariantTy::new("(b)").unwrap()),
            gio::DBusCallFlags::NONE,
            1_000,
            gio::Cancellable::NONE,
        )
        .ok()?;
    reply.child_value(0).get::<bool>()
}

/// Cleanly asks an already-running primary instance to execute `app.quit` over the
/// session D-Bus and waits up to `timeout` for it to release its bus name.
/// Returns 0 if no instance is running or it exited cleanly, 1 on D-Bus/timeout error.
fn quit_running_instance(app_id: &str, timeout: std::time::Duration) -> i32 {
    let conn = match gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("messenger --quit: cannot connect to session D-Bus: {err}");
            return 1;
        }
    };

    if dbus_name_has_owner(&conn, app_id) != Some(true) {
        return 0;
    }

    let object_path = dbus_object_path_for_app_id(app_id);
    if let Err(err) = conn.call_sync(
        Some(app_id),
        &object_path,
        "org.gtk.Actions",
        "Activate",
        Some(&gtk_action_activate_params("quit")),
        None,
        gio::DBusCallFlags::NONE,
        2_000,
        gio::Cancellable::NONE,
    ) {
        // The peer may have closed the connection immediately after receiving quit.
        if dbus_name_has_owner(&conn, app_id) == Some(false) {
            return 0;
        }
        eprintln!("messenger --quit: failed to activate quit on {app_id}: {err}");
        return 1;
    }

    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        if dbus_name_has_owner(&conn, app_id) == Some(false) {
            return 0;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }

    if dbus_name_has_owner(&conn, app_id) == Some(false) {
        0
    } else {
        eprintln!("apsis-messenger --quit: timed out waiting for {app_id} to exit");
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dbus_quit_helpers_match_gtk_actions_signature() {
        assert_eq!(
            dbus_object_path_for_app_id("com.norvitech.ApsisMessenger"),
            "/com/norvitech/ApsisMessenger"
        );
        let params = gtk_action_activate_params("quit");
        assert_eq!(params.type_().as_str(), "(sava{sv})");
        assert_eq!(params.child_value(0).get::<String>().as_deref(), Some("quit"));
    }
}


/// A QA snapshot of account data: a real directory holding the `APSIS_QA_SNAPSHOT`
/// marker the probe script writes, and not the live data directory under any spelling
/// (`..`, symlinks): compared by canonical path against the live directory of both the
/// current `HOME` and the account's home in the password database.
#[cfg(feature = "qa")]
fn qa_snapshot_dir(snapshot: &std::path::Path) -> Result<PathBuf, String> {
    let mut live_dirs = vec![
        glib::user_data_dir().join("apsis-messenger"),
        glib::home_dir().join(".local/share/apsis-messenger"),
    ];
    if let Some(home) = passwd_home() {
        live_dirs.push(home.join(".local/share/apsis-messenger"));
    }
    check_qa_snapshot(snapshot, &live_dirs)
}

#[cfg(feature = "qa")]
fn check_qa_snapshot(snapshot: &std::path::Path, live_dirs: &[PathBuf]) -> Result<PathBuf, String> {
    let canonical = std::fs::canonicalize(snapshot).map_err(|e| format!("{}: {e}", snapshot.display()))?;
    if !canonical.join("APSIS_QA_SNAPSHOT").is_file() {
        return Err(format!("{} has no APSIS_QA_SNAPSHOT marker", canonical.display()));
    }
    // A link inside the copy (a database directory pointing at the live one) would make
    // TDLib open live data: the snapshot must be plain files and directories.
    match first_symlink(&canonical, 0) {
        Ok(None) => {}
        Ok(Some(link)) => {
            return Err(format!("{} contains a symbolic link ({})", canonical.display(), link.display()));
        }
        Err(e) => return Err(format!("{} cannot be checked: {e}", canonical.display())),
    }
    for live in live_dirs {
        let live = std::fs::canonicalize(live).unwrap_or_else(|_| live.clone());
        if canonical == live || canonical.starts_with(&live) || live.starts_with(&canonical) {
            return Err(format!("{} is (or contains) the live data directory", canonical.display()));
        }
    }
    Ok(canonical)
}

/// The first symbolic link under `dir`, or an error for anything that cannot be read
/// (an unreadable directory could hide a link to live data).
#[cfg(feature = "qa")]
fn first_symlink(dir: &std::path::Path, depth: u32) -> std::io::Result<Option<PathBuf>> {
    if depth > 8 {
        return Err(std::io::Error::other(format!("{} is nested too deeply", dir.display())));
    }
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        let meta = std::fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() {
            return Ok(Some(path));
        }
        if meta.is_dir() {
            if let Some(link) = first_symlink(&path, depth + 1)? {
                return Ok(Some(link));
            }
        }
    }
    Ok(None)
}

/// The account's home directory from the password database (HOME may be a sandbox's).
#[cfg(feature = "qa")]
fn passwd_home() -> Option<PathBuf> {
    let uid = std::fs::metadata("/proc/self").ok().map(|m| std::os::unix::fs::MetadataExt::uid(&m))?;
    let passwd = std::fs::read_to_string("/etc/passwd").ok()?;
    passwd.lines().find_map(|line| {
        let fields: Vec<&str> = line.split(':').collect();
        (fields.len() > 5 && fields[2].parse::<u32>().ok() == Some(uid)).then(|| PathBuf::from(fields[5]))
    })
}

#[cfg(all(test, feature = "qa"))]
mod qa_snapshot_tests {
    use super::check_qa_snapshot;
    use std::path::PathBuf;

    #[test]
    fn snapshot_guard_refuses_the_live_directory_under_any_spelling() {
        let root = std::env::temp_dir().join(format!("apsis-qa-guard-{}", std::process::id()));
        let live = root.join("home/.local/share/apsis-messenger");
        let snap = root.join("snap/apsis-messenger");
        std::fs::create_dir_all(&live).unwrap();
        std::fs::create_dir_all(&snap).unwrap();
        let lives = vec![live.clone()];

        // Without the marker even a snapshot is refused; with it, it is accepted.
        assert!(check_qa_snapshot(&snap, &lives).is_err());
        std::fs::write(snap.join("APSIS_QA_SNAPSHOT"), "").unwrap();
        assert_eq!(check_qa_snapshot(&snap, &lives).unwrap(), std::fs::canonicalize(&snap).unwrap());

        // The live directory, even carrying a marker, by alias, symlink or parent.
        std::fs::write(live.join("APSIS_QA_SNAPSHOT"), "").unwrap();
        assert!(check_qa_snapshot(&live, &lives).is_err());
        assert!(check_qa_snapshot(&live.join("../apsis-messenger"), &lives).is_err());
        let link = root.join("link");
        std::os::unix::fs::symlink(&live, &link).unwrap();
        assert!(check_qa_snapshot(&link, &lives).is_err());
        let parent = root.join("home/.local/share");
        std::fs::write(parent.join("APSIS_QA_SNAPSHOT"), "").unwrap();
        assert!(check_qa_snapshot(&parent, &lives).is_err());
        assert!(check_qa_snapshot(&PathBuf::from("/nonexistent/apsis"), &lives).is_err());
        // A marked copy whose database directory links to the live one.
        std::os::unix::fs::symlink(&live, snap.join("db1")).unwrap();
        assert!(check_qa_snapshot(&snap, &lives).is_err());
        std::fs::remove_file(snap.join("db1")).unwrap();
        // A directory that cannot be listed could hide one: refused too. Root lists it
        // whatever its mode (container builds run the tests as root), and then scans it.
        let hidden = snap.join("db2");
        std::fs::create_dir(&hidden).unwrap();
        std::fs::set_permissions(&hidden, std::os::unix::fs::PermissionsExt::from_mode(0o100)).unwrap();
        let listable = std::fs::read_dir(&hidden).is_ok();
        assert_eq!(check_qa_snapshot(&snap, &lives).is_ok(), listable);
        std::fs::set_permissions(&hidden, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
        assert!(check_qa_snapshot(&snap, &lives).is_ok());

        let _ = std::fs::remove_dir_all(&root);
    }
}
