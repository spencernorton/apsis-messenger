//! Resource profile on real account data, offline (`APSIS_QA_ONLY=offline-profile`, run by
//! `scripts/qa-offline-probe.sh`). Every build runs the same scripted phases, so CPU time,
//! wake-ups and memory can be compared between builds:
//!
//! - `list-idle`: the chat list on screen, nothing selected.
//! - `tour`: the most recent chats opened one after another.
//! - `chat-idle`: the most recent chat on screen, untouched.
//! - `scroll`: that chat's history scrolled back and down again.
//! - `hidden`: the window closed (hidden, as in background mode).
//! - `traffic`: still hidden, messages arriving in chats nobody has open (synthetic, local
//!   to the model: 1200 text messages into three closed chats).
//! - `reopen`: the window shown again, timed to its first frame.
//!
//! Each phase records the process's CPU time (`getrusage`), the voluntary context switches
//! of its threads (wake-ups), the busiest threads by name, `smaps_rollup` at its end and the
//! number of widgets under the window. Phase boundaries are printed with wall-clock
//! milliseconds (`QA_PROFILE_PHASE`) so a sampler outside the sandbox can attribute GPU
//! memory to them. Each phase also counts the widgets by type and the messages the chats
//! keep cached. Counts and sizes only: no names, ids or text from the account.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use adw::prelude::*;
use serde_json::json;
use serde_json::Value;

use crate::model;
use crate::qa_sandbox::settle_ui;
use gtk::glib;
use crate::ui;

/// How long the idle phases watch the process.
const IDLE: Duration = Duration::from_secs(20);
/// How long the hidden phase lasts: long enough for anything scheduled after hiding.
const HIDDEN: Duration = Duration::from_secs(45);
/// Chats visited by the tour.
const TOUR_CHATS: u32 = 12;

struct ThreadStat {
    name: String,
    ticks: u64,
    wakeups: u64,
}

struct Sample {
    at: Instant,
    unix_ms: u64,
    cpu_us: u64,
    threads: HashMap<u64, ThreadStat>,
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn cpu_us() -> u64 {
    // SAFETY: getrusage only writes into the zeroed struct this function owns.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    if unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) } != 0 {
        return 0;
    }
    let micros = |t: libc::timeval| t.tv_sec as u64 * 1_000_000 + t.tv_usec as u64;
    micros(usage.ru_utime) + micros(usage.ru_stime)
}

/// Per-thread CPU ticks and voluntary context switches. The main thread is named "main".
fn thread_stats() -> HashMap<u64, ThreadStat> {
    let pid = std::process::id() as u64;
    let mut out = HashMap::new();
    let Ok(dir) = std::fs::read_dir("/proc/self/task") else {
        return out;
    };
    for entry in dir.flatten() {
        let Ok(tid) = entry.file_name().to_string_lossy().parse::<u64>() else {
            continue;
        };
        let path = entry.path();
        let name = if tid == pid {
            "main".to_string()
        } else {
            std::fs::read_to_string(path.join("comm")).unwrap_or_default().trim().to_string()
        };
        // Fields after the parenthesised name start at field 3 (state); utime and stime are
        // fields 14 and 15.
        let ticks = std::fs::read_to_string(path.join("stat"))
            .ok()
            .and_then(|stat| {
                let rest = stat.get(stat.rfind(')')? + 2..)?;
                let fields: Vec<&str> = rest.split_whitespace().collect();
                Some(fields.get(11)?.parse::<u64>().ok()? + fields.get(12)?.parse::<u64>().ok()?)
            })
            .unwrap_or(0);
        let wakeups = std::fs::read_to_string(path.join("status"))
            .ok()
            .and_then(|status| {
                status
                    .lines()
                    .find_map(|l| l.strip_prefix("voluntary_ctxt_switches:"))
                    .and_then(|v| v.trim().parse().ok())
            })
            .unwrap_or(0);
        out.insert(tid, ThreadStat { name, ticks, wakeups });
    }
    out
}

fn sample() -> Sample {
    Sample {
        at: Instant::now(),
        unix_ms: unix_ms(),
        cpu_us: cpu_us(),
        threads: thread_stats(),
    }
}

/// Resident and proportional memory, in KiB.
fn memory() -> Value {
    let mut out = serde_json::Map::new();
    if let Ok(rollup) = std::fs::read_to_string("/proc/self/smaps_rollup") {
        for line in rollup.lines() {
            let mut parts = line.split_whitespace();
            let (Some(key), Some(value)) = (parts.next(), parts.next()) else {
                continue;
            };
            let key = key.trim_end_matches(':');
            if matches!(key, "Rss" | "Pss" | "Pss_Anon" | "Pss_File" | "Private_Dirty") {
                if let Ok(kib) = value.parse::<u64>() {
                    out.insert(format!("{}_kib", key.to_lowercase()), json!(kib));
                }
            }
        }
    }
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            let mut parts = line.split_whitespace();
            match (parts.next(), parts.next()) {
                (Some("VmHWM:"), Some(v)) => {
                    out.insert("hwm_kib".into(), json!(v.parse::<u64>().unwrap_or(0)));
                }
                (Some("Threads:"), Some(v)) => {
                    out.insert("threads".into(), json!(v.parse::<u64>().unwrap_or(0)));
                }
                _ => {}
            }
        }
    }
    Value::Object(out)
}

fn count_widgets(root: &gtk::Widget) -> u64 {
    let mut count = 1;
    let mut child = root.first_child();
    while let Some(widget) = child {
        count += count_widgets(&widget);
        child = widget.next_sibling();
    }
    count
}

/// Widgets under the window per type, most first.
fn widget_types(root: &gtk::Widget) -> Vec<Value> {
    fn walk(widget: &gtk::Widget, counts: &mut HashMap<String, u64>) {
        *counts.entry(widget.type_().name().to_string()).or_default() += 1;
        let mut child = widget.first_child();
        while let Some(next) = child {
            walk(&next, counts);
            child = next.next_sibling();
        }
    }
    let mut counts = HashMap::new();
    walk(root, &mut counts);
    let mut counts: Vec<(String, u64)> = counts.into_iter().collect();
    counts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    counts.into_iter().take(25).map(|(name, n)| json!([name, n])).collect()
}

fn phase_report(
    name: &str,
    start: &Sample,
    window: &ui::Window,
    session: &model::ClientStateSession,
) -> Value {
    let end = sample();
    let wall_ms = end.at.duration_since(start.at).as_millis().max(1) as u64;
    let mut by_name: HashMap<String, (u64, u64)> = HashMap::new();
    let mut wakeups = 0;
    for (tid, stat) in &end.threads {
        let (ticks0, wakeups0) = start
            .threads
            .get(tid)
            .map_or((0, 0), |s| (s.ticks, s.wakeups));
        let ticks = stat.ticks.saturating_sub(ticks0);
        let woke = stat.wakeups.saturating_sub(wakeups0);
        wakeups += woke;
        let entry = by_name.entry(stat.name.clone()).or_default();
        entry.0 += ticks;
        entry.1 += woke;
    }
    let mut busiest: Vec<(String, (u64, u64))> = by_name
        .into_iter()
        .filter(|(_, (ticks, woke))| *ticks > 0 || *woke > 0)
        .collect();
    busiest.sort_by(|a, b| (b.1).cmp(&a.1));
    let cpu_ms = end.cpu_us.saturating_sub(start.cpu_us) as f64 / 1000.0;
    println!(
        "QA_PROFILE_PHASE {name} start_ms={} end_ms={}",
        start.unix_ms, end.unix_ms
    );
    json!({
        "phase": name,
        "start_ms": start.unix_ms,
        "end_ms": end.unix_ms,
        "wall_ms": wall_ms,
        "cpu_ms": (cpu_ms * 10.0).round() / 10.0,
        "cpu_percent": (cpu_ms / wall_ms as f64 * 1000.0).round() / 10.0,
        "wakeups": wakeups,
        "wakeups_per_s": (wakeups as f64 * 10_000.0 / wall_ms as f64).round() / 10.0,
        "threads": busiest
            .iter()
            .take(12)
            .map(|(name, (ticks, woke))| json!({"name": name, "ticks": ticks, "wakeups": woke}))
            .collect::<Vec<_>>(),
        "memory": memory(),
        "widgets": count_widgets(window.upcast_ref()),
        "widget_types": widget_types(window.upcast_ref()),
        "cached_messages": session.qa_cached_message_count(),
    })
}

fn find_descendant<T: IsA<gtk::Widget>>(root: &gtk::Widget) -> Option<T> {
    let mut child = root.first_child();
    while let Some(widget) = child {
        if let Ok(found) = widget.clone().downcast::<T>() {
            return Some(found);
        }
        if let Some(found) = find_descendant::<T>(&widget) {
            return Some(found);
        }
        child = widget.next_sibling();
    }
    None
}

/// Moves the history by a fraction of its page per step, towards older (`up`) or newer
/// messages, waiting between steps so loading and rendering keep up as they would for a
/// person scrolling.
async fn scroll_history(history: &ui::ChatHistory, up: bool, steps: u32) {
    let Some(scroller) = find_descendant::<gtk::ScrolledWindow>(history.upcast_ref()) else {
        return;
    };
    let adjustment = scroller.vadjustment();
    for _ in 0..steps {
        let page = adjustment.page_size().max(1.0);
        let target = if up {
            (adjustment.value() - page * 0.6).max(adjustment.lower())
        } else {
            (adjustment.value() + page * 0.6).min(adjustment.upper() - page)
        };
        adjustment.set_value(target);
        settle_ui(250).await;
    }
}

pub(crate) async fn qa_offline_profile(
    main_window: &ui::Window,
    failures: &mut Vec<String>,
    checks: &mut serde_json::Map<String, Value>,
) {
    let startup = sample();
    main_window.set_default_size(1280, 820);
    main_window.present();
    let mut session_ui: Option<ui::Session> = None;
    while startup.at.elapsed() < Duration::from_secs(90) {
        session_ui = find_descendant::<ui::Session>(main_window.upcast_ref())
            .filter(|s| s.model().is_some());
        if session_ui.is_some() {
            break;
        }
        settle_ui(250).await;
    }
    let Some(session_ui) = session_ui else {
        failures.push("offline profile: the restored account never reached its chat list".into());
        return;
    };
    let session = session_ui.model().unwrap();
    settle_ui(3000).await;
    let mut phases = vec![phase_report("startup", &startup, main_window, &session)];

    let start = sample();
    settle_ui(IDLE.as_millis() as u64).await;
    phases.push(phase_report("list-idle", &start, main_window, &session));

    let list = session.main_chat_list();
    let mut chats: Vec<model::Chat> = (0..list.n_items().min(TOUR_CHATS))
        .filter_map(|i| list.item(i).and_downcast::<model::ChatListItem>().map(|i| i.chat_()))
        .collect();
    chats.dedup_by_key(|c| c.id());
    if chats.is_empty() {
        failures.push("offline profile: the chat list is empty".into());
        return;
    }
    let start = sample();
    for chat in &chats {
        session_ui.select_chat(chat.id());
        settle_ui(2500).await;
    }
    phases.push(phase_report("tour", &start, main_window, &session));

    session_ui.select_chat(chats[0].id());
    settle_ui(2500).await;
    let start = sample();
    settle_ui(IDLE.as_millis() as u64).await;
    phases.push(phase_report("chat-idle", &start, main_window, &session));

    let start = sample();
    if let Some(history) = find_descendant::<ui::ChatHistory>(session_ui.upcast_ref()) {
        scroll_history(&history, true, 48).await;
        scroll_history(&history, false, 48).await;
    } else {
        failures.push("offline profile: no chat history to scroll".into());
    }
    settle_ui(1000).await;
    phases.push(phase_report("scroll", &start, main_window, &session));

    let start = sample();
    main_window.close();
    settle_ui(HIDDEN.as_millis() as u64).await;
    if main_window.is_visible() {
        failures.push("offline profile: closing did not hide the window".into());
    }
    phases.push(phase_report("hidden", &start, main_window, &session));

    // Background traffic: what the app does all day while it waits in the background.
    let me = session.me_().id();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i32)
        .unwrap_or(0);
    let start = sample();
    let mut next_id: i64 = 1 << 50;
    for _ in 0..20 {
        for chat in chats.iter().skip(1).take(3) {
            for _ in 0..20 {
                next_id += 1;
                let message = crate::qa_chat::td_text_message(
                    next_id,
                    chat.id(),
                    me,
                    now,
                    "A message that arrived in the background",
                    None,
                    false,
                );
                session.handle_update(tdlib::enums::Update::NewMessage(
                    tdlib::types::UpdateNewMessage { message },
                ));
            }
        }
        settle_ui(250).await;
    }
    settle_ui(2000).await;
    phases.push(phase_report("traffic", &start, main_window, &session));

    // Reopened as the launcher does (`present_and_focus`), timed to the first frame.
    let start = sample();
    let first_frame: Rc<Cell<Option<Instant>>> = Rc::default();
    let shown_at = Instant::now();
    main_window.present_and_focus();
    {
        let first_frame = first_frame.clone();
        main_window.add_tick_callback(move |_, _| {
            first_frame.set(Some(Instant::now()));
            glib::ControlFlow::Break
        });
    }
    while first_frame.get().is_none() && shown_at.elapsed() < Duration::from_secs(10) {
        settle_ui(5).await;
    }
    let reopen_ms = first_frame.get().map(|t| t.duration_since(shown_at).as_millis() as u64);
    settle_ui(3000).await;
    let mut reopen = phase_report("reopen", &start, main_window, &session);
    reopen["first_frame_ms"] = json!(reopen_ms);
    phases.push(reopen);

    let summary: Vec<String> = phases
        .iter()
        .map(|p| {
            format!(
                "{} cpu={}ms wake/s={} rss={}MiB pss_anon={}MiB widgets={}",
                p["phase"].as_str().unwrap_or(""),
                p["cpu_ms"],
                p["wakeups_per_s"],
                p["memory"]["rss_kib"].as_u64().unwrap_or(0) / 1024,
                p["memory"]["pss_anon_kib"].as_u64().unwrap_or(0) / 1024,
                p["widgets"],
            )
        })
        .collect();
    for line in &summary {
        println!("QA_PROFILE {line}");
    }
    checks.insert(
        "offline_profile".into(),
        json!({"phases": phases, "chats_toured": chats.len(), "summary": summary}),
    );
}
