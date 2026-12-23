//! `--sandbox-probe`: checks what the app can do inside the confinement it is
//! installed with, prints one line per check and exits (0 when every check passed).
//!
//! The Snap CI job runs it in the installed, strictly confined snap. WebKitGTK does
//! not start its own bubblewrap sandbox inside a Snap, so the Snap's confinement is
//! the only sandbox around Mini App pages. The probe checks that:
//! - a page's JavaScript runs in WebKit's web process with the Mini App settings
//!   (and reports the web process's AppArmor label where it may read it);
//! - a loopback port can be bound and listened on (Tor and the proxy bridges do);
//! - the process that draws animated stickers starts and answers;
//! - inside a Snap, nothing in the user's home folder can be opened.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use gtk::gio;
use gtk::glib;
use gtk::prelude::*;
use webkit6::prelude::*;

const PAGE: &str = "<!doctype html><title>probe</title>\
                    <script>document.title = 'apsis-' + (6 * 7);</script>";
const EXPECTED_TITLE: &str = "apsis-42";
/// Generous: a cold WebKit start with software rendering on a CI runner.
const WEB_TIMEOUT: Duration = Duration::from_secs(90);
const MAX_HOLD_SECS: u64 = 120;

pub(crate) fn run() -> i32 {
    println!(
        "sandbox-probe: apsis-messenger {}, WebKitGTK {}.{}.{}",
        crate::config::VERSION,
        webkit6::functions::major_version(),
        webkit6::functions::minor_version(),
        webkit6::functions::micro_version(),
    );
    let in_snap = std::env::var_os("SNAP_NAME").is_some();
    let results = [
        check_loopback_listener(),
        check_sticker_renderer(),
        check_home(in_snap),
        check_web_page(),
    ];
    if results.iter().all(|passed| *passed) {
        println!("sandbox-probe: all checks passed");
        0
    } else {
        println!("sandbox-probe: FAILED");
        1
    }
}

fn check_loopback_listener() -> bool {
    match std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)) {
        Ok(_) => {
            println!("sandbox-probe: ok: a loopback port can be bound and listened on");
            true
        }
        Err(error) => {
            println!("sandbox-probe: FAIL: cannot listen on a loopback port: {error}");
            false
        }
    }
}

fn check_sticker_renderer() -> bool {
    match crate::ui::LottieAnimation::probe_renderer() {
        Ok(()) => {
            println!("sandbox-probe: ok: the sticker renderer draws a frame");
            true
        }
        Err(error) => {
            println!("sandbox-probe: FAIL: the sticker renderer does not answer: {error}");
            false
        }
    }
}

/// Inside a Snap, `$HOME` is the snap's own folder and `SNAP_REAL_HOME` the user's.
/// Without `home`, listing that folder is refused; where a confinement allows the
/// listing, this also opens what is in it.
fn check_home(in_snap: bool) -> bool {
    let Some(home) = std::env::var_os("SNAP_REAL_HOME")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
    else {
        println!("sandbox-probe: note: no home folder in the environment");
        return true;
    };
    let entries = match std::fs::read_dir(&home) {
        Ok(entries) => entries,
        Err(error) => {
            println!("sandbox-probe: ok: the home folder cannot be listed ({error})");
            return true;
        }
    };
    let mut tried = 0usize;
    let mut opened = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        // Hidden entries are not part of the `home` interface; `snap` holds the snap's own data.
        if name.starts_with('.') || name == "snap" {
            continue;
        }
        tried += 1;
        if can_open(&entry.path()) {
            opened.push(name.into_owned());
        }
    }
    match (in_snap, tried, opened.is_empty()) {
        (_, 0, _) => {
            println!("sandbox-probe: note: the home folder has nothing to try opening");
            true
        }
        (true, _, true) => {
            println!("sandbox-probe: ok: none of {tried} entries in the home folder can be opened");
            true
        }
        (true, _, false) => {
            println!(
                "sandbox-probe: FAIL: the Snap can open {} of {tried} entries in the home folder",
                opened.len()
            );
            false
        }
        (false, _, _) => {
            println!(
                "sandbox-probe: note: not in a Snap; {} of {tried} entries in the home folder can be opened",
                opened.len()
            );
            true
        }
    }
}

fn can_open(path: &Path) -> bool {
    if path.is_dir() {
        std::fs::read_dir(path).is_ok()
    } else {
        std::fs::File::open(path).is_ok()
    }
}

fn check_web_page() -> bool {
    let main_loop = glib::MainLoop::new(None, false);
    let outcome: Rc<RefCell<Option<Result<String, String>>>> = Rc::default();
    let finish = {
        let main_loop = main_loop.clone();
        let outcome = outcome.clone();
        move |result: Result<String, String>| {
            outcome.borrow_mut().get_or_insert(result);
            main_loop.quit();
        }
    };

    let web_view = webkit6::WebView::builder()
        .network_session(&webkit6::NetworkSession::new_ephemeral())
        .build();
    crate::mini_apps::apply_web_view_settings(&web_view);
    let window = gtk::Window::builder()
        .title("Apsis sandbox probe")
        .default_width(320)
        .default_height(240)
        .child(&web_view)
        .build();

    web_view.connect_web_process_terminated({
        let finish = finish.clone();
        move |_, reason| finish(Err(format!("the web process ended ({reason:?})")))
    });
    web_view.connect_load_failed({
        let finish = finish.clone();
        move |_, _, _, error| {
            finish(Err(format!("the page did not load: {error}")));
            false
        }
    });
    web_view.connect_load_changed({
        let finish = finish.clone();
        move |view, event| {
            if event != webkit6::LoadEvent::Finished {
                return;
            }
            let finish = finish.clone();
            view.evaluate_javascript(
                "document.title",
                None,
                None,
                None::<&gio::Cancellable>,
                move |result| {
                    finish(match result {
                        Ok(value) => Ok(value.to_str().to_string()),
                        Err(error) => Err(format!("JavaScript did not run: {error}")),
                    })
                },
            );
        }
    });
    let timeout: Rc<RefCell<Option<glib::SourceId>>> = Rc::default();
    let timeout_id = glib::timeout_add_local_once(WEB_TIMEOUT, {
        let finish = finish.clone();
        let timeout = timeout.clone();
        move || {
            timeout.borrow_mut().take();
            finish(Err(format!("no answer within {} s", WEB_TIMEOUT.as_secs())));
        }
    });
    timeout.borrow_mut().replace(timeout_id);

    window.present();
    web_view.load_html(PAGE, Some("about:blank"));
    main_loop.run();

    // The web process is still running here: report how it is confined. A Snap with
    // `browser-support` may not read the labels itself, so a caller outside it can
    // ask for a pause (APSIS_SANDBOX_PROBE_HOLD_SECS) to read them from /proc.
    for (pid, name, label) in child_processes() {
        println!("sandbox-probe: child {name} (pid {pid}): {label}");
    }
    if let Some(timeout_id) = timeout.borrow_mut().take() {
        timeout_id.remove();
    }
    let hold = std::env::var("APSIS_SANDBOX_PROBE_HOLD_SECS")
        .ok()
        .and_then(|secs| secs.trim().parse::<u64>().ok())
        .map_or(0, |secs| secs.min(MAX_HOLD_SECS));
    if hold > 0 {
        println!("sandbox-probe: holding the web process for {hold} s");
        let hold_loop = glib::MainLoop::new(None, false);
        glib::timeout_add_local_once(Duration::from_secs(hold), {
            let hold_loop = hold_loop.clone();
            move || hold_loop.quit()
        });
        hold_loop.run();
    }
    window.destroy();

    match outcome.take() {
        Some(Ok(title)) if title == EXPECTED_TITLE => {
            println!("sandbox-probe: ok: WebKit ran the page's JavaScript");
            true
        }
        Some(Ok(title)) => {
            println!("sandbox-probe: FAIL: WebKit returned {title:?}, expected {EXPECTED_TITLE:?}");
            false
        }
        Some(Err(message)) => {
            println!("sandbox-probe: FAIL: WebKit: {message}");
            false
        }
        None => {
            println!("sandbox-probe: FAIL: WebKit: no result");
            false
        }
    }
}

/// Direct children of this process (WebKit's web and network processes), with the
/// AppArmor label each runs under.
fn child_processes() -> Vec<(u32, String, String)> {
    let mut pids = Vec::new();
    if let Ok(tasks) = std::fs::read_dir("/proc/self/task") {
        for task in tasks.flatten() {
            if let Ok(children) = std::fs::read_to_string(task.path().join("children")) {
                pids.extend(children.split_whitespace().filter_map(|pid| pid.parse::<u32>().ok()));
            }
        }
    }
    pids.sort_unstable();
    pids.dedup();
    pids.into_iter()
        .map(|pid| {
            let proc_dir = PathBuf::from(format!("/proc/{pid}"));
            let name = std::fs::read_to_string(proc_dir.join("comm"))
                .map(|name| name.trim().to_string())
                .unwrap_or_else(|_| "?".into());
            let label = ["attr/apparmor/current", "attr/current"]
                .iter()
                .find_map(|file| std::fs::read_to_string(proc_dir.join(file)).ok())
                .map(|label| label.trim_matches(|c: char| c == '\0' || c.is_whitespace()).to_string())
                .filter(|label| !label.is_empty())
                .unwrap_or_else(|| "AppArmor label not readable".into());
            (pid, name, label)
        })
        .collect()
}
