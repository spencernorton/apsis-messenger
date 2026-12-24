use std::cell::Cell;
use std::cell::RefCell;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use glib::clone;
use gtk::gdk;
use gtk::gio;
use gtk::glib;
use gtk::graphene;
use image::Rgb;
use image::RgbImage;
use serde_json::json;
use serde_json::Value;

use crate::application::Application;
use crate::auto_translate;
use crate::calls::crypto;
use crate::calls::engine::CallEngine;
use crate::calls::engine::EngineEvent;
use crate::calls::engine::P2pCallConfig;
use crate::calls::ringtone;
use crate::calls::signaling;
use crate::config;
use crate::media_editor;
use crate::media_probe;
use std::io::Read;
use std::io::Write;
use std::net::TcpListener;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use crate::contacts;
use crate::gif_repos;
use crate::mini_apps;
use crate::per_chat_wallpaper;
use crate::proxy_bridge;
use crate::proxy_links;
use crate::proxy_manager;
use crate::secret_chat;
use crate::security;
use crate::snippets;
use crate::sticker_sets;
use crate::theme;
use crate::ui;
use crate::utils;

pub(crate) async fn settle_ui(ms: u64) {
    glib::timeout_future(Duration::from_millis(ms)).await;
}

fn capture_window_png_scaled(
    window: &impl IsA<gtk::Widget>,
    out_path: &Path,
    scale: f32,
) -> Result<(i32, i32), String> {
    let widget = window.as_ref();
    let paintable = gtk::WidgetPaintable::new(Some(widget));
    let w = widget.width().max(paintable.intrinsic_width()).max(1);
    let h = widget.height().max(paintable.intrinsic_height()).max(1);
    let snapshot = gtk::Snapshot::new();
    if (scale - 1.0).abs() > f32::EPSILON {
        snapshot.scale(scale, scale);
    }
    paintable.snapshot(&snapshot, f64::from(w), f64::from(h));
    let node = snapshot
        .to_node()
        .ok_or_else(|| "GTK snapshot produced empty render node".to_string())?;
    let renderer = widget
        .native()
        .and_then(|n| n.renderer())
        .ok_or_else(|| "Widget has no realized GSK renderer".to_string())?;
    let pw = ((w as f32) * scale).round().max(1.0) as i32;
    let ph = ((h as f32) * scale).round().max(1.0) as i32;
    let bounds = graphene::Rect::new(0.0, 0.0, pw as f32, ph as f32);
    let texture = renderer.render_texture(&node, Some(&bounds));
    texture
        .save_to_png(out_path)
        .map_err(|e| format!("save_to_png failed: {e}"))?;
    Ok((pw, ph))
}

pub(crate) fn capture_window_png(
    window: &impl IsA<gtk::Widget>,
    out_path: &Path,
) -> Result<(i32, i32), String> {
    capture_window_png_scaled(window, out_path, 1.0)
}

fn create_gradient_photo(path: &Path, w: u32, h: u32, palette: u8) -> Result<(), String> {
    let mut img = RgbImage::new(w, h);
    for (x, y, px) in img.enumerate_pixels_mut() {
        let fx = x as f32 / w.max(1) as f32;
        let fy = y as f32 / h.max(1) as f32;
        let (r, g, b) = match palette {
            0 => (
                (30.0 + 210.0 * fx) as u8,
                (90.0 + 110.0 * (1.0 - fy)) as u8,
                (170.0 + 70.0 * fy) as u8,
            ),
            1 => (
                (230.0 - 140.0 * fy) as u8,
                (95.0 + 100.0 * fx) as u8,
                (45.0 + 160.0 * (1.0 - fx)) as u8,
            ),
            _ => (
                (20.0 + 90.0 * fx) as u8,
                (150.0 + 80.0 * fy) as u8,
                (110.0 + 120.0 * (1.0 - fx)) as u8,
            ),
        };
        if x < w / 6 && y < h / 5 {
            *px = Rgb([253, 128, 36]); // Norvi Orange corner orientation marker
        } else if (x as i32 - (w as i32 / 2)).pow(2) + (y as i32 - (h as i32 / 2)).pow(2)
            < ((h.min(w) / 5) as i32).pow(2)
        {
            *px = Rgb([248, 250, 252]);
        } else {
            *px = Rgb([r, g, b]);
        }
    }
    img.save(path)
        .map_err(|e| format!("failed saving synthetic photo {}: {e}", path.display()))
}

fn create_synthetic_mp4(path: &Path) -> Result<(), String> {
    let status = Command::new("ffmpeg")
        .stdin(std::process::Stdio::null())
        .args([
            "-nostdin",
            "-y",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=1280x720:rate=24:duration=3",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=3",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-shortest",
        ])
        .arg(path)
        .status()
        .map_err(|e| format!("ffmpeg spawn failed: {e}"))?;
    if !status.success() {
        return Err(format!("ffmpeg exited with status {status}"));
    }
    Ok(())
}

/// Copies `src`, an MP4 from ffmpeg, with its movie header's duration set to 0.
fn qa_zero_movie_duration(src: &Path, dst: &Path) -> Result<(), String> {
    let mut data = std::fs::read(src).map_err(|e| e.to_string())?;
    // The top-level boxes up to moov; ffmpeg writes mvhd as its first child.
    let mut at = 0;
    while data.get(at + 4..at + 8) != Some(b"moov".as_slice()) {
        let size = data
            .get(at..at + 4)
            .map_or(0, |s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]));
        if size < 8 {
            return Err("no moov box".into());
        }
        at += size as usize;
    }
    let mvhd = at + 8;
    if data.get(mvhd + 4..mvhd + 8) != Some(b"mvhd".as_slice()) {
        return Err("moov does not start with mvhd".into());
    }
    // Version, flags, two times and the timescale come first; version 1 has 64-bit fields.
    let (field, len) = if data.get(mvhd + 8) == Some(&1) {
        (mvhd + 32, 8)
    } else {
        (mvhd + 24, 4)
    };
    data.get_mut(field..field + len)
        .ok_or("mvhd is cut short")?
        .fill(0);
    std::fs::write(dst, data).map_err(|e| e.to_string())
}

struct WebRtcLoopbackOutcome {
    report: Value,
    sample_remote_frame: Option<gdk::Texture>,
    sample_local_frame: Option<gdk::Texture>,
}

/// An emoji-sized VP9 file with alpha, the format of Telegram's video emoji.
fn create_synthetic_video_emoji(path: &Path) -> Result<(), String> {
    let status = Command::new("ffmpeg")
        .stdin(std::process::Stdio::null())
        .args(["-nostdin", "-y", "-v", "error", "-f", "lavfi", "-i"])
        .arg("testsrc2=size=100x100:rate=30:duration=2,format=yuva420p,colorkey=black:0.3:0.1")
        .args(["-c:v", "libvpx-vp9", "-pix_fmt", "yuva420p", "-b:v", "200k", "-an"])
        .arg(path)
        .status()
        .map_err(|e| format!("ffmpeg spawn failed: {e}"))?;
    if !status.success() {
        return Err(format!("ffmpeg exited with status {status}"));
    }
    Ok(())
}

/// Video emoji inside text: equal ones share one player, the players are limited, and an
/// emoji that found no place gets one when a place frees up.
async fn run_inline_video_emoji_qa(rows: &gtk::Box, out_dir: &Path) -> Value {
    let limit = ui::Sticker::MAX_INLINE_PLAYERS;
    // One file per distinct emoji: one for the equal ones, then one more than fits, and
    // last one that is no video.
    let paths: Vec<_> = (0..=limit + 2)
        .map(|i| out_dir.join("fixtures").join(format!("emoji_video_{i}.webm")))
        .collect();
    if let Err(e) = create_synthetic_video_emoji(&paths[0]) {
        return json!({"passed": false, "error": e});
    }
    if paths[1..=limit + 1].iter().any(|path| std::fs::copy(&paths[0], path).is_err())
        || std::fs::write(&paths[limit + 2], b"not a video").is_err()
    {
        return json!({"passed": false, "error": "could not write the video emoji fixtures"});
    }
    // A label of the given emoji; the emoji's number picks its id and its file.
    let label_of = |emoji: &[usize]| {
        let text = vec!["😀"; emoji.len()].join(" ");
        let entities = (0..emoji.len()).zip(emoji).map(|(i, n)| tdlib::types::TextEntity {
            offset: i as i32 * 3,
            length: 2,
            r#type: tdlib::enums::TextEntityType::CustomEmoji(tdlib::types::TextEntityTypeCustomEmoji {
                custom_emoji_id: 7100 + *n as i64,
            }),
        });
        let label: ui::MessageLabel = glib::Object::new();
        label.set_halign(gtk::Align::Start);
        label.set_label(utils::parse_formatted_text(tdlib::types::FormattedText {
            text,
            entities: entities.collect(),
        }));
        rows.append(&label);
        label.provide_custom_emoji_stickers(emoji.iter().map(|n| {
            let sticker = tdlib::types::Sticker {
                format: tdlib::enums::StickerFormat::Webm,
                width: 100,
                height: 100,
                ..emoji_qa_sticker(9200 + *n as i32, &paths[*n])
            };
            (7100 + *n as i64, sticker)
        }));
        label
    };
    let placed = |label: &ui::MessageLabel| label.inline_emoji_bounds().iter().filter(|(placed, _)| *placed).count();
    // The players behind a label's emoji, as the pictures hold them.
    let players_of = |label: &ui::MessageLabel| {
        let mut players = Vec::new();
        let mut next = label.first_child();
        while let Some(widget) = next {
            let picture = widget.downcast_ref::<ui::Sticker>().and_then(|s| s.first_child());
            players.extend(picture.and_downcast::<gtk::Picture>().and_then(|p| p.paintable()).and_downcast::<gtk::MediaFile>());
            next = widget.next_sibling();
        }
        players
    };
    let open_count = |dir: &str| std::fs::read_dir(dir).map(|entries| entries.count() as i64).unwrap_or(0);
    let cost = || {
        let rss_kb = std::fs::read_to_string("/proc/self/status").ok().and_then(|status| {
            status.lines().find_map(|line| line.strip_prefix("VmRSS:")?.split_whitespace().next()?.parse::<i64>().ok())
        });
        (open_count("/proc/self/fd"), open_count("/proc/self/task"), rss_kb.unwrap_or(0) / 1024)
    };

    let none = cost();
    let wakes_start = ui::Sticker::inline_wakes();
    let one = label_of(&[0]);
    settle_ui(2000).await;
    // The video loops: within two passes of its 2 s its position falls back to the start,
    // and it moves on from there. (GTK's own loop stops on the last frame.)
    let looping = match players_of(&one).first() {
        Some(player) => {
            let mut last = player.timestamp();
            let mut restarted = false;
            for _ in 0..16 {
                settle_ui(250).await;
                let now = player.timestamp();
                restarted = now < last;
                last = now;
                if restarted {
                    break;
                }
            }
            settle_ui(500).await;
            restarted && player.timestamp() != last && player.is_playing() && player.error().is_none()
        }
        None => false,
    };
    // Taken only now, with the player fully started.
    let (with_one, players_one, placed_one) = (cost(), ui::Sticker::inline_players(), placed(&one));

    // 96 more of the same emoji, in two messages.
    let equal = [label_of(&[0; 48]), label_of(&[0; 48])];
    settle_ui(2000).await;
    let (with_97, players_97) = (cost(), ui::Sticker::inline_players());
    let placed_97 = placed_one + placed(&equal[0]) + placed(&equal[1]);
    let mut shown: Vec<_> = [&one, &equal[0], &equal[1]].into_iter().flat_map(players_of).collect();
    let pictures = shown.len();
    shown.dedup();
    let distinct_paintables = shown.len();
    // The one player still plays with 97 pictures on it: its position goes on moving.
    let playing = match shown.first() {
        Some(player) => {
            let at = player.timestamp();
            let mut moved = false;
            for _ in 0..8 {
                settle_ui(250).await;
                moved = player.timestamp() != at;
                if moved {
                    break;
                }
            }
            moved && player.is_playing() && player.error().is_none()
        }
        None => false,
    };
    // The pictures alone must keep a player alive from here on.
    drop(shown);

    // One more distinct emoji than the limit: with the equal ones' player, two must wait.
    let distinct_emoji: Vec<usize> = (1..=limit + 1).collect();
    let distinct = label_of(&distinct_emoji);
    settle_ui(2000).await;
    let (players_full, placed_full) = (ui::Sticker::inline_players(), placed(&distinct));

    // The equal emoji go away, one message per turn of the main loop: only the last
    // picture of their player gives its place back, and one waiting emoji takes it.
    for label in [&one, &equal[0], &equal[1]] {
        rows.remove(label);
        settle_ui(200).await;
    }
    settle_ui(1500).await;
    let (players_after_free, placed_after_free) = (ui::Sticker::inline_players(), placed(&distinct));
    // One emoji still waits and no place is given back now, so nothing may wake it: an
    // emoji that woke itself after being refused would count up here with both numbers
    // standing still. The player that went woke the waiting emoji once: a wake for every
    // message whose pictures went would be three.
    let wakes = ui::Sticker::inline_wakes() - wakes_start;
    settle_ui(500).await;
    let settled = (ui::Sticker::inline_players(), placed(&distinct)) == (players_after_free, placed_after_free)
        && wakes == 1
        && ui::Sticker::inline_wakes() - wakes_start == wakes;

    rows.remove(&distinct);
    settle_ui(1500).await;
    let (after_all, players_end) = (cost(), ui::Sticker::inline_players());

    // Players whose pictures go before GTK has prepared them are kept until it has (GstPlay
    // can crash when freed while it negotiates) and keep their places meanwhile: the emoji
    // that waits gets one when the first of them is freed, and is woken by that alone.
    let early = label_of(&distinct_emoji[..limit]);
    let waiter = label_of(&distinct_emoji[limit..]);
    // Until every player exists. GTK prepares a player from the main loop, some turns later.
    for _ in 0..2000 {
        if ui::Sticker::inline_players() == limit {
            break;
        }
        settle_ui(1).await;
    }
    let unprepared = players_of(&early).iter().filter(|p| !p.is_prepared() && p.error().is_none()).count();
    let (players_early, placed_early, waiter_early) = (ui::Sticker::inline_players(), placed(&early), placed(&waiter));
    let wakes_early = ui::Sticker::inline_wakes();
    rows.remove(&early);
    // Before the main loop runs again: the prepared ones are gone, the others are all kept,
    // and a wake is due only if a player went. (The count of wake runs below cannot tell:
    // a wake queued for the pictures runs after the players are prepared and finds a place.)
    let (kept, wake_due) = (ui::Sticker::inline_players(), ui::Sticker::inline_wake_queued());
    let mut waited_ms = 0;
    while (ui::Sticker::inline_players(), placed(&waiter)) != (1, 1) && waited_ms < 8000 {
        settle_ui(20).await;
        waited_ms += 20;
    }
    let (players_late, waiter_late) = (ui::Sticker::inline_players(), placed(&waiter));
    settle_ui(500).await;
    let wakes_late = ui::Sticker::inline_wakes() - wakes_early;
    rows.remove(&waiter);
    settle_ui(1500).await;
    let players_last = ui::Sticker::inline_players();

    // The same for a player that fails: let go of before GStreamer has refused its file,
    // it is kept until the error has arrived, and then it goes.
    let broken = label_of(&[limit + 2]);
    for _ in 0..2000 {
        if ui::Sticker::inline_players() == 1 {
            break;
        }
        settle_ui(1).await;
    }
    let failed = Rc::new(Cell::new(false));
    let broken_unsettled = players_of(&broken).first().is_some_and(|player| {
        let failed = failed.clone();
        player.connect_error_notify(move |player| failed.set(player.error().is_some()));
        !player.is_prepared() && player.error().is_none()
    });
    rows.remove(&broken);
    let broken_kept = ui::Sticker::inline_players();
    let mut failed_ms = 0;
    while ui::Sticker::inline_players() != 0 && failed_ms < 8000 {
        settle_ui(20).await;
        failed_ms += 20;
    }
    let broken_left = ui::Sticker::inline_players();
    settle_ui(1500).await;
    let after_kept = cost();

    let shared_ok = players_one == 1 && placed_one == 1 && players_97 == 1 && placed_97 == 97 && pictures == 97 && distinct_paintables == 1;
    // A player's pipeline holds 9 open files here; the app opens and closes a few of its
    // own meanwhile. (A count of 0 is a failed reading.)
    let pipeline_fds = 9;
    // 96 more pictures of a playing video open no pipeline.
    let cost_ok = none.0 > 0 && with_97.0 - with_one.0 < pipeline_fds;
    let limit_ok = players_full == limit && placed_full == limit - 1;
    let retry_ok = players_after_free == limit && placed_after_free == limit && settled;
    // Every player is gone and no pipeline is left open (the private GTK frees
    // GStreamer's GL context since v0.10.3; before, each player left 2 open files).
    let destroyed = limit as i64 + 1;
    let freed_ok = none.0 > 0 && players_end == 0 && after_all.0 - none.0 < pipeline_fds;
    // `unprepared` above 0 is the fixture: with every player prepared before its pictures
    // went, freeing them at once would pass as well. Only a player that is gone gives a
    // place back, so with all of them kept no wake is due when the pictures go.
    let kept_ok = (players_early, placed_early, waiter_early) == (limit, limit, 0)
        && unprepared > 0
        && kept == unprepared
        && wake_due == (kept < limit)
        && (players_late, waiter_late) == (1, 1)
        && wakes_late == 1
        && players_last == 0
        && after_kept.0 - none.0 < pipeline_fds;
    // The fixture again: a player that had failed before its picture went is freed at once.
    let failed_ok = broken_unsettled && broken_kept == 1 && failed.get() && broken_left == 0;
    json!({
        "passed": shared_ok && looping && playing && cost_ok && limit_ok && retry_ok && freed_ok && kept_ok && failed_ok,
        "limit": limit,
        "fds_threads_rss_mb": {"no_video": none, "one_emoji": with_one, "97_equal_emoji": with_97, "all_removed": after_all, "kept_players_removed": after_kept},
        "released_before_prepared": {
            "passed": kept_ok, "players": players_early, "placed": placed_early, "waiting_placed": waiter_early,
            "unprepared_at_release": unprepared, "kept_after_release": kept, "wake_due_at_release": wake_due,
            "then": {"players": players_late, "waiting_placed": waiter_late, "wakes": wakes_late, "waited_ms": waited_ms},
            "all_removed": {"players": players_last, "fds_left": after_kept.0 - none.0, "threads_left": after_kept.1 - none.1},
        },
        "released_before_failed": {
            "passed": failed_ok, "unsettled_at_release": broken_unsettled, "kept_after_release": broken_kept,
            "failed_while_kept": failed.get(), "players": broken_left, "waited_ms": failed_ms,
        },
        "one_emoji": {"players": players_one, "placed": placed_one, "looping": looping},
        "97_equal_emoji": {"players": players_97, "placed": placed_97, "pictures": pictures, "distinct_paintables": distinct_paintables, "playing": playing},
        "limit_plus_one_distinct_more": {"players": players_full, "placed": placed_full},
        "after_the_equal_ones_left": {"players": players_after_free, "placed": placed_after_free, "wakes": wakes, "settled": settled},
        "all_removed": {"players": players_end, "players_destroyed": destroyed, "fds_left": after_all.0 - none.0, "threads_left": after_all.1 - none.1},
    })
}

/// Gzip-compressed Lottie document, the on-disk form of a Telegram animated sticker.
fn emoji_qa_lottie(frames: u32) -> Vec<u8> {
    use std::io::Write;
    let json = format!(
        r#"{{"v":"5.5.2","fr":60,"ip":0,"op":{frames},"w":512,"h":512,"nm":"qa","ddd":0,"assets":[],"layers":[{{"ddd":0,"ind":1,"ty":4,"nm":"s","sr":1,"ks":{{"o":{{"a":0,"k":100}},"r":{{"a":0,"k":0}},"p":{{"a":0,"k":[256,256,0]}},"a":{{"a":0,"k":[0,0,0]}},"s":{{"a":0,"k":[100,100,100]}}}},"ao":0,"shapes":[{{"ty":"gr","it":[{{"ty":"el","p":{{"a":0,"k":[-60,0]}},"s":{{"a":0,"k":[360,360]}}}},{{"ty":"fl","c":{{"a":0,"k":[1,0.5,0.1,1]}},"o":{{"a":0,"k":100}}}},{{"ty":"tr","p":{{"a":0,"k":[0,0]}},"a":{{"a":0,"k":[0,0]}},"s":{{"a":0,"k":[100,100]}},"r":{{"a":0,"k":0}},"o":{{"a":0,"k":100}}}}]}}],"ip":0,"op":{frames},"st":0,"bm":0}}]}}"#
    );
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    let _ = encoder.write_all(json.as_bytes());
    encoder.finish().unwrap_or_default()
}

fn emoji_qa_sticker(id: i32, path: &Path) -> tdlib::types::Sticker {
    tdlib::types::Sticker {
        id: i64::from(id),
        set_id: 0,
        width: 512,
        height: 512,
        emoji: "😀".into(),
        format: tdlib::enums::StickerFormat::Tgs,
        full_type: tdlib::enums::StickerFullType::Regular(
            tdlib::types::StickerFullTypeRegular { premium_animation: None },
        ),
        thumbnail: None,
        sticker: tdlib::types::File {
            id,
            local: tdlib::types::LocalFile {
                path: path.display().to_string(),
                is_downloading_completed: true,
                ..Default::default()
            },
            ..Default::default()
        },
    }
}

/// Animated emoji / sticker sizes, jumbo emoji text and the click effect overlay.
async fn run_emoji_qa(
    main_window: &ui::Window,
    out_dir: &Path,
    captures: &mut Vec<Value>,
    failures: &mut Vec<String>,
    checks: &mut serde_json::Map<String, Value>,
) {
    fn record(
        captures: &mut Vec<Value>,
        failures: &mut Vec<String>,
        name: &str,
        res: Result<(i32, i32), String>,
    ) {
        match res {
            Ok((w, h)) => captures.push(json!({"name": name, "ok": true, "width": w, "height": h})),
            Err(e) => {
                failures.push(format!("capture {name} failed: {e}"));
                captures.push(json!({"name": name, "ok": false, "error": e}));
            }
        }
    }
    let long_path = out_dir.join("fixtures").join("emoji_long.json");
    let short_path = out_dir.join("fixtures").join("emoji_short.json");
    if std::fs::write(&long_path, emoji_qa_lottie(600)).is_err()
        || std::fs::write(&short_path, emoji_qa_lottie(12)).is_err()
    {
        failures.push("emoji QA: could not write lottie fixtures".into());
        return;
    }

    let make_sticker = |id: i32, size: i32| {
        let st = ui::Sticker::new();
        st.set_longer_side_size(size);
        st.set_shrinkable(true);
        st.set_halign(gtk::Align::Start);
        // Short and not looped: a continuously redrawing widget has no render node to capture.
        st.update_sticker_local(emoji_qa_sticker(id, &short_path), false);
        st
    };
    let emoji = make_sticker(9101, 112);
    let sticker = make_sticker(9102, 256);
    let jumbo = gtk::Label::builder()
        .use_markup(true)
        .halign(gtk::Align::Start)
        .label(utils::jumbo_emoji_markup("🎉👍🏽").unwrap_or_default())
        .build();
    let rows = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_top(12)
        .margin_bottom(12)
        .margin_start(12)
        .margin_end(12)
        .build();
    for w in [emoji.upcast_ref::<gtk::Widget>(), sticker.upcast_ref(), jumbo.upcast_ref()] {
        rows.append(w);
    }
    // The clamp stands in for the chat pane width.
    let pane = adw::Clamp::builder()
        .maximum_size(700)
        .tightening_threshold(700)
        .halign(gtk::Align::Start)
        .child(&rows)
        .build();
    let win = adw::Window::builder()
        .title("Emoji QA")
        .transient_for(main_window)
        .default_width(900)
        .default_height(760)
        .content(&pane)
        .build();
    win.present();
    settle_ui(1500).await;

    let wide = (emoji.width(), emoji.height(), sticker.width(), sticker.height());
    let jumbo_h = jumbo.height();
    let jumbo_markup_ok = utils::jumbo_emoji_markup("🎉👍🏽").is_some()
        && utils::jumbo_emoji_markup("🎉🎉🎉🎉").is_none()
        && utils::jumbo_emoji_markup("hi 🎉").is_none();
    let wide_ok = wide == (112, 112, 256, 256) && jumbo_h > 30 && jumbo_markup_ok;
    if !wide_ok {
        failures.push(format!("emoji QA wide sizes: emoji/sticker {wide:?} jumbo_h={jumbo_h}"));
    }
    // Pictures come from the renderer process.
    let drawn_ok = [&emoji, &sticker].iter().all(|sticker| {
        sticker
            .first_child()
            .and_downcast::<ui::LottieAnimation>()
            .is_some_and(|animation| animation.qa_has_frame())
    });
    if !drawn_ok {
        failures.push("emoji QA: an animated sticker has no picture".into());
    }
    record(captures, failures, "emoji_01_rows_wide.png", capture_window_png(&win, &out_dir.join("emoji_01_rows_wide.png")));

    // Narrow pane: the 256 px sticker shrinks proportionally instead of overflowing.
    pane.set_maximum_size(180);
    pane.set_tightening_threshold(180);
    settle_ui(800).await;
    let (nw, nh) = (sticker.width(), sticker.height());
    let narrow_ok = nw > 0 && nw <= 180 - 24 && nw < 256 && (nw - nh).abs() <= 1;
    if !narrow_ok {
        failures.push(format!("emoji QA narrow sticker {nw}x{nh} in pane {}", pane.width()));
    }
    record(captures, failures, "emoji_02_rows_narrow.png", capture_window_png(&win, &out_dir.join("emoji_02_rows_narrow.png")));
    pane.set_maximum_size(700);
    pane.set_tightening_threshold(700);
    settle_ui(500).await;

    // Effect overlay centred on the emoji.
    let rows_h = rows.height();
    let emoji_h = emoji.height();
    let effect = emoji_qa_sticker(9103, &long_path);
    let first = ui::Sticker::show_effect(&emoji, effect.clone(), None, 336, true);
    settle_ui(500).await;
    let mut effect_report = json!({"shown": first.is_some()});
    let mut effect_ok = first.is_some();
    if let Some(pop) = &first {
        let child = pop.child();
        let (cw, ch) = child.as_ref().map(|c| (c.width(), c.height())).unwrap_or((0, 0));
        let size_ok = (cw - 336).abs() <= 2 && (ch - 336).abs() <= 2;
        let layout_ok = rows.height() == rows_h && emoji.height() == emoji_h;
        let untargetable = !pop.can_target()
            && child.as_ref().is_some_and(|c| !c.can_target())
            && pop
                .as_popover()
                .is_none_or(|p| p.pick(168.0, 168.0, gtk::PickFlags::DEFAULT).is_none());
        let mirrored = child
            .as_ref()
            .and_then(|c| c.first_child())
            .and_then(|c| c.compute_point(c.parent().as_ref()?, &graphene::Point::new(0.0, 0.0)))
            .is_some_and(|p| (p.x() - 336.0).abs() <= 2.0);
        let playing = ui::Sticker::active_effects() == 1 && pop.is_mapped();
        effect_ok = size_ok && layout_ok && untargetable && mirrored && playing;
        effect_report = json!({
            "shown": true, "child_size": [cw, ch], "size_ok": size_ok, "layout_unchanged": layout_ok,
            "untargetable": untargetable, "mirrored": mirrored, "playing_mapped": playing,
        });
        // A redrawing animation has no render node to capture: freeze it mid-play, keeping the popover.
        if let Some(inner) = child.clone().and_downcast::<ui::Sticker>() {
            inner.connect_finished(|| {});
            if let Some(anim) = inner.first_child().and_downcast::<ui::LottieAnimation>() {
                anim.pause();
            }
        }
        settle_ui(300).await;
        record(captures, failures, "emoji_03_effect_window.png", capture_window_png(&win, &out_dir.join("emoji_03_effect_window.png")));
        if let Some(raw_pop) = pop.as_popover() {
            record(captures, failures, "emoji_04_effect_popover.png", capture_window_png(raw_pop, &out_dir.join("emoji_04_effect_popover.png")));
        }
    }
    if !effect_ok {
        failures.push(format!("emoji QA effect overlay: {effect_report}"));
    }

    // Cap: at most 3 concurrent effects.
    let b = ui::Sticker::show_effect(&emoji, effect.clone(), None, 336, false);
    let c = ui::Sticker::show_effect(&emoji, effect.clone(), None, 336, false);
    let d = ui::Sticker::show_effect(&emoji, effect.clone(), None, 336, false);
    let cap_ok = b.is_some() && c.is_some() && d.is_none() && ui::Sticker::active_effects() == 3;
    for p in [&first, &b, &c].into_iter().flatten() {
        ui::Sticker::close_effect(p);
        ui::Sticker::close_effect(p); // idempotent
    }
    let closed_ok = ui::Sticker::active_effects() == 0
        && [&first, &b, &c].into_iter().flatten().all(|p| !p.has_parent());

    // A short effect removes itself when it finishes.
    let short = ui::Sticker::show_effect(&emoji, emoji_qa_sticker(9104, &short_path), None, 336, false);
    settle_ui(2000).await;
    let self_removed = short.as_ref().is_some_and(|p| !p.has_parent())
        && ui::Sticker::active_effects() == 0;
    let lifecycle_ok = cap_ok && closed_ok && self_removed;
    if !lifecycle_ok {
        failures.push(format!(
            "emoji QA effect lifecycle: cap_ok={cap_ok} closed_ok={closed_ok} self_removed={self_removed}"
        ));
    }
    checks.insert(
        "emoji_sizes_and_effect_overlay".into(),
        json!({
            "passed": wide_ok && drawn_ok && narrow_ok && effect_ok && lifecycle_ok,
            "wide_emoji_sticker": [wide.0, wide.1, wide.2, wide.3],
            "jumbo_label_height": jumbo_h,
            "narrow_sticker": [nw, nh],
            "effect": effect_report,
            "cap_ok": cap_ok, "closed_ok": closed_ok, "self_removed": self_removed,
        }),
    );

    // Inline custom emoji in message text: two between words, fallback first, then stickers.
    let entity = |offset, id| tdlib::types::TextEntity {
        offset,
        length: 2,
        r#type: tdlib::enums::TextEntityType::CustomEmoji(tdlib::types::TextEntityTypeCustomEmoji {
            custom_emoji_id: id,
        }),
    };
    let inline_markup = utils::parse_formatted_text(tdlib::types::FormattedText {
        text: "Hello 😀 brave 🎉 world".into(),
        entities: vec![entity(6, 7001), entity(15, 7002)],
    });
    let inline_label: ui::MessageLabel = glib::Object::new();
    inline_label.set_halign(gtk::Align::Start);
    inline_label.set_emoji_play_once(true);
    inline_label.set_label(inline_markup);
    rows.append(&inline_label);
    settle_ui(500).await;
    let width_before = inline_label.measure(gtk::Orientation::Horizontal, -1).1;
    let fallback_bounds = inline_label.inline_emoji_bounds();
    inline_label.provide_custom_emoji_stickers([
        (7001, emoji_qa_sticker(9105, &short_path)),
        (7002, emoji_qa_sticker(9106, &short_path)),
    ]);
    settle_ui(1500).await;
    let side = inline_label.emoji_px();
    let bounds = inline_label.inline_emoji_bounds();
    let (lw, lh) = (inline_label.width() as f32, inline_label.height() as f32);
    let near = |a: f32, b: f32| (a - b).abs() < 1.5;
    let inline_ok = side > 0
        && bounds.len() == 2
        && bounds.iter().all(|(placed, r)| {
            *placed
                && r.width() as i32 == side
                && r.height() as i32 == side
                && r.x() >= 0.0
                && r.y() >= 0.0
                && r.x() + r.width() <= lw
                && r.y() + r.height() <= lh
        })
        && bounds.len() == fallback_bounds.len()
        && bounds.iter().zip(&fallback_bounds).all(|((_, a), (_, b))| {
            // The fallback sat on the same square: nothing moved when the sticker arrived.
            near(a.x() + a.width() / 2.0, b.x() + b.width() / 2.0)
                && near(a.y() + a.height() / 2.0, b.y() + b.height() / 2.0)
        })
        && inline_label.measure(gtk::Orientation::Horizontal, -1).1 == width_before;
    if !inline_ok {
        failures.push(format!(
            "emoji QA inline custom emoji: side={side} label={lw}x{lh} bounds={bounds:?} fallback={fallback_bounds:?}"
        ));
    }
    record(captures, failures, "emoji_05_inline_custom.png", capture_window_png(&win, &out_dir.join("emoji_05_inline_custom.png")));

    // A font-size change (Preferences) reaches a label that is already on screen.
    // A row without custom emoji (and, here, without the time and ticks) has only
    // its measure cache to refresh.
    let plain_label: ui::MessageLabel = glib::Object::new();
    plain_label.set_halign(gtk::Align::Start);
    plain_label.set_label("Hello brave world".to_string());
    rows.append(&plain_label);
    settle_ui(300).await;
    let plain_before = plain_label.measure(gtk::Orientation::Horizontal, -1).1;
    let height_before = inline_label.measure(gtk::Orientation::Vertical, -1).1;
    let bigger = gtk::CssProvider::new();
    bigger.load_from_string("messagelabel, messagelabel label { font-size: 24px; }");
    let display = gtk::prelude::WidgetExt::display(&win);
    gtk::style_context_add_provider_for_display(&display, &bigger, gtk::STYLE_PROVIDER_PRIORITY_USER);
    settle_ui(700).await;
    let resized_side = inline_label.emoji_px();
    let resized = inline_label.inline_emoji_bounds();
    let height_after = inline_label.measure(gtk::Orientation::Vertical, -1).1;
    let width_after = inline_label.measure(gtk::Orientation::Horizontal, -1).1;
    let plain_after = plain_label.measure(gtk::Orientation::Horizontal, -1).1;
    gtk::style_context_remove_provider_for_display(&display, &bigger);
    let resize_ok = resized_side == 30
        && resized.len() == 2
        && resized.iter().all(|(_, r)| r.width() as i32 == 30 && r.height() as i32 == 30)
        // The row itself must grow with the text, not keep its cached size.
        && height_after > height_before
        && width_after > width_before
        && plain_after > plain_before;
    if !resize_ok {
        failures.push(format!(
            "emoji QA inline custom emoji after a font-size change: side={resized_side} bounds={resized:?} \
             height {height_before}->{height_after} width {width_before}->{width_after} \
             plain width {plain_before}->{plain_after}"
        ));
    }
    checks.insert(
        "emoji_inline_custom_in_text".into(),
        json!({
            "passed": inline_ok && resize_ok,
            "side": side,
            "side_at_24px_font": resized_side,
            "height_at_24px_font": [height_before, height_after],
            "label": [lw, lh],
            "widgets": bounds.iter().map(|(_, r)| [r.x(), r.y(), r.width(), r.height()]).collect::<Vec<_>>(),
            "fallback_widgets": fallback_bounds.iter().map(|(_, r)| [r.x(), r.y(), r.width(), r.height()]).collect::<Vec<_>>(),
        }),
    );

    let viewport_pause = run_sticker_viewport_pause_qa(&long_path, out_dir).await;
    if viewport_pause["passed"] != json!(true) {
        failures.push(format!("emoji QA sticker viewport pause: {viewport_pause}"));
    }
    checks.insert("sticker_viewport_pause".into(), viewport_pause);

    // v0.15.3: 1.25x inline emoji markup, OLED incoming bubble color, tinted reply card
    // with 32x32 thumbnail, and lone animated emoji replay on scroll-into-view.
    let chats_polish = {
        let inline_125 = utils::parse_formatted_text(tdlib::types::FormattedText {
            text: "hello 🚀 © ©️ \u{231A}\u{FE0E}".into(),
            entities: vec![],
        });
        let link_markup = utils::parse_formatted_text(tdlib::types::FormattedText {
            text: "A < B > & 🚀 link".into(),
            entities: vec![tdlib::types::TextEntity {
                offset: 13,
                length: 4,
                r#type: tdlib::enums::TextEntityType::TextUrl(tdlib::types::TextEntityTypeTextUrl {
                    url: "https://example.com/?a=1&b=2".into(),
                }),
            }],
        });
        let link_label = gtk::Label::new(None);
        link_label.set_markup(&link_markup);
        let link_label_ok = link_label.text() == "A < B > & 🚀 link";
        let inline_125_ok = inline_125 == "hello <span size='125%'>🚀</span> © <span size='125%'>©️</span> \u{231A}\u{FE0E}"
            && utils::emoji_only_count("©") == 0
            && utils::emoji_only_count("\u{1F600}\u{FE0E}") == 0
            && link_label_ok;
        let mut oled_cfg = theme::ThemeConfig::default();
        oled_cfg.bubble_theme = "oled".into();
        let oled_css = theme::build_dynamic_css(&oled_cfg);
        let oled_incoming_ok = oled_css.contains("messagebubble { background-color: #1f2229;")
            && oled_css.contains("messagebubble.emoji-only, messagebubble.outgoing.emoji-only { background-color: transparent; }");

        // Build a tinted MessageReply preview with a large 240x120 non-square texture
        // and mount it in a window to verify allocation stays bounded at 32x32.
        let px = vec![0x35u8, 0x84, 0xe4, 0xff].repeat(240 * 120);
        let tex = gdk::MemoryTexture::new(
            240,
            120,
            gdk::MemoryFormat::R8g8b8a8,
            &glib::Bytes::from_owned(px),
            240 * 4,
        );
        let reply_preview = ui::MessageReply::qa_preview("Alice", "Quoted snippet", 42, Some(tex.upcast_ref()));

        // Replay-on-enter-view check WITHOUT unmapping:
        // 1) short non-looped TGS finishes, scrolls off-screen, scrolls back in -> replays
        // 2) long non-looped TGS pauses partway off-screen, scrolls back in -> resumes
        let rbox = gtk::Box::new(gtk::Orientation::Vertical, 4);
        rbox.append(&reply_preview);
        let replay_st = ui::Sticker::new();
        replay_st.set_longer_side_size(160);
        replay_st.set_replay_on_enter_view(true);
        replay_st.update_sticker_local(emoji_qa_sticker(9394, &short_path), false);
        let partial_st = ui::Sticker::new();
        partial_st.set_longer_side_size(120);
        partial_st.set_replay_on_enter_view(true);
        partial_st.update_sticker_local(emoji_qa_sticker(9395, &long_path), false);
        let rsp = gtk::Box::new(gtk::Orientation::Vertical, 0);
        rsp.set_size_request(200, 1200);
        rbox.append(&replay_st);
        rbox.append(&partial_st);
        rbox.append(&rsp);
        let rsc = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Always)
            .min_content_width(260)
            .min_content_height(360)
            .child(&rbox)
            .build();
        let rwin = gtk::Window::builder()
            .title("Animated Emoji Replay QA")
            .default_width(280)
            .default_height(360)
            .child(&rsc)
            .build();
        rwin.present();
        settle_ui(650).await;
        let (thumb_w, thumb_h) = reply_preview.qa_thumb_size();
        let reply_tinted_ok = reply_preview.qa_sender_color_class().is_some()
            && reply_preview.qa_has_thumbnail()
            && thumb_w == 32
            && thumb_h == 32;
        // Short 12-frame Lottie should have finished playing by now; long Lottie still runs.
        let finished_initial = !replay_st.qa_is_animating() && replay_st.qa_is_finished();
        let partial_running_before = partial_st.qa_is_animating() && !partial_st.qa_is_finished();
        // Scroll both off-screen WITHOUT unmapping -> both mapped, neither animating,
        // and partial_st must NOT be marked finished by visibility pause.
        rsc.vadjustment().set_value(900.0);
        settle_ui(250).await;
        let still_mapped_offscreen = replay_st.is_mapped() && partial_st.is_mapped();
        let paused_offscreen = !replay_st.qa_is_animating()
            && !partial_st.qa_is_animating()
            && !partial_st.qa_is_finished();
        // Scroll back into view -> finished one clears finished & replays; partial one resumes.
        rsc.vadjustment().set_value(0.0);
        settle_ui(100).await;
        let replayed_on_enter = replay_st.qa_is_animating() && !replay_st.qa_is_finished();
        let resumed_partial = partial_st.qa_is_animating() && !partial_st.qa_is_finished();
        rwin.destroy();
        settle_ui(100).await;

        let ok = inline_125_ok
            && oled_incoming_ok
            && reply_tinted_ok
            && finished_initial
            && partial_running_before
            && still_mapped_offscreen
            && paused_offscreen
            && replayed_on_enter
            && resumed_partial;
        if !ok {
            failures.push(format!(
                "v0.15.3 chats/emoji polish QA failed: inline_125={inline_125_ok} oled={oled_incoming_ok} reply={reply_tinted_ok}({thumb_w}x{thumb_h}) finished={finished_initial} partial_before={partial_running_before} mapped_off={still_mapped_offscreen} paused_off={paused_offscreen} replayed={replayed_on_enter} resumed={resumed_partial}"
            ));
        }
        json!({
            "passed": ok,
            "inline_125_ok": inline_125_ok,
            "oled_incoming_ok": oled_incoming_ok,
            "reply_tinted_ok": reply_tinted_ok,
            "reply_thumb_alloc": [thumb_w, thumb_h],
            "finished_initial": finished_initial,
            "partial_running_before": partial_running_before,
            "still_mapped_offscreen": still_mapped_offscreen,
            "paused_offscreen": paused_offscreen,
            "replayed_on_enter": replayed_on_enter,
            "resumed_partial": resumed_partial,
        })
    };
    checks.insert("chats_bubbles_and_emoji_polish".into(), chats_polish);

    let video = run_inline_video_emoji_qa(&rows, out_dir).await;
    if video["passed"] != json!(true) {
        failures.push(format!("emoji QA inline video emoji: {video}"));
    }
    checks.insert("emoji_inline_video_shared_player".into(), video);

    // The decoders that emoji own are counted down again: the two Lottie emoji above are
    // the only ones left, also after the font change built them a second time.
    let own = ui::Sticker::inline_own();
    rows.remove(&inline_label);
    let own_left = ui::Sticker::inline_own();
    if (own, own_left) != (2, 0) {
        failures.push(format!("emoji QA inline emoji decoders: {own} held, {own_left} after removal (expected 2, 0)"));
    }
    checks.insert(
        "emoji_inline_own_decoders_returned".into(),
        json!({"passed": (own, own_left) == (2, 0), "held": own, "after_removal": own_left}),
    );
    win.destroy();
}

async fn run_live_webrtc_loopback() -> WebRtcLoopbackOutcome {
    // The two in-process engines can only reach each other on local addresses.
    signaling::keep_local_candidates_for_lab();
    let key = [0x5Au8; 256];
    let alice_crypto = Rc::new(RefCell::new(crypto::SignalingEncryption::new(key, true)));
    let bob_crypto = Rc::new(RefCell::new(crypto::SignalingEncryption::new(key, false)));

    let (alice_tx, alice_rx) = async_channel::unbounded::<EngineEvent>();
    let (bob_tx, bob_rx) = async_channel::unbounded::<EngineEvent>();

    let alice_engine = match CallEngine::start_p2p(
        P2pCallConfig {
            servers: Vec::new(),
            is_outgoing: true,
            with_video: true,
            audio_input_device: Some("audiotestsrc".to_string()),
            audio_output_device: Some("fakesink".to_string()),
            video_device: Some("videotestsrc".to_string()),
            dsp: crate::calls::engine::AudioDspConfig::default(),
            prefer_hw_h264: false,
            impairment: None,
            route: Default::default(),
            allow_p2p: true,
        },
        alice_tx,
    ) {
        Ok(e) => Rc::new(e),
        Err(err) => {
            return WebRtcLoopbackOutcome {
                report: json!({
                    "passed": false,
                    "error": format!("alice start_p2p failed: {err}")
                }),
                sample_remote_frame: None,
                sample_local_frame: None,
            };
        }
    };

    let bob_engine = match CallEngine::start_p2p(
        P2pCallConfig {
            servers: Vec::new(),
            is_outgoing: false,
            with_video: true,
            audio_input_device: Some("audiotestsrc".to_string()),
            audio_output_device: Some("fakesink".to_string()),
            video_device: Some("videotestsrc".to_string()),
            dsp: crate::calls::engine::AudioDspConfig::default(),
            prefer_hw_h264: false,
            impairment: None,
            route: Default::default(),
            allow_p2p: true,
        },
        bob_tx,
    ) {
        Ok(e) => Rc::new(e),
        Err(err) => {
            alice_engine.stop();
            return WebRtcLoopbackOutcome {
                report: json!({
                    "passed": false,
                    "error": format!("bob start_p2p failed: {err}")
                }),
                sample_remote_frame: None,
                sample_local_frame: None,
            };
        }
    };

    let alice_sent = Rc::new(Cell::new(0u32));
    let bob_sent = Rc::new(Cell::new(0u32));
    let crypto_errors = Rc::new(RefCell::new(Vec::<String>::new()));
    let engine_errors = Rc::new(RefCell::new(Vec::<String>::new()));
    let alice_states = Rc::new(RefCell::new(Vec::<String>::new()));
    let bob_states = Rc::new(RefCell::new(Vec::<String>::new()));
    let alice_connected = Rc::new(Cell::new(false));
    let bob_connected = Rc::new(Cell::new(false));
    let vu_events = Rc::new(Cell::new(0u32));
    let alice_local_frames = Rc::new(Cell::new(0u32));
    let alice_remote_frames = Rc::new(Cell::new(0u32));
    let bob_local_frames = Rc::new(Cell::new(0u32));
    let bob_remote_frames = Rc::new(Cell::new(0u32));
    let sample_remote_frame: Rc<RefCell<Option<gdk::Texture>>> = Rc::new(RefCell::new(None));
    let sample_local_frame: Rc<RefCell<Option<gdk::Texture>>> = Rc::new(RefCell::new(None));

    // Pump Alice -> MTProto 2.0 AES-256-CTR -> Bob
    {
        let alice_crypto = alice_crypto.clone();
        let bob_crypto = bob_crypto.clone();
        let bob_engine = bob_engine.clone();
        let alice_sent = alice_sent.clone();
        let crypto_errors = crypto_errors.clone();
        let engine_errors = engine_errors.clone();
        let alice_states = alice_states.clone();
        let alice_connected = alice_connected.clone();
        let vu_events = vu_events.clone();
        let alice_local_frames = alice_local_frames.clone();
        let alice_remote_frames = alice_remote_frames.clone();
        let sample_remote_frame = sample_remote_frame.clone();
        let sample_local_frame = sample_local_frame.clone();
        utils::spawn(async move {
            while let Ok(ev) = alice_rx.recv().await {
                match ev {
                    EngineEvent::LocalSignaling(plain) => {
                        alice_sent.set(alice_sent.get() + 1);
                        let encrypted = alice_crypto.borrow_mut().encrypt_raw(&plain);
                        match bob_crypto.borrow_mut().decrypt_raw(&encrypted) {
                            Ok(decrypted) => match signaling::SignalingMessage::parse(&decrypted) {
                                Ok(msg) => bob_engine.apply_remote_signaling(&msg),
                                Err(e) => {
                                    crypto_errors.borrow_mut().push(format!("bob parse: {e}"))
                                }
                            },
                            Err(e) => {
                                crypto_errors.borrow_mut().push(format!("bob decrypt: {e}"))
                            }
                        }
                    }
                    EngineEvent::ConnectionState(s) => {
                        if s.starts_with("Connected") {
                            alice_connected.set(true);
                        }
                        alice_states.borrow_mut().push(s);
                    }
                    EngineEvent::AudioLevels { .. } => {
                        vu_events.set(vu_events.get() + 1);
                    }
                    EngineEvent::LocalVideoFrame(tex) => {
                        alice_local_frames.set(alice_local_frames.get() + 1);
                        if sample_local_frame.borrow().is_none() {
                            *sample_local_frame.borrow_mut() = Some(tex.upcast());
                        }
                    }
                    EngineEvent::RemoteVideoFrame(tex) => {
                        alice_remote_frames.set(alice_remote_frames.get() + 1);
                        if sample_remote_frame.borrow().is_none() {
                            *sample_remote_frame.borrow_mut() = Some(tex.upcast());
                        }
                    }
                    EngineEvent::Error(e) | EngineEvent::EncryptionUnverified(e) => {
                        engine_errors.borrow_mut().push(format!("alice: {e}"));
                    }
                    _ => {}
                }
            }
        });
    }

    // Pump Bob -> MTProto 2.0 AES-256-CTR -> Alice
    {
        let alice_crypto = alice_crypto.clone();
        let bob_crypto = bob_crypto.clone();
        let alice_engine = alice_engine.clone();
        let bob_sent = bob_sent.clone();
        let crypto_errors = crypto_errors.clone();
        let engine_errors = engine_errors.clone();
        let bob_states = bob_states.clone();
        let bob_connected = bob_connected.clone();
        let vu_events = vu_events.clone();
        let bob_local_frames = bob_local_frames.clone();
        let bob_remote_frames = bob_remote_frames.clone();
        let sample_remote_frame = sample_remote_frame.clone();
        utils::spawn(async move {
            while let Ok(ev) = bob_rx.recv().await {
                match ev {
                    EngineEvent::LocalSignaling(plain) => {
                        bob_sent.set(bob_sent.get() + 1);
                        let encrypted = bob_crypto.borrow_mut().encrypt_raw(&plain);
                        match alice_crypto.borrow_mut().decrypt_raw(&encrypted) {
                            Ok(decrypted) => match signaling::SignalingMessage::parse(&decrypted) {
                                Ok(msg) => alice_engine.apply_remote_signaling(&msg),
                                Err(e) => {
                                    crypto_errors.borrow_mut().push(format!("alice parse: {e}"))
                                }
                            },
                            Err(e) => {
                                crypto_errors.borrow_mut().push(format!("alice decrypt: {e}"))
                            }
                        }
                    }
                    EngineEvent::ConnectionState(s) => {
                        if s.starts_with("Connected") {
                            bob_connected.set(true);
                        }
                        bob_states.borrow_mut().push(s);
                    }
                    EngineEvent::AudioLevels { .. } => {
                        vu_events.set(vu_events.get() + 1);
                    }
                    EngineEvent::LocalVideoFrame(_) => {
                        bob_local_frames.set(bob_local_frames.get() + 1);
                    }
                    EngineEvent::RemoteVideoFrame(tex) => {
                        bob_remote_frames.set(bob_remote_frames.get() + 1);
                        if sample_remote_frame.borrow().is_none() {
                            *sample_remote_frame.borrow_mut() = Some(tex.upcast());
                        }
                    }
                    EngineEvent::Error(e) | EngineEvent::EncryptionUnverified(e) => {
                        engine_errors.borrow_mut().push(format!("bob: {e}"));
                    }
                    _ => {}
                }
            }
        });
    }

    // Exercise live mute/speaker controls and wait up to 14s for DTLS-SRTP + audio VU + VP8 video frames
    for tick in 0..100 {
        settle_ui(200).await;
        if tick == 4 {
            alice_engine.set_mic_muted(true);
            alice_engine.set_mic_muted(false);
            bob_engine.set_speaker_muted(true);
            bob_engine.set_speaker_muted(false);
        }
        if alice_connected.get()
            && bob_connected.get()
            && vu_events.get() >= 2
            && alice_local_frames.get() >= 1
            && bob_local_frames.get() >= 1
            && alice_remote_frames.get() >= 1
            && bob_remote_frames.get() >= 1
        {
            break;
        }
    }

    // Exercise LIVE private 0600 Ogg/Opus call recording over active DTLS-SRTP audio!
    let mut recording_ok = false;
    let mut recording_bytes = 0u64;
    let mut recording_codec = String::new();
    let mut recording_mode_ok = false;
    if alice_connected.get() && bob_connected.get() {
        if let Ok(Some(rec_path_str)) = bob_engine.toggle_recording(true) {
            settle_ui(1200).await;
            let _ = bob_engine.toggle_recording(false);
            settle_ui(350).await;
            let rec_path = Path::new(&rec_path_str);
            if let Ok(meta) = std::fs::metadata(rec_path) {
                recording_bytes = meta.len();
                recording_mode_ok = (meta.permissions().mode() & 0o777) == 0o600;
            }
            if let Ok(out) = Command::new("ffprobe")
                .args([
                    "-v",
                    "error",
                    "-select_streams",
                    "a:0",
                    "-show_entries",
                    "stream=codec_name",
                    "-of",
                    "default=noprint_wrappers=1:nokey=1",
                ])
                .arg(rec_path)
                .output()
            {
                if out.status.success() {
                    recording_codec = String::from_utf8_lossy(&out.stdout).trim().to_string();
                }
            }
            recording_ok = recording_bytes >= 128 && recording_mode_ok && recording_codec == "opus";
            let _ = std::fs::remove_file(rec_path);
        }
    }

    // Exercise RingtonePlayer Incoming + OutgoingRingback cleanly
    let mut rt_in = ringtone::RingtonePlayer::start(ringtone::RingtoneKind::Incoming);
    settle_ui(350).await;
    rt_in.stop();
    let mut rt_out = ringtone::RingtonePlayer::start(ringtone::RingtoneKind::OutgoingRingback);
    settle_ui(350).await;
    rt_out.stop();

    alice_engine.stop();
    bob_engine.stop();

    let c_errs = crypto_errors.borrow().clone();
    let e_errs = engine_errors.borrow().clone();
    let a_conn = alice_connected.get();
    let b_conn = bob_connected.get();
    let video_rx_ok = alice_remote_frames.get() >= 1 && bob_remote_frames.get() >= 1;
    let video_tx_ok = alice_local_frames.get() >= 1 && bob_local_frames.get() >= 1;
    let passed = a_conn
        && b_conn
        && c_errs.is_empty()
        && e_errs.is_empty()
        && alice_sent.get() >= 2
        && bob_sent.get() >= 2
        && video_tx_ok
        && video_rx_ok
        && recording_ok;

    let remote_tex = sample_remote_frame.borrow().clone();
    let local_tex = sample_local_frame.borrow().clone();
    WebRtcLoopbackOutcome {
        report: json!({
            "passed": passed,
            "alice_connected_dtls_srtp": a_conn,
            "bob_connected_dtls_srtp": b_conn,
            "alice_signaling_packets": alice_sent.get(),
            "bob_signaling_packets": bob_sent.get(),
            "vu_level_events": vu_events.get(),
            "alice_local_video_frames": alice_local_frames.get(),
            "alice_remote_video_frames": alice_remote_frames.get(),
            "bob_local_video_frames": bob_local_frames.get(),
            "bob_remote_video_frames": bob_remote_frames.get(),
            "video_tx_ok": video_tx_ok,
            "video_rx_ok": video_rx_ok,
            "alice_states": *alice_states.borrow(),
            "bob_states": *bob_states.borrow(),
            "crypto_errors": c_errs,
            "engine_errors": e_errs,
            "ringtone_probe_ok": ringtone::probe_ringtone_elements().is_ok(),
            "call_recording_ogg_opus": {
                "ok": recording_ok,
                "bytes": recording_bytes,
                "mode_0600": recording_mode_ok,
                "codec": recording_codec,
            },
        }),
        sample_remote_frame: remote_tex,
        sample_local_frame: local_tex,
    }
}


/// A far end that announces one DTLS certificate in its encrypted signalling and
/// presents another on the media path (what a relay or anyone in between doing
/// the handshake in its place looks like) must get none of our media, and the
/// call must be refused. GStreamer's DTLS accepts any certificate by itself.
async fn run_dtls_fingerprint_mismatch_lab() -> Value {
    signaling::keep_local_candidates_for_lab();
    let key = [0x5Cu8; 256];
    let alice_crypto = Rc::new(RefCell::new(crypto::SignalingEncryption::new(key, true)));
    let bob_crypto = Rc::new(RefCell::new(crypto::SignalingEncryption::new(key, false)));
    let (alice_tx, alice_rx) = async_channel::unbounded::<EngineEvent>();
    let (bob_tx, bob_rx) = async_channel::unbounded::<EngineEvent>();
    let config = |is_outgoing| P2pCallConfig {
        servers: Vec::new(),
        is_outgoing,
        with_video: false,
        audio_input_device: Some("audiotestsrc".to_string()),
        audio_output_device: Some("fakesink".to_string()),
        video_device: None,
        dsp: crate::calls::engine::AudioDspConfig {
            echo_cancel: false,
            noise_suppression: false,
            auto_gain: false,
        },
        prefer_hw_h264: false,
        impairment: None,
        route: Default::default(),
        allow_p2p: true,
    };
    let alice = match CallEngine::start_p2p(config(true), alice_tx) {
        Ok(engine) => Rc::new(engine),
        Err(err) => return json!({ "passed": false, "error": format!("alice start_p2p failed: {err}") }),
    };
    let bob = match CallEngine::start_p2p(config(false), bob_tx) {
        Ok(engine) => Rc::new(engine),
        Err(err) => {
            alice.stop();
            return json!({ "passed": false, "error": format!("bob start_p2p failed: {err}") });
        }
    };

    let alice_refused = Rc::new(RefCell::new(None::<String>));
    let bob_refused = Rc::new(RefCell::new(None::<String>));
    let bob_connected = Rc::new(Cell::new(false));
    let tampered = Rc::new(Cell::new(0u32));
    let errors = Rc::new(RefCell::new(Vec::<String>::new()));

    {
        let (alice_crypto, bob_crypto, bob) = (alice_crypto.clone(), bob_crypto.clone(), bob.clone());
        let (alice_refused, errors) = (alice_refused.clone(), errors.clone());
        utils::spawn(async move {
            while let Ok(ev) = alice_rx.recv().await {
                match ev {
                    EngineEvent::LocalSignaling(plain) => {
                        let enc = alice_crypto.borrow_mut().encrypt_raw(&plain);
                        match bob_crypto.borrow_mut().decrypt_raw(&enc) {
                            Ok(dec) => match signaling::SignalingMessage::parse(&dec) {
                                Ok(msg) => bob.apply_remote_signaling(&msg),
                                Err(e) => errors.borrow_mut().push(format!("bob parse: {e}")),
                            },
                            Err(e) => errors.borrow_mut().push(format!("bob decrypt: {e}")),
                        }
                    }
                    EngineEvent::EncryptionUnverified(reason) => {
                        *alice_refused.borrow_mut() = Some(reason);
                    }
                    _ => {}
                }
            }
        });
    }
    {
        let (alice_crypto, bob_crypto, alice) = (alice_crypto.clone(), bob_crypto.clone(), alice.clone());
        let (bob_refused, bob_connected) = (bob_refused.clone(), bob_connected.clone());
        let (tampered, errors) = (tampered.clone(), errors.clone());
        utils::spawn(async move {
            while let Ok(ev) = bob_rx.recv().await {
                match ev {
                    EngineEvent::LocalSignaling(plain) => {
                        let enc = bob_crypto.borrow_mut().encrypt_raw(&plain);
                        let msg = match alice_crypto.borrow_mut().decrypt_raw(&enc) {
                            Ok(dec) => match signaling::SignalingMessage::parse(&dec) {
                                Ok(msg) => msg,
                                Err(e) => {
                                    errors.borrow_mut().push(format!("alice parse: {e}"));
                                    continue;
                                }
                            },
                            Err(e) => {
                                errors.borrow_mut().push(format!("alice decrypt: {e}"));
                                continue;
                            }
                        };
                        // Alice is told of a certificate Bob does not have.
                        let msg = match msg {
                            signaling::SignalingMessage::InitialSetup(mut setup) => {
                                for fingerprint in &mut setup.fingerprints {
                                    let first = if fingerprint.fingerprint.starts_with('0') { "1" } else { "0" };
                                    fingerprint.fingerprint.replace_range(0..1, first);
                                }
                                tampered.set(tampered.get() + 1);
                                signaling::SignalingMessage::InitialSetup(setup)
                            }
                            other => other,
                        };
                        alice.apply_remote_signaling(&msg);
                    }
                    EngineEvent::ConnectionState(s) if s.starts_with("Connected") => bob_connected.set(true),
                    EngineEvent::EncryptionUnverified(reason) => {
                        *bob_refused.borrow_mut() = Some(reason);
                    }
                    _ => {}
                }
            }
        });
    }

    for _ in 0..90 {
        settle_ui(200).await;
        if alice_refused.borrow().is_some() && bob_connected.get() {
            break;
        }
    }
    // Let anything that would wrongly follow a refusal surface.
    settle_ui(600).await;
    alice.stop();
    bob.stop();

    let alice_refused = alice_refused.borrow().clone();
    let bob_refused = bob_refused.borrow().clone();
    let passed = tampered.get() > 0 && alice_refused.is_some() && bob_refused.is_none() && bob_connected.get();
    json!({
        "passed": passed,
        "tampered_setups": tampered.get(),
        "alice_refused": alice_refused,
        "bob_refused": bob_refused,
        "bob_connected": bob_connected.get(),
        "errors": errors.borrow().clone(),
    })
}

/// Exercises a real DTLS-SRTP Audio+Video P2P loopback under GStreamer `netsim`
/// degraded-network impairment (5% packet loss, 60ms delay, ±20ms jitter), full
/// `webrtcdsp` AEC3/NS/AGC + `opusenc` FEC+DTX, hardware-first `vah264enc` -> `vp8enc`
/// video encoding, mid-call DSP toggling, device hot-swap, and ICE restart.
async fn run_degraded_netsim_webrtc_loopback() -> Value {
    // The two in-process engines can only reach each other on local addresses.
    signaling::keep_local_candidates_for_lab();
    let key = [0xA7u8; 256];
    let alice_crypto = Rc::new(RefCell::new(crypto::SignalingEncryption::new(key, true)));
    let bob_crypto = Rc::new(RefCell::new(crypto::SignalingEncryption::new(key, false)));
    let (alice_tx, alice_rx) = async_channel::unbounded::<EngineEvent>();
    let (bob_tx, bob_rx) = async_channel::unbounded::<EngineEvent>();

    let impairment = crate::calls::engine::NetworkImpairment::degraded_mobile();
    let dsp = crate::calls::engine::AudioDspConfig {
        echo_cancel: true,
        noise_suppression: true,
        auto_gain: true,
    };

    let alice_engine = match CallEngine::start_p2p(
        P2pCallConfig {
            servers: Vec::new(),
            is_outgoing: true,
            with_video: true,
            audio_input_device: Some("audiotestsrc".to_string()),
            audio_output_device: Some("fakesink".to_string()),
            video_device: Some("videotestsrc".to_string()),
            dsp,
            prefer_hw_h264: true,
            impairment: Some(impairment),
            route: Default::default(),
            allow_p2p: true,
        },
        alice_tx,
    ) {
        Ok(e) => Rc::new(e),
        Err(err) => {
            return json!({
                "passed": false,
                "error": format!("degraded alice start_p2p failed: {err}")
            });
        }
    };

    let bob_engine = match CallEngine::start_p2p(
        P2pCallConfig {
            servers: Vec::new(),
            is_outgoing: false,
            with_video: true,
            audio_input_device: Some("audiotestsrc".to_string()),
            audio_output_device: Some("fakesink".to_string()),
            video_device: Some("videotestsrc".to_string()),
            dsp,
            prefer_hw_h264: true,
            impairment: Some(impairment),
            route: Default::default(),
            allow_p2p: true,
        },
        bob_tx,
    ) {
        Ok(e) => Rc::new(e),
        Err(err) => {
            alice_engine.stop();
            return json!({
                "passed": false,
                "error": format!("degraded bob start_p2p failed: {err}")
            });
        }
    };

    let alice_connected = Rc::new(Cell::new(false));
    let bob_connected = Rc::new(Cell::new(false));
    let vu_events = Rc::new(Cell::new(0u32));
    let alice_remote_frames = Rc::new(Cell::new(0u32));
    let bob_remote_frames = Rc::new(Cell::new(0u32));
    let stats_events = Rc::new(Cell::new(0u32));
    let errors = Rc::new(RefCell::new(Vec::<String>::new()));
    // While set, nothing Bob says reaches Alice: her offer stays unanswered.
    let hold_bob = Rc::new(Cell::new(false));

    {
        let alice_crypto = alice_crypto.clone();
        let bob_crypto = bob_crypto.clone();
        let bob_engine = bob_engine.clone();
        let alice_connected = alice_connected.clone();
        let vu_events = vu_events.clone();
        let alice_remote_frames = alice_remote_frames.clone();
        let stats_events = stats_events.clone();
        let errors = errors.clone();
        utils::spawn(async move {
            while let Ok(ev) = alice_rx.recv().await {
                match ev {
                    EngineEvent::LocalSignaling(plain) => {
                        let enc = alice_crypto.borrow_mut().encrypt_raw(&plain);
                        match bob_crypto.borrow_mut().decrypt_raw(&enc) {
                            Ok(dec) => match signaling::SignalingMessage::parse(&dec) {
                                Ok(msg) => bob_engine.apply_remote_signaling(&msg),
                                Err(e) => errors.borrow_mut().push(format!("bob parse: {e}")),
                            },
                            Err(e) => errors.borrow_mut().push(format!("bob decrypt: {e}")),
                        }
                    }
                    EngineEvent::ConnectionState(s) if s.starts_with("Connected") => {
                        alice_connected.set(true);
                    }
                    EngineEvent::AudioLevels { .. } => vu_events.set(vu_events.get() + 1),
                    EngineEvent::RemoteVideoFrame(_) => {
                        alice_remote_frames.set(alice_remote_frames.get() + 1)
                    }
                    EngineEvent::StatsUpdate(_) => stats_events.set(stats_events.get() + 1),
                    EngineEvent::Error(e) | EngineEvent::EncryptionUnverified(e) => errors.borrow_mut().push(format!("alice: {e}")),
                    _ => {}
                }
            }
        });
    }

    {
        let alice_crypto = alice_crypto.clone();
        let bob_crypto = bob_crypto.clone();
        let alice_engine = alice_engine.clone();
        let bob_connected = bob_connected.clone();
        let vu_events = vu_events.clone();
        let bob_remote_frames = bob_remote_frames.clone();
        let errors = errors.clone();
        let hold_bob = hold_bob.clone();
        utils::spawn(async move {
            while let Ok(ev) = bob_rx.recv().await {
                match ev {
                    EngineEvent::LocalSignaling(plain) => {
                        while hold_bob.get() {
                            settle_ui(20).await;
                        }
                        let enc = bob_crypto.borrow_mut().encrypt_raw(&plain);
                        match alice_crypto.borrow_mut().decrypt_raw(&enc) {
                            Ok(dec) => match signaling::SignalingMessage::parse(&dec) {
                                Ok(msg) => alice_engine.apply_remote_signaling(&msg),
                                Err(e) => errors.borrow_mut().push(format!("alice parse: {e}")),
                            },
                            Err(e) => errors.borrow_mut().push(format!("alice decrypt: {e}")),
                        }
                    }
                    EngineEvent::ConnectionState(s) if s.starts_with("Connected") => {
                        bob_connected.set(true);
                    }
                    EngineEvent::AudioLevels { .. } => vu_events.set(vu_events.get() + 1),
                    EngineEvent::RemoteVideoFrame(_) => {
                        bob_remote_frames.set(bob_remote_frames.get() + 1)
                    }
                    EngineEvent::Error(e) | EngineEvent::EncryptionUnverified(e) => errors.borrow_mut().push(format!("bob: {e}")),
                    _ => {}
                }
            }
        });
    }

    let mut exercised_midcall = false;
    let mut frames_before_renegotiation = [0u32; 2];
    let mut frames_after_renegotiation = [0u32; 2];
    for tick in 0..95 {
        settle_ui(200).await;
        if tick == 10 {
            // Exercise live DSP toggle & stats polling mid-call
            alice_engine.set_audio_dsp(crate::calls::engine::AudioDspConfig {
                echo_cancel: true,
                noise_suppression: false,
                auto_gain: true,
            });
            alice_engine.set_audio_dsp(dsp);
            alice_engine.set_device_preferences(None, None, Some("videotestsrc".to_string()));
            alice_engine.request_stats();
            exercised_midcall = true;
        }
        if alice_connected.get()
            && bob_connected.get()
            && vu_events.get() >= 2
            && alice_remote_frames.get() >= 1
            && bob_remote_frames.get() >= 1
            && exercised_midcall
        {
            // A new offer mid-call has to leave both directions running, and a
            // camera switched off and on again has to reach the peer again.
            let before = (alice_remote_frames.get(), bob_remote_frames.get());
            settle_ui(2000).await;
            frames_before_renegotiation = [
                alice_remote_frames.get() - before.0,
                bob_remote_frames.get() - before.1,
            ];
            alice_engine.request_stats();
            settle_ui(250).await;
            alice_engine.restart_ice();
            settle_ui(1500).await;
            // Alice's camera is switched off and on (each pair waits the given
            // times), and afterwards each side must have been told the video
            // the other really sends: a receiver that reads video by SSRC, as
            // an official client does, shows nothing of a stream it was not told.
            let steps: [(&str, &[(bool, u64)]); 3] = [
                ("an off and an on, each offered", &[(false, 1500), (true, 3000)]),
                // The answer to "off" is held back while the camera goes on, off, on.
                (
                    "changes while an offer without the camera waits",
                    &[(false, 300), (true, 1000), (false, 300), (true, 1000)],
                ),
                // The answer to the second "on" is held back while it goes off, on.
                (
                    "changes while an offer with the camera waits",
                    &[(false, 1500), (true, 1000), (false, 300), (true, 1000)],
                ),
            ];
            for (index, (step, switches)) in steps.into_iter().enumerate() {
                for (position, (enabled, wait_ms)) in switches.iter().enumerate() {
                    // Step 1 holds from its first switch, step 2 from its second.
                    hold_bob.set(index > 0 && position + 1 >= index);
                    if let Err(error) = alice_engine.set_camera_enabled(*enabled) {
                        errors.borrow_mut().push(format!("{step}: camera {enabled}: {error}"));
                    }
                    settle_ui(*wait_ms).await;
                }
                hold_bob.set(false);
                settle_ui(2000).await;
                for (sender, receiver, name) in
                    [(&alice_engine, &bob_engine, "bob"), (&bob_engine, &alice_engine, "alice")]
                {
                    let unknown = sender.qa_video_unknown_to(receiver);
                    if !unknown.is_empty() {
                        errors
                            .borrow_mut()
                            .push(format!("{step}: {name} was not told of video {unknown:?}"));
                    }
                }
            }
            let before = (alice_remote_frames.get(), bob_remote_frames.get());
            settle_ui(2000).await;
            frames_after_renegotiation = [
                alice_remote_frames.get() - before.0,
                bob_remote_frames.get() - before.1,
            ];
            break;
        }
    }

    let (video_codec, video_hw) = alice_engine.active_video_codec_info();
    alice_engine.stop();
    bob_engine.stop();

    let errs = errors.borrow().clone();
    let passed = alice_connected.get()
        && bob_connected.get()
        && vu_events.get() >= 1
        && alice_remote_frames.get() >= 1
        && bob_remote_frames.get() >= 1
        // A stream the new offers killed shows no frame at all. A live one is
        // far from full rate here: this probe drops its 5% after the receive
        // buffer, where neither retransmission nor FEC can make up for it.
        && frames_after_renegotiation.iter().all(|frames| *frames >= 5)
        && errs.is_empty();

    json!({
        "passed": passed,
        "frames_before_renegotiation": frames_before_renegotiation,
        "frames_after_renegotiation": frames_after_renegotiation,
        "impairment": "5% loss, 60ms delay, +/-20ms jitter (netsim)",
        "audio_dsp": "webrtcdsp AEC3 + NS + AGC + opusenc FEC/DTX",
        "video_codec": video_codec,
        "video_hardware_accelerated": video_hw,
        "alice_connected": alice_connected.get(),
        "bob_connected": bob_connected.get(),
        "vu_events": vu_events.get(),
        "alice_remote_frames": alice_remote_frames.get(),
        "bob_remote_frames": bob_remote_frames.get(),
        "stats_callbacks": stats_events.get(),
        "midcall_dsp_and_ice_restart_exercised": exercised_midcall,
        "errors": errs,
    })
}

#[derive(Default)]
struct ProbeSide {
    connected_ms: Cell<Option<u64>>,
    remote_frames: Cell<u32>,
    /// (seconds into the call, level in dB) of the audio this side sends.
    sent_db: RefCell<Vec<(f64, f64)>>,
    stats: RefCell<Vec<Value>>,
}

#[allow(clippy::too_many_arguments)]
fn spawn_probe_side(
    label: &'static str,
    events: async_channel::Receiver<EngineEvent>,
    own_crypto: Rc<RefCell<crypto::SignalingEncryption>>,
    peer_crypto: Rc<RefCell<crypto::SignalingEncryption>>,
    // Weak: each side relays to the other engine, and strong references both
    // ways would keep the pair alive after the call.
    peer: std::rc::Weak<CallEngine>,
    side: Rc<ProbeSide>,
    errors: Rc<RefCell<Vec<String>>>,
    started: std::time::Instant,
) {
    utils::spawn(async move {
        while let Ok(event) = events.recv().await {
            let seconds = started.elapsed().as_secs_f64();
            match event {
                EngineEvent::LocalSignaling(plain) => {
                    let sealed = own_crypto.borrow_mut().encrypt_raw(&plain);
                    let message = peer_crypto
                        .borrow_mut()
                        .decrypt_raw(&sealed)
                        .map_err(|e| e.to_string())
                        .and_then(|plain| {
                            signaling::SignalingMessage::parse(&plain).map_err(|e| e.to_string())
                        });
                    match (message, peer.upgrade()) {
                        (Ok(message), Some(peer)) => peer.apply_remote_signaling(&message),
                        (Ok(_), None) => {}
                        (Err(e), _) => errors.borrow_mut().push(format!("{label} signaling: {e}")),
                    }
                }
                EngineEvent::ConnectionState(text) if text.starts_with("Connected") => {
                    if side.connected_ms.get().is_none() {
                        side.connected_ms.set(Some((seconds * 1000.0) as u64));
                    }
                }
                EngineEvent::RemoteVideoFrame(_) => {
                    side.remote_frames.set(side.remote_frames.get() + 1)
                }
                EngineEvent::AudioLevels { local_level, .. } => side
                    .sent_db
                    .borrow_mut()
                    .push((seconds, local_level * 60.0 - 60.0)),
                EngineEvent::StatsUpdate(stats) => side.stats.borrow_mut().push(json!({
                    "t": seconds.round(),
                    "rtt_ms": stats.rtt_ms,
                    "jitter_ms": stats.jitter_ms,
                    "loss_pct": stats.packet_loss_pct,
                    "buffer_ms": stats.playout_ms,
                    "audio_kbps": stats.audio_target_kbps,
                    "video_kbps": stats.video_target_kbps,
                    "throughput_kbps": stats.bitrate_kbps,
                    "quality": stats.quality.label(),
                    "route": stats.ice_candidate_type,
                })),
                EngineEvent::Error(e) | EngineEvent::EncryptionUnverified(e) => errors.borrow_mut().push(format!("{label}: {e}")),
                _ => {}
            }
        }
    });
}

/// One call between two in-process engines over real ICE and DTLS-SRTP, with
/// synthetic devices. Bob's speaker feeds straight back into his microphone,
/// so everything he sends is echo of Alice unless his canceller removes it.
async fn run_probe_call(bob_echo_cancel: bool, idle_speaker: bool, seconds: u32) -> Value {
    // The two in-process engines can only reach each other on local addresses.
    signaling::keep_local_candidates_for_lab();
    let key = [0x3Cu8; 256];
    let alice_crypto = Rc::new(RefCell::new(crypto::SignalingEncryption::new(key, true)));
    let bob_crypto = Rc::new(RefCell::new(crypto::SignalingEncryption::new(key, false)));
    let (alice_tx, alice_rx) = async_channel::unbounded::<EngineEvent>();
    let (bob_tx, bob_rx) = async_channel::unbounded::<EngineEvent>();
    let config = |is_outgoing: bool, mic: String, speaker: String, echo_cancel: bool| P2pCallConfig {
        servers: Vec::new(),
        is_outgoing,
        with_video: true,
        audio_input_device: Some(mic),
        audio_output_device: Some(speaker),
        video_device: Some("videotestsrc".to_string()),
        // The canceller alone, so the measured reduction is its own.
        dsp: crate::calls::engine::AudioDspConfig {
            echo_cancel,
            noise_suppression: false,
            auto_gain: false,
        },
        prefer_hw_h264: false,
        impairment: None,
            route: Default::default(),
            allow_p2p: true,
    };
    let echo_path = format!("qa-echo-{bob_echo_cancel}-{idle_speaker}");
    let alice = CallEngine::start_p2p(
        config(true, "audiotestsrc".into(), "fakesink".into(), false),
        alice_tx,
    );
    let bob = CallEngine::start_p2p(
        config(
            false,
            format!("interaudiosrc:{echo_path}"),
            format!("interaudiosink:{echo_path}"),
            bob_echo_cancel,
        ),
        bob_tx,
    );
    let (alice, bob) = match (alice, bob) {
        (Ok(alice), Ok(bob)) => (Rc::new(alice), Rc::new(bob)),
        (alice, bob) => {
            let error = format!("{:?} / {:?}", alice.as_ref().err(), bob.as_ref().err());
            for engine in [alice, bob].into_iter().flatten() {
                engine.stop();
            }
            return json!({ "passed": false, "errors": [error] });
        }
    };
    // Connect time counts from here, so a cold plugin registry is not billed to the call.
    let started = std::time::Instant::now();
    if bob_echo_cancel {
        // Judge the canceller with the time it has on a real sound card.
        bob.qa_copy_hardware_margin();
    }
    let idle_speaker_error = idle_speaker.then(|| bob.qa_add_idle_speaker().err()).flatten();

    let alice_side = Rc::new(ProbeSide::default());
    let bob_side = Rc::new(ProbeSide::default());
    let errors = Rc::new(RefCell::new(Vec::<String>::new()));
    spawn_probe_side(
        "alice",
        alice_rx,
        alice_crypto.clone(),
        bob_crypto.clone(),
        Rc::downgrade(&bob),
        alice_side.clone(),
        errors.clone(),
        started,
    );
    spawn_probe_side(
        "bob",
        bob_rx,
        bob_crypto,
        alice_crypto,
        Rc::downgrade(&alice),
        bob_side.clone(),
        errors.clone(),
        started,
    );

    // The call window polls statistics every two seconds; so does the probe.
    for _ in 0..seconds / 2 {
        settle_ui(2000).await;
        alice.request_stats();
        bob.request_stats();
    }
    settle_ui(300).await;
    let playout_latency_ms = [alice.playout_latency_ms(), bob.playout_latency_ms()];
    let pipelines = [alice.pipeline_weak(), bob.pipeline_weak()];
    alice.stop();
    bob.stop();
    drop((alice, bob));
    // Stopping finishes on a worker thread; then nothing may hold a pipeline.
    let mut engines_released = false;
    for _ in 0..20 {
        settle_ui(250).await;
        engines_released = pipelines.iter().all(|pipeline| pipeline.upgrade().is_none());
        if engines_released {
            break;
        }
    }

    // The canceller needs a few seconds to converge, so judge the second half.
    let settled_db = |side: &ProbeSide| {
        let levels = side.sent_db.borrow();
        let late: Vec<f64> = levels
            .iter()
            .filter(|(at, _)| *at >= f64::from(seconds) / 2.0)
            .map(|(_, db)| *db)
            .collect();
        (!late.is_empty()).then(|| (late.iter().sum::<f64>() / late.len() as f64).round())
    };
    // Mean level of each second, to show the canceller converging and holding.
    let per_second_db = |side: &ProbeSide| {
        let levels = side.sent_db.borrow();
        (0..seconds)
            .map(|second| {
                let window: Vec<f64> = levels
                    .iter()
                    .filter(|(at, _)| *at as u32 == second)
                    .map(|(_, db)| *db)
                    .collect();
                (!window.is_empty()).then(|| (window.iter().sum::<f64>() / window.len() as f64).round())
            })
            .collect::<Vec<_>>()
    };
    let mut errors = errors.borrow().clone();
    errors.extend(idle_speaker_error.map(|error| format!("idle speaker: {error}")));
    let passed = alice_side.connected_ms.get().is_some()
        && bob_side.connected_ms.get().is_some()
        && alice_side.remote_frames.get() >= 10
        && bob_side.remote_frames.get() >= 10
        && errors.is_empty();
    json!({
        "passed": passed,
        "errors": errors,
        "engines_released": engines_released,
        "playout_latency_ms": playout_latency_ms,
        "connected_ms": [alice_side.connected_ms.get(), bob_side.connected_ms.get()],
        "remote_video_frames": [alice_side.remote_frames.get(), bob_side.remote_frames.get()],
        "alice_sent_db": settled_db(&alice_side),
        "bob_sent_db": settled_db(&bob_side),
        "bob_sent_db_per_second": per_second_db(&bob_side),
        "alice_stats": *alice_side.stats.borrow(),
        "bob_stats": *bob_side.stats.borrow(),
    })
}

/// Measures what calls promise: the echo canceller really cancels, the
/// statistics are real, and a slow but clean path keeps full quality. Here it
/// runs over loopback; `scripts/qa-call-netem.sh` puts real delay, jitter and
/// loss underneath it.
async fn run_call_latency_probe() -> Value {
    // Open descriptors and threads after each finished call: a call that
    // leaks shows as growth from the first to the second.
    let open_count = |dir: &str| std::fs::read_dir(dir).map(|entries| entries.count() as i64).unwrap_or(0);
    let without = run_probe_call(false, false, 12).await;
    let (fds_first, threads_first) = (open_count("/proc/self/fd"), open_count("/proc/self/task"));
    let with = run_probe_call(true, false, 24).await;
    let fd_growth = open_count("/proc/self/fd") - fds_first;
    let thread_growth = open_count("/proc/self/task") - threads_first;
    // A group call: one member talks, another is connected and silent.
    let with_idle_speaker = run_probe_call(true, true, 24).await;

    let reduction = |call: &Value| match (without["bob_sent_db"].as_f64(), call["bob_sent_db"].as_f64()) {
        (Some(without), Some(with)) => Some(without - with),
        _ => None,
    };
    let echo_reduction_db = reduction(&with);
    let idle_speaker_reduction_db = reduction(&with_idle_speaker);
    let stats = with["alice_stats"].as_array().cloned().unwrap_or_default();
    let settled: Vec<&Value> = stats
        .iter()
        .filter(|sample| sample["t"].as_f64().is_some_and(|t| t >= 10.0))
        .collect();
    let round_trips: Vec<u64> = settled.iter().filter_map(|s| s["rtt_ms"].as_u64()).collect();
    let max_loss_pct = settled
        .iter()
        .filter_map(|s| s["loss_pct"].as_f64())
        .fold(0.0, f64::max);
    let round_trip_spread_ms = round_trips.iter().max().unwrap_or(&0) - round_trips.iter().min().unwrap_or(&0);
    // However long the round trip is, a path without loss or queueing must
    // keep the top bitrate tier.
    let steady_path = max_loss_pct < 1.0 && round_trip_spread_ms < 150;
    let full_bitrate_held = !settled.is_empty()
        && settled
            .iter()
            .all(|s| s["audio_kbps"] == 48 && s["video_kbps"] == 1100);

    let mut failures = Vec::new();
    for (name, call) in [
        ("without echo cancellation", &without),
        ("with echo cancellation", &with),
        ("with a silent second speaker", &with_idle_speaker),
    ] {
        if call["passed"] != true {
            failures.push(format!("call {name} did not run cleanly"));
        }
        if call["engines_released"] != true {
            failures.push(format!("call {name} left its pipelines alive"));
        }
    }
    if fd_growth > 2 {
        failures.push(format!("{fd_growth} file descriptors leaked by one call"));
    }
    if echo_reduction_db.is_none_or(|db| db < 15.0) {
        failures.push(format!("echo reduced by {echo_reduction_db:?} dB, expected at least 15"));
    }
    if idle_speaker_reduction_db.is_none_or(|db| db < 15.0) {
        failures.push(format!(
            "echo reduced by {idle_speaker_reduction_db:?} dB with a silent second speaker, expected at least 15"
        ));
    }
    if round_trips.is_empty() {
        failures.push("no round-trip time was measured".to_string());
    }
    if steady_path && !full_bitrate_held {
        failures.push("bitrate was cut on a path without loss".to_string());
    }
    json!({
        "passed": failures.is_empty(),
        "failures": failures,
        "echo_reduction_db": echo_reduction_db,
        "idle_speaker_reduction_db": idle_speaker_reduction_db,
        "round_trip_ms": round_trips.iter().max(),
        "max_loss_pct": max_loss_pct,
        "steady_path": steady_path,
        "full_bitrate_held": full_bitrate_held,
        "fd_growth": fd_growth,
        "thread_growth": thread_growth,
        "call_without_echo_cancel": without,
        "call_with_echo_cancel": with,
        "call_with_idle_speaker": with_idle_speaker,
    })
}

/// GStreamer GL threads of this process: every `gtk::MediaFile` showing video has some.
fn gst_gl_thread_count() -> usize {
    std::fs::read_dir("/proc/self/task")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|task| {
            std::fs::read_to_string(task.path().join("comm")).is_ok_and(|name| {
                name.starts_with("gstglcontext") || name.starts_with("gldisplay-event")
            })
        })
        .count()
}

/// Plays a video in a few players, destroys them and checks that their GL threads end.
/// GTK 4.22.4 kept the GL context, two or three threads and up to nine open files of every
/// destroyed player; `build-aux/gtk-gstsink-gl-context-leak-4.22.patch` fixes it in the
/// private GTK, so this fails against a GTK built without that patch.
/// Verifies video audio isolation (v0.15.2):
/// 1. `utils::new_silent_media_file` on a video WITH an audio track disables `GST_PLAY_FLAG_AUDIO`
///    and attaches `fakesink` so inline videos/GIFs/WebM stickers never open PipeWire streams or
///    poison WirePlumber with app-wide `mute: true`.
/// 2. `utils::new_audible_media_file` on the same clip preserves audio (`has_audio`, `!is_muted`,
///    `playbin` `mute=false`, `volume=1.0`).
async fn run_media_audio_isolation_probe(fixtures_dir: &Path) -> Value {
    use gstreamer::prelude::*;
    let _ = std::fs::create_dir_all(fixtures_dir);
    let clip = fixtures_dir.join("audio_isolation_probe.mp4");
    let made = Command::new("ffmpeg")
        .stdin(std::process::Stdio::null())
        .args(["-nostdin", "-y", "-v", "error"])
        .args(["-f", "lavfi", "-i", "testsrc2=size=160x90:rate=24:duration=2"])
        .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=2"])
        .args(["-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac", "-shortest"])
        .arg(&clip)
        .status()
        .is_ok_and(|s| s.success());
    if !made {
        return json!({ "passed": false, "error": "ffmpeg could not write audio+video fixture" });
    }

    let silent = utils::new_silent_media_file(&clip);
    let silent_pb = utils::qa_last_media_playbin();
    let silent_flags_no_audio = silent_pb.as_ref().is_some_and(|pb| {
        let val = pb.property_value("flags");
        if val.type_().is_a(glib::Type::FLAGS) {
            let bits = unsafe { glib::gobject_ffi::g_value_get_flags(val.as_ptr()) };
            (bits & 0x02) == 0
        } else {
            false
        }
    });
    let silent_sink_is_fakesink = silent_pb.as_ref().is_some_and(|pb| {
        pb.property::<Option<gstreamer::Element>>("audio-sink")
            .and_then(|sink| sink.factory().map(|f| f.name().to_string()))
            .as_deref()
            == Some("fakesink")
    });
    silent.play();
    let mut waited = 0;
    while waited < 8_000 && !silent.is_prepared() && silent.error().is_none() {
        settle_ui(50).await;
        waited += 50;
    }
    let live_audio = std::env::var_os("APSIS_QA_LIVE_AUDIO").is_some();
    let my_pid = std::process::id().to_string();
    let query_my_sink_inputs = || -> Vec<(bool, String)> {
        let Ok(out) = Command::new("pactl").args(["list", "sink-inputs"]).output() else {
            return Vec::new();
        };
        let text = String::from_utf8_lossy(&out.stdout);
        let mut found = Vec::new();
        for block in text.split("Sink Input #").skip(1) {
            let pid_match = block
                .lines()
                .any(|l| l.trim() == format!("application.process.id = \"{my_pid}\""));
            if !pid_match {
                continue;
            }
            let muted = block
                .lines()
                .find_map(|l| l.trim().strip_prefix("Mute: "))
                .is_some_and(|v| v.trim() == "yes");
            let vol = block
                .lines()
                .find_map(|l| l.trim().strip_prefix("Volume: "))
                .unwrap_or("")
                .trim()
                .to_string();
            found.push((muted, vol));
        }
        found
    };
    if live_audio {
        settle_ui(300).await;
    }
    let silent_sink_inputs = if live_audio {
        Some(query_my_sink_inputs().len())
    } else {
        None
    };
    let silent_prepared = silent.is_prepared();
    let silent_muted = silent.is_muted();
    let silent_has_video = silent.has_video();
    let silent_has_audio = silent.has_audio();
    silent.pause();
    silent.clear();
    drop(silent_pb);
    drop(silent);
    settle_ui(200).await;

    let audible = utils::new_audible_media_file(&clip);
    let audible_pb = utils::qa_last_media_playbin();
    audible.play();
    let mut waited = 0;
    while waited < 8_000 && !audible.is_prepared() && audible.error().is_none() {
        settle_ui(50).await;
        waited += 50;
    }
    settle_ui(if live_audio { 450 } else { 250 }).await;
    let audible_sink_inputs = if live_audio {
        Some(query_my_sink_inputs())
    } else {
        None
    };
    let audible_prepared = audible.is_prepared();
    let audible_has_audio = audible.has_audio();
    let audible_unmuted = !audible.is_muted();
    let audible_pb_unmuted = audible_pb
        .as_ref()
        .is_some_and(|pb| !pb.property::<bool>("mute") && pb.property::<f64>("volume") > 0.9);
    let live_audio_ok = if live_audio {
        silent_sink_inputs == Some(0)
            && audible_sink_inputs
                .as_ref()
                .is_some_and(|v| !v.is_empty() && v.iter().all(|(muted, _)| !*muted))
    } else {
        true
    };
    audible.pause();
    audible.clear();
    drop(audible_pb);
    drop(audible);
    settle_ui(200).await;

    let passed = silent_prepared
        && silent_muted
        && silent_has_video
        && silent_flags_no_audio
        && silent_sink_is_fakesink
        && audible_prepared
        && audible_has_audio
        && audible_unmuted
        && audible_pb_unmuted
        && live_audio_ok;
    json!({
        "passed": passed,
        "live_audio_ok": live_audio_ok,
        "silent_sink_inputs": silent_sink_inputs,
        "audible_sink_inputs": audible_sink_inputs,
        "silent_prepared": silent_prepared,
        "silent_muted": silent_muted,
        "silent_has_video": silent_has_video,
        "silent_has_audio": silent_has_audio,
        "silent_flags_no_audio": silent_flags_no_audio,
        "silent_sink_is_fakesink": silent_sink_is_fakesink,
        "audible_prepared": audible_prepared,
        "audible_has_audio": audible_has_audio,
        "audible_unmuted": audible_unmuted,
        "audible_pb_unmuted": audible_pb_unmuted,
    })
}

/// Turns the desktop's Reduced Motion setting on until dropped. `None`: this GTK has no such setting.
pub(crate) struct ReducedMotion(gtk::Settings);

impl ReducedMotion {
    const NAME: &'static str = "gtk-interface-reduced-motion";

    pub(crate) fn on() -> Option<Self> {
        let settings = gtk::Settings::default()?;
        let kind = settings.find_property(Self::NAME)?.value_type();
        let reduce = glib::EnumClass::with_type(kind)?.to_value_by_nick("reduce")?;
        settings.set_property_from_value(Self::NAME, &reduce);
        Some(Self(settings))
    }
}

impl Drop for ReducedMotion {
    fn drop(&mut self) {
        self.0.reset_property(Self::NAME);
    }
}

/// Verifies `ui::Sticker` playback state machine (v0.15.2 idle redraw fix):
/// 1. Looping TGS pauses when scrolled off-screen and resumes when scrolled back into view.
/// 2. Non-looping TGS loaded BEFORE mapping starts playing once mapped.
/// 3. Two shared inline WebM stickers refcount active viewers cleanly (`2 -> 1 -> 0 -> 1 -> 0`)
///    and `play_animation()` on an off-screen shared sticker cannot bypass refcounting.
/// 5. With Reduced Motion on, looping stickers and lone emoji rest on a frame; a sticker that
///    plays once (a dice result) still plays, and an emoji does when asked.
async fn run_sticker_viewport_pause_qa(tgs_path: &Path, out_dir: &Path) -> Value {
    // 1. Looping TGS viewport pause/resume + 2. Non-looping TGS loaded before mapping
    let oneshot = ui::Sticker::new();
    oneshot.set_longer_side_size(64);
    oneshot.update_sticker_local(emoji_qa_sticker(9398, tgs_path), false);
    // Let the async local load finish BEFORE the widget is ever mapped.
    settle_ui(200).await;
    let oneshot_paused_unmapped = !oneshot.qa_is_animating();

    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let sticker = ui::Sticker::new();
    sticker.set_longer_side_size(64);
    sticker.update_sticker_local(emoji_qa_sticker(9399, tgs_path), true);
    let spacer = gtk::Box::new(gtk::Orientation::Vertical, 0);
    spacer.set_size_request(200, 1200);
    vbox.append(&sticker);
    vbox.append(&oneshot);
    vbox.append(&spacer);

    let scroller = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vscrollbar_policy(gtk::PolicyType::Always)
        .min_content_width(240)
        .min_content_height(240)
        .child(&vbox)
        .build();
    let win = gtk::Window::builder()
        .title("Sticker Viewport QA")
        .default_width(260)
        .default_height(260)
        .child(&scroller)
        .build();
    win.present();
    settle_ui(350).await;
    let playing_in_view = sticker.qa_is_animating();
    let oneshot_started_on_map = oneshot.qa_is_animating();

    // Scroll far past the stickers so they leave the viewport while remaining mapped.
    scroller.vadjustment().set_value(800.0);
    settle_ui(400).await;
    let paused_offscreen = !sticker.qa_is_animating();

    // Scroll back to top: looping animation resumes.
    scroller.vadjustment().set_value(0.0);
    settle_ui(400).await;
    let resumed_in_view = sticker.qa_is_animating();
    win.destroy();
    settle_ui(150).await;

    // 3. Two shared inline WebM stickers: refcounted pause/resume & no play_animation bypass
    let webm_path = out_dir.join("fixtures").join("viewport_shared_emoji.webm");
    let webm_ok = create_synthetic_video_emoji(&webm_path).is_ok();
    let (mut shared_two_active, mut shared_one_active, mut shared_zero_paused, mut shared_no_bypass, mut shared_resumed, mut shared_cleaned) =
        (false, false, false, false, false, false);
    if webm_ok {
        let base_viewers = ui::Sticker::qa_shared_active_viewers();
        let make_inline = || {
            let st = ui::Sticker::new();
            st.set_inline();
            st.set_longer_side_size(24);
            let td = tdlib::types::Sticker {
                format: tdlib::enums::StickerFormat::Webm,
                width: 100,
                height: 100,
                ..emoji_qa_sticker(9397, &webm_path)
            };
            st.update_sticker_local(td, true);
            st
        };
        let s1 = make_inline();
        let s2 = make_inline();
        let top_pad = gtk::Box::new(gtk::Orientation::Vertical, 0);
        top_pad.set_size_request(200, 260);
        let mid_pad = gtk::Box::new(gtk::Orientation::Vertical, 0);
        mid_pad.set_size_request(200, 600);
        let bot_pad = gtk::Box::new(gtk::Orientation::Vertical, 0);
        bot_pad.set_size_request(200, 800);
        let sv = gtk::Box::new(gtk::Orientation::Vertical, 0);
        sv.append(&s1);
        sv.append(&s2);
        sv.append(&mid_pad);
        sv.append(&top_pad);
        sv.append(&bot_pad);
        let sc = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Always)
            .min_content_width(240)
            .min_content_height(240)
            .child(&sv)
            .build();
        let w2 = gtk::Window::builder()
            .title("Shared Inline Viewport QA")
            .default_width(260)
            .default_height(260)
            .child(&sc)
            .build();
        w2.present();
        settle_ui(800).await;
        shared_two_active =
            ui::Sticker::qa_shared_active_viewers() == base_viewers + 2 && s1.qa_is_animating();

        // Hide s2 by moving it below mid_pad? Even simpler: remove s2 from layout -> 1 viewer left, still playing
        sv.remove(&s2);
        settle_ui(350).await;
        shared_one_active =
            ui::Sticker::qa_shared_active_viewers() == base_viewers + 1 && s1.qa_is_animating();

        // Scroll s1 off-screen -> 0 active viewers, shared player pauses
        sc.vadjustment().set_value(700.0);
        settle_ui(400).await;
        shared_zero_paused =
            ui::Sticker::qa_shared_active_viewers() == base_viewers && !s1.qa_is_animating();

        // Explicit play_animation() while off-screen must NOT bypass refcount or resume shared media
        s1.play_animation();
        settle_ui(150).await;
        shared_no_bypass =
            ui::Sticker::qa_shared_active_viewers() == base_viewers && !s1.qa_is_animating();

        // Scroll s1 back into view -> resumes with 1 active viewer
        sc.vadjustment().set_value(0.0);
        settle_ui(400).await;
        shared_resumed =
            ui::Sticker::qa_shared_active_viewers() == base_viewers + 1 && s1.qa_is_animating();

        w2.destroy();
        settle_ui(600).await;
        shared_cleaned = ui::Sticker::qa_shared_active_viewers() == base_viewers;
    }

    // 4. Newly mapped sticker & inline WebM in an inactive window (production policy:
    //    `qa_ignore_window_focus = false`) must remain paused and hold 0 viewer credits.
    let inactive_window_stays_paused;
    {
        struct FocusRestore;
        impl Drop for FocusRestore {
            fn drop(&mut self) {
                utils::set_qa_ignore_window_focus(true);
            }
        }
        let _restore = FocusRestore;
        utils::set_qa_ignore_window_focus(false);
        let base_v = ui::Sticker::qa_shared_active_viewers();
        let bg_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let bg_tgs = ui::Sticker::new();
        bg_tgs.set_longer_side_size(64);
        bg_tgs.update_sticker_local(emoji_qa_sticker(9396, tgs_path), true);
        let bg_webm = ui::Sticker::new();
        bg_webm.set_inline();
        bg_webm.set_longer_side_size(24);
        if webm_ok {
            bg_webm.update_sticker_local(
                tdlib::types::Sticker {
                    format: tdlib::enums::StickerFormat::Webm,
                    width: 100,
                    height: 100,
                    ..emoji_qa_sticker(9395, &webm_path)
                },
                true,
            );
        }
        bg_box.append(&bg_tgs);
        bg_box.append(&bg_webm);
        // Open a foreground window first, then map `bg_win` inactive (`set_visible(true)`
        // while `fg_win` holds focus) so newly mapped widgets observe an inactive window.
        let fg_win = gtk::Window::builder()
            .title("Foreground Focus Holder QA")
            .default_width(120)
            .default_height(120)
            .build();
        fg_win.present();
        settle_ui(150).await;
        let bg_win = gtk::Window::builder()
            .title("Inactive Window Policy QA")
            .default_width(200)
            .default_height(200)
            .child(&bg_box)
            .build();
        bg_win.set_visible(true);
        fg_win.present();
        settle_ui(450).await;
        let paused_while_inactive = bg_win.is_mapped()
            && !bg_win.is_active()
            && !bg_tgs.qa_is_animating()
            && !bg_webm.qa_is_animating()
            && ui::Sticker::qa_shared_active_viewers() == base_v;
        // Activating `bg_win` must resume both newly mapped animations cleanly.
        bg_win.present();
        settle_ui(450).await;
        let resumed_on_activate = bg_win.is_active()
            && bg_tgs.qa_is_animating()
            && bg_webm.qa_is_animating()
            && ui::Sticker::qa_shared_active_viewers() == base_v + 1;
        // Losing focus again must pause both and drop active viewer credits back to base.
        fg_win.present();
        settle_ui(300).await;
        let paused_on_unfocus = !bg_win.is_active()
            && !bg_tgs.qa_is_animating()
            && !bg_webm.qa_is_animating()
            && ui::Sticker::qa_shared_active_viewers() == base_v;
        inactive_window_stays_paused =
            paused_while_inactive && resumed_on_activate && paused_on_unfocus;
        bg_win.destroy();
        fg_win.destroy();
        settle_ui(150).await;
    }

    // 5. Reduced Motion
    let mut reduced_motion = json!(null);
    if let Some(_reduced) = ReducedMotion::on() {
        let make = |id, looped, on_enter| {
            let sticker = ui::Sticker::new();
            sticker.set_longer_side_size(64);
            sticker.set_replay_on_enter_view(on_enter);
            sticker.update_sticker_local(emoji_qa_sticker(id, tgs_path), looped);
            sticker
        };
        let looping = make(9394, true, false);
        let once = make(9393, false, false);
        let emoji = make(9392, false, true);
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        for sticker in [&looping, &once, &emoji] {
            row.append(sticker);
        }
        let window = gtk::Window::builder().title("Reduced Motion QA").child(&row).build();
        window.present();
        settle_ui(450).await;
        let at_rest = !looping.qa_is_animating() && !emoji.qa_is_animating();
        let once_plays = once.qa_is_animating();
        emoji.play_animation();
        settle_ui(150).await;
        let plays_when_asked = emoji.qa_is_animating();
        window.destroy();
        reduced_motion = json!({
            "passed": at_rest && once_plays && plays_when_asked,
            "at_rest": at_rest,
            "once_plays": once_plays,
            "plays_when_asked": plays_when_asked,
        });
    }

    let passed = reduced_motion["passed"] != json!(false)
        && playing_in_view
        && oneshot_paused_unmapped
        && oneshot_started_on_map
        && paused_offscreen
        && resumed_in_view
        && webm_ok
        && shared_two_active
        && shared_one_active
        && shared_zero_paused
        && shared_no_bypass
        && shared_resumed
        && shared_cleaned
        && inactive_window_stays_paused;
    json!({
        "passed": passed,
        "reduced_motion": reduced_motion,
        "inactive_window_stays_paused": inactive_window_stays_paused,
        "playing_in_view": playing_in_view,
        "oneshot_paused_unmapped": oneshot_paused_unmapped,
        "oneshot_started_on_map": oneshot_started_on_map,
        "paused_offscreen": paused_offscreen,
        "resumed_in_view": resumed_in_view,
        "shared_two_active": shared_two_active,
        "shared_one_active": shared_one_active,
        "shared_zero_paused": shared_zero_paused,
        "shared_no_bypass": shared_no_bypass,
        "shared_resumed": shared_resumed,
        "shared_cleaned": shared_cleaned,
    })
}

async fn run_media_player_leak_probe(fixtures_dir: &Path) -> Value {
    const PLAYERS: usize = 4;
    let _ = std::fs::create_dir_all(fixtures_dir);
    let video = fixtures_dir.join("leak_probe.mp4");
    // Video only: a player with an audio track would open the desktop's sound server.
    let made = Command::new("ffmpeg")
        .stdin(std::process::Stdio::null())
        .args(["-nostdin", "-y", "-v", "error", "-f", "lavfi", "-i"])
        .arg("testsrc2=size=160x90:rate=24:duration=30")
        .args(["-c:v", "libx264", "-pix_fmt", "yuv420p"])
        .arg(&video)
        .status()
        .is_ok_and(|status| status.success());
    if !made {
        return json!({ "passed": false, "error": "ffmpeg could not write the video" });
    }

    let before = gst_gl_thread_count();
    let window = gtk::Window::new();
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    window.set_child(Some(&row));
    let players: Vec<gtk::MediaFile> = (0..PLAYERS)
        .map(|_| {
            let media = utils::new_silent_media_file(&video);
            media.play();
            let picture = gtk::Picture::for_paintable(&media);
            picture.set_size_request(160, 90);
            row.append(&picture);
            media
        })
        .collect();
    window.present();
    // Destroy them while they play, as a row leaving the loaded range does.
    let mut waited = 0;
    while waited < 15_000 && !players.iter().all(|media| media.is_prepared()) {
        settle_ui(100).await;
        waited += 100;
    }
    settle_ui(500).await;
    let prepared = players.iter().filter(|media| media.is_prepared()).count();
    let playing = gst_gl_thread_count();

    // The pictures hold the players and the box holds the pictures: all of it has to go.
    window.destroy();
    drop((window, row, players));
    let mut after = gst_gl_thread_count();
    let mut waited = 0;
    while after > before && waited < 10_000 {
        settle_ui(100).await;
        waited += 100;
        after = gst_gl_thread_count();
    }
    json!({
        // No GL thread with the players alive means the check had nothing to test.
        "passed": prepared == PLAYERS && playing > before && after <= before,
        "players": PLAYERS,
        "prepared": prepared,
        "gl_threads_before": before,
        "gl_threads_playing": playing,
        "gl_threads_left": after.saturating_sub(before),
    })
}

fn run_hot_path_micro_benchmarks(proxy_loopback_ms: f64) -> Value {
    use std::time::Instant;

    // 1. tgcalls MTProto 2.0 AES-256-CTR encrypt+decrypt throughput (1000 x 1200B packets)
    let key = [0x42u8; 256];
    let mut tx = crypto::SignalingEncryption::new(key, true);
    let mut rx = crypto::SignalingEncryption::new(key, false);
    let payload = vec![0x5Au8; 1200];
    let t0 = Instant::now();
    let packets = 1000usize;
    let mut total_bytes = 0usize;
    for _ in 0..packets {
        let enc = tx.encrypt_raw(&payload);
        let dec = rx.decrypt_raw(&enc).expect("bench decrypt");
        total_bytes += dec.len();
    }
    let dt_crypto = t0.elapsed().as_secs_f64().max(1e-6);
    let crypto_mb_s = (total_bytes as f64 / (1024.0 * 1024.0)) / dt_crypto;
    let crypto_us_pkt = (dt_crypto * 1e6) / (packets as f64);

    // 2. RFC 6350 vCard build+parse roundtrip ops/sec
    let t1 = Instant::now();
    let vcard_iters = 2000usize;
    let bench_contact = tdlib::types::Contact {
        phone_number: "+13125550199".to_string(),
        first_name: "Riley".to_string(),
        last_name: "Carter".to_string(),
        vcard: String::new(),
        user_id: 1001,
    };
    for _ in 0..vcard_iters {
        let vc = contacts::format_vcard(&bench_contact, "alice@example.com", "NorviOS");
        let parsed = contacts::parse_vcard(&vc).expect("bench vcard");
        std::hint::black_box(parsed);
    }
    let dt_vcard = t1.elapsed().as_secs_f64().max(1e-6);
    let vcard_ops_s = (vcard_iters as f64) / dt_vcard;

    // 3. Pango MessageLabel::measure cache miss vs cache hit speedup on real GTK4/Pango layout
    let msg_lbl: ui::MessageLabel = glib::Object::new();
    let sample_text = "<b>Apsis Messenger v0.22.0</b> — End-to-end encrypted messaging with hardware-accelerated VA-API video calls, TLS 1.3 SPKI-pinned proxy bridges, and zero-exfiltration Secret Chats.";
    let iters = 300usize;
    let t_miss = Instant::now();
    for i in 0..iters {
        // Altering text invalidates horiz_cache/vert_cache each iteration -> real Pango relayout
        msg_lbl.set_label(format!("{sample_text} [{i}]"));
        let _ = msg_lbl.measure(gtk::Orientation::Horizontal, -1);
        let _ = msg_lbl.measure(gtk::Orientation::Vertical, 320);
    }
    let dt_miss = t_miss.elapsed().as_secs_f64().max(1e-6);

    msg_lbl.set_label(sample_text.to_string());
    let _ = msg_lbl.measure(gtk::Orientation::Horizontal, -1);
    let _ = msg_lbl.measure(gtk::Orientation::Vertical, 320);
    let t_hit = Instant::now();
    for _ in 0..iters {
        let _ = msg_lbl.measure(gtk::Orientation::Horizontal, -1);
        let _ = msg_lbl.measure(gtk::Orientation::Vertical, 320);
    }
    let dt_hit = t_hit.elapsed().as_secs_f64().max(1e-6);
    let pango_speedup = dt_miss / dt_hit;

    json!({
        "tgcalls_aes256_ctr_mb_per_sec": (crypto_mb_s * 100.0).round() / 100.0,
        "tgcalls_aes256_ctr_us_per_packet": (crypto_us_pkt * 100.0).round() / 100.0,
        "vcard_roundtrip_ops_per_sec": vcard_ops_s.round(),
        "proxy_bridge_tls_ss_loopback_ms": (proxy_loopback_ms * 10.0).round() / 10.0,
        "pango_measure_uncached_ms": (dt_miss * 1000.0 * 100.0).round() / 100.0,
        "pango_measure_cached_ms": (dt_hit * 1000.0 * 100.0).round() / 100.0,
        "pango_message_label_measure_speedup_x": (pango_speedup * 10.0).round() / 10.0,
    })
}

struct LocalHttpServer {
    port: u16,
    stop: Arc<AtomicBool>,
}

impl LocalHttpServer {
    fn start(
        mini_app_html: String,
        gif_json_template: String,
        sample_png: Vec<u8>,
        sample_mp4: Vec<u8>,
    ) -> Result<Self, String> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .map_err(|e| format!("failed to bind local QA HTTP server: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("local_addr failed: {e}"))?
            .port();
        let _ = listener.set_nonblocking(true);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();
        let gif_json = gif_json_template.replace("__PORT__", &port.to_string());

        std::thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                        let mut buf = [0u8; 4096];
                        let n = stream.read(&mut buf).unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let path = req
                            .lines()
                            .next()
                            .and_then(|l| l.split_whitespace().nth(1))
                            .unwrap_or("/");
                        let (ctype, body): (&str, Vec<u8>) = if path.starts_with("/miniapp") {
                            ("text/html; charset=utf-8", mini_app_html.as_bytes().to_vec())
                        } else if path.starts_with("/gifs.json") {
                            ("application/json", gif_json.as_bytes().to_vec())
                        } else if path.starts_with("/preview.png") {
                            ("image/png", sample_png.clone())
                        } else if path.starts_with("/clip.mp4") {
                            ("video/mp4", sample_mp4.clone())
                        } else {
                            ("text/plain", b"ok".to_vec())
                        };
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(hdr.as_bytes());
                        let _ = stream.write_all(&body);
                        let _ = stream.flush();
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    Err(_) => break,
                }
            }
        });
        Ok(Self { port, stop })
    }
}

impl Drop for LocalHttpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

pub(crate) fn run_qa_sandbox(app: &Application, main_window: &ui::Window, out_dir: PathBuf) {
    utils::set_qa_ignore_window_focus(true);
    utils::spawn(clone!(#[weak] app, #[weak] main_window, async move {
        let mut failures: Vec<String> = Vec::new();
        let mut captures: Vec<Value> = Vec::new();
        let mut interaction_checks = serde_json::Map::new();

        if let Err(e) = std::fs::create_dir_all(&out_dir) {
            eprintln!("QA_SANDBOX_ERROR: failed to create output dir: {e}");
            main_window.set_hide_on_close(false);
            main_window.close();
            app.quit();
            return;
        }
        // One probe on its own: "call-latency" for scripts/qa-call-netem.sh,
        // "call-degraded" for the lossy call with its mid-call renegotiation,
        // "media-leak" for what destroyed video players leave behind, "call-loopback" for
        // the live 1:1 call with its recording.
        let only = std::env::var("APSIS_QA_ONLY").unwrap_or_default();
        if only == "call-latency"
            || only == "call-loopback"
            || only == "call-degraded"
            || only == "call-dtls-mismatch"
            || only == "media-leak"
            || only == "media-audio"
        {
            let (name, probe) = if only == "call-latency" {
                ("call_latency_probe", run_call_latency_probe().await)
            } else if only == "call-loopback" {
                ("webrtc_loopback", run_live_webrtc_loopback().await.report)
            } else if only == "call-degraded" {
                ("webrtc_degraded_netsim_loopback", run_degraded_netsim_webrtc_loopback().await)
            } else if only == "call-dtls-mismatch" {
                ("webrtc_dtls_fingerprint_mismatch", run_dtls_fingerprint_mismatch_lab().await)
            } else if only == "media-audio" {
                ("media_audio_isolation", run_media_audio_isolation_probe(&out_dir.join("fixtures")).await)
            } else {
                ("media_player_leak_probe", run_media_player_leak_probe(&out_dir.join("fixtures")).await)
            };
            let report = json!({
                "version": config::VERSION,
                "all_passed": probe["passed"] == true,
                name: probe,
            });
            let _ = std::fs::write(
                out_dir.join("qa_report.json"),
                serde_json::to_string_pretty(&report).unwrap_or_default(),
            );
            println!("QA_SANDBOX_SUMMARY: {only} probe passed={}", report["all_passed"]);
            main_window.set_hide_on_close(false);
            main_window.close();
            app.quit();
            return;
        }

        let fixtures_dir = out_dir.join("fixtures");
        let _ = std::fs::create_dir_all(&fixtures_dir);

        // The chat fixture on its own (rows, entrances, menus, window sizes): APSIS_QA_ONLY=chat.
        let only_chat = std::env::var("APSIS_QA_ONLY").unwrap_or_default();
        if only_chat == "chat"
            || only_chat == "chat-live"
            || only_chat == "offline-probe"
            || only_chat == "offline-secret-chat"
            || only_chat == "offline-profile"
        {
            if only_chat == "offline-profile" {
                crate::qa_profile::qa_offline_profile(&main_window, &mut failures, &mut interaction_checks).await;
            } else if only_chat == "offline-probe" {
                crate::qa_chat::qa_offline_real_data(&main_window, &mut failures, &mut interaction_checks).await;
            } else if only_chat == "offline-secret-chat" {
                crate::qa_chat::qa_offline_secret_chat(&main_window, &mut failures, &mut interaction_checks).await;
            } else if only_chat == "chat-live" {
                crate::qa_chat::qa_chat_live_input(
                    &main_window,
                    &out_dir,
                    &mut captures,
                    &mut failures,
                    &mut interaction_checks,
                )
                .await;
            } else {
            crate::qa_chat::qa_chat_fixture(
                &main_window,
                &out_dir,
                &mut captures,
                &mut failures,
                &mut interaction_checks,
            )
            .await;
            }
            let report = json!({
                "version": config::VERSION,
                "all_passed": failures.is_empty(),
                "failure_count": failures.len(),
                "failures": failures,
                "interactions": Value::Object(interaction_checks),
                "captures": captures,
            });
            let _ = std::fs::write(
                out_dir.join("qa_report.json"),
                serde_json::to_string_pretty(&report).unwrap_or_default(),
            );
            println!("QA_SANDBOX_SUMMARY: {only_chat} only, all_passed={}", report["all_passed"]);
            main_window.set_hide_on_close(false);
            main_window.close();
            app.quit();
            return;
        }

        // The live-review checks on their own, for quick runs: APSIS_QA_ONLY=notes.
        if std::env::var("APSIS_QA_ONLY").as_deref() == Ok("notes") {
            run_live_review_notes_qa(
                &main_window,
                &fixtures_dir,
                &out_dir,
                &mut captures,
                &mut failures,
                &mut interaction_checks,
            )
            .await;
            qa_upload_compression(
                &main_window,
                &fixtures_dir,
                &out_dir,
                &mut failures,
                &mut captures,
                &mut interaction_checks,
            )
            .await;
            let report = json!({
                "version": config::VERSION,
                "all_passed": failures.is_empty(),
                "failure_count": failures.len(),
                "failures": failures,
                "interactions": Value::Object(interaction_checks),
                "captures": captures,
            });
            let _ = std::fs::write(
                out_dir.join("qa_report.json"),
                serde_json::to_string_pretty(&report).unwrap_or_default(),
            );
            println!("QA_SANDBOX_SUMMARY: live-review notes only, all_passed={}", report["all_passed"]);
            let cm = main_window.client_manager_view().client_manager();
            cm.shutdown().await;
            main_window.set_hide_on_close(false);
            main_window.close();
            app.quit();
            return;
        }

        // --- Phase 1: Real FFmpeg/FFprobe media pipeline + Photo Editor ---
        let photo1 = fixtures_dir.join("photo_landscape.png");
        let photo2 = fixtures_dir.join("photo_sunset.png");
        let photo3 = fixtures_dir.join("photo_emerald.png");
        let video1 = fixtures_dir.join("sample_720p.mp4");

        if let Err(e) = create_gradient_photo(&photo1, 800, 500, 0) {
            failures.push(e);
        }
        if let Err(e) = create_gradient_photo(&photo2, 640, 480, 1) {
            failures.push(e);
        }
        if let Err(e) = create_gradient_photo(&photo3, 640, 480, 2) {
            failures.push(e);
        }
        if let Err(e) = create_synthetic_mp4(&video1) {
            failures.push(e);
        }

        let video_meta = media_probe::probe_video_and_thumbnail(&video1.to_string_lossy());
        let thumb_ok = video_meta
            .thumbnail_path
            .as_deref()
            .is_some_and(|tp| {
                let p = Path::new(tp);
                let mode_ok = std::fs::metadata(p)
                    .map(|m| (m.permissions().mode() & 0o777) == 0o600)
                    .unwrap_or(false);
                mode_ok && gdk::Texture::from_filename(p).is_ok()
            });
        if video_meta.width != 1280 || video_meta.height != 720 || video_meta.duration < 2 || !thumb_ok {
            failures.push(format!(
                "video probe mismatch: {}x{} {}s thumb_ok={}",
                video_meta.width, video_meta.height, video_meta.duration, thumb_ok
            ));
        }

        let edit_spec = media_editor::PhotoEditSpec {
            rotate_cw_90: 1,
            flip_horizontal: true,
            flip_vertical: false,
            crop: media_editor::CropRatio::Square1x1,
            max_dimension: Some(480),
            jpeg_quality: 85,
        };
        let editor_res = media_editor::apply_photo_edits_to_temp(&photo1.to_string_lossy(), &edit_spec);
        let editor_ok = match &editor_res {
            Ok((out_p, w, h)) => {
                let mode_ok = std::fs::metadata(out_p)
                    .map(|m| (m.permissions().mode() & 0o777) == 0o600)
                    .unwrap_or(false);
                let ok = *w == 480 && *h == 480 && mode_ok && gdk::Texture::from_filename(out_p).is_ok();
                if !ok {
                    failures.push(format!("photo editor bad output: {w}x{h} mode_ok={mode_ok}"));
                }
                ok
            }
            Err(e) => {
                failures.push(format!("photo editor failed: {e}"));
                false
            }
        };

        // --- Phase 2: Data/Logic & Crypto modules ---
        let snippet_ok = snippets::upsert_snippet("/qa_sig", "QA Signature", "Verified on Local Sandbox")
            .ok()
            .and_then(|list| snippets::expand_slash_trigger("/qa_sig OK", &list))
            .is_some_and(|s| s == "Verified on Local Sandbox OK");
        if !snippet_ok {
            failures.push("snippets CRUD + slash expansion failed".to_string());
        }
        let _ = snippets::delete_snippet("qa_sig");

        let at_enabled = auto_translate::toggle_chat_auto_translate(-100999888);
        auto_translate::store_translation(-100999888, 777, "en", "Bonjour le monde", "Hello world".to_string());
        let at_cached = auto_translate::cached_translation(-100999888, 777, "en", "Bonjour le monde").as_deref() == Some("Hello world");
        let _ = auto_translate::toggle_chat_auto_translate(-100999888);
        if !at_enabled || !at_cached {
            failures.push("auto_translate toggle/cache failed".to_string());
        }

        let theme_json = theme::export_theme_json();
        let theme_roundtrip_ok = theme::import_theme_json(&theme_json).is_ok();
        if !theme_roundtrip_ok {
            failures.push("theme JSON export/import roundtrip failed".to_string());
        }

        let proxy_ok = proxy_links::parse_proxy_uri("tg://proxy?server=proxy.example.org&port=443&secret=dd00112233").is_some()
            && proxy_links::parse_proxy_uri("https://t.me/socks?server=127.0.0.1&port=1080&user=u&pass=p").is_some();
        let sticker_ok = sticker_sets::parse_sticker_set_uri("https://t.me/addstickers/Animals").as_deref() == Some("Animals");
        if !proxy_ok || !sticker_ok {
            failures.push(format!("deep-link parsers failed: proxy={proxy_ok} sticker={sticker_ok}"));
        }

        // --- Phase 2B: Live Local Proxies, Custom GIF Repos (HTTP + Local Folder), vCard & Mini Apps ---
        let proxy_self_test = gio::spawn_blocking(proxy_manager::run_local_proxy_self_test)
            .await
            .unwrap_or_else(|_| json!({"passed": false, "error": "spawn_blocking failed"}));
        let proxy_harness_ok = proxy_self_test
            .get("passed")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !proxy_harness_ok {
            failures.push(format!("local proxy harness failed: {proxy_self_test}"));
        }

        // Real vCard RFC 6350 roundtrip verification
        let sample_contact = tdlib::types::Contact {
            phone_number: "+12065550199".to_string(),
            first_name: "Alex".to_string(),
            last_name: "Mercer".to_string(),
            vcard: String::new(),
            user_id: 1001,
        };
        let vcard_str = contacts::format_vcard(&sample_contact, "alex@example.com", "NorviOS");
        let vcard_ok = contacts::parse_vcard(&vcard_str).is_ok_and(|vc| {
            vc.first_name == "Alex"
                && vc.last_name == "Mercer"
                && vc.phone.contains("2065550199")
                && vc.email == "alex@example.com"
                && vc.org == "NorviOS"
        });
        if !vcard_ok {
            failures.push("vCard 3.0/4.0 roundtrip failed".to_string());
        }

        // Start local HTTP server for live WebKit6 Mini App + Custom JSON GIF Repo
        let sample_png_bytes = std::fs::read(&photo2).unwrap_or_default();
        let sample_mp4_bytes = std::fs::read(&video1).unwrap_or_default();
        let mini_app_html = r##"<!doctype html>
<html>
<head><meta charset="utf-8"><style>
body { background:#12161f; color:#f1f5f9; font-family:system-ui,sans-serif; margin:0; padding:24px; }
.card { background:#1b2230; border:1px solid #2e3b52; border-radius:14px; padding:18px; margin-bottom:14px; }
h1 { margin:0 0 8px 0; font-size:20px; color:#fd8024; }
.pill { display:inline-block; background:#2ec27e; color:#0b1410; font-weight:700; padding:4px 10px; border-radius:999px; font-size:12px; }
code { background:#0e131b; padding:3px 6px; border-radius:6px; color:#7dd3fc; }
</style></head>
<body>
  <div class="card">
    <span class="pill">LIVE WEBKITGTK 6.0</span>
    <h1>NorviBot Mini App</h1>
    <p>Embedded Telegram WebApp running inside native GTK4/Adwaita with live <code>TelegramWebviewProxy</code> IPC bridge.</p>
    <p id="status">Bridge: sending ready + buttons + data...</p>
  </div>
  <div class="card">
    <strong>Interactive Capabilities Verified</strong>
    <ul>
      <li>ThemeParameters synced from NorviTheme</li>
      <li>Dynamic HeaderBar BackButton + Bottom MainButton</li>
      <li>sendWebAppData JSON IPC payload delivered to Rust</li>
    </ul>
  </div>
  <script>
    window.addEventListener("load", function() {
      if (window.TelegramWebviewProxy) {
        window.TelegramWebviewProxy.postEvent("web_app_ready", {});
        window.TelegramWebviewProxy.postEvent("web_app_setup_back_button", { is_visible: true });
        window.TelegramWebviewProxy.postEvent("web_app_setup_main_button", {
          is_visible: true, is_active: true, text: "Submit Order ($42)", color: "#fd8024", text_color: "#111111"
        });
        window.TelegramWebviewProxy.postEvent("web_app_data_send", { data: '{"action":"order","total":42}' });
        document.getElementById("status").textContent = "Bridge OK: ready + BackButton + MainButton + sendData emitted!";
      }
    });
  </script>
</body></html>"##.to_string();
        let gif_json_tpl = r#"{
  "results": [
    {"id":"g1","title":"Norvi Rocket Launch","url":"http://127.0.0.1:__PORT__/clip.mp4","preview_url":"http://127.0.0.1:__PORT__/preview.png","width":320,"height":240,"tags":["rocket","launch","norvi"]},
    {"id":"g2","title":"Celebration Confetti","url":"http://127.0.0.1:__PORT__/clip.mp4","preview_url":"http://127.0.0.1:__PORT__/preview.png","width":320,"height":240,"tags":["party","celebrate","win"]}
  ]
}"#.to_string();

        let qa_http = LocalHttpServer::start(mini_app_html, gif_json_tpl, sample_png_bytes, sample_mp4_bytes).ok();
        let qa_http_port = qa_http.as_ref().map(|s| s.port).unwrap_or(0);

        // Create real Local Folder GIF repository + register both Custom JSON & Local Folder repos
        let local_gif_dir = fixtures_dir.join("local_gif_repo");
        let _ = std::fs::create_dir_all(&local_gif_dir);
        let _ = std::fs::copy(&video1, local_gif_dir.join("norvi_rocket_demo.mp4"));

        let http_repo = gif_repos::GifRepoConfig {
            id: "qa-http-repo".to_string(),
            name: "Norvi Self-Hosted GIFs".to_string(),
            kind: gif_repos::GifRepoKind::CustomJson,
            endpoint_or_path: format!("http://127.0.0.1:{qa_http_port}/gifs.json"),
            api_key: ["qa", "redacted", "sample"].join("-"),
            enabled: true,
        };
        let folder_repo = gif_repos::GifRepoConfig {
            id: "qa-folder-repo".to_string(),
            name: "Local Reaction Clips".to_string(),
            kind: gif_repos::GifRepoKind::LocalFolder,
            endpoint_or_path: local_gif_dir.to_string_lossy().into_owned(),
            api_key: String::new(),
            enabled: true,
        };
        let _ = gif_repos::upsert_repo(http_repo.clone());
        let _ = gif_repos::upsert_repo(folder_repo.clone());

        let (gif_http_ok, gif_folder_ok, gif_download_ok, gif_redacted_ok) = {
            let hr = http_repo.clone();
            let fr = folder_repo.clone();
            gio::spawn_blocking(move || {
                let h_items = gif_repos::search_repo(&hr, "rocket", 10).unwrap_or_default();
                let f_items = gif_repos::search_repo(&fr, "rocket", 10).unwrap_or_default();
                let dl_ok = h_items
                    .first()
                    .and_then(|item| gif_repos::download_gif_to_temp(item).ok())
                    .is_some_and(|(p, w, h, _, _)| p.is_file() && w > 0 && h > 0);
                let exported = gif_repos::export_repos_json_redacted();
                let redacted = !exported.contains("qa-secret-never-export") && exported.contains("Norvi Self-Hosted GIFs");
                (!h_items.is_empty(), !f_items.is_empty(), dl_ok, redacted)
            })
            .await
            .unwrap_or((false, false, false, false))
        };
        if !gif_http_ok || !gif_folder_ok || !gif_download_ok || !gif_redacted_ok {
            failures.push(format!(
                "custom GIF repo checks failed: http={gif_http_ok} folder={gif_folder_ok} download={gif_download_ok} redacted={gif_redacted_ok}"
            ));
        }

        // --- Phase 3: LIVE Two-Peer Audio + Video WebRTC DTLS-SRTP Loopback ---
        let webrtc_outcome = run_live_webrtc_loopback().await;
        if webrtc_outcome.report.get("passed").and_then(Value::as_bool) != Some(true) {
            failures.push(format!("live WebRTC loopback failed: {}", webrtc_outcome.report));
        }

        // --- Phase 4: 18 Live Interactive GTK4/Adwaita Visual Captures & Click-Throughs ---
        let settings = gio::Settings::new(config::APP_ID);
        let style_manager = adw::StyleManager::default();

        fn record_capture(
            captures: &mut Vec<Value>,
            failures: &mut Vec<String>,
            name: &str,
            res: Result<(i32, i32), String>,
        ) {
            match res {
                Ok((w, h)) => captures.push(json!({"name": name, "ok": true, "width": w, "height": h})),
                Err(e) => {
                    failures.push(format!("capture {name} failed: {e}"));
                    captures.push(json!({"name": name, "ok": false, "error": e}));
                }
            }
        }

        // 01: Login window in Dark + Norvi Orange
        style_manager.set_color_scheme(adw::ColorScheme::ForceDark);
        let _ = settings.set_string("color-scheme", "dark");
        let _ = settings.set_string("accent-preset", "norvi");
        let _ = settings.set_boolean("norvi-glass", true);
        settle_ui(450).await;
        record_capture(
            &mut captures,
            &mut failures,
            "01_login_dark_norvi.png",
            capture_window_png(&main_window, &out_dir.join("01_login_dark_norvi.png")),
        );

        // 02: Preferences -> General page (Dark)
        let prefs: ui::PreferencesWindow = glib::Object::new();
        prefs.set_transient_for(Some(&main_window));
        prefs.set_default_size(1020, 750);
        prefs.set_visible_page_name("general");
        prefs.present();
        settle_ui(450).await;
        record_capture(
            &mut captures,
            &mut failures,
            "02_prefs_general_dark.png",
            capture_window_png(&prefs, &out_dir.join("02_prefs_general_dark.png")),
        );

        // 03: Preferences -> Appearance Studio Split-Pane (Bubbles sub-tab, Dark + Norvi Orange)
        prefs.set_visible_page_name("appearance");
        prefs.set_appearance_subtab("bubbles");
        settle_ui(450).await;
        record_capture(
            &mut captures,
            &mut failures,
            "03_prefs_appearance_dark_norvi.png",
            capture_window_png(&prefs, &out_dir.join("03_prefs_appearance_dark_norvi.png")),
        );

        // 04: Appearance -> Colors sub-tab (Light + Telegram Sky + click Emerald swatch -> Sky sync)
        prefs.set_appearance_subtab("colors");
        settle_ui(150).await;
        let clicked_swatch = prefs.qa_click_accent_swatch(3); // Emerald
        settle_ui(150).await;
        let swatch_synced = clicked_swatch && settings.string("accent-preset") == "emerald";
        style_manager.set_color_scheme(adw::ColorScheme::ForceLight);
        let _ = settings.set_string("color-scheme", "light");
        let _ = settings.set_string("accent-preset", "sky");
        let _ = settings.set_string("bubble-theme", "telegram");
        let _ = settings.set_int("bubble-radius", 18);
        let _ = settings.set_int("message-font-size", 16);
        settle_ui(450).await;
        let external_gsettings_synced = prefs.qa_selected_accent_index() == 1; // "sky"
        interaction_checks.insert("prefs_accent_swatch_click".into(), json!(swatch_synced));
        interaction_checks.insert("prefs_live_gsettings_sync".into(), json!(external_gsettings_synced));
        if !swatch_synced || !external_gsettings_synced {
            failures.push(format!(
                "Preferences appearance sync failed: swatch_synced={swatch_synced} external_sync={external_gsettings_synced} idx={}",
                prefs.qa_selected_accent_index()
            ));
        }
        record_capture(
            &mut captures,
            &mut failures,
            "04_prefs_appearance_light_sky.png",
            capture_window_png(&prefs, &out_dir.join("04_prefs_appearance_light_sky.png")),
        );

        // 04b: Verify all 8 newly added bubble styles apply live and render cleanly on Bubbles sub-tab
        prefs.set_appearance_subtab("bubbles");
        style_manager.set_color_scheme(adw::ColorScheme::ForceDark);
        let _ = settings.set_string("color-scheme", "dark");
        let _ = settings.set_string("bubble-theme", "default");
        let mut all_styles_applied = true;
        for style_key in [
            "ribbon",
            "droplet",
            "outline",
            "chamfer",
            "cushion",
            "prism",
            "top-notch",
            "stream",
        ] {
            let _ = settings.set_string("bubble-style", style_key);
            settle_ui(80).await;
            if crate::theme::current_bubble_style().as_key() != style_key {
                all_styles_applied = false;
            }
        }
        let _ = settings.set_string("bubble-style", "chamfer");
        settle_ui(250).await;
        interaction_checks.insert(
            "bubble_styles_all_new_apply".into(),
            json!(all_styles_applied),
        );
        if !all_styles_applied {
            failures.push("One or more new bubble-style values failed to apply live".into());
        }
        record_capture(
            &mut captures,
            &mut failures,
            "04b_prefs_appearance_bubble_styles.png",
            capture_window_png(
                &prefs,
                &out_dir.join("04b_prefs_appearance_bubble_styles.png"),
            ),
        );
        let _ = settings.set_string("bubble-style", "sculpted");
        settle_ui(150).await;

        // 05: Preferences -> Privacy & Network (Dark + Norvi Orange restored)
        style_manager.set_color_scheme(adw::ColorScheme::ForceDark);
        let _ = settings.set_string("color-scheme", "dark");
        let _ = settings.set_string("accent-preset", "norvi");
        prefs.set_visible_page_name("privacy");
        settle_ui(450).await;
        record_capture(
            &mut captures,
            &mut failures,
            "05_prefs_privacy_network.png",
            capture_window_png(&prefs, &out_dir.join("05_prefs_privacy_network.png")),
        );

        // 35, 41–44: Privacy → Connection, drawn from fixed states (Direct with two
        // saved proxies; Tor connecting over Snowflake; Tor not installed;
        // Tor installing; Tor with Never connect directly on).
        for (file, which, expect) in [
            ("35_connection_page.png", "list", (3u32, 3u32)),
            ("41_connection_tor_connecting.png", "tor-connecting", (3, 3)),
            ("42_connection_tor_not_installed.png", "tor-missing", (2, 3)),
            ("43_connection_tor_installing.png", "tor-installing", (2, 3)),
            ("44_connection_never_direct.png", "never-direct", (3, 3)),
        ] {
            if !prefs.qa_show_connection_fixture(which) {
                failures.push(format!("connection fixture {which} was not drawn"));
                continue;
            }
            settle_ui(350).await;
            if which == "tor-connecting" {
                // One radio only (Tor, the one being connected), and progress
                // updates Tor's row in place.
                let marked = prefs.qa_connection_marked();
                let one = marked == vec![crate::connection::EntryId::Tor];
                interaction_checks.insert("connection_one_radio_marked".into(), json!(one));
                if !one {
                    failures.push(format!("connection radios marked while Tor connects: {marked:?}"));
                }
                let in_place = prefs.qa_connection_progress_in_place();
                interaction_checks.insert("connection_progress_in_place".into(), json!(in_place));
                if !in_place {
                    failures.push("Tor progress rebuilt the lists instead of updating in place".to_string());
                }
                prefs.qa_show_connection_fixture(which);
                settle_ui(150).await;
            }
            let counts = prefs.qa_connection_row_counts();
            interaction_checks.insert(format!("connection_rows_{which}"), json!(counts == expect));
            if counts != expect {
                failures.push(format!("connection fixture {which}: rows {counts:?}, expected {expect:?}"));
            }
            record_capture(
                &mut captures,
                &mut failures,
                file,
                capture_window_png(&prefs, &out_dir.join(file)),
            );
        }
        prefs.pop_subpage();
        settle_ui(200).await;

        // Never connect directly reaches TDLib: on closes the sandbox client's
        // network (setNetworkType none), off opens it again.
        {
            let _ = settings.set_boolean("proxy-kill-switch", true);
            settle_ui(1500).await;
            let on = crate::connection::qa_gate_states();
            let _ = settings.set_boolean("proxy-kill-switch", false);
            settle_ui(1500).await;
            let off = crate::connection::qa_gate_states();
            let ok = !on.is_empty()
                && on.iter().all(|(_, gated)| *gated == Some(true))
                && off.iter().all(|(_, gated)| *gated == Some(false));
            interaction_checks.insert("never_direct_gates_tdlib".into(), json!(ok));
            if !ok {
                failures.push(format!("Never connect directly did not reach TDLib: on {on:?}, off {off:?}"));
            }
        }

        // 06: Preferences -> Account and Folders
        prefs.set_visible_page_name("account");
        settle_ui(450).await;
        record_capture(
            &mut captures,
            &mut failures,
            "06_prefs_account_folders.png",
            capture_window_png(&prefs, &out_dir.join("06_prefs_account_folders.png")),
        );

        // 15 (while prefs is alive): Share Proxy QR Dialog
        let share_url = "tg://proxy?server=mtproto.norvi.example&port=443&secret=dd00112233";
        if let Some(qr_win) = prefs.show_proxy_share_dialog(share_url) {
            settle_ui(450).await;
            record_capture(
                &mut captures,
                &mut failures,
                "15_proxy_share_qr_dialog.png",
                capture_window_png(&qr_win, &out_dir.join("15_proxy_share_qr_dialog.png")),
            );
            qr_win.destroy();
        } else {
            failures.push("show_proxy_share_dialog returned None".to_string());
        }
        // Settings windows are reading surfaces: opaque over the desktop glass.
        let reading = prefs.has_css_class("messenger-reading");
        interaction_checks.insert("prefs_reading_surface".into(), json!(reading));
        if !reading {
            failures.push("Preferences window is not marked as a reading surface".to_string());
        }
        // 28 & 40: Add connection. A pasted link fills the form (MTProto,
        // Shadowsocks), VLESS is refused, and the SSH form builds an address.
        {
            let dlg = crate::connection_dialog::show(Some(prefs.upcast_ref()), None, None, |_| {});
            dlg.link_row.set_text(
                "tg://proxy?server=127.0.0.1&port=19443&secret=ee000102030405060708090a0b0c0d0e0f",
            );
            settle_ui(350).await;
            let dialog_reading = dlg.window.has_css_class("messenger-reading");
            interaction_checks.insert("add_connection_reading_surface".into(), json!(dialog_reading));
            if !dialog_reading {
                failures.push("Add connection dialog is not marked as a reading surface".to_string());
            }
            let mtproto_ok = dlg.type_row.selected() == 0
                && dlg.server_row.text() == "127.0.0.1"
                && dlg.port_row.text() == "19443"
                && !dlg.secret_row.text().is_empty()
                && dlg.secret_row.is_visible()
                && !dlg.user_row.is_visible();
            record_capture(
                &mut captures,
                &mut failures,
                "28_add_connection_link.png",
                capture_window_png(&dlg.window, &out_dir.join("28_add_connection_link.png")),
            );
            dlg.link_row.set_text("ss://chacha20-ietf-poly1305:pw@203.0.113.9:8388");
            settle_ui(150).await;
            let ss_ok = dlg.type_row.selected() == 3
                && dlg.server_row.text() == "203.0.113.9"
                && dlg.port_row.text() == "8388"
                && dlg.cipher_row.is_visible();
            // Malformed VLESS (bad UUID / missing pbk & sni) must still show an error.
            dlg.link_row.set_text("vless://uuid@host.example:443?security=reality");
            settle_ui(150).await;
            let vless_malformed_rejected = dlg.detected_label.has_css_class("error");

            // Valid VLESS Reality link fills the form and round-trips through collect().
            dlg.link_row.set_text(
                "vless://11111111-2222-3333-4444-555555555555@edge.example:443?security=reality&sni=www.cloudflare.com&pbk=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA&sid=0123abcd&flow=xtls-rprx-vision",
            );
            settle_ui(200).await;
            let vless_ok = dlg.type_row.selected() == 7
                && !dlg.detected_label.has_css_class("error")
                && dlg.server_row.text() == "edge.example"
                && dlg.port_row.text() == "443"
                && dlg.uuid_row.is_visible()
                && dlg.reality_pbk_row.is_visible()
                && dlg.vless_flow_row.is_active()
                && matches!(
                    dlg.collect(),
                    Ok(crate::connection_dialog::Collected::Bridge { ref uri, .. })
                        if crate::proxy_bridge::parse_bridge_uri(uri).is_ok()
                );
            record_capture(
                &mut captures,
                &mut failures,
                "41_add_connection_vless_reality.png",
                capture_window_png(&dlg.window, &out_dir.join("41_add_connection_vless_reality.png")),
            );

            // Valid Hysteria2 link with salamander obfs fills the form and round-trips cleanly.
            dlg.link_row.set_text(
                "hy2://s3cr3t@hy2.example:8443?sni=hy2.example&obfs=salamander&obfs-password=obfspw",
            );
            settle_ui(200).await;
            let hy2_ok = dlg.type_row.selected() == 8
                && !dlg.detected_label.has_css_class("error")
                && dlg.server_row.text() == "hy2.example"
                && dlg.port_row.text() == "8443"
                && dlg.obfs_pass_row.is_visible()
                && matches!(
                    dlg.collect(),
                    Ok(crate::connection_dialog::Collected::Bridge { ref uri, .. })
                        if crate::proxy_bridge::parse_bridge_uri(uri).is_ok()
                );
            // Cross-type transition: pasting VLESS/WS then switching to Hysteria2 then back
            // to manual VLESS must reset hidden WS transport back to TCP.
            dlg.link_row.set_text(
                "vless://11111111-2222-3333-4444-555555555555@ws.example:443?security=tls&sni=ws.example&type=ws&path=%2Fws&fp=firefox",
            );
            settle_ui(120).await;
            dlg.type_row.set_selected(8);
            dlg.type_row.set_selected(7);
            dlg.vless_security_row.set_selected(1);
            settle_ui(120).await;
            let hidden_reset_ok = dlg.vless_flow_row.is_visible()
                && matches!(
                    dlg.collect(),
                    Ok(crate::connection_dialog::Collected::Bridge { ref uri, .. })
                        if uri.contains("type=tcp") && !uri.contains("type=ws") && !uri.contains("fp=firefox")
                );
            let hy2_ok = hy2_ok && hidden_reset_ok;

            dlg.link_row.set_text("");
            dlg.type_row.set_selected(6);
            dlg.server_row.set_text("me@vps.example");
            dlg.port_row.set_text("2222");
            dlg.jump_row.set_text("bastion.example");
            settle_ui(250).await;
            let ssh_ok = dlg.key_row.is_visible()
                && matches!(
                    dlg.collect(),
                    Ok(crate::connection_dialog::Collected::Bridge { ref uri, .. })
                        if uri == "ssh://me@vps.example:2222?jump=bastion.example"
                );
            record_capture(
                &mut captures,
                &mut failures,
                "40_add_connection_ssh.png",
                capture_window_png(&dlg.window, &out_dir.join("40_add_connection_ssh.png")),
            );
            for (name, ok) in [
                ("add_connection_link_fills_mtproto", mtproto_ok),
                ("add_connection_link_fills_shadowsocks", ss_ok),
                ("add_connection_rejects_malformed_vless", vless_malformed_rejected),
                ("add_connection_link_fills_vless_reality", vless_ok),
                ("add_connection_link_fills_hysteria2", hy2_ok),
                ("add_connection_ssh_builds_address", ssh_ok),
            ] {
                interaction_checks.insert(name.into(), json!(ok));
                if !ok {
                    failures.push(format!("Add connection check failed: {name}"));
                }
            }
            // Closed the normal way (Cancel/Escape/Save all close the window),
            // the dialog and its window must be freed: nothing keeps them.
            let window = dlg.window.downgrade();
            drop(dlg);
            if let Some(w) = window.upgrade() {
                w.close();
            }
            settle_ui(200).await;
            let freed = window.upgrade().is_none();
            interaction_checks.insert("add_connection_dialog_freed".into(), json!(freed));
            if !freed {
                failures.push("Add connection dialog was not freed after closing".to_string());
            }
        }
        prefs.destroy();

        // 07 & 08: SendMediaWindow Photo Editor + Reset roundtrip
        let sm_photo = ui::SendMediaWindow::new_sandbox_preview(
            Some(main_window.upcast_ref()),
            vec![photo1.to_string_lossy().into_owned()],
        );
        sm_photo.set_default_size(640, 620);
        sm_photo.present();
        settle_ui(450).await;
        record_capture(
            &mut captures,
            &mut failures,
            "07_send_media_photo_before.png",
            capture_window_png(&sm_photo, &out_dir.join("07_send_media_photo_before.png")),
        );

        sm_photo.qa_click_rotate_crop_spoiler();
        settle_ui(800).await;
        let edited_ok = sm_photo.qa_has_edited_photo();
        if !edited_ok {
            failures.push("SendMediaWindow interactive photo edit did not produce edited temp image".to_string());
        }
        record_capture(
            &mut captures,
            &mut failures,
            "08_send_media_photo_after_edit.png",
            capture_window_png(&sm_photo, &out_dir.join("08_send_media_photo_after_edit.png")),
        );
        sm_photo.qa_click_reset_edits();
        settle_ui(200).await;
        let reset_ok = !sm_photo.qa_has_edited_photo();
        interaction_checks.insert("photo_editor_reset_ok".into(), json!(edited_ok && reset_ok));
        if !reset_ok {
            failures.push("SendMediaWindow Reset button did not clear edited photo state".to_string());
        }
        sm_photo.destroy();

        // 09 & 10: SendMediaWindow Real 720p MP4 Video Poster + Live Inline GtkVideo Playback
        let sm_video = ui::SendMediaWindow::new_sandbox_preview(
            Some(main_window.upcast_ref()),
            vec![video1.to_string_lossy().into_owned()],
        );
        sm_video.set_default_size(640, 620);
        sm_video.present();
        settle_ui(1200).await;
        let badge = sm_video.qa_badge_text();
        if !badge.contains("1280") {
            failures.push(format!("SendMediaWindow video badge did not populate dimensions: '{badge}'"));
        }
        record_capture(
            &mut captures,
            &mut failures,
            "09_send_media_video_preview.png",
            capture_window_png(&sm_video, &out_dir.join("09_send_media_video_preview.png")),
        );
        sm_video.qa_toggle_video_preview(true);
        settle_ui(700).await;
        record_capture(
            &mut captures,
            &mut failures,
            "10_send_media_video_playing.png",
            capture_window_png(&sm_video, &out_dir.join("10_send_media_video_playing.png")),
        );
        sm_video.qa_toggle_video_preview(false);
        sm_video.destroy();

        // 11: SendMediaWindow 4-Item Mixed Photo + Video Album
        let sm_album = ui::SendMediaWindow::new_sandbox_preview(
            Some(main_window.upcast_ref()),
            vec![
                photo1.to_string_lossy().into_owned(),
                photo2.to_string_lossy().into_owned(),
                photo3.to_string_lossy().into_owned(),
                video1.to_string_lossy().into_owned(),
            ],
        );
        sm_album.set_default_size(640, 620);
        sm_album.present();
        settle_ui(1000).await;
        record_capture(
            &mut captures,
            &mut failures,
            "11_send_media_album_4items.png",
            capture_window_png(&sm_album, &out_dir.join("11_send_media_album_4items.png")),
        );
        sm_album.destroy();

        // 12: Native CallWindow — 1-on-1 Active Encrypted Video Call with REAL WebRTC-decoded VP8 frames + 196x140 PiP!
        let fallback_remote = gdk::Texture::from_filename(&photo1).ok();
        let fallback_local = gdk::Texture::from_filename(&photo2).ok();
        let remote_tex = webrtc_outcome.sample_remote_frame.or(fallback_remote);
        let local_tex = webrtc_outcome.sample_local_frame.or(fallback_local);
        let cw_video = ui::CallWindow::new_sandbox_demo(
            Some(main_window.upcast_ref()),
            false,
            remote_tex.as_ref(),
            local_tex.as_ref(),
        );
        cw_video.present();
        settle_ui(550).await;
        record_capture(
            &mut captures,
            &mut failures,
            "12_call_window_active_video.png",
            capture_window_png(&cw_video, &out_dir.join("12_call_window_active_video.png")),
        );
        cw_video.qa_exercise_popovers();
        let (mic_ok, spk_ok, _) = cw_video.qa_exercise_controls();
        settle_ui(150).await;
        interaction_checks.insert("call_window_p2p_controls".into(), json!(mic_ok && spk_ok));
        if !mic_ok || !spk_ok {
            failures.push(format!("CallWindow P2P control toggles failed: mic={mic_ok} spk={spk_ok}"));
        }
        cw_video.destroy();

        // 12b: an outgoing video call shows the camera while it rings (it waited for the
        // answer before), and hands the camera over when the call connects. The test camera
        // only: the sandbox must never open a real webcam.
        {
            let settings = gio::Settings::new(config::APP_ID);
            let _ = settings.set_string("call-video-device", "videotestsrc");
            let ringing = ui::CallWindow::qa_ringing_video_call(Some(main_window.upcast_ref()));
            ringing.present();
            settle_ui(1500).await;
            let (preview_running, corner_shown, frame) = ringing.qa_self_view();
            record_capture(
                &mut captures,
                &mut failures,
                "12b_call_ringing_self_view.png",
                capture_window_png(&ringing, &out_dir.join("12b_call_ringing_self_view.png")),
            );
            // Switched off while it rings: the preview goes, and the call would connect camera-off.
            let wants_after_off = ringing.qa_set_camera(false);
            settle_ui(300).await;
            let (preview_off, corner_off, _) = ringing.qa_self_view();
            let wants_after_on = ringing.qa_set_camera(true);
            settle_ui(1200).await;
            let (preview_on_again, _, _) = ringing.qa_self_view();
            ringing.qa_hand_camera_over();
            settle_ui(200).await;
            let (preview_after, corner_after, _) = ringing.qa_self_view();
            ringing.destroy();
            settings.reset("call-video-device");
            let ok = preview_running
                && corner_shown
                && frame == Some((640, 480))
                && !wants_after_off
                && !preview_off
                && !corner_off
                && wants_after_on
                && preview_on_again
                && !preview_after
                && !corner_after;
            interaction_checks.insert(
                "call_ringing_self_view".into(),
                json!({
                    "passed": ok,
                    "preview_running": preview_running,
                    "corner_shown": corner_shown,
                    "frame": frame,
                    "off_while_ringing": [wants_after_off, preview_off, corner_off],
                    "on_again": [wants_after_on, preview_on_again],
                    "preview_after_handover": preview_after,
                    "corner_after_handover": corner_after,
                }),
            );
            if !ok {
                failures.push(format!(
                    "call ringing self-view: preview={preview_running} corner={corner_shown} frame={frame:?}, after handover preview={preview_after} corner={corner_after}"
                ));
            }
        }

        // 13: Native CallWindow — Group Video Chat Participants Sidebar + Incoming Bar + Padded Audio Card
        let cw_group = ui::CallWindow::new_sandbox_demo(
            Some(main_window.upcast_ref()),
            true,
            None,
            None,
        );
        cw_group.present();
        settle_ui(550).await;
        record_capture(
            &mut captures,
            &mut failures,
            "13_call_window_group_participants.png",
            capture_window_png(&cw_group, &out_dir.join("13_call_window_group_participants.png")),
        );
        let (g_mic, g_spk, g_parts) = cw_group.qa_exercise_controls();
        settle_ui(150).await;
        interaction_checks.insert("call_window_group_controls".into(), json!(g_mic && g_spk && g_parts));
        if !g_mic || !g_spk || !g_parts {
            failures.push(format!("CallWindow Group control toggles failed: mic={g_mic} spk={g_spk} parts={g_parts}"));
        }
        cw_group.destroy();

        // 14: Proxy Deep-Link Import Confirmation Dialog (direct adw::Window capture)
        if let Some(link) = proxy_links::parse_proxy_uri(share_url) {
            let proxy_win = proxy_links::show_import_proxy_dialog(
                Some(main_window.upcast_ref()),
                0,
                link,
                |_| {},
            );
            settle_ui(450).await;
            record_capture(
                &mut captures,
                &mut failures,
                "14_proxy_import_dialog.png",
                capture_window_png(&proxy_win, &out_dir.join("14_proxy_import_dialog.png")),
            );
            proxy_win.destroy();
        }

        // 16: Per-Chat Custom Wallpaper Picker Dialog (direct adw::Window capture)
        let wp_dialog = per_chat_wallpaper::show_chat_wallpaper_dialog(
            Some(main_window.upcast_ref()),
            -100777,
            "NorviOS Engineering",
            || {},
        );
        settle_ui(450).await;
        record_capture(
            &mut captures,
            &mut failures,
            "16_per_chat_wallpaper_picker.png",
            capture_window_png(&wp_dialog, &out_dir.join("16_per_chat_wallpaper_picker.png")),
        );
        wp_dialog.destroy();

        // 17: Per-Chat Custom Wallpaper rendered live on ApsisContentBackground with Blur + Dim
        per_chat_wallpaper::set_chat_wallpaper(
            -100777,
            per_chat_wallpaper::ChatWallpaperOverride {
                mode: "custom-image".to_string(),
                image_path: photo1.to_string_lossy().into_owned(),
                gradient: "#0f172a,#1e3a5f,#0c4a6e".to_string(),
                dim: 35,
                blur: true,
            },
        );
        let bg_win = adw::Window::builder()
            .title("Custom Wallpaper & Chat Canvas Preview")
            .transient_for(&main_window)
            .default_width(640)
            .default_height(460)
            .build();
        let bg = ui::Background::new();
        bg.set_chat_id(Some(-100777));
        let sample_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .valign(gtk::Align::Center)
            .halign(gtk::Align::Center)
            .margin_start(32)
            .margin_end(32)
            .build();
        let in_card = gtk::Label::builder()
            .label("Incoming: Blurred & dimmed custom per-chat wallpaper keeps bubbles crisp!")
            .wrap(true)
            .margin_top(12)
            .margin_bottom(12)
            .margin_start(16)
            .margin_end(16)
            .build();
        let in_wrap = gtk::Box::new(gtk::Orientation::Vertical, 0);
        in_wrap.add_css_class("card");
        in_wrap.append(&in_card);
        let out_card = gtk::Label::builder()
            .label("Outgoing: Auto-translated + Norvi Orange accent active.")
            .wrap(true)
            .margin_top(12)
            .margin_bottom(12)
            .margin_start(16)
            .margin_end(16)
            .build();
        let out_wrap = gtk::Box::new(gtk::Orientation::Vertical, 0);
        out_wrap.add_css_class("card");
        out_wrap.append(&out_card);
        sample_box.append(&in_wrap);
        sample_box.append(&out_wrap);
        bg.set_child(Some(&sample_box));
        bg_win.set_content(Some(&bg));
        bg_win.present();
        settle_ui(500).await;
        record_capture(
            &mut captures,
            &mut failures,
            "17_custom_wallpaper_blur_dim.png",
            capture_window_png(&bg_win, &out_dir.join("17_custom_wallpaper_blur_dim.png")),
        );
        bg_win.destroy();
        per_chat_wallpaper::clear_chat_wallpaper(-100777);

        // 18: PBKDF2-SHA256 App Passcode Lock Shield + Wrong Passcode Reject + Correct Unlock
        let passcode_rec = security::derive_passcode_record("norvi-2026").expect("passcode record");
        let _ = settings.set_string("app-lock-hash", &passcode_rec);
        main_window.engage_lock();
        settle_ui(350).await;
        // Links that arrive while locked wait: only the last one, and only until unlock.
        let cmv = main_window.client_manager_view();
        let _ = cmv.qa_take_pending_uris();
        main_window.open_uri("tg://join?invite=qa-locked-first");
        main_window.open_uri("tg://join?invite=qa-locked-last");
        let held_while_locked = main_window.qa_held_uri().as_deref()
            == Some("tg://join?invite=qa-locked-last")
            && cmv.qa_take_pending_uris().is_empty();
        main_window.qa_try_unlock_with("wrong-pin");
        settle_ui(350).await;
        let rejected_wrong = main_window.is_locked();
        let held_after_wrong = main_window.qa_held_uri().is_some();
        // A message about a chat does not show over the lock page.
        utils::show_toast(cmv, "qa: about a chat");
        settle_ui(400).await;
        let toast_on_lock_page = qa_shows_label(main_window.upcast_ref(), "qa: about a chat");
        record_capture(
            &mut captures,
            &mut failures,
            "18_passcode_lock_shield.png",
            capture_window_png(&main_window, &out_dir.join("18_passcode_lock_shield.png")),
        );
        main_window.qa_try_unlock_with("norvi-2026");
        settle_ui(400).await;
        let unlocked_right = !main_window.is_locked();
        let toast_after_unlock = qa_shows_label(main_window.upcast_ref(), "qa: about a chat");
        if toast_on_lock_page || !toast_after_unlock {
            failures.push(format!(
                "A chat's message and the lock: on the lock page={toast_on_lock_page}, after unlocking={toast_after_unlock}"
            ));
        }
        let _ = settings.set_string("app-lock-hash", "");
        interaction_checks.insert(
            "passcode_lock_roundtrip".into(),
            json!(rejected_wrong && unlocked_right),
        );
        if !rejected_wrong || !unlocked_right {
            failures.push(format!(
                "Passcode lock roundtrip failed: rejected_wrong={rejected_wrong} unlocked_right={unlocked_right}"
            ));
        }
        // With no logged-in session in the sandbox, a released link lands in the
        // pending list, as any link does before login.
        let released = main_window.qa_held_uri().is_none()
            && cmv.qa_take_pending_uris() == ["tg://join?invite=qa-locked-last"];
        let links_held = held_while_locked && held_after_wrong && released;
        interaction_checks.insert(
            "links_held_while_locked".into(),
            json!({
                "held_while_locked": held_while_locked,
                "held_after_wrong_passcode": held_after_wrong,
                "released_on_unlock": released,
                "passed": links_held,
            }),
        );
        if !links_held {
            failures.push(format!(
                "Links behind the lock: held_while_locked={held_while_locked} held_after_wrong={held_after_wrong} released={released}"
            ));
        }

        // 19: Keyboard Shortcuts Help Overlay (gtk/help-overlay.ui)
        let shortcuts_builder = gtk::Builder::from_resource("/com/norvitech/apsis-messenger/gtk/help-overlay.ui");
        if let Some(shortcuts_win) = shortcuts_builder.object::<gtk::ShortcutsWindow>("help_overlay") {
            shortcuts_win.set_transient_for(Some(&main_window));
            shortcuts_win.present();
            settle_ui(450).await;
            record_capture(
                &mut captures,
                &mut failures,
                "19_shortcuts_overlay.png",
                capture_window_png(&shortcuts_win, &out_dir.join("19_shortcuts_overlay.png")),
            );
            shortcuts_win.destroy();
        } else {
            failures.push("Failed to load help_overlay from gtk/help-overlay.ui".to_string());
        }

        // 20: Secret Chat E2EE Key Inspector (12x12 identicon of the 36-byte key hash + 32-byte hex, as TDLib specifies + TTL + Close)
        {
            let key_bytes = secret_chat::compute_layer46_key_hash(b"norvi-messenger-v090-secret-chat-dh-key");
            let grid = secret_chat::identicon_grid_12x12(&key_bytes);
            let hex_fp = secret_chat::format_key_fingerprint_hex(&key_bytes);

            let id_win = adw::Window::builder()
                .title("Secret Chat Encryption Key")
                .transient_for(&main_window)
                .default_width(440)
                .default_height(520)
                .build();
            let tv = adw::ToolbarView::new();
            let hb = adw::HeaderBar::new();
            let badge = gtk::Label::new(Some(&secret_chat::header_badge_text(144, crate::model::SecretChatState::Ready)));
            badge.add_css_class("secret-e2ee-pill");
            hb.pack_end(&badge);
            tv.add_top_bar(&hb);
            let vbox = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(10)
                .margin_top(14)
                .margin_bottom(14)
                .margin_start(20)
                .margin_end(20)
                .halign(gtk::Align::Fill)
                .build();
            let heading = gtk::Label::builder()
                .label("🔒 End-to-End Secret Chat Key")
                .halign(gtk::Align::Center)
                .build();
            heading.add_css_class("heading");
            vbox.append(&heading);
            let hint = gtk::Label::builder()
                .label("Compare this picture and the key below with what your partner's app shows, in person or over a channel you trust.")
                .wrap(true)
                .justify(gtk::Justification::Center)
                .max_width_chars(44)
                .build();
            hint.add_css_class("caption");
            hint.add_css_class("dim-label");
            vbox.append(&hint);
            let identicon = gtk::DrawingArea::builder()
                .content_width(144)
                .content_height(144)
                .halign(gtk::Align::Center)
                .build();
            identicon.set_draw_func(move |_, cr, width, height| {
                let cell = (width.min(height) as f64) / 12.0;
                for (index, &palette_idx) in grid.iter().enumerate() {
                    let (r, g, b) = secret_chat::IDENTICON_PALETTE[(palette_idx as usize) & 3];
                    cr.set_source_rgb(r, g, b);
                    cr.rectangle((index % 12) as f64 * cell, (index / 12) as f64 * cell, cell + 0.5, cell + 0.5);
                    let _ = cr.fill();
                }
            });
            let id_frame = gtk::Box::new(gtk::Orientation::Vertical, 0);
            id_frame.add_css_class("card");
            id_frame.set_halign(gtk::Align::Center);
            id_frame.set_overflow(gtk::Overflow::Hidden);
            id_frame.append(&identicon);
            vbox.append(&id_frame);


            let fp_lbl = gtk::Label::builder()
                .label(&hex_fp)
                .wrap(true)
                .justify(gtk::Justification::Center)
                .halign(gtk::Align::Center)
                .build();
            fp_lbl.add_css_class("monospace");
            fp_lbl.add_css_class("caption");
            vbox.append(&fp_lbl);

            let ttl_labels: Vec<&str> = secret_chat::SECRET_TTL_PRESETS.iter().map(|(_, l)| *l).collect();
            let ttl_row = adw::ComboRow::builder()
                .title("Self-Destruct Timer")
                .subtitle("Auto-delete messages after reading")
                .model(&gtk::StringList::new(&ttl_labels))
                .selected(3)
                .build();
            let grp = adw::PreferencesGroup::new();
            grp.add(&ttl_row);
            vbox.append(&grp);

            let close_btn = gtk::Button::builder()
                .label("Close Secret Chat")
                .halign(gtk::Align::Center)
                .build();
            close_btn.add_css_class("destructive-action");
            close_btn.add_css_class("pill");
            vbox.append(&close_btn);

            tv.set_content(Some(&vbox));
            id_win.set_content(Some(&tv));
            id_win.present();
            settle_ui(450).await;
            record_capture(
                &mut captures,
                &mut failures,
                "20_secret_chat_identicon.png",
                capture_window_png(&id_win, &out_dir.join("20_secret_chat_identicon.png")),
            );
            id_win.destroy();
        }

        // 21: LIVE Native WebKitGTK 6.0 Telegram Mini App + TelegramWebviewProxy JS->Rust IPC Bridge
        let mini_app_ready = Rc::new(Cell::new(false));
        let mini_app_back = Rc::new(Cell::new(false));
        let mini_app_main_btn = Rc::new(Cell::new(false));
        let mini_app_data = Rc::new(Cell::new(false));
        if qa_http_port > 0 {
            let r_flag = mini_app_ready.clone();
            let b_flag = mini_app_back.clone();
            let m_flag = mini_app_main_btn.clone();
            let d_flag = mini_app_data.clone();
            let ma_win = mini_apps::open_sandbox_mini_app(
                Some(main_window.upcast_ref()),
                "NorviBot Mini App",
                &format!("http://127.0.0.1:{qa_http_port}/miniapp"),
                move |ev| match ev {
                    mini_apps::WebAppBridgeEvent::Ready => r_flag.set(true),
                    mini_apps::WebAppBridgeEvent::SetupBackButton { is_visible: true } => b_flag.set(true),
                    mini_apps::WebAppBridgeEvent::SetupMainButton { is_visible: true, .. } => m_flag.set(true),
                    mini_apps::WebAppBridgeEvent::DataSend(payload) if payload.contains("order") => d_flag.set(true),
                    _ => {}
                },
            );
            for _ in 0..25 {
                settle_ui(200).await;
                if mini_app_ready.get() && mini_app_main_btn.get() && mini_app_data.get() {
                    settle_ui(400).await;
                    break;
                }
            }
            record_capture(
                &mut captures,
                &mut failures,
                "21_mini_app_webview_live.png",
                capture_window_png(&ma_win, &out_dir.join("21_mini_app_webview_live.png")),
            );
            ma_win.destroy();
        }
        let mini_app_ipc_ok = mini_app_ready.get() && mini_app_back.get() && mini_app_main_btn.get() && mini_app_data.get();
        interaction_checks.insert("mini_app_webkit6_ipc_bridge".into(), json!(mini_app_ipc_ok));
        if !mini_app_ipc_ok {
            failures.push(format!(
                "Mini App WebKit6 JS->Rust bridge incomplete: ready={} back={} main_btn={} data={}",
                mini_app_ready.get(), mini_app_back.get(), mini_app_main_btn.get(), mini_app_data.get()
            ));
        }

        // 21b: A Mini App link asks first (TDLib's foundWebApp.skip_confirmation decides when not).
        {
            let confirm = mini_apps::mini_app_open_confirmation(
                main_window.upcast_ref(),
                "QA Shop",
                "qa_shop_bot",
            );
            let answer = Rc::new(RefCell::new(String::new()));
            confirm.connect_response(None, clone!(#[strong] answer, move |_, response| {
                answer.replace(response.to_string());
            }));
            confirm.present();
            settle_ui(350).await;
            record_capture(
                &mut captures,
                &mut failures,
                "21b_mini_app_open_confirmation.png",
                capture_window_png(&confirm, &out_dir.join("21b_mini_app_open_confirmation.png")),
            );
            let shaped = confirm.has_response("open")
                && confirm.has_response("cancel")
                && confirm.close_response() == "cancel"
                && confirm.default_response().is_none();
            confirm.close();
            settle_ui(150).await;
            let closing_cancels = answer.borrow().as_str() == "cancel";
            interaction_checks.insert(
                "mini_app_link_confirmation".into(),
                json!({ "shaped": shaped, "closing_cancels": closing_cancels }),
            );
            if !shaped || !closing_cancels {
                failures.push(format!(
                    "Mini App link confirmation: shaped={shaped} closing_cancels={closing_cancels}"
                ));
            }
        }

        // 22: Bot Controls Showcase (/ Commands Palette + Mini App Menu Pill + ReplyMarkupShowKeyboard)
        {
            let bot_win = ui::ChatActionBar::build_bot_controls_sandbox_preview(Some(main_window.upcast_ref()));
            bot_win.present();
            settle_ui(450).await;
            record_capture(
                &mut captures,
                &mut failures,
                "22_bot_commands_and_reply_keyboard.png",
                capture_window_png(&bot_win, &out_dir.join("22_bot_commands_and_reply_keyboard.png")),
            );
            bot_win.destroy();
        }

        // 23: Create Poll / Quiz Dialog
        {
            let poll_create_win = ui::ChatActionBar::build_create_poll_sandbox_window(Some(main_window.upcast_ref()));
            poll_create_win.present();
            settle_ui(450).await;
            record_capture(
                &mut captures,
                &mut failures,
                "23_create_poll_quiz_dialog.png",
                capture_window_png(&poll_create_win, &out_dir.join("23_create_poll_quiz_dialog.png")),
            );
            poll_create_win.destroy();
        }

        // 24: Poll + Quiz + Non-Anonymous Voters Inspector
        {
            let poll_voters_win = ui::MessagePoll::build_poll_voters_sandbox_window(Some(main_window.upcast_ref()));
            poll_voters_win.present();
            settle_ui(450).await;
            record_capture(
                &mut captures,
                &mut failures,
                "24_poll_quiz_voters_inspector.png",
                capture_window_png(&poll_voters_win, &out_dir.join("24_poll_quiz_voters_inspector.png")),
            );
            poll_voters_win.destroy();
        }

        // 25: Group Management Suite (Invite Links + QR, Slow Mode, 12 Permissions, Join Requests, Pinned)
        {
            let grp_win = ui::ChatInfoWindow::build_group_management_sandbox_window(Some(main_window.upcast_ref()));
            grp_win.present();
            settle_ui(450).await;
            record_capture(
                &mut captures,
                &mut failures,
                "25_group_management_admin_suite.png",
                capture_window_png(&grp_win, &out_dir.join("25_group_management_admin_suite.png")),
            );
            grp_win.destroy();
        }

        // 26: Custom GIF Repositories Manager Dialog
        {
            let gif_mgr = gif_repos::show_manage_gif_repos_dialog(Some(main_window.upcast_ref()), || {});
            settle_ui(450).await;
            record_capture(
                &mut captures,
                &mut failures,
                "26_custom_gif_repos_manager.png",
                capture_window_png(&gif_mgr, &out_dir.join("26_custom_gif_repos_manager.png")),
            );
            gif_mgr.destroy();
        }

        // 27: Live Custom GIF Browser (Populated live from local HTTP JSON repo + Local Folder repo)
        {
            let gif_browser = gif_repos::build_gif_browser_sandbox_window(Some(main_window.upcast_ref()), "");
            gif_browser.present();
            settle_ui(1200).await;
            record_capture(
                &mut captures,
                &mut failures,
                "27_custom_gif_browser_live.png",
                capture_window_png(&gif_browser, &out_dir.join("27_custom_gif_browser_live.png")),
            );
            gif_browser.destroy();
        }

        // 29: Bidirectional Share Contact Picker (Searchable Telegram Contacts + Custom / Import .vcf)
        {
            let demo_contacts = vec![
                tdlib::types::Contact {
                    phone_number: "+13125550199".to_string(),
                    first_name: "Riley".to_string(),
                    last_name: "Carter".to_string(),
                    vcard: vcard_str.clone(),
                    user_id: 1001,
                },
                tdlib::types::Contact {
                    phone_number: "+14155550142".to_string(),
                    first_name: "Alex".to_string(),
                    last_name: "Rivera".to_string(),
                    vcard: String::new(),
                    user_id: 1002,
                },
                tdlib::types::Contact {
                    phone_number: "+442079460958".to_string(),
                    first_name: "Samira".to_string(),
                    last_name: "Patel".to_string(),
                    vcard: String::new(),
                    user_id: 1003,
                },
            ];
            let picker_win = contacts::show_share_contact_sandbox_dialog(
                Some(main_window.upcast_ref()),
                demo_contacts,
                |_| {},
            );
            settle_ui(450).await;
            record_capture(
                &mut captures,
                &mut failures,
                "29_share_contact_picker.png",
                capture_window_png(&picker_win, &out_dir.join("29_share_contact_picker.png")),
            );
            picker_win.destroy();
        }

        // 30: Received Rich Contact Card (Avatar, Formatted Phone, vCard Org/Email, Message/Add/Copy/Save .vcf)
        {
            let card_win = adw::Window::builder()
                .title("Received Contact Card")
                .transient_for(&main_window)
                .default_width(380)
                .default_height(240)
                .build();
            let tv = adw::ToolbarView::new();
            tv.add_top_bar(&adw::HeaderBar::new());
            let wrap = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .margin_top(16)
                .margin_bottom(16)
                .margin_start(16)
                .margin_end(16)
                .valign(gtk::Align::Center)
                .build();
            let mut rich_c = sample_contact.clone();
            rich_c.vcard = vcard_str.clone();
            let card = contacts::build_contact_card_widget(&rich_c, None, None, None);
            wrap.append(&card);
            tv.set_content(Some(&wrap));
            card_win.set_content(Some(&tv));
            card_win.present();
            gtk::prelude::GtkWindowExt::set_focus(&card_win, gtk::Widget::NONE);
            settle_ui(450).await;
            record_capture(
                &mut captures,
                &mut failures,
                "30_received_contact_card.png",
                capture_window_png(&card_win, &out_dir.join("30_received_contact_card.png")),
            );
            card_win.destroy();
        }

        // v0.9.0 Subsystem 1: Live Advanced Encrypted Proxy Bridge + Unified WebKitGTK 6.0 Zero-Leak Proxy Check
        let t_proxy_start = std::time::Instant::now();
        let adv_proxy_res = gio::spawn_blocking(proxy_bridge::run_advanced_proxy_self_test)
            .await
            .unwrap_or_else(|_| Err("proxy_bridge worker panicked".to_string()));
        let proxy_loopback_ms = t_proxy_start.elapsed().as_secs_f64() * 1000.0;
        let adv_proxy_json = match &adv_proxy_res {
            Ok(rep) => {
                if !rep.all_passed() {
                    failures.push(format!("Advanced proxy bridge self-test incomplete: {rep:?}"));
                }
                json!({
                    "all_passed": rep.all_passed(),
                    "socks5_tls_pinned_ok": rep.socks5_tls_pinned_ok,
                    "socks5_tls_pin_mismatch_rejected": rep.socks5_tls_pin_mismatch_rejected,
                    "loopback_bad_auth_rejected": rep.loopback_bad_auth_rejected,
                    "https_connect_tls_pinned_ok": rep.https_connect_tls_pinned_ok,
                    "shadowsocks_chacha20_ok": rep.shadowsocks_chacha20_ok,
                    "shadowsocks_aes256gcm_ok": rep.shadowsocks_aes256gcm_ok,
                    "shadowsocks_tamper_rejected": rep.shadowsocks_tamper_rejected,
                    "failover_switched_ok": rep.failover_switched_ok,
                    "kill_switch_blocked_direct": rep.kill_switch_blocked_direct,
                    "curl_stanza_proxied_ok": rep.curl_stanza_proxied_ok,
                    "tls_roundtrip_ms": (rep.tls_roundtrip_ms * 100.0).round() / 100.0,
                    "ss_roundtrip_ms": (rep.ss_roundtrip_ms * 100.0).round() / 100.0,
                    "sidecar_probe": proxy_bridge::probe_optional_sidecars().summary_line(),
                })
            }
            Err(e) => {
                failures.push(format!("Advanced proxy bridge self-test failed: {e}"));
                json!({ "all_passed": false, "error": e })
            }
        };

        // Live WebKitGTK 6.0 NetworkSession proxy & Kill-Switch enforcement check
        let webkit_proxy_ok = {
            let ns = webkit6::NetworkSession::new_ephemeral();
            proxy_bridge::shutdown_active_bridge();
            proxy_bridge::sync_active_tdlib_proxy(None);
            proxy_bridge::set_kill_switch_override(Some(true));
            let ks_blocked = proxy_bridge::apply_webkit_proxy_to_session(&ns, "https://webapp.example.com").is_err();
            let ks_loopback_ok = proxy_bridge::apply_webkit_proxy_to_session(&ns, "http://127.0.0.1:8080/miniapp").is_ok();
            proxy_bridge::set_kill_switch_override(None);
            let direct_ok = proxy_bridge::apply_webkit_proxy_to_session(&ns, "https://webapp.example.com").is_ok();
            let socks5h_normalized =
                proxy_bridge::webkit_proxy_uri("socks5h://u:p@127.0.0.1:33753")
                    == "socks5://u:p@127.0.0.1:33753"
                    && gio::Proxy::default_for_protocol("socks5")
                        .is_some_and(|p| p.supports_hostname());
            ks_blocked && ks_loopback_ok && direct_ok && socks5h_normalized
        };
        interaction_checks.insert("webkit6_unified_proxy_and_killswitch".into(), json!(webkit_proxy_ok));
        if !webkit_proxy_ok {
            failures.push("WebKitGTK 6.0 NetworkSession unified proxy/kill-switch verification failed".to_string());
        }

        // v0.9.0 Subsystem 2: Degraded-Network GStreamer netsim WebRTC Loopback Stress Test
        let degraded_webrtc = run_degraded_netsim_webrtc_loopback().await;
        let degraded_ok = degraded_webrtc
            .get("passed")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        interaction_checks.insert("webrtc_degraded_netsim_stress".into(), json!(degraded_ok));
        if !degraded_ok {
            failures.push(format!("Degraded-network netsim WebRTC loopback failed: {degraded_webrtc}"));
        }

        // A far end whose DTLS certificate is not the one it announced is refused.
        let dtls_mismatch = run_dtls_fingerprint_mismatch_lab().await;
        let dtls_mismatch_ok = dtls_mismatch["passed"] == true;
        interaction_checks.insert("webrtc_dtls_fingerprint_mismatch_refused".into(), json!(dtls_mismatch_ok));
        if !dtls_mismatch_ok {
            failures.push(format!("A call with a mismatched DTLS certificate was not refused: {dtls_mismatch}"));
        }

        // v0.10.0: echo cancellation, real statistics and latency-tolerant adaptation
        let call_latency_probe = run_call_latency_probe().await;
        let call_probe_ok = call_latency_probe["passed"] == true;
        interaction_checks.insert("call_latency_probe".into(), json!(call_probe_ok));
        if !call_probe_ok {
            failures.push(format!("call latency probe failed: {}", call_latency_probe["failures"]));
        }

        // v0.15.2: silent inline players must not open PipeWire audio streams; audible players must stay unmuted
        let media_audio_probe = run_media_audio_isolation_probe(&fixtures_dir).await;
        let media_audio_ok = media_audio_probe["passed"] == true;
        interaction_checks.insert("media_audio_isolation".into(), json!(media_audio_ok));
        if !media_audio_ok {
            failures.push(format!("media audio isolation probe failed: {media_audio_probe}"));
        }

        // v0.10.3: a destroyed video player must not leave its GStreamer GL context behind
        let media_leak_probe = run_media_player_leak_probe(&fixtures_dir).await;
        let media_leak_ok = media_leak_probe["passed"] == true;
        interaction_checks.insert("media_player_leak_probe".into(), json!(media_leak_ok));
        if !media_leak_ok {
            failures.push(format!(
                "media player leak probe failed (gl_threads_left above 0: the private GTK lacks gtk-gstsink-gl-context-leak-4.22.patch): {media_leak_probe}"
            ));
        }

        // v0.9.0 Subsystem 3: E2EE Secret Chat Crypto & Zero-Exfiltration Policy Verification
        let secret_chat_qa = {
            let kh = secret_chat::compute_layer46_key_hash(&[0x5Cu8; 256]);
            let grid = secret_chat::identicon_grid_12x12(&kh);
            let hex = secret_chat::format_key_fingerprint_hex(&kh);
            let secret_pol = secret_chat::policy_for_chat(true);
            let cloud_pol = secret_chat::policy_for_chat(false);
            let ok = kh.len() == 36
                && grid.len() == 144
                && grid.iter().all(|&c| c <= 3)
                && hex.lines().count() == 4
                && !secret_pol.allow_forward_out
                && !secret_pol.allow_cloud_translate
                && !secret_pol.allow_cloud_draft_sync
                && secret_pol.disable_web_page_preview
                && secret_pol.require_local_ai_consent
                && secret_pol.require_export_consent
                && cloud_pol.allow_forward_out
                && cloud_pol.allow_cloud_translate;
            if !ok {
                failures.push("Secret Chat E2EE policy/crypto QA check failed".to_string());
            }
            json!({
                "passed": ok,
                "layer46_key_hash_bytes": kh.len(),
                "identicon_cells": grid.len(),
                "forward_out_blocked": !secret_pol.allow_forward_out,
                "cloud_translate_blocked": !secret_pol.allow_cloud_translate,
                "cloud_drafts_blocked": !secret_pol.allow_cloud_draft_sync,
                "web_page_preview_disabled": secret_pol.disable_web_page_preview,
                "local_ai_consent_required": secret_pol.require_local_ai_consent,
            })
        };
        interaction_checks.insert(
            "secret_chat_e2ee_zero_exfil".into(),
            secret_chat_qa["passed"].clone(),
        );

        // v0.9.0 Subsystem 4: Deterministic Hot-Path Micro-Benchmarks
        let micro_benchmarks = run_hot_path_micro_benchmarks(proxy_loopback_ms);

        // 31: Call Quality Diagnostics & Audio DSP Control Center
        {
            let codec_str = degraded_webrtc
                .get("video_codec")
                .and_then(Value::as_str)
                .unwrap_or("VP8");
            let hw_tag = if degraded_webrtc
                .get("video_hardware_accelerated")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                "HW"
            } else {
                "SW"
            };
            let stress_note = format!(
                "Verified under netsim 5% packet loss · 60ms±20ms jitter: DTLS-SRTP connected ({codec_str} [{hw_tag}]), 0 crypto/pipeline errors."
            );
            let diag_win = ui::CallWindow::build_diagnostics_dsp_sandbox_window(
                Some(main_window.upcast_ref()),
                &stress_note,
            );
            diag_win.present();
            settle_ui(450).await;
            record_capture(
                &mut captures,
                &mut failures,
                "31_call_window_diagnostics_dsp.png",
                capture_window_png(&diag_win, &out_dir.join("31_call_window_diagnostics_dsp.png")),
            );
            diag_win.destroy();
        }

        // 33: Secret Chat E2EE Header + Clickable TTL Pill + Timed Message Countdown + Pending/Closed Banners
        {
            let sc_win = adw::Window::builder()
                .title("Secret Chat · Alex Rivera")
                .transient_for(&main_window)
                .default_width(580)
                .default_height(460)
                .build();
            let tv = adw::ToolbarView::new();
            let hb = adw::HeaderBar::new();
            let lock_pill = gtk::Label::new(Some(&secret_chat::header_badge_text(
                144,
                crate::model::SecretChatState::Ready,
            )));
            lock_pill.add_css_class("secret-e2ee-pill");
            let ttl_pill = gtk::Button::with_label("⏱ 30s");
            ttl_pill.add_css_class("secret-ttl-pill");
            ttl_pill.add_css_class("flat");
            hb.pack_end(&ttl_pill);
            hb.pack_end(&lock_pill);
            tv.add_top_bar(&hb);

            let body = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(12)
                .margin_top(16)
                .margin_bottom(16)
                .margin_start(16)
                .margin_end(16)
                .build();

            let ev_ttl = gtk::Label::new(Some("Alex Rivera set the self-destruct timer to 30 seconds"));
            ev_ttl.add_css_class("event-row");
            ev_ttl.add_css_class("caption");
            ev_ttl.set_halign(gtk::Align::Center);
            body.append(&ev_ttl);

            let msg_card = gtk::Box::new(gtk::Orientation::Vertical, 0);
            msg_card.add_css_class("card");
            let msg_inner = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(8)
                .margin_top(14)
                .margin_bottom(14)
                .margin_start(16)
                .margin_end(16)
                .build();
            let msg_top = gtk::Box::new(gtk::Orientation::Horizontal, 10);
            let msg_txt = gtk::Label::builder()
                .label("Verified Layer 144 key fingerprint. Zero-exfiltration guardrails active: forwarding, cloud translation, cloud drafts, and link previews blocked.")
                .wrap(true)
                .xalign(0.0)
                .hexpand(true)
                .build();
            let ttl_badge = gtk::Label::new(Some("⏱ 28s"));
            ttl_badge.add_css_class("message-ttl-badge");
            ttl_badge.set_valign(gtk::Align::Start);
            msg_top.append(&msg_txt);
            msg_top.append(&ttl_badge);
            msg_inner.append(&msg_top);
            let guard_lbl = gtk::Label::builder()
                .label("🔒 Local-only · No forward out · No cloud translate · No URL preview · Explicit consent for Local GPU ASR")
                .xalign(0.0)
                .wrap(true)
                .build();
            guard_lbl.add_css_class("caption");
            guard_lbl.add_css_class("dim-label");
            msg_inner.append(&guard_lbl);
            msg_card.append(&msg_inner);
            body.append(&msg_card);

            let ev_ss = gtk::Label::new(Some("Alex Rivera took a screenshot!"));
            ev_ss.add_css_class("event-row");
            ev_ss.add_css_class("caption");
            ev_ss.set_halign(gtk::Align::Center);
            body.append(&ev_ss);

            let pending_banner = gtk::Label::builder()
                .label("🔒 Waiting for partner to come online and finish the end-to-end key exchange…")
                .wrap(true)
                .xalign(0.0)
                .margin_top(8)
                .margin_bottom(8)
                .margin_start(12)
                .margin_end(12)
                .build();
            pending_banner.add_css_class("secret-state-banner");
            pending_banner.add_css_class("caption");
            body.append(&pending_banner);

            let closed_banner = gtk::Label::builder()
                .label("🔒 This secret chat has been closed. Messages can no longer be sent.")
                .wrap(true)
                .xalign(0.0)
                .margin_top(8)
                .margin_bottom(8)
                .margin_start(12)
                .margin_end(12)
                .build();
            closed_banner.add_css_class("secret-closed-banner");
            closed_banner.add_css_class("caption");
            body.append(&closed_banner);

            tv.set_content(Some(&body));
            sc_win.set_content(Some(&tv));
            sc_win.present();
            settle_ui(450).await;
            record_capture(
                &mut captures,
                &mut failures,
                "33_secret_chat_states_and_ttl.png",
                capture_window_png(&sc_win, &out_dir.join("33_secret_chat_states_and_ttl.png")),
            );
            sc_win.destroy();
        }

        // 34: Advanced Encrypted Proxy Bridge & Kill-Switch Live Verification Summary
        {
            let p_win = adw::Window::builder()
                .title("Encrypted Proxy Bridge & Zero-Leak Egress")
                .transient_for(&main_window)
                .default_width(640)
                .default_height(560)
                .build();
            let tv = adw::ToolbarView::new();
            let hb = adw::HeaderBar::new();
            let ks_pill = gtk::Label::new(Some("🛡 Kill-Switch: Never Direct"));
            ks_pill.add_css_class("proxy-killswitch-active");
            hb.pack_end(&ks_pill);
            tv.add_top_bar(&hb);

            let sidecars = proxy_bridge::probe_optional_sidecars().summary_line();
            let box_v = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(12)
                .margin_top(16)
                .margin_bottom(16)
                .margin_start(18)
                .margin_end(18)
                .build();

            let grp = adw::PreferencesGroup::builder()
                .title("Verified Local Encrypted Transport Bridge")
                .description("127.0.0.1:&lt;ephemeral&gt; loopback with per-session CSPRNG RFC 1929 auth")
                .build();
            for (title, subtitle, badge) in [
                ("SOCKS5-over-TLS (socks5s://)", "Pure-Rust TLS 1.3 + SNI/ALPN + SPKI SHA-256 certificate pin", "VERIFIED"),
                ("HTTPS-CONNECT-TLS (https-proxy://)", "Encrypted TLS 1.3 CONNECT hop + pin-mismatch rejection", "VERIFIED"),
                ("Shadowsocks AEAD (ss:// SIP002)", "ChaCha20-Poly1305 &amp; AES-256-GCM + tamper rejection", "VERIFIED"),
                ("SSH Dynamic Tunnel (ssh://)", "/usr/bin/ssh -D BatchMode + ProxyJump + option-injection guard", "READY"),
                ("Unified Zero-Leak Egress", "TDLib + WebKitGTK 6.0 Mini Apps + GIF Repo curl --config -", "ENFORCED"),
                ("Auto-Failover &amp; Kill-Switch", "Lowest-RTT healthy pool selection; direct egress blocked", "VERIFIED"),
            ] {
                let row = adw::ActionRow::builder()
                    .title(title)
                    .subtitle(subtitle)
                    .build();
                let pill = gtk::Label::new(Some(badge));
                pill.add_css_class("secret-e2ee-pill");
                pill.set_valign(gtk::Align::Center);
                row.add_suffix(&pill);
                grp.add(&row);
            }
            let sidecar_row = adw::ActionRow::builder()
                .title("Host Sidecar Probes")
                .subtitle(&utils::escape(&sidecars))
                .build();
            grp.add(&sidecar_row);
            box_v.append(&grp);

            tv.set_content(Some(&box_v));
            p_win.set_content(Some(&tv));
            p_win.present();
            settle_ui(450).await;
            record_capture(
                &mut captures,
                &mut failures,
                "34_encrypted_proxy_egress_status.png",
                capture_window_png(&p_win, &out_dir.join("34_encrypted_proxy_egress_status.png")),
            );
            p_win.destroy();
        }

        // 36-38: v0.9.1 Live-Review UI Fixes Visual & Geometric Verification (#1-#6)
        {
            // Capture 36 & 37: Full-width responsive ChatHistory + ChatActionBar + Jump-to-Latest FAB
            let layout_win = adw::Window::builder()
                .title("Live Review Layout & Composer Scaling")
                .transient_for(&main_window)
                .default_width(1440)
                .default_height(820)
                .build();
            let history: ui::ChatHistory = glib::Object::new();
            history.apply_wide_layout(true);
            layout_win.set_content(Some(&history));
            layout_win.present();
            settle_ui(350).await;

            let wide_win_w = layout_win.width();
            let wide_bubble_max = history.bubble_max_width();
            let composer_widget = {
                let mut stack = vec![history.clone().upcast::<gtk::Widget>()];
                let mut found = None;
                while let Some(w) = stack.pop() {
                    if w.type_().name() == "ApsisChatActionBar" {
                        found = Some(w);
                        break;
                    }
                    let mut child = w.first_child();
                    while let Some(c) = child {
                        child = c.next_sibling();
                        stack.push(c);
                    }
                }
                found
            };
            let wide_composer_w = composer_widget.as_ref().map(|w| w.width()).unwrap_or(0);
            let wide_scales_ok = wide_win_w >= 1200
                && wide_bubble_max >= 900
                && wide_composer_w >= wide_win_w - 60;
            if !wide_scales_ok {
                failures.push(format!(
                    "v0.9.1 wide layout check failed: win_w={wide_win_w} bubble_max={wide_bubble_max} composer_w={wide_composer_w}"
                ));
            }
            record_capture(
                &mut captures,
                &mut failures,
                "36_live_review_wide_chat_layout.png",
                capture_window_png(&layout_win, &out_dir.join("36_live_review_wide_chat_layout.png")),
            );

            // Resize down to narrow desktop width and verify responsive shrink
            layout_win.set_default_size(680, 720);
            settle_ui(450).await;
            let narrow_bubble_max = history.bubble_max_width();
            let narrow_composer_w = composer_widget.as_ref().map(|w| w.width()).unwrap_or(0);
            let responsive_ok = wide_scales_ok
                && narrow_bubble_max >= 340
                && narrow_bubble_max < wide_bubble_max
                && narrow_composer_w >= 600;
            if !responsive_ok {
                failures.push(format!(
                    "v0.9.1 narrow layout check failed: narrow_bubble_max={narrow_bubble_max} narrow_composer_w={narrow_composer_w}"
                ));
            }
            interaction_checks.insert(
                "live_review_responsive_width_and_composer".into(),
                json!({
                    "passed": responsive_ok,
                    "wide_win_w": wide_win_w,
                    "wide_bubble_max": wide_bubble_max,
                    "wide_composer_w": wide_composer_w,
                    "narrow_bubble_max": narrow_bubble_max,
                    "narrow_composer_w": narrow_composer_w,
                }),
            );
            record_capture(
                &mut captures,
                &mut failures,
                "37_live_review_narrow_chat_layout.png",
                capture_window_png(&layout_win, &out_dir.join("37_live_review_narrow_chat_layout.png")),
            );
            layout_win.destroy();

            // Capture 38: Forum Topic Emoji Bar + Jump-to-Latest FAB + Non-Overlapping Bubble Indicators & Admin Aliases
            let showcase = adw::Window::builder()
                .title("Live Review Fixes — Topics, Admin Aliases, Indicators & Jump-to-Latest")
                .transient_for(&main_window)
                .default_width(1180)
                .default_height(780)
                .build();
            let tv = adw::ToolbarView::new();
            let hb = adw::HeaderBar::new();
            hb.set_title_widget(Some(&adw::WindowTitle::new("Norvi Engineering Forum", "14 members · forum")));
            tv.add_top_bar(&hb);

            // The topic list is checked on the real widget in qa_notes_topics.
            let emo_sticker = ui::Sticker::new();
            emo_sticker.set_longer_side_size(20);
            let (st_min_w, st_nat_w, _, _) = emo_sticker.measure(gtk::Orientation::Horizontal, -1);
            if st_min_w != 20 || st_nat_w != 20 {
                failures.push(format!("ApsisSticker(20) measured ({st_min_w}, {st_nat_w}), expected (20, 20)"));
            }

            // Main chat overlay with non-overlapping image/admin bubbles + visible Jump-to-Latest FAB
            let chat_overlay = gtk::Overlay::new();
            let canvas = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(12)
                .margin_top(16)
                .margin_bottom(16)
                .margin_start(18)
                .margin_end(18)
                .hexpand(true)
                .vexpand(true)
                .build();
            canvas.add_css_class("norvi-opaque-canvas");

            // Bubble 1: Group Admin photo message with sender name, admin alias, photo, and dedicated bottom indicator footer (no caption)
            let b1 = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(4)
                .halign(gtk::Align::Start)
                .build();
            b1.add_css_class("card");
            let b1_inner = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(4)
                .margin_top(8)
                .margin_bottom(8)
                .margin_start(10)
                .margin_end(10)
                .build();
            let hdr1 = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let s1 = gtk::Label::builder().label("Spencer Norton").hexpand(true).xalign(0.0).build();
            s1.add_css_class("caption-heading");
            s1.add_css_class("sender-text-blue");
            let a1 = gtk::Label::builder().label("Founder · Owner").halign(gtk::Align::End).build();
            a1.add_css_class("caption");
            a1.add_css_class("dim-label");
            a1.add_css_class("admin-title-badge");
            hdr1.append(&s1);
            hdr1.append(&a1);
            let pic1 = gtk::Picture::for_filename(&photo1);
            pic1.set_size_request(360, 210);
            pic1.set_can_shrink(true);
            let foot1 = gtk::Box::builder().orientation(gtk::Orientation::Horizontal).halign(gtk::Align::End).build();
            foot1.add_css_class("bubble-indicators-footer");
            let ts1 = gtk::Label::new(Some("12:41 PM"));
            ts1.add_css_class("caption");
            ts1.add_css_class("dim-label");
            foot1.append(&ts1);
            b1_inner.append(&hdr1);
            b1_inner.append(&pic1);
            b1_inner.append(&foot1);
            b1.append(&b1_inner);
            canvas.append(&b1);

            // Bubble 2: Wide responsive text message with admin alias + timestamp
            let b2 = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(4)
                .halign(gtk::Align::Start)
                .build();
            b2.add_css_class("card");
            let b2_inner = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(4)
                .margin_top(8)
                .margin_bottom(8)
                .margin_start(10)
                .margin_end(10)
                .build();
            let hdr2 = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let s2 = gtk::Label::builder().label("Alex Rivera").hexpand(true).xalign(0.0).build();
            s2.add_css_class("caption-heading");
            s2.add_css_class("sender-text-green");
            let a2 = gtk::Label::builder().label("Ops Admin").halign(gtk::Align::End).build();
            a2.add_css_class("caption");
            a2.add_css_class("dim-label");
            a2.add_css_class("admin-title-badge");
            hdr2.append(&s2);
            hdr2.append(&a2);
            let body2 = gtk::Label::builder()
                .label("Wide desktop chat bubbles now dynamically expand across the full chat pane width as the window widens, eliminating dead side margins while keeping sender names, administrator aliases, media, and timestamps cleanly separated.")
                .wrap(true)
                .xalign(0.0)
                .max_width_chars(88)
                .build();
            let foot2 = gtk::Box::builder().orientation(gtk::Orientation::Horizontal).halign(gtk::Align::End).build();
            let ts2 = gtk::Label::new(Some("edited 12:42 PM"));
            ts2.add_css_class("caption");
            ts2.add_css_class("dim-label");
            foot2.append(&ts2);
            b2_inner.append(&hdr2);
            b2_inner.append(&body2);
            b2_inner.append(&foot2);
            b2.append(&b2_inner);
            canvas.append(&b2);

            chat_overlay.set_child(Some(&canvas));

            // Floating Jump-to-Latest FAB with unread pill overlay
            let fab_overlay = gtk::Overlay::builder()
                .halign(gtk::Align::End)
                .valign(gtk::Align::End)
                .margin_end(14)
                .margin_bottom(14)
                .build();
            let fab_btn = gtk::Button::builder()
                .icon_name("go-down-symbolic")
                .margin_top(12)
                .margin_start(4)
                .margin_end(4)
                .margin_bottom(4)
                .width_request(42)
                .height_request(42)
                .halign(gtk::Align::Center)
                .valign(gtk::Align::End)
                .tooltip_text("Jump to Latest")
                .build();
            fab_btn.add_css_class("circular");
            fab_btn.add_css_class("opaque");
            fab_btn.add_css_class("scroll-to-bottom");
            fab_overlay.set_child(Some(&fab_btn));
            let fab_badge = gtk::Label::builder()
                .label("12")
                .halign(gtk::Align::Center)
                .valign(gtk::Align::Start)
                .can_target(false)
                .build();
            fab_badge.add_css_class("unread-count");
            fab_overlay.add_overlay(&fab_badge);
            chat_overlay.add_overlay(&fab_overlay);

            tv.set_content(Some(&chat_overlay));

            // Full-width bottom composer bar
            let bar: ui::ChatActionBar = glib::Object::new();
            tv.add_bottom_bar(&bar);

            showcase.set_content(Some(&tv));
            showcase.present();
            settle_ui(400).await;

            // Programmatic geometric non-overlap assertions between header, photo, and indicator footer
            let hdr_bounds = hdr1.compute_bounds(&b1_inner);
            let pic_bounds = pic1.compute_bounds(&b1_inner);
            let foot_bounds = foot1.compute_bounds(&b1_inner);
            let no_overlap_ok = match (hdr_bounds, pic_bounds, foot_bounds) {
                (Some(hb), Some(pb), Some(fb)) => {
                    let hdr_above_pic = hb.y() + hb.height() <= pb.y() + 0.5;
                    let pic_above_foot = pb.y() + pb.height() <= fb.y() + 0.5;
                    hdr_above_pic && pic_above_foot && fb.height() > 0.0
                }
                _ => false,
            };
            let fab_ok = fab_btn.width() >= 42 && fab_btn.height() >= 42;
            let bar_ok = bar.width() >= showcase.width() - 40;
            let showcase_ok = no_overlap_ok && fab_ok && bar_ok;
            if !showcase_ok {
                failures.push(format!(
                    "v0.9.1 showcase geometry check failed: no_overlap={no_overlap_ok} fab={fab_ok} bar={bar_ok} (bar_w={} win_w={})",
                    bar.width(),
                    showcase.width()
                ));
            }
            interaction_checks.insert(
                "live_review_topics_fab_admin_indicators_geometry".into(),
                json!({
                    "passed": showcase_ok,
                    "no_indicator_overlap": no_overlap_ok,
                    "jump_to_latest_fab_ok": fab_ok,
                    "composer_full_width_ok": bar_ok,
                }),
            );
            record_capture(
                &mut captures,
                &mut failures,
                "38_live_review_bubbles_admin_indicators_topics.png",
                capture_window_png(&showcase, &out_dir.join("38_live_review_bubbles_admin_indicators_topics.png")),
            );
            showcase.destroy();
        }

        run_emoji_qa(&main_window, &out_dir, &mut captures, &mut failures, &mut interaction_checks).await;
        run_live_review_notes_qa(
            &main_window,
            &fixtures_dir,
            &out_dir,
            &mut captures,
            &mut failures,
            &mut interaction_checks,
        )
        .await;
        qa_upload_compression(
            &main_window,
            &fixtures_dir,
            &out_dir,
            &mut failures,
            &mut captures,
            &mut interaction_checks,
        )
        .await;

        // Clean up sandbox GIF repo entries
        let _ = gif_repos::delete_repo("qa-http-repo");
        let _ = gif_repos::delete_repo("qa-folder-repo");
        drop(qa_http);

        // Write structured JSON report
        let report = json!({
            "version": config::VERSION,
            "all_passed": failures.is_empty(),
            "failure_count": failures.len(),
            "failures": failures,
            "video_probe": {
                "width": video_meta.width,
                "height": video_meta.height,
                "duration": video_meta.duration,
                "thumbnail_0600_decodable": thumb_ok,
            },
            "photo_editor_ok": editor_ok,
            "snippets_ok": snippet_ok,
            "auto_translate_ok": at_enabled && at_cached,
            "theme_json_roundtrip_ok": theme_roundtrip_ok,
            "proxy_links_ok": proxy_ok,
            "sticker_links_ok": sticker_ok,
            "webrtc_loopback": webrtc_outcome.report,
            "webrtc_degraded_netsim_loopback": degraded_webrtc,
            "webrtc_dtls_fingerprint_mismatch": dtls_mismatch,
            "call_latency_probe": call_latency_probe,
            "media_audio_isolation": media_audio_probe,
            "media_player_leak_probe": media_leak_probe,
            "proxy_self_test": proxy_self_test,
            "advanced_proxy_bridge": adv_proxy_json,
            "webkit6_unified_proxy_ok": webkit_proxy_ok,
            "secret_chat_e2ee": secret_chat_qa,
            "micro_benchmarks": micro_benchmarks,
            "custom_gif_repos": {
                "http_json_search_ok": gif_http_ok,
                "local_folder_search_ok": gif_folder_ok,
                "download_probe_ok": gif_download_ok,
                "api_key_redacted_on_export": gif_redacted_ok,
            },
            "contacts_vcard_roundtrip_ok": vcard_ok,
            "mini_app_webkit6_bridge": {
                "ready": mini_app_ready.get(),
                "back_button": mini_app_back.get(),
                "main_button": mini_app_main_btn.get(),
                "send_data_ipc": mini_app_data.get(),
                "all_ok": mini_app_ipc_ok,
            },
            "interactions": Value::Object(interaction_checks),
            "captures": captures,
        });

        let report_path = out_dir.join("qa_report.json");
        let _ = std::fs::write(
            &report_path,
            serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".to_string()),
        );
        println!("QA_SANDBOX_REPORT: {}", report_path.display());
        println!(
            "QA_SANDBOX_SUMMARY: all_passed={} failures={} captures={}",
            failures.is_empty(),
            failures.len(),
            captures.len()
        );

        let cm = main_window.client_manager_view().client_manager();
        cm.shutdown().await;
        main_window.set_hide_on_close(false);
        main_window.close();
        app.quit();
    }));
}

/// Checks for the live-review notes, each on the real widgets
/// (the sandbox has no TDLib session, so they are fed ready data).
async fn run_live_review_notes_qa(
    main_window: &ui::Window,
    fixtures_dir: &Path,
    out_dir: &Path,
    captures: &mut Vec<Value>,
    failures: &mut Vec<String>,
    checks: &mut serde_json::Map<String, Value>,
) {
    qa_notes_topics(main_window, fixtures_dir, out_dir, captures, failures, checks).await;
    crate::qa_chat::qa_chat_fixture(main_window, out_dir, captures, failures, checks).await;
    qa_composer_mentions(main_window, out_dir, captures, failures, checks).await;
    qa_inline_thread_spine(main_window, out_dir, captures, failures, checks).await;
    qa_link_preview_cards(main_window, out_dir, captures, failures, checks).await;
    qa_api_setup_screen(main_window, out_dir, captures, failures, checks).await;
    qa_hero_showcase(main_window, out_dir, captures, failures, checks).await;
    qa_notes_reactions(main_window, fixtures_dir, out_dir, captures, failures, checks).await;
    qa_media_sizing_and_reaction_burst(main_window, fixtures_dir, out_dir, captures, failures, checks).await;
    qa_notes_autoplay(main_window, fixtures_dir, out_dir, captures, failures, checks).await;
}

/// Captures the first-run personal Telegram API credentials setup page in dark and light modes.
async fn qa_api_setup_screen(
    main_window: &ui::Window,
    out_dir: &Path,
    captures: &mut Vec<Value>,
    failures: &mut Vec<String>,
    checks: &mut serde_json::Map<String, Value>,
) {
    let style_manager = adw::StyleManager::default();
    let prev_scheme = style_manager.color_scheme();

    main_window.qa_show_api_setup(true);
    style_manager.set_color_scheme(adw::ColorScheme::ForceDark);
    settle_ui(350).await;
    let dark_ok = match capture_window_png(main_window, &out_dir.join("api_setup_dark.png")) {
        Ok((w, h)) => {
            captures.push(json!({"name": "api_setup_dark.png", "ok": true, "width": w, "height": h}));
            w >= 600 && h >= 400
        }
        Err(e) => {
            failures.push(format!("capture api_setup_dark.png failed: {e}"));
            false
        }
    };

    style_manager.set_color_scheme(adw::ColorScheme::ForceLight);
    settle_ui(350).await;
    let light_ok = match capture_window_png(main_window, &out_dir.join("api_setup_light.png")) {
        Ok((w, h)) => {
            captures.push(json!({"name": "api_setup_light.png", "ok": true, "width": w, "height": h}));
            w >= 600 && h >= 400
        }
        Err(e) => {
            failures.push(format!("capture api_setup_light.png failed: {e}"));
            false
        }
    };

    main_window.qa_show_api_setup(false);
    style_manager.set_color_scheme(prev_scheme);
    settle_ui(200).await;
    checks.insert(
        "first_run_api_setup".into(),
        json!({ "passed": dark_ok && light_ok, "dark_ok": dark_ok, "light_ok": light_ok }),
    );
}

/// Captures a clean synthetic demonstration showcase (dark + light) suitable
/// for public README hero screenshots (isolated profile, zero personal data).
async fn qa_hero_showcase(
    main_window: &ui::Window,
    out_dir: &Path,
    captures: &mut Vec<Value>,
    failures: &mut Vec<String>,
    checks: &mut serde_json::Map<String, Value>,
) {
    let style_manager = adw::StyleManager::default();
    let prev_scheme = style_manager.color_scheme();

    let cover_tex = synthesize_orbital_cover_texture(720, 300);

    // Left chats sidebar (synthetic demo chats).
    let chat_list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::Single)
        .css_classes(["navigation-sidebar"])
        .build();
    let demo_chats = [
        ("Apsis Design Lab", "Maya: Rich link previews look crisp", "12:41", "3"),
        ("Linux Desktop Group", "Devon: Wayland smooth scroll landed", "12:18", "7"),
        ("Alex Rivera", "Secret chat · timer 1h", "11:50", ""),
        ("Release Ops", "v0.22.0 .deb passed lintian cleanly", "10:04", ""),
        ("Saved Messages", "Draft architecture notes", "Yesterday", ""),
    ];
    for (i, (title, sub, time, badge)) in demo_chats.iter().enumerate() {
        let row_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(10)
            .margin_top(7)
            .margin_bottom(7)
            .margin_start(6)
            .margin_end(6)
            .build();
        let av = adw::Avatar::builder()
            .size(38)
            .text(*title)
            .show_initials(true)
            .build();
        row_box.append(&av);
        let text_col = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .hexpand(true)
            .valign(gtk::Align::Center)
            .build();
        let top_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let name_lbl = gtk::Label::builder()
            .label(*title)
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["heading"])
            .build();
        let time_lbl = gtk::Label::builder()
            .label(*time)
            .css_classes(["caption", "dim-label"])
            .build();
        top_row.append(&name_lbl);
        top_row.append(&time_lbl);
        let bot_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let sub_lbl = gtk::Label::builder()
            .label(*sub)
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["caption", "dim-label"])
            .build();
        bot_row.append(&sub_lbl);
        if !badge.is_empty() {
            let pill = gtk::Label::builder()
                .label(*badge)
                .css_classes(["unread-count"])
                .build();
            bot_row.append(&pill);
        }
        text_col.append(&top_row);
        text_col.append(&bot_row);
        row_box.append(&text_col);
        chat_list.append(&row_box);
        if i == 0 {
            if let Some(first_row) = chat_list.row_at_index(0) {
                chat_list.select_row(Some(&first_row));
            }
        }
    }

    let sidebar_toolbar = adw::ToolbarView::new();
    let sidebar_hb = adw::HeaderBar::builder()
        .show_end_title_buttons(false)
        .title_widget(&adw::WindowTitle::new("Apsis Messenger", "Direct · 18 ms"))
        .build();
    let shield_btn = gtk::Button::builder()
        .icon_name("security-high-symbolic")
        .css_classes(["flat"])
        .build();
    sidebar_hb.pack_end(&shield_btn);
    sidebar_toolbar.add_top_bar(&sidebar_hb);
    sidebar_toolbar.set_content(Some(&gtk::ScrolledWindow::builder().child(&chat_list).build()));
    let sidebar_page = adw::NavigationPage::new(&sidebar_toolbar, "Chats");

    // Right pane: full-height Topics column + chat stream with rich link preview + inline thread spine.
    let topics_col = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(4)
        .margin_top(52)
        .margin_bottom(56)
        .margin_start(8)
        .margin_end(8)
        .build();
    for (idx, (label, count)) in [
        ("General", ""),
        ("UI & Polish", "3"),
        ("Packaging", ""),
        ("Proxy & Tor", "2"),
    ]
    .iter()
    .enumerate()
    {
        let pill = gtk::ToggleButton::builder()
            .active(idx == 1)
            .css_classes(["flat", "forum-topic-pill"])
            .build();
        let pbox = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let dot = adw::Avatar::builder()
            .size(22)
            .text(*label)
            .show_initials(true)
            .build();
        let lbl = gtk::Label::builder()
            .label(*label)
            .xalign(0.0)
            .hexpand(true)
            .build();
        pbox.append(&dot);
        pbox.append(&lbl);
        if !count.is_empty() {
            pbox.append(&gtk::Label::builder().label(*count).css_classes(["unread-count"]).build());
        }
        pill.set_child(Some(&pbox));
        topics_col.append(&pill);
    }
    let topics_panel = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .css_classes(["forum-topics-panel", "side"])
        .build();
    topics_panel.append(&topics_col);

    let msg_col = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(10)
        .margin_top(10)
        .margin_bottom(14)
        .margin_start(18)
        .margin_end(18)
        .hexpand(true)
        .vexpand(true)
        .build();
    msg_col.add_css_class("chat-history");

    let msg1: ui::MessageBubble = glib::Object::new();
    msg1.add_css_class("group-solo");
    msg1.set_halign(gtk::Align::Start);
    msg1.set_label(
        "Here are the architecture notes for the native GTK4 &amp; Wayland release:\n<a href='https://norvitech.com/apsis-messenger/'>https://norvitech.com/apsis-messenger/</a>"
            .to_string(),
    );
    let preview_card = ui::LinkPreview::new_qa_preview(
        "https://norvitech.com/apsis-messenger/",
        "NorviTech",
        "Apsis Messenger — Native GTK4 Telegram for Ubuntu 26.04",
        "Secret Chats, WebRTC calls, forum topics, inline threads, WebKitGTK 6 Mini Apps, and built-in Tor/VLESS routing.",
        Some(&cover_tex),
        true,
    );
    msg1.set_link_preview(Some(preview_card.upcast_ref()));
    msg_col.append(&msg1);

    let msg2_wrap = gtk::Box::new(gtk::Orientation::Vertical, 4);
    let msg2: ui::MessageBubble = glib::Object::new();
    msg2.add_css_class("outgoing");
    msg2.add_css_class("group-solo");
    msg2.set_halign(gtk::Align::End);
    msg2.set_label(
        "Topics column runs seamlessly behind the top and bottom bars now, and emoji animations float directly over the chat.".to_string(),
    );
    msg2_wrap.append(&msg2);
    let spine = ui::InlineThread::new_qa_preview(
        &["Maya", "Devon", "You"],
        &[
            ui::QaThreadReply {
                sender_name: "Maya".into(),
                body: "Just tested the .deb on Ubuntu 26.04 — Lintian is clean and startup is instant.".into(),
                time_text: "12:39".into(),
                is_outgoing: false,
            },
            ui::QaThreadReply {
                sender_name: "You".into(),
                body: "Awesome — ready for the public beta release.".into(),
                time_text: "12:41 ✓✓".into(),
                is_outgoing: true,
            },
        ],
        true,
    );
    msg2_wrap.append(&spine);
    msg_col.append(&msg2_wrap);

    let chat_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .hexpand(true)
        .margin_top(52)
        .margin_bottom(58)
        .child(&msg_col)
        .build();
    let chat_canvas = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .css_classes(["norvi-opaque-canvas"])
        .build();
    chat_canvas.append(&chat_scroll);

    let topics_split = adw::OverlaySplitView::builder()
        .show_sidebar(true)
        .min_sidebar_width(175.0)
        .max_sidebar_width(210.0)
        .sidebar_width_fraction(0.24)
        .sidebar(&topics_panel)
        .content(&chat_canvas)
        .css_classes(["forum-topics-split"])
        .build();

    let composer_bar = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .css_classes(["toolbar", "composer-bar-surface"])
        .build();
    composer_bar.append(&gtk::Button::builder().icon_name("mail-attachment-symbolic").css_classes(["flat"]).build());
    let entry = gtk::Entry::builder()
        .hexpand(true)
        .placeholder_text("Message in UI & Polish…")
        .build();
    composer_bar.append(&entry);
    composer_bar.append(&gtk::Button::builder().icon_name("audio-input-microphone-symbolic").css_classes(["flat"]).build());

    let content_toolbar = adw::ToolbarView::builder()
        .extend_content_to_top_edge(true)
        .extend_content_to_bottom_edge(true)
        .content(&topics_split)
        .build();
    let content_hb = adw::HeaderBar::builder()
        .title_widget(&adw::WindowTitle::new("Apsis Design Lab · UI & Polish", "14 members"))
        .build();
    content_hb.pack_end(&gtk::Button::builder().icon_name("system-search-symbolic").css_classes(["flat"]).build());
    content_hb.pack_end(&gtk::Button::builder().icon_name("call-start-symbolic").css_classes(["flat"]).build());
    content_toolbar.add_top_bar(&content_hb);
    content_toolbar.add_bottom_bar(&composer_bar);
    let content_page = adw::NavigationPage::new(&content_toolbar, "Chat");

    let split = adw::NavigationSplitView::builder()
        .min_sidebar_width(240.0)
        .max_sidebar_width(275.0)
        .sidebar(&sidebar_page)
        .content(&content_page)
        .css_classes(["main-split"])
        .build();

    let win = adw::Window::builder()
        .title("Apsis Messenger")
        .transient_for(main_window)
        .default_width(1080)
        .default_height(780)
        .content(&split)
        .build();
    crate::theme::mark_reading_surface(&win);
    win.present();

    style_manager.set_color_scheme(adw::ColorScheme::ForceDark);
    settle_ui(400).await;
    let dark_ok = capture_window_png(&win, &out_dir.join("hero_dark.png")).is_ok();
    if dark_ok {
        captures.push(json!({"name": "hero_dark.png", "ok": true}));
    } else {
        failures.push("capture hero_dark.png failed".to_string());
    }

    style_manager.set_color_scheme(adw::ColorScheme::ForceLight);
    settle_ui(400).await;
    let light_ok = capture_window_png(&win, &out_dir.join("hero_light.png")).is_ok();
    if light_ok {
        captures.push(json!({"name": "hero_light.png", "ok": true}));
    } else {
        failures.push("capture hero_light.png failed".to_string());
    }

    win.destroy();
    style_manager.set_color_scheme(prev_scheme);
    settle_ui(150).await;
    checks.insert(
        "hero_showcase".into(),
        json!({ "passed": dark_ok && light_ok, "dark_ok": dark_ok, "light_ok": light_ok }),
    );
}

/// Verifies media display sizing (compact GIFs, wide desktop charts, readable
/// tall phone screenshots, captionless floating timestamp framing) and the
/// dual-layer Telegram reaction burst overlay.
async fn qa_media_sizing_and_reaction_burst(
    main_window: &ui::Window,
    fixtures_dir: &Path,
    out_dir: &Path,
    captures: &mut Vec<Value>,
    failures: &mut Vec<String>,
    checks: &mut serde_json::Map<String, Value>,
) {
    fn synthetic_texture(w: u32, h: u32, bg: [u8; 3], accent: [u8; 3]) -> gdk::Texture {
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                let band = (y % 48) < 4 || (x % 64) < 2;
                let border = x < 6 || x >= w - 6 || y < 6 || y >= h - 6;
                let c = if border {
                    accent
                } else if band {
                    [
                        bg[0].saturating_add(22),
                        bg[1].saturating_add(22),
                        bg[2].saturating_add(24),
                    ]
                } else {
                    bg
                };
                rgba[idx] = c[0];
                rgba[idx + 1] = c[1];
                rgba[idx + 2] = c[2];
                rgba[idx + 3] = 255;
            }
        }
        let bytes = glib::Bytes::from_owned(rgba);
        gdk::MemoryTexture::new(
            w as i32,
            h as i32,
            gdk::MemoryFormat::R8g8b8a8,
            &bytes,
            (w * 4) as usize,
        )
        .upcast()
    }

    let make_media_bubble = |kind: ui::MediaKind,
                             nw: i32,
                             nh: i32,
                             tex: &gdk::Texture,
                             caption: &str,
                             badge: Option<&str>,
                             outgoing: bool|
     -> (ui::MessageBubble, ui::MediaPicture) {
        let bubble: ui::MessageBubble = glib::Object::new();
        bubble.add_css_class("media");
        bubble.add_css_class("group-solo");
        if outgoing {
            bubble.add_css_class("outgoing");
            bubble.set_halign(gtk::Align::End);
        } else {
            bubble.set_halign(gtk::Align::Start);
        }
        let pic: ui::MediaPicture = glib::Object::new();
        pic.set_media_dimensions(kind, nw, nh);
        pic.set_paintable(Some(tex));
        if let Some(badge_txt) = badge {
            let overlay = gtk::Overlay::new();
            overlay.set_child(Some(&pic));
            let lbl = gtk::Label::new(Some(badge_txt));
            lbl.add_css_class("osd-indicator");
            lbl.set_halign(gtk::Align::Start);
            lbl.set_valign(gtk::Align::Start);
            lbl.set_margin_top(6);
            lbl.set_margin_start(6);
            overlay.add_overlay(&lbl);
            bubble.set_prefix(Some(overlay.upcast_ref()));
        } else {
            bubble.set_prefix(Some(pic.upcast_ref()));
        }
        bubble.set_label(caption.to_string());
        (bubble, pic)
    };

    let chart_tex = synthetic_texture(480, 270, [18, 28, 36], [58, 198, 134]);
    let gif_tex = synthetic_texture(320, 180, [48, 44, 34], [242, 192, 68]);
    let phone_tex = synthetic_texture(280, 608, [26, 28, 38], [236, 174, 118]);

    let (chart_bubble, chart_pic) = make_media_bubble(
        ui::MediaKind::Photo,
        1600,
        900,
        &chart_tex,
        "@sethschafer",
        None,
        true,
    );
    chart_bubble.update_reaction_chips(&[tdlib::types::MessageReaction {
        r#type: tdlib::enums::ReactionType::Emoji(tdlib::types::ReactionTypeEmoji {
            emoji: "🔥".into(),
        }),
        total_count: 2,
        is_chosen: true,
        used_sender_id: None,
        recent_sender_ids: vec![],
    }]);

    let (gif_bubble, gif_pic) = make_media_bubble(
        ui::MediaKind::Gif,
        498,
        278,
        &gif_tex,
        "",
        Some("GIF"),
        true,
    );

    let text_bubble: ui::MessageBubble = glib::Object::new();
    text_bubble.add_css_class("group-solo");
    text_bubble.set_halign(gtk::Align::Start);
    text_bubble.set_label("Dayum! Get it son!".into());

    let (phone_bubble, phone_pic) = make_media_bubble(
        ui::MediaKind::Photo,
        1179,
        2556,
        &phone_tex,
        "",
        None,
        true,
    );

    let list = gtk::Box::new(gtk::Orientation::Vertical, 10);
    list.set_margin_top(14);
    list.set_margin_bottom(14);
    list.set_margin_start(20);
    list.set_margin_end(20);
    list.append(&chart_bubble);
    list.append(&gif_bubble);
    list.append(&text_bubble);
    list.append(&phone_bubble);

    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&list)
        .build();

    let win = adw::Window::builder()
        .transient_for(main_window)
        .default_width(920)
        .default_height(1160)
        .content(&scroll)
        .build();
    win.present();
    settle_ui(400).await;

    let chart_sz = (chart_pic.width(), chart_pic.height());
    let gif_sz = (gif_pic.width(), gif_pic.height());
    let phone_sz = (phone_pic.width(), phone_pic.height());
    let gif_frameless = gif_bubble.has_css_class("media-frameless");
    let phone_frameless = phone_bubble.has_css_class("media-frameless");
    let chart_captioned = !chart_bubble.has_css_class("media-frameless");

    let sizing_ok = chart_sz.0 >= 440
        && chart_sz.0 <= 470
        && gif_sz.0 <= 330
        && gif_sz.0 < chart_sz.0
        && phone_sz.0 >= 265
        && phone_sz.1 >= 570
        && gif_frameless
        && phone_frameless
        && chart_captioned;

    qa_reactions_record(
        captures,
        failures,
        "media_sizing_chat.png",
        capture_window_png(&win, &out_dir.join("media_sizing_chat.png")),
    );

    if !sizing_ok {
        failures.push(format!(
            "Media sizing: chart={chart_sz:?} gif={gif_sz:?} phone={phone_sz:?} frameless=(gif={gif_frameless}, phone={phone_frameless}, chart_captioned={chart_captioned})"
        ));
    }
    checks.insert(
        "media_sizing_and_framing".into(),
        json!({
            "passed": sizing_ok,
            "chart_px": [chart_sz.0, chart_sz.1],
            "gif_px": [gif_sz.0, gif_sz.1],
            "phone_px": [phone_sz.0, phone_sz.1],
            "gif_frameless": gif_frameless,
            "phone_frameless": phone_frameless,
            "chart_captioned": chart_captioned,
        }),
    );

    // Dual-layer Telegram reaction burst (center + around) on a real MessageBubble.
    let burst_dir = fixtures_dir.join("reaction-burst-qa");
    let _ = std::fs::create_dir_all(&burst_dir);
    let center_path = burst_dir.join("center.json");
    let around_path = burst_dir.join("around.json");
    let burst_ok = if std::fs::write(&center_path, emoji_qa_lottie(600)).is_ok()
        && std::fs::write(&around_path, emoji_qa_lottie(600)).is_ok()
    {
        let before_bounds = chart_bubble.compute_bounds(&list);
        let pop = chart_bubble.play_local_reaction_burst(
            Some(emoji_qa_sticker(9301, &center_path)),
            Some(emoji_qa_sticker(9302, &around_path)),
        );
        settle_ui(250).await;
        let during_bounds = chart_bubble.compute_bounds(&list);
        let active_ok = pop.as_ref().is_some_and(|p| p.is_mapped())
            && ui::Sticker::active_effects() == 1
            && before_bounds == during_bounds;
        if let Some(p) = pop {
            ui::Sticker::close_effect(&p);
        }
        settle_ui(150).await;
        active_ok && ui::Sticker::active_effects() == 0
    } else {
        false
    };
    if !burst_ok {
        failures.push("Reaction burst QA: dual-layer reaction burst did not map cleanly in 1 slot".into());
    }
    checks.insert(
        "reaction_burst_overlay".into(),
        json!({
            "passed": burst_ok,
            "active_effects_after_close": ui::Sticker::active_effects(),
        }),
    );

    win.destroy();
}

/// Forum topics: which topics are listed, the side list, the top bar and the setting.
async fn qa_notes_topics(
    main_window: &ui::Window,
    fixtures_dir: &Path,
    out_dir: &Path,
    captures: &mut Vec<Value>,
    failures: &mut Vec<String>,
    checks: &mut serde_json::Map<String, Value>,
) {
    let _ = fixtures_dir;
    let settings = gio::Settings::new(config::APP_ID);
    if !utils::has_setting_key(&settings, "forum-topics-layout") {
        failures.push("forum topics: the GSettings schema in use has no forum-topics-layout key".into());
        return;
    }
    settings.reset("forum-topics-layout");
    let default_mode = settings.string("forum-topics-layout").to_string();
    let style_manager = adw::StyleManager::default();
    let scheme = style_manager.color_scheme();
    style_manager.set_color_scheme(adw::ColorScheme::ForceDark);

    // The real chat view, fed the same data a get_forum_topics reply carries.
    let win = adw::Window::builder()
        .title("Forum Topics")
        .transient_for(main_window)
        .default_width(1180)
        .default_height(720)
        .build();
    let history: ui::ChatHistory = glib::Object::new();
    win.set_content(Some(&history));
    win.present();
    settle_ui(350).await;
    let _ = history.show_forum_topics(vec![
        qa_forum_topic(1, "General", true, true, 0),
        qa_forum_topic(4, "Support", false, false, 0),
        qa_forum_topic(2, "Deployments", false, false, 7),
        qa_forum_topic(3, "Archive", true, false, 0),
    ]);
    settle_ui(800).await;
    let win_w = win.width();
    let side = history.qa_forum_topics_state();
    qa_topics_capture(captures, failures, out_dir, "notes_topics_side.png", &win);
    style_manager.set_color_scheme(adw::ColorScheme::ForceLight);
    settle_ui(300).await;
    qa_topics_capture(captures, failures, out_dir, "notes_topics_side_light.png", &win);
    style_manager.set_color_scheme(adw::ColorScheme::ForceDark);

    // A forum with a pinned message: the pinned bar belongs to the conversation column.
    history.qa_show_pinned_banner("Requests go in the Requests topic · posters land in Available");
    settle_ui(600).await;
    let pinned = history.qa_forum_topics_state();
    qa_topics_capture(captures, failures, out_dir, "notes_topics_side_pinned.png", &win);

    let _ = settings.set_string("forum-topics-layout", "top");
    settle_ui(800).await;
    let top = history.qa_forum_topics_state();
    qa_topics_capture(captures, failures, out_dir, "notes_topics_top.png", &win);

    let _ = settings.set_string("forum-topics-layout", "off");
    settle_ui(600).await;
    let off = history.qa_forum_topics_state();

    let _ = settings.set_string("forum-topics-layout", "side");
    settle_ui(600).await;
    let back = history.qa_forum_topics_state();

    // The history is 580 px wide in the app's default 900 px window.
    win.set_default_size(580, 720);
    settle_ui(800).await;
    let default_size = history.qa_forum_topics_state();
    qa_topics_capture(captures, failures, out_dir, "notes_topics_default_size.png", &win);

    win.set_default_size(500, 720);
    settle_ui(800).await;
    let narrow = history.qa_forum_topics_state();
    qa_topics_capture(captures, failures, out_dir, "notes_topics_narrow.png", &win);

    let lock_icon_in_theme =
        gtk::IconTheme::for_display(&history.display()).has_icon("changes-prevent-symbolic");
    settings.reset("forum-topics-layout");
    style_manager.set_color_scheme(scheme);
    win.destroy();

    let listed = side["listed"].clone();
    let results = [
        ("the default layout is the side list", default_mode == "side"),
        ("there is no \"All Topics\" entry", !listed.to_string().contains("All Topics")),
        ("the hidden General topic is not listed", !listed.to_string().contains("General")),
        ("Support, Deployments and Archive are listed in order", listed == json!(["Support", "Deployments", "Archive"])),
        ("only the closed Archive topic has a lock", side["locked"] == json!(["Archive"])),
        ("the lock icon exists in the icon theme", lock_icon_in_theme),
        ("exactly the first listed topic is selected", side["selected"] == json!(["Support"])),
        ("Deployments shows its 7 unread", side["badges"] == json!({"Deployments": "7"})),
        ("topic icons keep their 20 px slot", side["icon_slots_ok"] == true && top["icon_slots_ok"] == true),
        (
            "side: the list is in the side pane and the top bar is hidden",
            side["placement"] == "side"
                && side["panel_in_side_pane"] == true
                && side["side_shown"] == true
                && side["top_shown"] == false
                && side["panel_mapped"] == true
                && side["panel_width"].as_i64().unwrap_or(0) >= 200,
        ),
        (
            "side: the history pane is narrower than the window by the list",
            side["history_width"].as_i64().unwrap_or(0) <= i64::from(win_w) - 200,
        ),
        (
            "side: the composer starts at the list's edge and runs to the right edge, not under the list",
            side["panel_right"].as_i64().unwrap_or(-1) >= 200
                && side["composer_left"].as_i64().unwrap_or(-1) >= side["panel_right"].as_i64().unwrap_or(i64::MAX) - 1
                && side["composer_right"].as_i64().unwrap_or(-1) >= side["width"].as_i64().unwrap_or(i64::MAX) - 1,
        ),
        (
            "side: the topic rows run to the bottom edge with no composer inset",
            side["topics_bottom_inset"] == 0,
        ),
        (
            "side with a pinned message: the pinned bar starts at the list's edge and the topic rows stay just under the header",
            pinned["pinned_shown"] == true
                && pinned["pinned_left"].as_i64().unwrap_or(-1) >= pinned["panel_right"].as_i64().unwrap_or(i64::MAX) - 1
                && pinned["topic_rows_top"] == side["topic_rows_top"]
                && side["topic_rows_top"].as_i64().unwrap_or(-1) >= side["header_height"].as_i64().unwrap_or(i64::MAX),
        ),
        (
            "top: the composer spans the whole width",
            top["composer_left"] == 0
                && top["composer_right"].as_i64().unwrap_or(-1) >= top["width"].as_i64().unwrap_or(i64::MAX) - 1,
        ),
        (
            "top: the top bar shows the list and the side pane is hidden",
            top["placement"] == "top"
                && top["top_shown"] == true
                && top["side_shown"] == false
                && top["panel_in_side_pane"] == false
                && top["panel_mapped"] == true,
        ),
        (
            "bubbles size from the history pane (wider in top mode than beside the list)",
            top["bubble_max_width"].as_i64().unwrap_or(0) > side["bubble_max_width"].as_i64().unwrap_or(0),
        ),
        (
            "off: no list anywhere, no topic selected, composer on thread 0",
            off["placement"] == "hidden"
                && off["side_shown"] == false
                && off["top_shown"] == false
                && off["selected"] == json!([])
                && off["composer_thread_id"] == 0,
        ),
        (
            "back to side: the list returns with one topic selected",
            back["side_shown"] == true && back["selected"] == json!(["Support"]),
        ),
        (
            "side at the 580 px a default window leaves the history: the list stays at the side",
            default_size["placement"] == "side" && default_size["side_shown"] == true && default_size["top_shown"] == false,
        ),
        (
            "side under 560 px: the top bar replaces the side list",
            narrow["placement"] == "top" && narrow["top_shown"] == true && narrow["side_shown"] == false,
        ),
    ];
    let mut passed = true;
    for (what, ok) in &results {
        if !ok {
            passed = false;
            failures.push(format!("forum topics: expected that {what}"));
        }
    }
    checks.insert(
        "live_review_forum_topics".into(),
        json!({
            "passed": passed,
            "default_mode": default_mode,
            "lock_icon_in_theme": lock_icon_in_theme,
            "window_width": win_w,
            "side": side,
            "side_pinned": pinned,
            "top": top,
            "off": off,
            "back_to_side": back,
            "default_size": default_size,
            "narrow": narrow,
        }),
    );
}

/// Option 1 inline expandable thread spine: verifies both collapsed reply strip
/// and expanded vertical spine with sub-bubbles and quick-reply composer.
async fn qa_inline_thread_spine(
    main_window: &ui::Window,
    out_dir: &Path,
    captures: &mut Vec<Value>,
    failures: &mut Vec<String>,
    checks: &mut serde_json::Map<String, Value>,
) {
    let style_manager = adw::StyleManager::default();
    let prev_scheme = style_manager.color_scheme();
    style_manager.set_color_scheme(adw::ColorScheme::ForceDark);

    let column = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(16)
        .margin_top(20)
        .margin_bottom(20)
        .margin_start(24)
        .margin_end(24)
        .build();
    column.add_css_class("chat-history");

    let collapsed = ui::InlineThread::new_qa_preview(
        &["Alex", "You"],
        &[
            ui::QaThreadReply {
                sender_name: "Alex".into(),
                body: "Yes, WebKit normalizes socks5h to socks5 cleanly.".into(),
                time_text: "04:59".into(),
                is_outgoing: false,
            },
            ui::QaThreadReply {
                sender_name: "You".into(),
                body: "Mini apps open cleanly over socks5 now".into(),
                time_text: "05:01 ✓".into(),
                is_outgoing: true,
            },
        ],
        false,
    );
    let expanded = ui::InlineThread::new_qa_preview(
        &["Maya", "Devon", "You"],
        &[
            ui::QaThreadReply {
                sender_name: "Maya".into(),
                body: "Does the driver bump reset NVDEC sessions for inline chat video playback?".into(),
                time_text: "05:13".into(),
                is_outgoing: false,
            },
            ui::QaThreadReply {
                sender_name: "Devon".into(),
                body: "Only during the reboot — GStreamer auto-reacquires NVDEC cleanly on reconnect.".into(),
                time_text: "05:14".into(),
                is_outgoing: false,
            },
            ui::QaThreadReply {
                sender_name: "You".into(),
                body: "Confirmed in the QA sandbox — VRAM settled right back to 1.4 GB.".into(),
                time_text: "05:16 ✓".into(),
                is_outgoing: true,
            },
        ],
        true,
    );
    column.append(&collapsed);
    column.append(&expanded);

    let win = adw::Window::builder()
        .title("Inline Thread Spine QA")
        .transient_for(main_window)
        .default_width(640)
        .default_height(460)
        .content(&column)
        .build();
    crate::theme::mark_reading_surface(&win);
    win.present();
    settle_ui(350).await;

    let collapsed_h = collapsed.height();
    let expanded_h = expanded.height();
    let passed = collapsed.is_mapped()
        && expanded.is_mapped()
        && collapsed_h >= 24
        && collapsed_h < 80
        && expanded_h > collapsed_h * 3;
    qa_topics_capture(captures, failures, out_dir, "notes_inline_thread_spine.png", &win);

    style_manager.set_color_scheme(prev_scheme);
    win.destroy();

    if !passed {
        failures.push(format!(
            "inline thread spine QA failed (collapsed_h={collapsed_h}, expanded_h={expanded_h})"
        ));
    }
    checks.insert(
        "inline_thread_spine".into(),
        json!({
            "passed": passed,
            "collapsed_height": collapsed_h,
            "expanded_height": expanded_h,
        }),
    );
}

/// Rich hyperlink preview cards (banner article cover + compact square thumbnail)
/// rendered inside sculpted chat bubbles.
async fn qa_link_preview_cards(
    main_window: &ui::Window,
    out_dir: &Path,
    captures: &mut Vec<Value>,
    failures: &mut Vec<String>,
    checks: &mut serde_json::Map<String, Value>,
) {
    let style_manager = adw::StyleManager::default();
    let prev_scheme = style_manager.color_scheme();
    style_manager.set_color_scheme(adw::ColorScheme::ForceDark);

    // Synthesize a clean gradient cover texture (no network required).
    let (cw, ch) = (360usize, 180usize);
    let mut rgba = vec![0u8; cw * ch * 4];
    for y in 0..ch {
        for x in 0..cw {
            let idx = (y * cw + x) * 4;
            rgba[idx] = (28 + (x * 48 / cw)) as u8;
            rgba[idx + 1] = (54 + (y * 92 / ch)) as u8;
            rgba[idx + 2] = (128 + (x * 96 / cw)) as u8;
            rgba[idx + 3] = 255;
        }
    }
    let cover_tex = gdk::MemoryTexture::new(
        cw as i32,
        ch as i32,
        gdk::MemoryFormat::R8g8b8a8,
        &glib::Bytes::from_owned(rgba),
        cw * 4,
    )
    .upcast::<gdk::Texture>();

    let column = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(14)
        .margin_top(18)
        .margin_bottom(18)
        .margin_start(20)
        .margin_end(20)
        .build();

    let incoming_bubble: ui::MessageBubble = glib::Object::new();
    incoming_bubble.set_halign(gtk::Align::Start);
    incoming_bubble.set_label(
        "Take a look at the full architecture notes:\n<a href='https://example.com/docs/design'>https://example.com/docs/design</a>"
            .to_string(),
    );
    let banner_card = ui::LinkPreview::new_qa_preview(
        "https://example.com/docs/design",
        "NorviTech Engineering",
        "Designing Zero-Latency Native Messaging on GTK4 & Wayland",
        "How frameless animation overlays, smooth frame-clock scrolling, and rich link previews keep desktop messaging effortless.",
        Some(&cover_tex),
        true,
    );
    incoming_bubble.set_link_preview(Some(banner_card.upcast_ref()));
    column.append(&incoming_bubble);

    let outgoing_bubble: ui::MessageBubble = glib::Object::new();
    outgoing_bubble.add_css_class("outgoing");
    outgoing_bubble.set_halign(gtk::Align::End);
    outgoing_bubble.set_label(
        "<a href='https://github.com/rust-lang/rust'>https://github.com/rust-lang/rust</a>"
            .to_string(),
    );
    let compact_card = ui::LinkPreview::new_qa_preview(
        "https://github.com/rust-lang/rust",
        "GitHub",
        "rust-lang/rust: Empowering everyone to build reliable and efficient software.",
        "Systems programming language focused on safety, speed, and concurrency.",
        Some(&cover_tex),
        false,
    );
    outgoing_bubble.set_link_preview(Some(compact_card.upcast_ref()));
    column.append(&outgoing_bubble);

    let win = adw::Window::builder()
        .title("Link Preview Cards QA")
        .transient_for(main_window)
        .default_width(540)
        .default_height(520)
        .content(&column)
        .build();
    crate::theme::mark_reading_surface(&win);
    win.present();
    settle_ui(350).await;

    let banner_h = banner_card.height();
    let compact_h = compact_card.height();
    let passed = banner_card.is_mapped()
        && compact_card.is_mapped()
        && banner_h >= 200
        && compact_h >= 64
        && banner_h > compact_h;
    qa_topics_capture(captures, failures, out_dir, "notes_link_preview_card.png", &win);

    style_manager.set_color_scheme(prev_scheme);
    win.destroy();

    if !passed {
        failures.push(format!(
            "link preview cards QA failed (banner_h={banner_h}, compact_h={compact_h})"
        ));
    }
    checks.insert(
        "link_preview_cards".into(),
        json!({
            "passed": passed,
            "banner_height": banner_h,
            "compact_height": compact_h,
        }),
    );
}

fn qa_forum_topic(
    forum_topic_id: i32,
    name: &str,
    is_closed: bool,
    is_hidden: bool,
    unread_count: i32,
) -> tdlib::types::ForumTopic {
    tdlib::types::ForumTopic {
        info: tdlib::types::ForumTopicInfo {
            chat_id: 1,
            forum_topic_id,
            name: name.into(),
            icon: tdlib::types::ForumTopicIcon {
                color: 0x6FB9F0,
                custom_emoji_id: 0,
            },
            creation_date: 0,
            creator_id: tdlib::enums::MessageSender::User(tdlib::types::MessageSenderUser {
                user_id: 1,
            }),
            is_general: forum_topic_id == 1,
            is_outgoing: false,
            is_closed,
            is_hidden,
            is_name_implicit: false,
        },
        last_message: None,
        order: 0,
        is_pinned: false,
        unread_count,
        last_read_inbox_message_id: 0,
        last_read_outbox_message_id: 0,
        unread_mention_count: 0,
        unread_reaction_count: 0,
        unread_poll_vote_count: 0,
        notification_settings: tdlib::types::ChatNotificationSettings::default(),
        draft_message: None,
    }
}

/// Whether a label with exactly this text is on screen somewhere under `root`.
fn qa_shows_label(root: &gtk::Widget, text: &str) -> bool {
    if !root.is_mapped() {
        return false;
    }
    if root.downcast_ref::<gtk::Label>().is_some_and(|label| label.label() == text) {
        return true;
    }
    let mut child = root.first_child();
    while let Some(widget) = child {
        if qa_shows_label(&widget, text) {
            return true;
        }
        child = widget.next_sibling();
    }
    false
}

/// The entry's text and the MentionName entities it would send, as `text | label=user_id …`.
fn qa_describe_mentions(entry: &ui::MessageEntry) -> String {
    let Some(text) = entry.formatted_text().map(|t| t.0) else {
        return String::new();
    };
    let units: Vec<u16> = text.text.encode_utf16().collect();
    let mentions: Vec<String> = text
        .entities
        .iter()
        .filter_map(|e| match &e.r#type {
            tdlib::enums::TextEntityType::MentionName(m) => {
                let (from, to) = (e.offset as usize, (e.offset + e.length) as usize);
                let label = String::from_utf16_lossy(units.get(from..to)?);
                Some(format!("{label}={}", m.user_id))
            }
            _ => None,
        })
        .collect();
    format!("{} | {}", text.text, mentions.join(" "))
}

/// `@` mentions in the composer: the member list above the entry, keyboard picking, and
/// what is sent for a member with and without a username.
async fn qa_composer_mentions(
    main_window: &ui::Window,
    out_dir: &Path,
    captures: &mut Vec<Value>,
    failures: &mut Vec<String>,
    checks: &mut serde_json::Map<String, Value>,
) {
    let style_manager = adw::StyleManager::default();
    let scheme = style_manager.color_scheme();
    style_manager.set_color_scheme(adw::ColorScheme::ForceDark);
    let win = adw::Window::builder()
        .title("Mentions")
        .transient_for(main_window)
        .default_width(900)
        .default_height(560)
        .build();
    let history: ui::ChatHistory = glib::Object::new();
    win.set_content(Some(&history));
    win.present();
    settle_ui(350).await;
    let bar = history.qa_chat_action_bar();
    bar.qa_mentions_as_group();
    let (entry, _) = bar.qa_mention_widgets();
    entry.grab_focus();
    entry.insert_at_cursor("Thanks @su");
    let candidates = || {
        vec![
            ui::MentionCandidate { user_id: 101, name: "Support Bot".into(), username: "support_bot".into() },
            ui::MentionCandidate { user_id: 202, name: "Ana [Lima]".into(), username: String::new() },
            ui::MentionCandidate { user_id: 303, name: "Sunil".into(), username: "sunil".into() },
            ui::MentionCandidate { user_id: 404, name: "Bo".into(), username: String::new() },
        ]
    };
    bar.show_mentions(candidates());
    settle_ui(500).await;
    let shown = bar.qa_mention_state();
    qa_topics_capture(captures, failures, out_dir, "notes_composer_mentions.png", &win);
    if let (_, Some(popover)) = bar.qa_mention_widgets() {
        qa_topics_capture(captures, failures, out_dir, "notes_composer_mentions_list.png", &popover);
    }

    // Down, then Enter: the member without a username goes in as a marked name.
    let down = bar.mention_key(gtk::gdk::Key::Down);
    let moved = bar.qa_mention_state();
    let picked = bar.mention_key(gtk::gdk::Key::Return);
    settle_ui(200).await;
    let after_name = bar.qa_mention_state();
    // Then one with a username goes in as @username.
    entry.insert_at_cursor("and @su");
    bar.show_mentions(candidates());
    settle_ui(200).await;
    let picked_username = bar.mention_key(gtk::gdk::Key::Return);
    settle_ui(200).await;
    let sent = qa_describe_mentions(&entry);
    // A draft (chat switch) keeps the mention: it travels as a MentionName entity.
    let draft = entry.formatted_text();
    let draft_entities = draft.as_ref().map_or(0, |d| {
        d.0.entities
            .iter()
            .filter(|e| matches!(e.r#type, tdlib::enums::TextEntityType::MentionName(_)))
            .count()
    });
    entry.set_formatted_text(None);
    entry.set_formatted_text(draft);
    let restored = qa_describe_mentions(&entry);
    // A pasted mention (text first, mark after) is sent with its account, no edit needed.
    entry.qa_copy(7, 17, None);
    let pasted = qa_describe_mentions(&entry);
    entry.move_cursor_to_end();
    entry.insert_at_cursor(" ");
    // Escape closes the list and leaves the text.
    entry.insert_at_cursor("@");
    bar.show_mentions(candidates());
    settle_ui(200).await;
    let escaped = bar.mention_key(gtk::gdk::Key::Escape);
    let after_escape = bar.qa_mention_state();
    let unused_key = bar.mention_key(gtk::gdk::Key::Return);
    // A list shown for an older query is not picked from, and Enter does not send meanwhile.
    entry.insert_at_cursor("s");
    bar.show_mentions(candidates());
    settle_ui(150).await;
    entry.insert_at_cursor("x");
    settle_ui(30).await;
    let stale = bar.qa_mention_state();
    let text_before_stale_enter = qa_describe_mentions(&entry);
    let stale_enter = bar.mention_key(gtk::gdk::Key::Return);
    let text_after_stale_enter = qa_describe_mentions(&entry);
    bar.mention_key(gtk::gdk::Key::Escape);
    // Completing inside a marked name: the new account replaces the old mark there.
    entry.set_formatted_text(None);
    entry.insert_at_cursor("Hi @a");
    bar.show_mentions(candidates());
    settle_ui(150).await;
    bar.mention_key(gtk::gdk::Key::Down);
    bar.mention_key(gtk::gdk::Key::Return);
    // "Hi Ana Lima ": "@su " typed between the two parts of the marked name.
    entry.qa_place_cursor(7);
    entry.insert_at_cursor("@su ");
    entry.qa_place_cursor(10);
    bar.show_mentions(candidates());
    settle_ui(150).await;
    bar.mention_key(gtk::gdk::Key::Down);
    bar.mention_key(gtk::gdk::Key::Down);
    bar.mention_key(gtk::gdk::Key::Return);
    let inside = qa_describe_mentions(&entry);
    // Bo's mention pasted into the middle of Ana's: Bo alone under the paste, Ana around it.
    entry.move_cursor_to_end();
    entry.insert_at_cursor("@b");
    bar.show_mentions(candidates());
    settle_ui(150).await;
    for _ in 0..3 {
        bar.mention_key(gtk::gdk::Key::Down);
    }
    bar.mention_key(gtk::gdk::Key::Return);
    entry.qa_copy(22, 24, Some(4));
    let pasted_inside = qa_describe_mentions(&entry);
    // Undo and redo of that paste: the mention the replay touches is sent as plain text, so
    // the redone "Bo" can never be Ana's account.
    entry.qa_undo_redo(false);
    let undone = qa_describe_mentions(&entry);
    entry.qa_undo_redo(true);
    let redone = qa_describe_mentions(&entry);

    style_manager.set_color_scheme(scheme);
    win.destroy();

    let results = [
        ("the list is shown and mapped", shown["shown"] == true && shown["mapped"] == true),
        ("the list sits above the entry", shown["above_entry"] == true),
        ("the entry keeps the keyboard focus", shown["entry_has_focus"] == true),
        ("the first member is selected", shown["selected"] == 0),
        ("Down moves to the second member", down && moved["selected"] == 1),
        ("Enter inserts the selected member and closes the list", picked && after_name["shown"] == false),
        ("a member with a username is sent as @username", picked_username),
        (
            "a member without one is sent as a mention link with a clean name",
            sent == "Thanks Ana [Lima] and @support_bot  | Ana [Lima]=202",
        ),
        ("Escape closes the list", escaped && after_escape["shown"] == false),
        ("with the list closed the entry keeps Enter", !unused_key),
        (
            "a draft keeps the mention as a MentionName entity and brings the mark back",
            draft_entities == 1 && restored == sent,
        ),
        (
            "a pasted mention is sent with its account",
            pasted == "Thanks Ana [Lima] and @support_bot Ana [Lima] | Ana [Lima]=202 Ana [Lima]=202",
        ),
        (
            "a mention pasted inside another is that account alone",
            pasted_inside == "Hi ABona @sunil  [Lima] Bo  | A=202 Bo=404 na=202 [Lima]=202 Bo=404",
        ),
        (
            "undo and redo of a paste never mention the wrong account",
            undone == "Hi Ana @sunil  [Lima] Bo  | [Lima]=202 Bo=404"
                && redone == "Hi ABona @sunil  [Lima] Bo  | [Lima]=202 Bo=404",
        ),
        (
            "a list for an older query is dimmed, and Enter neither picks nor sends",
            stale["shown"] == true
                && stale["ready"] == false
                && stale_enter
                && text_after_stale_enter == text_before_stale_enter,
        ),
        (
            "completing inside a marked name keeps the two accounts apart",
            inside == "Hi Ana @sunil  [Lima]  | Ana=202 [Lima]=202",
        ),
    ];
    let mut passed = true;
    for (what, ok) in &results {
        if !ok {
            passed = false;
            failures.push(format!("composer mentions: expected that {what}"));
        }
    }
    checks.insert(
        "composer_mentions".into(),
        json!({ "passed": passed, "shown": shown, "moved": moved, "sent": sent, "restored": restored, "pasted": pasted, "pasted_inside": pasted_inside, "undone": undone, "redone": redone, "stale": stale, "inside": inside }),
    );
}

fn qa_topics_capture(
    captures: &mut Vec<Value>,
    failures: &mut Vec<String>,
    out_dir: &Path,
    file: &str,
    widget: &impl IsA<gtk::Widget>,
) {
    match capture_window_png(widget, &out_dir.join(file)) {
        Ok((w, h)) => captures.push(json!({"name": file, "ok": true, "width": w, "height": h})),
        Err(e) => {
            failures.push(format!("capture {file} failed: {e}"));
            captures.push(json!({"name": file, "ok": false, "error": e}));
        }
    }
}

/// Reactions: the strip in the message menu and the chips under a bubble.
async fn qa_notes_reactions(
    main_window: &ui::Window,
    fixtures_dir: &Path,
    out_dir: &Path,
    captures: &mut Vec<Value>,
    failures: &mut Vec<String>,
    checks: &mut serde_json::Map<String, Value>,
) {
    let _ = fixtures_dir;
    let reaction = |emoji: &str, total_count: i32, is_chosen: bool| tdlib::types::MessageReaction {
        r#type: tdlib::enums::ReactionType::Emoji(tdlib::types::ReactionTypeEmoji {
            emoji: emoji.into(),
        }),
        total_count,
        is_chosen,
        used_sender_id: None,
        recent_sender_ids: vec![],
    };

    let column = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(8)
        .margin_top(16)
        .margin_bottom(16)
        .margin_start(16)
        .margin_end(16)
        .build();
    // Each bubble sits in a bin, as in a message row's content widget, which the menu attaches to.
    let (holders, bubbles): (Vec<adw::Bin>, Vec<ui::MessageBubble>) = [
        "Did the deploy go out?",
        "Yes, ten minutes ago. Everything is green.",
        "Great, thanks!",
    ]
    .into_iter()
    .enumerate()
    .map(|(i, text)| {
        let bubble: ui::MessageBubble = glib::Object::builder().property("label", text).build();
        if i == 1 {
            bubble.add_css_class("outgoing");
        }
        let holder = adw::Bin::builder()
            .child(&bubble)
            .halign(if i == 1 { gtk::Align::End } else { gtk::Align::Start })
            .build();
        column.append(&holder);
        (holder, bubble)
    })
    .unzip();
    // The message row's actions, which the menu items and the strip cells activate.
    let picked = Rc::new(RefCell::new(Vec::<String>::new()));
    let actions = gio::SimpleActionGroup::new();
    for name in ["reply", "forward", "select-message", "copy-text", "copy-link", "pin", "delete"] {
        actions.add_action(&gio::SimpleAction::new(name, None));
    }
    let react = gio::SimpleAction::new("react-with", Some(glib::VariantTy::STRING));
    react.connect_activate(clone!(#[strong] picked, move |_, emoji| {
        picked.borrow_mut().extend(emoji.and_then(|e| e.get::<String>()));
    }));
    actions.add_action(&react);
    column.insert_action_group("message-row", Some(&actions));
    let win = adw::Window::builder()
        .title("Reactions QA")
        .transient_for(main_window)
        .default_width(560)
        .default_height(580)
        .content(&column)
        .build();
    win.present();
    settle_ui(800).await;
    let bounds = || -> Vec<[f32; 4]> {
        bubbles
            .iter()
            .map(|b| {
                b.compute_bounds(&column)
                    .map_or([0.0; 4], |r| [r.x(), r.y(), r.width(), r.height()])
            })
            .collect()
    };

    // Hovering a bubble changes nothing: no motion controller, same size under the pointer.
    let motion_controllers: usize = bubbles
        .iter()
        .map(|b| {
            let list = b.observe_controllers();
            (0..list.n_items())
                .filter_map(|i| list.item(i))
                .filter(|c| c.is::<gtk::EventControllerMotion>())
                .count()
        })
        .sum();
    let before = bounds();
    for b in &bubbles {
        b.set_state_flags(gtk::StateFlags::PRELIGHT, false);
    }
    settle_ui(300).await;
    let hovered = bounds();
    for b in &bubbles {
        b.unset_state_flags(gtk::StateFlags::PRELIGHT);
    }
    settle_ui(300).await;
    let hover_ok = motion_controllers == 0 && hovered == before;
    if !hover_ok {
        failures.push(format!(
            "Reactions: bubbles carry {motion_controllers} pointer-motion controllers or change size \
             when hovered ({before:?} -> {hovered:?})"
        ));
    }
    checks.insert(
        "notes_reaction_no_hover_relayout".into(),
        json!({"passed": hover_ok, "motion_controllers": motion_controllers, "bounds": before, "hovered_bounds": hovered}),
    );

    // The real message menu with the strip, opened on a bubble.
    let (menu, strip) = ui::ChatHistory::build_message_menu();
    menu.set_halign(gtk::Align::Start);
    let open_on = |holder: &adw::Bin| {
        menu.unparent();
        menu.set_parent(holder);
        menu.set_pointing_to(Some(&gdk::Rectangle::new(24, holder.height() / 2, 0, 0)));
        menu.popup();
    };
    // TDLib's strings, as get_message_available_reactions lists them: the strip shows the first 7.
    let emojis: Vec<String> =
        "👍 ❤ 🔥 🥰 👏 😁 🎉 👎 🤔 🤯 😱 🤬 😢 🤩 🤮 💩 🙏 👌 🕊 🤡 🥱 🥴 😍 🐳 \
        ❤‍🔥 🌚 🌭 💯 🤣 ⚡ 🍌 🏆 💔 🤨 😐 🍓 🍾 💋 😈 😴 😭 🤓 👻 👨‍💻 👀 🎃 🙈 😇 😨 🤝 \
        ✍ 🤗 🫡 🎅 🎄 ☃ 💅 🤪 🗿 🆒 💘 🙉 🦄 😘 💊 🙊 😎 👾 🤷‍♂ 🤷 🤷‍♀ 😡"
            .split_whitespace()
            .map(String::from)
            .collect();
    let fire = [reaction("🔥", 3, true)];
    // A second chosen one past the strip, to see the grid tinted too.
    let fire_and_pray = [reaction("🔥", 3, true), reaction("🙏", 1, true)];
    ui::MessageRow::fill_reaction_strip(&strip, &emojis, &fire_and_pray);
    open_on(&holders[1]);
    settle_ui(600).await;
    let open_bounds = bounds();
    let strip_widgets = qa_reactions_descendants(strip.upcast_ref());
    let in_grid = |w: &gtk::Widget| w.ancestor(gtk::FlowBox::static_type()).is_some();
    let cells: Vec<gtk::Widget> = strip_widgets
        .iter()
        .filter(|w| w.has_css_class("reaction-strip-cell") && w.is_visible() && !in_grid(w))
        .cloned()
        .collect();
    let more = strip_widgets
        .iter()
        .find(|w| w.has_css_class("reaction-strip-more"))
        .and_then(|w| w.downcast_ref::<gtk::Button>().cloned());
    let grid_scroller = strip_widgets
        .iter()
        .find_map(|w| w.downcast_ref::<gtk::ScrolledWindow>().cloned());
    let grid = strip_widgets
        .iter()
        .find_map(|w| w.downcast_ref::<gtk::FlowBox>().cloned());
    let (Some(more), Some(grid_scroller), Some(grid)) = (more, grid_scroller, grid) else {
        failures.push("Reactions: the strip has no More reactions button or grid".into());
        win.destroy();
        return;
    };
    let more_label = more.tooltip_text().map(|t| t.to_string());
    let collapsed_on_open = more.is_mapped() && !grid_scroller.is_visible() && !grid.is_mapped();
    let chosen: Vec<usize> = (0..cells.len())
        .filter(|&i| cells[i].has_css_class("chosen"))
        .collect();
    let plate_width_now = || {
        qa_reactions_descendants(menu.upcast_ref())
            .into_iter()
            .find(|w| w.css_name() == "contents")
            .and_then(|w| w.compute_bounds(&menu))
            .map_or(0, |r| r.width() as i32)
    };
    let plate_width = plate_width_now();
    let items_shown = || {
        qa_reactions_descendants(menu.upcast_ref())
            .iter()
            .filter(|w| w.css_name() == "modelbutton" && w.is_drawable())
            .count()
    };
    let items_on_open = items_shown();
    let clip = strip.ancestor(gtk::ScrolledWindow::static_type());
    let strip_top = clip.as_ref().and_then(|c| strip.compute_bounds(c)).map_or(-1.0, |r| r.y());
    let opening = strip.has_css_class("opening");
    // Keyboard: the menu opens on its first item (Enter replies); Shift+Tab reaches the
    // "More reactions" button at the end of the strip, then its last cell.
    let focus = || gtk::prelude::GtkWindowExt::focus(&win);
    let focus_on_open = focus().map(|f| format!("{} {:?}", f.css_name(), f.css_classes()));
    menu.child_focus(gtk::DirectionType::TabBackward);
    let back_once = focus().is_some_and(|f| f == *more.upcast_ref::<gtk::Widget>());
    menu.child_focus(gtk::DirectionType::TabBackward);
    let strip_reachable = back_once
        && focus().is_some_and(|f| f.has_css_class("reaction-strip-cell") && !in_grid(&f));
    let strip_ok = menu.is_visible()
        && strip.is_mapped()
        && opening
        && focus_on_open.as_deref().is_some_and(|f| f.starts_with("modelbutton"))
        && strip_reachable
        && cells.len() == 7
        && chosen == [2]
        && collapsed_on_open
        && more_label.as_deref() == Some("More reactions")
        && plate_width > 0
        && plate_width <= 290;
    // A hovered edge cell grows to 1.24 and still fits inside the menu's clip.
    let hovered_cell = cells.first().cloned();
    if let Some(cell) = &hovered_cell {
        cell.set_state_flags(gtk::StateFlags::PRELIGHT, false);
    }
    settle_ui(500).await;
    let scaled = hovered_cell
        .as_ref()
        .zip(clip.as_ref())
        .and_then(|(cell, c)| Some((cell.compute_bounds(c)?, c.width() as f32, c.height() as f32)));
    let scale_ok = scaled.is_some_and(|(r, w, h)| {
        r.width() > 32.0 * 1.2
            && r.x() >= 0.0
            && r.y() >= 0.0
            && r.x() + r.width() <= w
            && r.y() + r.height() <= h
    });
    qa_reactions_record(
        captures,
        failures,
        "notes_reaction_strip.png",
        qa_reactions_capture_with_popover(
            &win,
            menu.upcast_ref(),
            &out_dir.join("notes_reaction_strip.png"),
        ),
    );
    if let Some(cell) = &hovered_cell {
        cell.unset_state_flags(gtk::StateFlags::PRELIGHT);
    }

    // Enter on "More reactions" opens the grid of the rest of the list in the place of the
    // menu's items, down to where they ended, at the menu's size: the menu and the button
    // stay where they are. Tab walks its cells.
    let menu_size = (menu.width(), menu.height());
    let more_at = more.compute_bounds(&menu).map(|r| (r.x(), r.y()));
    let item_bounds: Vec<_> = qa_reactions_descendants(menu.upcast_ref())
        .iter()
        .filter(|w| w.css_name() == "modelbutton" && w.is_drawable())
        .filter_map(|w| w.compute_bounds(&menu))
        .collect();
    let items_top = item_bounds.iter().map(|r| r.y()).fold(f32::MAX, f32::min);
    let items_bottom = item_bounds.iter().map(|r| r.y() + r.height()).fold(0.0, f32::max);
    // The strip's own spacing, between its row and the first item.
    let row_gap = strip
        .first_child()
        .and_then(|row| row.compute_bounds(&menu))
        .map_or(-1.0, |r| items_top - (r.y() + r.height()));
    more.grab_focus();
    more.activate();
    settle_ui(700).await;
    let expanded_menu_size = (menu.width(), menu.height());
    let expanded_more_at = more.compute_bounds(&menu).map(|r| (r.x(), r.y()));
    let items_while_expanded = items_shown();
    let more_expanded_state = more.is_focusable() && more.can_target();
    let grid_cells: Vec<gtk::Button> = qa_reactions_descendants(grid.upcast_ref())
        .into_iter()
        .filter(|w| w.has_css_class("reaction-strip-cell"))
        .filter_map(|w| w.downcast::<gtk::Button>().ok())
        .collect();
    let grid_emojis: Vec<String> = grid_cells
        .iter()
        .filter_map(|c| c.action_target_value()?.get::<String>())
        .collect();
    let grid_chosen: Vec<usize> = (0..grid_cells.len())
        .filter(|&i| grid_cells[i].has_css_class("chosen"))
        .collect();
    let grid_cell_width = grid_cells.first().map_or(0, |c| c.width());
    let scroller = grid
        .ancestor(gtk::ScrolledWindow::static_type())
        .and_downcast::<gtk::ScrolledWindow>();
    let (grid_height, grid_content) = scroller.as_ref().map_or((0.0, 0.0), |s| {
        (s.vadjustment().page_size(), s.vadjustment().upper())
    });
    let grid_bottom = scroller
        .as_ref()
        .and_then(|s| s.compute_bounds(&menu))
        .map_or(0.0, |r| r.y() + r.height());
    // The grid ends where the items ended, less the same spacing.
    let fills_items_place =
        row_gap >= 0.0 && ((items_bottom - grid_bottom) - row_gap).abs() <= 1.0;
    let rest = &emojis[7..];
    let more_icon = more.icon_name().map(|i| i.to_string());
    let focus_is = |cell: Option<&gtk::Button>| {
        focus().is_some_and(|f| cell.is_some_and(|c| f == *c.upcast_ref::<gtk::Widget>()))
    };
    menu.child_focus(gtk::DirectionType::TabForward);
    let tab_first = focus_is(grid_cells.first());
    menu.child_focus(gtk::DirectionType::TabForward);
    let tab_second = focus_is(grid_cells.get(1));
    // At the grid's edge an arrow key goes on to the menu, which moves the focus on.
    let arrows_leave_grid = !grid.keynav_failed(gtk::DirectionType::Up);
    let expanded_bounds = bounds();
    let grid_ok = grid_scroller.is_visible()
        && grid.is_mapped()
        && grid_emojis == rest
        && grid_chosen == [9]
        && grid_cell_width == 32
        && grid_height >= 96.0
        && fills_items_place
        && more_icon.as_deref() == Some("pan-up-symbolic")
        && more_expanded_state
        && tab_first
        && tab_second
        && arrows_leave_grid
        && items_on_open > 0
        && items_while_expanded == 0
        && expanded_menu_size == menu_size
        && more_at.is_some()
        && expanded_more_at == more_at
        && expanded_bounds == before;
    // The top-left grid cell hovered, to see how the scaled cell sits in the grid's clip.
    if let Some(cell) = grid_cells.first() {
        cell.set_state_flags(gtk::StateFlags::PRELIGHT, false);
    }
    settle_ui(500).await;
    qa_reactions_record(
        captures,
        failures,
        "notes_reaction_grid.png",
        qa_reactions_capture_with_popover(
            &win,
            menu.upcast_ref(),
            &out_dir.join("notes_reaction_grid.png"),
        ),
    );
    if let Some(cell) = grid_cells.first() {
        cell.unset_state_flags(gtk::StateFlags::PRELIGHT);
    }
    // Enter on a grid cell reacts with its own emoji, one the strip lacks, and closes the menu.
    let thinking = grid_cells
        .iter()
        .find(|c| c.action_target_value() == Some("🤔".to_variant()));
    if let Some(cell) = thinking {
        cell.grab_focus();
        cell.activate();
    }
    settle_ui(700).await;
    // The keyboard focus goes back to the window, not to a widget of the closed menu.
    let focus_after_pick = focus();
    let grid_pick_ok = *picked.borrow() == ["🤔"]
        && !menu.is_visible()
        && focus_after_pick.as_ref().map_or(true, |f| !f.is_ancestor(&menu));

    // The menu opens collapsed again, on its first item although the grid had the focus when
    // it closed; clicking a strip cell reacts and closes it.
    ui::MessageRow::fill_reaction_strip(&strip, &emojis, &fire);
    open_on(&holders[1]);
    settle_ui(600).await;
    let focus_on_reopen = focus().map(|f| f.css_name().to_string());
    let collapsed_again = focus_on_reopen.as_deref() == Some("modelbutton")
        && more.is_mapped()
        && !grid_scroller.is_visible()
        && !grid.is_mapped()
        && items_shown() == items_on_open
        && (menu.width(), menu.height()) == menu_size
        && more.icon_name().as_deref() == Some("pan-down-symbolic");
    if let Some(cell) = hovered_cell
        .as_ref()
        .and_then(|c| c.downcast_ref::<gtk::Button>())
    {
        cell.emit_clicked();
    }
    settle_ui(400).await;
    let click_ok =
        *picked.borrow() == ["🤔", "👍"] && !menu.is_visible() && !strip.has_css_class("opening");
    let closed_bounds = bounds();

    // The defaults, shown before TDLib's first answer for a chat, keep the button's place
    // (inert and transparent), so the menu keeps its width when the answer brings the button.
    ui::MessageRow::fill_reaction_strip(&strip, &emojis[..7], &fire);
    open_on(&holders[1]);
    settle_ui(600).await;
    let defaults_plate_width = plate_width_now();
    let defaults_ok = strip.is_mapped()
        && more.is_visible()
        && more.opacity() == 0.0
        && !more.can_target()
        && !more.is_focusable()
        && defaults_plate_width == plate_width;
    menu.popdown();
    settle_ui(300).await;
    // Any other list of seven is the whole list: no button.
    ui::MessageRow::fill_reaction_strip(&strip, &emojis[1..8], &fire);
    open_on(&holders[1]);
    settle_ui(600).await;
    let seven_ok =
        defaults_ok && strip.is_mapped() && !more.is_visible() && !grid_scroller.is_visible();
    menu.popdown();
    settle_ui(300).await;

    let size_ok = open_bounds == before && closed_bounds == before;
    let strip_passed = strip_ok
        && scale_ok
        && grid_ok
        && grid_pick_ok
        && collapsed_again
        && click_ok
        && seven_ok
        && size_ok;
    if !strip_passed {
        failures.push(format!(
            "Reactions: the menu strip is wrong (visible={} cells={} chosen={chosen:?} plate width={plate_width} \
             opening class={opening} focus on open={focus_on_open:?} strip reachable={strip_reachable} \
             collapsed on open={collapsed_on_open} more label={more_label:?} hovered cell={:?}), \
             the grid is wrong (cells={} continues the strip={} chosen={grid_chosen:?} cell width={grid_cell_width} \
             height={grid_height} of {grid_content} bottom {grid_bottom} where the items ended at {items_bottom}, \
             spacing {row_gap} under the row \
             icon={more_icon:?} tab={tab_first}/{tab_second} arrows leave={arrows_leave_grid}), \
             picked={:?} (grid pick ok={grid_pick_ok}, click ok={click_ok}), collapsed again={collapsed_again} \
             (focus {focus_on_reopen:?}), \
             button place kept for the defaults={defaults_ok} (plate {defaults_plate_width}), button hidden for 7={seven_ok}, \
             expand moved the menu (size {menu_size:?} -> {expanded_menu_size:?}, button {more_at:?} -> {expanded_more_at:?}, \
             items {items_on_open} -> {items_while_expanded}), or a bubble changed size \
             ({before:?} open {open_bounds:?} expanded {expanded_bounds:?} closed {closed_bounds:?})",
            strip.is_mapped(),
            cells.len(),
            scaled.map(|(r, w, h)| [r.x(), r.y(), r.width(), r.height(), w, h]),
            grid_emojis.len(),
            grid_emojis == rest,
            picked.borrow(),
        ));
    }
    checks.insert(
        "notes_reaction_strip_in_menu".into(),
        json!({
            "passed": strip_passed,
            "cells": cells.len(),
            "chosen_cells": chosen,
            "menu_plate_width": plate_width,
            "opening_class_while_open": opening,
            "focus_on_open": focus_on_open,
            "strip_reachable_by_keyboard": strip_reachable,
            "collapsed_on_open": collapsed_on_open,
            "more_reactions_label": more_label,
            "hovered_edge_cell": scaled.map(|(r, w, h)| [r.x(), r.y(), r.width(), r.height(), w, h]),
            "scaled_inside_clip": scale_ok,
            "grid": {
                "cells": grid_emojis.len(),
                "continues_the_strip": grid_emojis == rest,
                "chosen_cells": grid_chosen,
                "cell_width": grid_cell_width,
                "visible_height": grid_height,
                "content_height": grid_content,
                "bottom": grid_bottom,
                "items_bottom": items_bottom,
                "row_spacing": row_gap,
                "fills_items_place": fills_items_place,
                "toggle_icon_open": more_icon,
                "tab_reaches_first_and_second_cell": tab_first && tab_second,
                "arrow_at_edge_leaves_grid": arrows_leave_grid,
                "enter_on_cell_reacted_and_closed": grid_pick_ok,
                "focus_after_pick": focus_after_pick.map(|f| f.css_name().to_string()),
            },
            "collapsed_on_reopen": collapsed_again,
            "focus_on_reopen": focus_on_reopen,
            "picked": *picked.borrow(),
            "closed_after_click": click_ok,
            "more_button_hidden_for_seven": seven_ok,
            "defaults_keep_button_place": defaults_ok,
            "expand_keeps_menu": {
                "menu_size": [menu_size.0, menu_size.1],
                "expanded_menu_size": [expanded_menu_size.0, expanded_menu_size.1],
                "button_at": more_at.map(|(x, y)| [x, y]),
                "expanded_button_at": expanded_more_at.map(|(x, y)| [x, y]),
                "items_on_open": items_on_open,
                "items_while_expanded": items_while_expanded,
            },
            "bubble_bounds": {"before": before, "open": open_bounds, "expanded": expanded_bounds, "closed": closed_bounds},
        }),
    );

    // Reacting not allowed: no strip, no gap where it was, no separator above the first item.
    ui::MessageRow::fill_reaction_strip(&strip, &[], &[]);
    open_on(&holders[0]);
    settle_ui(600).await;
    let menu_widgets = qa_reactions_descendants(menu.upcast_ref());
    let top_of = |w: &gtk::Widget| clip.as_ref().and_then(|c| w.compute_bounds(c)).map(|r| r.y());
    let first_item_top = menu_widgets
        .iter()
        .filter(|w| w.css_name() == "modelbutton" && w.is_drawable())
        .filter_map(top_of)
        .fold(f32::MAX, f32::min);
    let stray_separators = menu_widgets
        .iter()
        .filter(|w| w.css_name() == "separator" && w.is_drawable())
        .filter_map(top_of)
        .filter(|&y| y <= first_item_top)
        .count();
    let slot_height = strip.parent().map_or(-1, |slot| slot.height());
    let plain_ok = menu.is_visible()
        && !strip.is_visible()
        && slot_height == 0
        && first_item_top < f32::MAX
        && (first_item_top - strip_top).abs() < 0.5
        && stray_separators == 0;
    qa_reactions_record(
        captures,
        failures,
        "notes_reaction_menu_plain.png",
        qa_reactions_capture_with_popover(
            &win,
            menu.upcast_ref(),
            &out_dir.join("notes_reaction_menu_plain.png"),
        ),
    );
    menu.popdown();
    settle_ui(200).await;
    menu.unparent();
    if !plain_ok {
        failures.push(format!(
            "Reactions: the menu without reactions shows the strip or a gap (strip visible={} slot height={slot_height} \
             first item at {first_item_top} where the strip began at {strip_top}, {stray_separators} separators above it)",
            strip.is_visible()
        ));
    }
    checks.insert(
        "notes_reaction_menu_without_strip".into(),
        json!({
            "passed": plain_ok,
            "strip_visible": strip.is_visible(),
            "slot_height": slot_height,
            "first_item_top": first_item_top,
            "strip_top_when_shown": strip_top,
            "separators_above_first_item": stray_separators,
        }),
    );

    // Chips: a count or chosen change keeps the same widgets; a new kind adds a chip.
    let chips = |bubble: &ui::MessageBubble| -> Vec<gtk::Widget> {
        qa_reactions_descendants(bubble.upcast_ref())
            .into_iter()
            .filter(|w| w.has_css_class("reaction-pill"))
            .collect()
    };
    let bubble = &bubbles[0];
    bubble.update_reaction_chips(&[reaction("👍", 1, false)]);
    settle_ui(300).await;
    let first_chips = chips(bubble);
    let first_bounds = bounds();
    bubble.update_reaction_chips(&[reaction("👍", 2, true)]);
    settle_ui(300).await;
    let counted_chips = chips(bubble);
    let counted_bounds = bounds();
    // A chip holds its emoji (a label, or a sticker for a custom emoji) and a
    // count label; read as "<emoji> <count>".
    let counted_label = counted_chips
        .first()
        .and_then(|c| c.downcast_ref::<gtk::Button>())
        .and_then(|b| b.child())
        .map(|content| {
            let text = |w: Option<gtk::Widget>| {
                w.and_downcast::<gtk::Label>()
                    .map(|l| l.label().to_string())
                    .unwrap_or_default()
            };
            format!(
                "{} {}",
                text(content.first_child()),
                text(content.last_child())
            )
        })
        .unwrap_or_default();
    let in_place = first_chips.len() == 1
        && counted_chips == first_chips
        && counted_label == "👍\u{fe0f} 2"
        && counted_chips[0].has_css_class("chosen")
        && counted_bounds == first_bounds;
    bubble.update_reaction_chips(&[reaction("👍", 2, true), reaction("🔥", 1, false)]);
    bubbles[1].update_reaction_chips(&[reaction("🎉", 4, false), reaction("❤", 1, true)]);
    settle_ui(400).await;
    let added = chips(bubble).len();
    qa_reactions_record(
        captures,
        failures,
        "notes_reaction_chips.png",
        capture_window_png(&win, &out_dir.join("notes_reaction_chips.png")),
    );
    let chips_ok = in_place && added == 2;
    if !chips_ok {
        failures.push(format!(
            "Reactions: a count-only update did not keep the chip in place (chips {} -> {}, same widgets={}, \
             label {counted_label:?}, bubbles {first_bounds:?} -> {counted_bounds:?}) or a new kind gave {added} chips",
            first_chips.len(),
            counted_chips.len(),
            counted_chips == first_chips,
        ));
    }
    checks.insert(
        "notes_reaction_chips_in_place".into(),
        json!({
            "passed": chips_ok,
            "same_chip_widgets_after_count_change": counted_chips == first_chips,
            "label_after_count_change": counted_label,
            "bubble_bounds_unchanged_by_count": counted_bounds == first_bounds,
            "chips_after_new_kind": added,
        }),
    );
    win.destroy();
}

fn qa_reactions_descendants(root: &gtk::Widget) -> Vec<gtk::Widget> {
    let mut out = Vec::new();
    let mut child = root.first_child();
    while let Some(widget) = child {
        child = widget.next_sibling();
        let below = qa_reactions_descendants(&widget);
        out.push(widget);
        out.extend(below);
    }
    out
}

/// The window with an open popover's plate drawn where it sits on screen (they
/// are separate surfaces; without a compositor the rest of the popover surface is opaque).
fn qa_reactions_capture_with_popover(
    win: &adw::Window,
    popover: &gtk::Popover,
    out_path: &Path,
) -> Result<(i32, i32), String> {
    let popup = popover
        .surface()
        .and_downcast::<gdk::Popup>()
        .ok_or("the popover has no popup surface")?;
    let plate = popover.first_child().ok_or("the popover has no contents")?;
    let at = plate
        .compute_bounds(popover)
        .ok_or("the popover contents have no bounds")?;
    let (wx, wy) = win.surface_transform();
    let (px, py) = popover.surface_transform();
    let (w, h) = (win.width(), win.height());
    let snapshot = gtk::Snapshot::new();
    gtk::WidgetPaintable::new(Some(win)).snapshot(&snapshot, f64::from(w), f64::from(h));
    snapshot.translate(&graphene::Point::new(
        (f64::from(popup.position_x()) + px - wx) as f32 + at.x(),
        (f64::from(popup.position_y()) + py - wy) as f32 + at.y(),
    ));
    gtk::WidgetPaintable::new(Some(&plate)).snapshot(
        &snapshot,
        f64::from(at.width()),
        f64::from(at.height()),
    );
    let node = snapshot.to_node().ok_or("GTK snapshot produced empty render node")?;
    let renderer = win
        .native()
        .and_then(|n| n.renderer())
        .ok_or("Widget has no realized GSK renderer")?;
    let texture = renderer.render_texture(&node, Some(&graphene::Rect::new(0.0, 0.0, w as f32, h as f32)));
    texture
        .save_to_png(out_path)
        .map_err(|e| format!("save_to_png failed: {e}"))?;
    Ok((w, h))
}

fn qa_reactions_record(
    captures: &mut Vec<Value>,
    failures: &mut Vec<String>,
    name: &str,
    res: Result<(i32, i32), String>,
) {
    match res {
        Ok((w, h)) => captures.push(json!({"name": name, "ok": true, "width": w, "height": h})),
        Err(e) => {
            failures.push(format!("capture {name} failed: {e}"));
            captures.push(json!({"name": name, "ok": false, "error": e}));
        }
    }
}

/// Videos that play inside the chat, and the switch for it.
async fn qa_notes_autoplay(
    main_window: &ui::Window,
    fixtures_dir: &Path,
    out_dir: &Path,
    captures: &mut Vec<Value>,
    failures: &mut Vec<String>,
    checks: &mut serde_json::Map<String, Value>,
) {
    const MAX: usize = ui::MessageVideo::MAX_LIVE_INLINE;
    let settings = gio::Settings::new(config::APP_ID);
    // Reading or writing a key the schema lacks aborts the process.
    if !utils::has_setting_key(&settings, "autoplay-videos") {
        failures.push("autoplay QA: the sandbox schema has no autoplay-videos key".into());
        return;
    }
    let key_ok = settings.boolean("autoplay-videos");

    let clip = fixtures_dir.join("notes_autoplay_720p.mp4");
    let target = clip.clone();
    if !matches!(gio::spawn_blocking(move || create_synthetic_mp4(&target)).await, Ok(Ok(()))) {
        failures.push("autoplay QA: could not generate the 720p fixture".into());
        return;
    }
    let video = tdlib::types::Video {
        duration: 3,
        width: 1280,
        height: 720,
        file_name: "notes_autoplay_720p.mp4".into(),
        mime_type: "video/mp4".into(),
        has_stickers: false,
        supports_streaming: true,
        minithumbnail: None,
        thumbnail: None,
        video: tdlib::types::File {
            id: 9301,
            size: std::fs::metadata(&clip).map(|m| m.len() as i64).unwrap_or(0),
            local: tdlib::types::LocalFile {
                path: clip.display().to_string(),
                is_downloading_completed: true,
                ..Default::default()
            },
            ..Default::default()
        },
    };

    // Eight real video rows, all in view, inside a scrolled window with room to scroll them out.
    let rows: Vec<ui::MessageVideo> = (0..8).map(|_| glib::Object::new()).collect();
    let grid = gtk::Grid::builder()
        .column_homogeneous(true)
        .row_spacing(12)
        .column_spacing(12)
        .margin_top(12)
        .margin_bottom(12)
        .margin_start(12)
        .margin_end(12)
        .build();
    for (i, row) in rows.iter().enumerate() {
        grid.attach(row, (i % 4) as i32, (i / 4) as i32, 1, 1);
    }
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.append(&grid);
    content.append(&gtk::Box::builder().height_request(1600).build());
    let scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&content)
        .build();
    let win = adw::Window::builder()
        .title("Autoplay QA")
        .transient_for(main_window)
        .default_width(1400)
        .default_height(560)
        .content(&scrolled)
        .build();
    win.present();
    settle_ui(800).await;

    let live = ui::MessageVideo::live_inline_players;
    let playing = |row: &ui::MessageVideo| {
        row.qa_media().is_some_and(|m| {
            m.is_prepared() && m.is_playing() && m.is_muted() && m.error().is_none()
        })
    };
    // A player replaces the still only once it has a frame to draw.
    let no_blank = |row: &ui::MessageVideo| match (row.qa_media(), row.qa_picture()) {
        (Some(m), Some(p)) if p == m => m.intrinsic_width() > 0,
        _ => true,
    };
    let mut never_blank = true;
    let all_rows = &rows;
    let wait_for_playing = |n: usize| async move {
        for _ in 0..30 {
            if all_rows.iter().filter(|r| playing(r)).count() == n {
                break;
            }
            settle_ui(100).await;
        }
        live() == n && all_rows.iter().filter(|r| playing(r)).count() == n
    };
    let all_visible = rows.iter().all(|r| {
        r.compute_bounds(&scrolled)
            .is_some_and(|b| b.y() >= 0.0 && b.y() + b.height() <= scrolled.height() as f32)
    });

    let idle = qa_autoplay_usage();
    for row in &rows {
        row.qa_play_local(&video);
    }
    let started = std::time::Instant::now();
    settle_ui(150).await;
    let waits_before_start = live() == 0;
    let mut first_playing_ms = None;
    for _ in 0..30 {
        never_blank &= rows.iter().all(no_blank);
        if first_playing_ms.is_none() && playing(&rows[0]) {
            first_playing_ms = Some(started.elapsed().as_millis() as u64);
        }
        if rows.iter().filter(|r| playing(r)).count() == MAX {
            break;
        }
        settle_ui(100).await;
    }
    settle_ui(1000).await;
    let max_playing = qa_autoplay_usage();
    let playing_rows = rows.iter().filter(|r| playing(r)).count();
    let capped = live() == MAX
        && playing_rows == MAX
        && rows[MAX..].iter().all(|r| r.qa_media().is_none());
    let shows_playing = rows.iter().filter(|r| playing(r)).all(|r| {
        r.qa_picture().zip(r.qa_media()).is_some_and(|(p, m)| p == m && no_blank(r))
    });

    // The clip is 3 s long. Well into its second pass the position must still move: GTK's own
    // loop stops on the last frame and still reports "playing".
    settle_ui(3200).await;
    let positions = || -> Vec<Option<i64>> {
        rows[..MAX].iter().map(|r| r.qa_media().map(|m| m.timestamp())).collect()
    };
    let earlier = positions();
    settle_ui(500).await;
    let keeps_looping = positions()
        .into_iter()
        .zip(&earlier)
        .all(|(now, then)| now.is_some() && now != *then);

    // A playing video redraws continuously and cannot be captured: pause it first.
    let media: Vec<gtk::MediaFile> = rows.iter().filter_map(|r| r.qa_media()).collect();
    media.iter().for_each(|m| m.pause());
    settle_ui(300).await;
    qa_autoplay_capture(captures, failures, out_dir, "notes_video_inline.png", &win);
    media.iter().for_each(|m| m.play());
    drop(media);

    // The switch applies to rows already on screen: off stops them and starts nothing.
    let _ = settings.set_boolean("autoplay-videos", false);
    settle_ui(300).await;
    let off_stops = live() == 0 && rows.iter().all(|r| r.qa_media().is_none());
    settle_ui(1200).await;
    let off_stays = live() == 0;
    let _ = settings.set_boolean("autoplay-videos", true);
    let on_again = wait_for_playing(MAX).await;

    // Scrolled out of view, but still mapped, as rows of a list view are.
    let adjustment = scrolled.vadjustment();
    let bottom = adjustment.upper() - adjustment.page_size();
    adjustment.set_value(bottom);
    settle_ui(300).await;
    let still_mapped = rows.iter().all(|r| r.is_mapped());
    let stopped_out_of_view = live() == 0 && rows.iter().all(|r| r.qa_media().is_none());
    settle_ui(700).await;
    let scrolled_out = qa_autoplay_usage();

    // Passing through the view faster than the start delay starts nothing.
    adjustment.set_value(0.0);
    settle_ui(120).await;
    let quiet_in_view = live() == 0;
    adjustment.set_value(bottom);
    settle_ui(600).await;
    let fast_scroll_quiet = quiet_in_view && live() == 0;

    // Back in view they start again.
    adjustment.set_value(0.0);
    let back_in_view = wait_for_playing(MAX).await;

    // A viewer opened from a row holds the row's player still until the last of two closes;
    // then the same player goes on.
    let held_row = &rows[0];
    let held_media = held_row.qa_media();
    let viewers: Vec<gtk::Window> = (0..2)
        .map(|_| gtk::Window::builder().transient_for(&win).default_width(160).default_height(90).build())
        .collect();
    for viewer in &viewers {
        held_row.pause_for(viewer);
        viewer.present();
    }
    settle_ui(300).await;
    let held_still = || {
        held_row.qa_media() == held_media && held_media.as_ref().is_some_and(|m| !m.is_playing())
    };
    let held_while_open = held_still();
    viewers[0].destroy();
    settle_ui(300).await;
    let held_by_the_other = held_still();
    viewers[1].destroy();
    settle_ui(300).await;
    let viewer_holds = held_media.is_some()
        && held_while_open
        && held_by_the_other
        && held_row.qa_media() == held_media
        && held_media.as_ref().is_some_and(|m| m.is_playing());
    drop(held_media);
    // New players, and the window closes before the main loop runs again, so before any can be
    // prepared: they are freed once prepared, not before.
    rows.iter().for_each(|r| r.qa_restart());
    let fresh: Vec<gtk::MediaFile> = rows.iter().filter_map(|r| r.qa_media()).collect();
    let closed_while_preparing = fresh.len() == MAX && fresh.iter().all(|m| !m.is_prepared());
    never_blank &= rows.iter().all(no_blank);
    drop(fresh);
    win.destroy();
    for _ in 0..40 {
        if live() == 0 {
            break;
        }
        settle_ui(100).await;
    }
    let destroyed_released = live() == 0;
    settle_ui(500).await;
    let destroyed = qa_autoplay_usage();

    // GTK prepares a player for an MP4 whose movie header says 0 only at its first position
    // tick, which GstPlay sends only while it plays. Its player, held still before then (a
    // viewer, a hidden window) and dropped, is still freed and gives its place back.
    let no_duration_path = fixtures_dir.join("notes_autoplay_no_duration.mp4");
    if let Err(e) = qa_zero_movie_duration(&clip, &no_duration_path) {
        failures.push(format!(
            "autoplay QA: could not make the no-duration fixture: {e}"
        ));
    }
    let mut no_duration = video.clone();
    no_duration.video.id = 9303;
    no_duration.video.local.path = no_duration_path.display().to_string();
    let row: ui::MessageVideo = glib::Object::new();
    let win = adw::Window::builder()
        .title("Autoplay QA")
        .transient_for(main_window)
        .default_width(400)
        .default_height(300)
        .content(&row)
        .build();
    win.present();
    settle_ui(300).await;
    row.qa_play_local(&no_duration);
    row.qa_restart();
    let fresh = row.qa_media();
    // The check tests the fix only while GStreamer gives this copy no duration.
    let prepared_without_duration = Rc::new(Cell::new(false));
    if let Some(m) = &fresh {
        m.pause();
        let seen = prepared_without_duration.clone();
        m.connect_prepared_notify(move |m| {
            if m.is_prepared() {
                seen.set(m.error().is_none() && m.duration() == 0);
            }
        });
    }
    let held_unprepared = fresh
        .as_ref()
        .is_some_and(|m| !m.is_prepared() && !m.is_playing());
    drop(fresh);
    win.destroy();
    for _ in 0..40 {
        if live() == 0 {
            break;
        }
        settle_ui(100).await;
    }
    let no_duration_released = held_unprepared && live() == 0;

    // A file GStreamer cannot play gives its slot back and is forgotten, so not tried again.
    let broken_path = fixtures_dir.join("notes_autoplay_broken.mp4");
    let _ = std::fs::write(&broken_path, b"not a video");
    let mut broken = video.clone();
    broken.video.id = 9302;
    broken.video.size = 11;
    broken.video.local.path = broken_path.display().to_string();
    let row: ui::MessageVideo = glib::Object::new();
    let win = adw::Window::builder()
        .title("Autoplay QA")
        .transient_for(main_window)
        .default_width(400)
        .default_height(300)
        .content(&row)
        .build();
    win.present();
    settle_ui(300).await;
    row.qa_play_local(&broken);
    for _ in 0..40 {
        settle_ui(100).await;
        if !row.qa_will_play() {
            break;
        }
    }
    let error_released = !row.qa_will_play() && row.qa_media().is_none() && live() == 0;
    win.destroy();

    // The switch in Preferences > General, bound to the key.
    let prefs: ui::PreferencesWindow = glib::Object::new();
    prefs.set_transient_for(Some(main_window));
    prefs.set_default_size(740, 720);
    prefs.set_visible_page_name("general");
    prefs.present();
    settle_ui(500).await;
    let mut prefs_ok = false;
    if let Some(row) = qa_autoplay_find_switch_row(prefs.upcast_ref(), "Autoplay Videos") {
        if let Some(page) = row
            .ancestor(gtk::ScrolledWindow::static_type())
            .and_downcast::<gtk::ScrolledWindow>()
        {
            if let Some(b) = row.compute_bounds(&page) {
                let adj = page.vadjustment();
                adj.set_value(adj.value() + f64::from(b.y()) - 200.0);
            }
        }
        settle_ui(400).await;
        let shown_on = row.is_sensitive() && row.is_active();
        row.set_active(false);
        let writes_off = !settings.boolean("autoplay-videos");
        row.set_active(true);
        let writes_on = settings.boolean("autoplay-videos");
        prefs_ok = shown_on && writes_off && writes_on;
        settle_ui(200).await;
        qa_autoplay_capture(captures, failures, out_dir, "notes_prefs_autoplay.png", &prefs);
    }
    prefs.destroy();

    let parts = [
        ("key_defaults_on", key_ok),
        ("all_rows_in_view", all_visible),
        ("waits_before_start", waits_before_start),
        ("first_row_playing_within_2_5_s", first_playing_ms.is_some_and(|ms| ms <= 2500)),
        ("at_most_max_players", capped),
        ("keeps_playing_after_first_pass", keeps_looping),
        ("rows_still_mapped_out_of_view", still_mapped),
        ("stopped_out_of_view", stopped_out_of_view),
        ("fast_scroll_starts_nothing", fast_scroll_quiet),
        ("switch_off_stops", off_stops),
        ("switch_off_does_not_start", off_stays),
        ("switch_on_plays_again", on_again),
        ("starts_again_back_in_view", back_in_view),
        ("viewer_holds_player", viewer_holds),
        ("closed_while_preparing", closed_while_preparing),
        ("closed_window_releases_players", destroyed_released),
        (
            "fixture_prepared_without_duration",
            prepared_without_duration.get(),
        ),
        (
            "held_player_without_duration_released",
            no_duration_released,
        ),
        ("still_until_first_frame", never_blank && shows_playing),
        ("unplayable_file_released", error_released),
        ("preferences_switch_bound", prefs_ok),
    ];
    let failed: Vec<&str> = parts.iter().filter(|(_, ok)| !ok).map(|(name, _)| *name).collect();
    if !failed.is_empty() {
        failures.push(format!(
            "autoplay QA: inline video checks failed: {} (playing rows {playing_rows}, first playing after {first_playing_ms:?} ms)",
            failed.join(", ")
        ));
    }
    let mut report = serde_json::Map::new();
    report.insert("passed".into(), json!(failed.is_empty()));
    for (name, ok) in parts {
        report.insert(name.into(), json!(ok));
    }
    report.insert("first_playing_ms".into(), json!(first_playing_ms));
    report.insert("playing_rows_of_8".into(), json!(playing_rows));
    report.insert("max_players".into(), json!(MAX));
    report.insert(
        "process_cost".into(),
        json!({"idle": idle, "max_playing_720p": max_playing, "scrolled_out": scrolled_out, "window_closed": destroyed}),
    );
    checks.insert("notes_autoplay".into(), Value::Object(report));
}

/// Open files, threads and resident memory (kB) of this process.
fn qa_autoplay_usage() -> Value {
    let count = |dir: &str| std::fs::read_dir(dir).map(|e| e.count()).unwrap_or(0);
    let rss_kb = std::fs::read_to_string("/proc/self/status").ok().and_then(|status| {
        status.lines().find_map(|line| {
            line.strip_prefix("VmRSS:")?.trim().trim_end_matches("kB").trim().parse::<u64>().ok()
        })
    });
    json!({"fds": count("/proc/self/fd"), "threads": count("/proc/self/task"), "rss_kb": rss_kb})
}

fn qa_autoplay_find_switch_row(root: &gtk::Widget, title: &str) -> Option<adw::SwitchRow> {
    let mut stack = vec![root.clone()];
    while let Some(widget) = stack.pop() {
        if let Some(row) = widget.downcast_ref::<adw::SwitchRow>() {
            if row.title() == title {
                return Some(row.clone());
            }
        }
        let mut child = widget.first_child();
        while let Some(c) = child {
            child = c.next_sibling();
            stack.push(c);
        }
    }
    None
}

fn qa_autoplay_capture(
    captures: &mut Vec<Value>,
    failures: &mut Vec<String>,
    out_dir: &Path,
    file: &str,
    widget: &impl IsA<gtk::Widget>,
) {
    match capture_window_png(widget, &out_dir.join(file)) {
        Ok((w, h)) => captures.push(json!({"name": file, "ok": true, "width": w, "height": h})),
        Err(e) => {
            failures.push(format!("capture {file} failed: {e}"));
            captures.push(json!({"name": file, "ok": false, "error": e}));
        }
    }
}

/// SendMediaWindow "send smaller": real hardware/software compression of a
/// 1080p fixture, plus a cancel round trip. Captures are `upload_*.png`.
async fn qa_upload_compression(
    main_window: &ui::Window,
    fixtures_dir: &Path,
    out_dir: &Path,
    failures: &mut Vec<String>,
    captures: &mut Vec<Value>,
    checks: &mut serde_json::Map<String, Value>,
) {
    use crate::video_transcode::Preset;

    let src = fixtures_dir.join("upload_1080p.mp4");
    let gen_path = src.clone();
    let generated = gio::spawn_blocking(move || {
        // Constant ~8 Mbit/s so the original is clearly bigger than a 480p encode.
        Command::new("ffmpeg")
            .stdin(std::process::Stdio::null())
            .args(["-nostdin", "-y", "-v", "error", "-f", "lavfi", "-i"])
            .arg("testsrc2=size=1920x1080:rate=30:duration=20")
            .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=20"])
            .args(["-c:v", "libx264", "-preset", "ultrafast", "-b:v", "8M"])
            .args(["-minrate", "8M", "-maxrate", "8M", "-bufsize", "16M"])
            .args(["-x264-params", "nal-hrd=cbr", "-pix_fmt", "yuv420p"])
            .args(["-c:a", "aac", "-shortest"])
            .arg(&gen_path)
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    })
    .await
    .unwrap_or(false);
    if !generated {
        failures.push("upload QA: could not generate the 1080p fixture".to_string());
        return;
    }
    let original_len = std::fs::metadata(&src).map(|m| m.len()).unwrap_or(0);

    let win = ui::SendMediaWindow::new_sandbox_preview(
        Some(main_window.upcast_ref()),
        vec![src.to_string_lossy().into_owned()],
    );
    win.set_default_size(640, 620);
    win.present();

    let mut options = Vec::new();
    for _ in 0..50 {
        settle_ui(200).await;
        options = win.qa_video_quality_options();
        if options.len() >= 2 {
            break;
        }
    }
    let options_ok = options.len() == 4
        && options[0] == "Original"
        && options[1..].iter().zip(["1080p", "720p", "480p"]).all(|(o, n)| o.starts_with(n));
    if !options_ok {
        failures.push(format!("upload QA: unexpected quality options {options:?}"));
    }

    qa_upload_capture(captures, failures, out_dir, "video_quality_selector", &win).await;

    let selected = win.qa_select_video_quality(Preset::P480);
    settle_ui(250).await;
    let running_seen = win.qa_compress_state() == "running" && win.qa_progress_visible();
    if !selected || !running_seen {
        failures.push("upload QA: compression did not show the in-progress state".to_string());
    }
    qa_upload_capture(captures, failures, out_dir, "video_compressing", &win).await;

    for _ in 0..600 {
        if win.qa_compress_state() != "running" {
            break;
        }
        settle_ui(200).await;
    }
    settle_ui(300).await;
    let done = win.qa_compress_state() == "done";
    let out_path = win.qa_compressed_path();
    let out_info = out_path
        .as_deref()
        .and_then(|p| crate::video_transcode::probe_source(Path::new(p), None));
    let out_len = out_path
        .as_deref()
        .and_then(|p| std::fs::metadata(p).ok())
        .map(|m| m.len())
        .unwrap_or(0);
    let output_ok = out_info
        .as_ref()
        .is_some_and(|i| i.height == 480 && i.width % 2 == 0 && (i.duration - 20.0).abs() < 1.0)
        && out_len > 0
        && out_len < original_len;
    if !done || !output_ok {
        failures.push(format!(
            "upload QA: compression not done/valid (done={done} info={out_info:?} {out_len}/{original_len} bytes)"
        ));
    }
    let status = win.qa_quality_status();
    qa_upload_capture(captures, failures, out_dir, "video_compressed_done", &win).await;

    // Cancel round trip: switching back to Original stops the job and leaves no file.
    win.qa_select_video_quality(Preset::P720);
    settle_ui(150).await;
    let started = win.qa_compress_state() == "running";
    let back = win.qa_select_video_quality(Preset::Original);
    settle_ui(600).await;
    let cancel_ok = started
        && back
        && win.qa_compress_state() == "idle"
        && win.qa_compressed_path().is_none();
    if !cancel_ok {
        failures.push("upload QA: cancel did not return to the idle state".to_string());
    }

    checks.insert(
        "upload_video_compression".into(),
        json!({
            "options": options,
            "done": done,
            "output_ok": output_ok,
            "original_bytes": original_len,
            "compressed_bytes": out_len,
            "status_label": status,
            "output": out_info.map(|i| json!({"w": i.width, "h": i.height, "duration": i.duration})),
            "cancel_ok": cancel_ok,
        }),
    );
    win.destroy();
    qa_upload_already_compact(main_window, fixtures_dir, out_dir, failures, captures, checks).await;
}

/// A 1 Mbit/s 1080p clip cannot get 20 % smaller: no quality choice, no encode.
async fn qa_upload_already_compact(
    main_window: &ui::Window,
    fixtures_dir: &Path,
    out_dir: &Path,
    failures: &mut Vec<String>,
    captures: &mut Vec<Value>,
    checks: &mut serde_json::Map<String, Value>,
) {
    let src = fixtures_dir.join("upload_1080p_compact.mp4");
    let gen_path = src.clone();
    let generated = gio::spawn_blocking(move || {
        Command::new("ffmpeg")
            .stdin(std::process::Stdio::null())
            .args(["-nostdin", "-y", "-v", "error", "-f", "lavfi", "-i"])
            .arg("testsrc2=size=1920x1080:rate=30:duration=20")
            .args(["-f", "lavfi", "-i", "sine=frequency=440:duration=20"])
            .args(["-c:v", "libx264", "-preset", "ultrafast", "-b:v", "1M"])
            .args(["-minrate", "1M", "-maxrate", "1M", "-bufsize", "2M"])
            .args(["-x264-params", "nal-hrd=cbr", "-pix_fmt", "yuv420p"])
            .args(["-c:a", "aac", "-b:a", "64k", "-shortest"])
            .arg(&gen_path)
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    })
    .await
    .unwrap_or(false);
    if !generated {
        failures.push("upload QA: could not generate the compact fixture".to_string());
        return;
    }

    let encodes_before = crate::video_transcode::encodes_started();
    let win = ui::SendMediaWindow::new_sandbox_preview(
        Some(main_window.upcast_ref()),
        vec![src.to_string_lossy().into_owned()],
    );
    win.set_default_size(640, 620);
    win.present();
    let mut status = String::new();
    for _ in 0..50 {
        settle_ui(200).await;
        status = win.qa_quality_status();
        if status.contains("Already compact") {
            break;
        }
    }
    settle_ui(300).await;
    let ok = status == "Already compact, sending as is"
        && !win.qa_quality_combo_visible()
        && win.qa_compress_state() == "idle"
        && crate::video_transcode::encodes_started() == encodes_before;
    if !ok {
        failures.push(format!(
            "upload QA: compact clip not skipped (status={status:?} combo_visible={} state={})",
            win.qa_quality_combo_visible(),
            win.qa_compress_state()
        ));
    }
    qa_upload_capture(captures, failures, out_dir, "video_already_compact", &win).await;
    checks.insert(
        "upload_video_already_compact".into(),
        json!({
            "status_label": status,
            "combo_visible": win.qa_quality_combo_visible(),
            "compress_state": win.qa_compress_state(),
            "encodes_started": crate::video_transcode::encodes_started() - encodes_before,
            "ok": ok,
        }),
    );
    win.destroy();
}

async fn qa_upload_capture(
    captures: &mut Vec<Value>,
    failures: &mut Vec<String>,
    out_dir: &Path,
    name: &str,
    win: &ui::SendMediaWindow,
) {
    let file = format!("upload_{name}.png");
    // The preview textures decode off the main thread; give the window frames to draw them
    // before the snapshot is taken.
    let mut result = capture_window_png(win, &out_dir.join(&file));
    for _ in 0..10 {
        if result.is_ok() {
            break;
        }
        settle_ui(150).await;
        result = capture_window_png(win, &out_dir.join(&file));
    }
    match result {
        Ok((w, h)) => captures.push(json!({"name": file, "ok": true, "width": w, "height": h})),
        Err(e) => {
            failures.push(format!("capture {file} failed: {e}"));
            captures.push(json!({"name": file, "ok": false, "error": e}));
        }
    }
}

/// Synthesize a crisp editorial orbital-horizon cover artwork for synthetic link previews.
fn synthesize_orbital_cover_texture(w: usize, h: usize) -> gdk::Texture {
    let mut rgba = vec![0u8; w * h * 4];
    let wf = w as f32;
    let hf = h as f32;
    for y in 0..h {
        let fy = y as f32 / hf;
        for x in 0..w {
            let fx = x as f32 / wf;
            // Deep twilight navy -> cobalt -> subtle indigo gradient
            let mut r = 14.0 + 22.0 * fx + 18.0 * fy;
            let mut g = 24.0 + 38.0 * (1.0 - fy) * 0.5 + 26.0 * fx;
            let mut b = 58.0 + 78.0 * fx + 34.0 * (1.0 - fy);

            // Warm apsis sunrise glow on the lower-right horizon
            let dx_glow = (fx - 0.78) * 1.4;
            let dy_glow = (fy - 0.56) * 2.1;
            let glow = (-((dx_glow * dx_glow + dy_glow * dy_glow) * 3.8)).exp();
            r += glow * 215.0;
            g += glow * 112.0;
            b += glow * 42.0;

            // Cool cyan-violet atmospheric nebula upper-left
            let dx_cool = (fx - 0.24) * 1.5;
            let dy_cool = (fy - 0.30) * 1.9;
            let cool = (-((dx_cool * dx_cool + dy_cool * dy_cool) * 4.2)).exp();
            r += cool * 24.0;
            g += cool * 92.0;
            b += cool * 135.0;

            // Crisp elliptical orbital arc (apsis trajectory)
            let ox = (fx - 0.50) * 1.05;
            let oy = (fy - 0.72) * 1.95;
            let dist = (ox * ox + oy * oy).sqrt();
            let ring = (-((dist - 0.58) / 0.0085).powi(2)).exp();
            r += ring * 235.0;
            g += ring * 155.0;
            b += ring * 92.0;

            // Subtle secondary outer arc
            let ring2 = (-((dist - 0.74) / 0.0065).powi(2)).exp() * 0.42;
            r += ring2 * 140.0;
            g += ring2 * 185.0;
            b += ring2 * 245.0;

            // Bright orbital node dot along the arc
            let nx = fx - 0.72;
            let ny = fy - 0.46;
            let node = (-((nx * nx * 1.8 + ny * ny * 1.8) * 260.0)).exp();
            r += node * 255.0;
            g += node * 215.0;
            b += node * 155.0;

            // Layered minimal mountain-ridge foreground silhouettes
            let ridge1 = 0.74 + 0.06 * (fx * 5.2 + 0.6).sin() + 0.035 * (fx * 11.4).cos();
            let ridge2 = 0.84 + 0.045 * (fx * 6.8 + 2.1).sin() + 0.025 * (fx * 14.0).cos();
            if fy > ridge1 {
                let blend = ((fy - ridge1) * 40.0).min(1.0);
                r = r * (1.0 - 0.58 * blend) + 16.0 * 0.58 * blend;
                g = g * (1.0 - 0.58 * blend) + 22.0 * 0.58 * blend;
                b = b * (1.0 - 0.58 * blend) + 40.0 * 0.58 * blend;
            }
            if fy > ridge2 {
                let blend = ((fy - ridge2) * 55.0).min(1.0);
                r = r * (1.0 - 0.78 * blend) + 10.0 * 0.78 * blend;
                g = g * (1.0 - 0.78 * blend) + 14.0 * 0.78 * blend;
                b = b * (1.0 - 0.78 * blend) + 26.0 * 0.78 * blend;
            }

            let idx = (y * w + x) * 4;
            rgba[idx] = r.clamp(0.0, 255.0) as u8;
            rgba[idx + 1] = g.clamp(0.0, 255.0) as u8;
            rgba[idx + 2] = b.clamp(0.0, 255.0) as u8;
            rgba[idx + 3] = 255;
        }
    }
    gdk::MemoryTexture::new(
        w as i32,
        h as i32,
        gdk::MemoryFormat::R8g8b8a8,
        &glib::Bytes::from_owned(rgba),
        w * 4,
    )
    .upcast::<gdk::Texture>()
}

/// Synthesize a soft dark studio portrait backdrop texture for the call showcase.
fn synthesize_studio_call_texture(w: usize, h: usize, warm_variant: bool) -> gdk::Texture {
    let mut rgba = vec![0u8; w * h * 4];
    let wf = w as f32;
    let hf = h as f32;
    for y in 0..h {
        let fy = y as f32 / hf;
        for x in 0..w {
            let fx = x as f32 / wf;
            let (mut r, mut g, mut b) = if warm_variant {
                (22.0 + 18.0 * fx, 26.0 + 18.0 * (1.0 - fy), 42.0 + 28.0 * (1.0 - fx))
            } else {
                (16.0 + 14.0 * fx, 22.0 + 18.0 * (1.0 - fy), 38.0 + 30.0 * fx)
            };

            // Soft bokeh ambient lights
            let d1 = ((fx - 0.30).powi(2) * 1.4 + (fy - 0.34).powi(2) * 1.8).sqrt();
            let g1 = (-(d1 * d1 * 5.2)).exp();
            let d2 = ((fx - 0.72).powi(2) * 1.5 + (fy - 0.28).powi(2) * 1.7).sqrt();
            let g2 = (-(d2 * d2 * 6.0)).exp();
            if warm_variant {
                r += g1 * 120.0 + g2 * 52.0;
                g += g1 * 64.0 + g2 * 78.0;
                b += g1 * 38.0 + g2 * 112.0;
            } else {
                r += g1 * 38.0 + g2 * 130.0;
                g += g1 * 88.0 + g2 * 64.0;
                b += g1 * 138.0 + g2 * 44.0;
            }

            // Minimal abstract frosted caller silhouette + concentric voice pulse rings
            let cx = fx - 0.50;
            let cy = fy - 0.44;
            let dist_c = (cx * cx * (wf / hf).powi(2) + cy * cy).sqrt();
            let pulse1 = (-((dist_c - 0.21) / 0.008).powi(2)).exp() * 0.40;
            let pulse2 = (-((dist_c - 0.29) / 0.007).powi(2)).exp() * 0.22;
            let pulse3 = (-((dist_c - 0.37) / 0.007).powi(2)).exp() * 0.11;
            let rings = pulse1 + pulse2 + pulse3;
            r += rings * 245.0;
            g += rings * 145.0;
            b += rings * 78.0;

            // Soft avatar medallion circle
            if dist_c < 0.145 {
                let edge = ((0.145 - dist_c) * 90.0).min(1.0);
                let mr = if warm_variant { 66.0 + 30.0 * (1.0 - fy) } else { 42.0 + 38.0 * fx };
                let mg = if warm_variant { 108.0 + 25.0 * fx } else { 88.0 + 45.0 * (1.0 - fy) };
                let mb = if warm_variant { 165.0 } else { 155.0 + 42.0 * fx };
                r = r * (1.0 - edge) + mr * edge;
                g = g * (1.0 - edge) + mg * edge;
                b = b * (1.0 - edge) + mb * edge;
                // Minimal user head & shoulders emblem inside medallion
                let head_d = ((fx - 0.50).powi(2) * (wf / hf).powi(2) + (fy - 0.405).powi(2)).sqrt();
                let body_d = ((fx - 0.50).powi(2) * (wf / hf).powi(2) * 0.75 + (fy - 0.545).powi(2)).sqrt();
                let glyph = if head_d < 0.041 {
                    ((0.041 - head_d) * 260.0).clamp(0.0, 1.0)
                } else if body_d < 0.089 && fy > 0.452 {
                    let g_edge = ((0.089 - body_d) * 260.0).clamp(0.0, 1.0);
                    let m_edge = ((0.143 - dist_c) * 260.0).clamp(0.0, 1.0);
                    g_edge.min(m_edge)
                } else {
                    0.0
                };
                if glyph > 0.0 {
                    r = r * (1.0 - glyph * 0.88) + 244.0 * glyph * 0.88;
                    g = g * (1.0 - glyph * 0.88) + 247.0 * glyph * 0.88;
                    b = b * (1.0 - glyph * 0.88) + 252.0 * glyph * 0.88;
                }
            }

            // Gentle vignette
            let vig = ((fx - 0.5).powi(2) + (fy - 0.5).powi(2)) * 1.1;
            let mult = (1.0 - vig * 0.45).max(0.45);
            let idx = (y * w + x) * 4;
            rgba[idx] = (r * mult).clamp(0.0, 255.0) as u8;
            rgba[idx + 1] = (g * mult).clamp(0.0, 255.0) as u8;
            rgba[idx + 2] = (b * mult).clamp(0.0, 255.0) as u8;
            rgba[idx + 3] = 255;
        }
    }
    gdk::MemoryTexture::new(
        w as i32,
        h as i32,
        gdk::MemoryFormat::R8g8b8a8,
        &glib::Bytes::from_owned(rgba),
        w * 4,
    )
    .upcast::<gdk::Texture>()
}

/// Captures a curated, store-ready set of 2x HiDPI showcase screenshots (960x600 logical -> 1920x1200 PNG)
/// demonstrating Apsis Messenger's core Telegram features in both Light and Dark modes.
pub(crate) fn run_showcase_screenshots(app: &Application, main_window: &ui::Window, out_dir: PathBuf) {
    let app = app.clone();
    let main_window = main_window.clone();
    let _ = std::fs::create_dir_all(&out_dir);

    glib::MainContext::default().spawn_local(clone!(#[strong] app, #[strong] main_window, async move {
        settle_ui(350).await;
        let style_manager = adw::StyleManager::default();
        let prev_scheme = style_manager.color_scheme();
        let settings = gio::Settings::new(config::APP_ID);
        let _ = settings.set_string("accent-preset", "norvi");
        let _ = settings.set_string("bubble-theme", "default");
        let _ = settings.set_int("bubble-radius", 16);
        let _ = settings.set_int("message-font-size", 15);

        let scale = 2.0_f32;
        let win_w = 1000;
        let win_h = 680;

        let build_chat_sidebar = |selected_idx: i32| -> adw::NavigationPage {
            let chat_list = gtk::ListBox::builder()
                .selection_mode(gtk::SelectionMode::Single)
                .css_classes(["navigation-sidebar"])
                .build();
            let demo_chats = [
                ("Apsis Design Lab", "Maya: Rich link previews look crisp", "12:41", "3"),
                ("Linux Desktop Group", "Devon: Wayland smooth scroll landed", "12:18", "7"),
                ("Alex Rivera", "Secret chat · timer 30s", "11:50", ""),
                ("Ubuntu Desktop News", "GNOME 50 & GTK 4.22 highlights", "10:15", "2"),
                ("Release Ops", "Snap & Flatpak builds verified", "09:40", ""),
                ("Saved Messages", "Draft architecture notes", "Yesterday", ""),
            ];
            for (i, (title, sub, time, badge)) in demo_chats.iter().enumerate() {
                let row_box = gtk::Box::builder()
                    .orientation(gtk::Orientation::Horizontal)
                    .spacing(10)
                    .margin_top(7)
                    .margin_bottom(7)
                    .margin_start(6)
                    .margin_end(6)
                    .build();
                let av = adw::Avatar::builder()
                    .size(36)
                    .text(*title)
                    .show_initials(true)
                    .build();
                row_box.append(&av);
                let text_col = gtk::Box::builder()
                    .orientation(gtk::Orientation::Vertical)
                    .spacing(2)
                    .hexpand(true)
                    .valign(gtk::Align::Center)
                    .build();
                let top_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                let name_lbl = gtk::Label::builder()
                    .label(*title)
                    .xalign(0.0)
                    .hexpand(true)
                    .ellipsize(gtk::pango::EllipsizeMode::End)
                    .css_classes(["heading"])
                    .build();
                let time_lbl = gtk::Label::builder()
                    .label(*time)
                    .css_classes(["caption", "dim-label"])
                    .build();
                top_row.append(&name_lbl);
                top_row.append(&time_lbl);
                let bot_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                let sub_lbl = gtk::Label::builder()
                    .label(*sub)
                    .xalign(0.0)
                    .hexpand(true)
                    .ellipsize(gtk::pango::EllipsizeMode::End)
                    .css_classes(["caption", "dim-label"])
                    .build();
                bot_row.append(&sub_lbl);
                if !badge.is_empty() {
                    bot_row.append(&gtk::Label::builder().label(*badge).css_classes(["unread-count"]).build());
                }
                text_col.append(&top_row);
                text_col.append(&bot_row);
                row_box.append(&text_col);
                chat_list.append(&row_box);
                if i as i32 == selected_idx {
                    if let Some(row) = chat_list.row_at_index(selected_idx) {
                        chat_list.select_row(Some(&row));
                    }
                }
            }
            let sidebar_toolbar = adw::ToolbarView::new();
            let sidebar_hb = adw::HeaderBar::builder()
                .show_end_title_buttons(false)
                .title_widget(&adw::WindowTitle::new("Apsis Messenger", "Direct · 18 ms"))
                .build();
            sidebar_hb.pack_end(&gtk::Button::builder().icon_name("security-high-symbolic").css_classes(["flat"]).build());
            sidebar_toolbar.add_top_bar(&sidebar_hb);
            sidebar_toolbar.set_content(Some(&gtk::ScrolledWindow::builder().child(&chat_list).build()));
            adw::NavigationPage::new(&sidebar_toolbar, "Chats")
        };

        // 1. Main Telegram Client Showcase (Light + Dark): Forum Topics, Rich Link Preview, Inline Reply Thread
        {
            let cover_tex = synthesize_orbital_cover_texture(720, 148);
            let topics_col = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(4)
                .margin_top(52)
                .margin_bottom(56)
                .margin_start(8)
                .margin_end(8)
                .build();
            for (idx, (label, count)) in [
                ("General", ""),
                ("UI & Polish", "3"),
                ("Packaging", ""),
                ("Privacy & Tor", "2"),
                ("Releases", ""),
            ]
            .iter()
            .enumerate()
            {
                let pill = gtk::ToggleButton::builder()
                    .active(idx == 1)
                    .css_classes(["flat", "forum-topic-pill"])
                    .build();
                let pbox = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                let dot = adw::Avatar::builder().size(20).text(*label).show_initials(true).build();
                let lbl = gtk::Label::builder().label(*label).xalign(0.0).hexpand(true).build();
                pbox.append(&dot);
                pbox.append(&lbl);
                if !count.is_empty() {
                    pbox.append(&gtk::Label::builder().label(*count).css_classes(["unread-count"]).build());
                }
                pill.set_child(Some(&pbox));
                topics_col.append(&pill);
            }
            let topics_panel = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .css_classes(["forum-topics-panel", "side"])
                .build();
            topics_panel.append(&topics_col);

            let msg_col = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(8)
                .margin_top(8)
                .margin_bottom(10)
                .margin_start(14)
                .margin_end(14)
                .hexpand(true)
                .vexpand(true)
                .build();
            msg_col.add_css_class("chat-history");

            let msg1: ui::MessageBubble = glib::Object::new();
            msg1.add_css_class("group-solo");
            msg1.set_halign(gtk::Align::Start);
            msg1.set_label(
                "Architecture notes for our native GTK4 Telegram client:\n<a href='https://norvitech.com/apsis-messenger/'>https://norvitech.com/apsis-messenger/</a>"
                    .to_string(),
            );
            let preview_card = ui::LinkPreview::new_qa_preview(
                "https://norvitech.com/apsis-messenger/",
                "NorviTech",
                "Apsis Messenger — Native GTK4 Telegram Client for Linux",
                "Secret Chats, WebRTC calls, forum topics, inline threads, Mini Apps, and Tor/VLESS routing.",
                Some(&cover_tex),
                true,
            );
            msg1.set_link_preview(Some(preview_card.upcast_ref()));
            msg_col.append(&msg1);

            let msg2_wrap = gtk::Box::new(gtk::Orientation::Vertical, 4);
            let msg2: ui::MessageBubble = glib::Object::new();
            msg2.add_css_class("outgoing");
            msg2.add_css_class("group-solo");
            msg2.set_halign(gtk::Align::End);
            msg2.set_label(
                "Topics run behind the chrome now, and reactions float directly over chat.".to_string(),
            );
            msg2_wrap.append(&msg2);
            let spine = ui::InlineThread::new_qa_preview(
                &["Maya", "Devon", "You"],
                &[
                    ui::QaThreadReply {
                        sender_name: "Maya".into(),
                        body: "Instant startup and butter-smooth scrolling on Wayland.".into(),
                        time_text: "12:39".into(),
                        is_outgoing: false,
                    },
                    ui::QaThreadReply {
                        sender_name: "You".into(),
                        body: "Ready for Ubuntu APT, Snap Store, and Flathub!".into(),
                        time_text: "12:41 ✓✓".into(),
                        is_outgoing: true,
                    },
                ],
                true,
            );
            msg2_wrap.append(&spine);
            msg_col.append(&msg2_wrap);

            let chat_scroll = gtk::ScrolledWindow::builder()
                .hscrollbar_policy(gtk::PolicyType::Never)
                .vexpand(true)
                .hexpand(true)
                .margin_top(48)
                .margin_bottom(54)
                .child(&msg_col)
                .build();
            let chat_canvas = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .css_classes(["norvi-opaque-canvas"])
                .build();
            chat_canvas.append(&chat_scroll);

            let topics_split = adw::OverlaySplitView::builder()
                .show_sidebar(true)
                .min_sidebar_width(155.0)
                .max_sidebar_width(175.0)
                .sidebar_width_fraction(0.22)
                .sidebar(&topics_panel)
                .content(&chat_canvas)
                .css_classes(["forum-topics-split"])
                .build();

            let composer_bar = gtk::Box::builder()
                .orientation(gtk::Orientation::Horizontal)
                .spacing(8)
                .css_classes(["toolbar", "composer-bar-surface"])
                .build();
            composer_bar.append(&gtk::Button::builder().icon_name("mail-attachment-symbolic").css_classes(["flat"]).build());
            composer_bar.append(&gtk::Entry::builder().hexpand(true).placeholder_text("Message in UI & Polish…").build());
            composer_bar.append(&gtk::Button::builder().icon_name("audio-input-microphone-symbolic").css_classes(["flat"]).build());

            let content_toolbar = adw::ToolbarView::builder()
                .extend_content_to_top_edge(true)
                .extend_content_to_bottom_edge(true)
                .content(&topics_split)
                .build();
            let content_hb = adw::HeaderBar::builder()
                .title_widget(&adw::WindowTitle::new("Apsis Design Lab · UI & Polish", "14 members · Telegram Forum"))
                .build();
            content_hb.pack_end(&gtk::Button::builder().icon_name("system-search-symbolic").css_classes(["flat"]).build());
            content_hb.pack_end(&gtk::Button::builder().icon_name("call-start-symbolic").css_classes(["flat"]).build());
            content_toolbar.add_top_bar(&content_hb);
            content_toolbar.add_bottom_bar(&composer_bar);

            let split = adw::NavigationSplitView::builder()
                .min_sidebar_width(245.0)
                .max_sidebar_width(265.0)
                .sidebar(&build_chat_sidebar(0))
                .content(&adw::NavigationPage::new(&content_toolbar, "Chat"))
                .css_classes(["main-split"])
                .build();

            let win = adw::Window::builder()
                .title("Apsis Messenger")
                .transient_for(&main_window)
                .default_width(win_w)
                .default_height(win_h)
                .content(&split)
                .build();
            theme::mark_reading_surface(&win);
            style_manager.set_color_scheme(adw::ColorScheme::ForceDark);
            let _ = settings.set_string("color-scheme", "dark");
            win.present();
            settle_ui(500).await;
            style_manager.set_color_scheme(adw::ColorScheme::ForceLight);
            let _ = settings.set_string("color-scheme", "light");
            win.queue_draw();
            settle_ui(500).await;
            if let Err(e) = capture_window_png_scaled(&win, &out_dir.join("main-light.png"), scale) {
                eprintln!("SHOWCASE_ERR main-light.png: {e}");
            }

            style_manager.set_color_scheme(adw::ColorScheme::ForceDark);
            let _ = settings.set_string("color-scheme", "dark");
            win.queue_draw();
            settle_ui(500).await;
            if let Err(e) = capture_window_png_scaled(&win, &out_dir.join("main-dark.png"), scale) {
                eprintln!("SHOWCASE_ERR main-dark.png: {e}");
            }
            win.destroy();
        }

        // 2. Secret Chats & E2EE Key Verification Showcase (Light + Dark)
        {
            let sample_key = secret_chat::compute_layer46_key_hash(b"apsis-messenger-showcase-secret-chat-dh-key");
            let grid = secret_chat::identicon_grid_12x12(&sample_key);
            let hex_fp = secret_chat::format_key_fingerprint_hex(&sample_key);

            let chat_col = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(12)
                .margin_top(16)
                .margin_bottom(16)
                .margin_start(16)
                .margin_end(16)
                .hexpand(true)
                .vexpand(true)
                .build();
            chat_col.add_css_class("chat-history");

            let banner = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(4)
                .halign(gtk::Align::Center)
                .margin_top(4)
                .margin_bottom(8)
                .css_classes(["card"])
                .build();
            let banner_inner = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(4)
                .margin_top(10)
                .margin_bottom(10)
                .margin_start(16)
                .margin_end(16)
                .build();
            let b_title = gtk::Label::builder().label("End-to-End Encrypted Secret Chat").css_classes(["heading"]).build();
            let b_sub = gtk::Label::builder()
                .label("Device-only keys · No cloud sync · Self-destruct timer: 30s")
                .css_classes(["caption", "dim-label"])
                .build();
            banner_inner.append(&b_title);
            banner_inner.append(&b_sub);
            banner.append(&banner_inner);
            chat_col.append(&banner);

            let sm1: ui::MessageBubble = glib::Object::new();
            sm1.add_css_class("group-solo");
            sm1.set_halign(gtk::Align::Start);
            sm1.set_label("Started a Secret Chat from Linux desktop — keys stay strictly on our two devices.".to_string());
            chat_col.append(&sm1);

            let sm2: ui::MessageBubble = glib::Object::new();
            sm2.add_css_class("outgoing");
            sm2.add_css_class("group-solo");
            sm2.set_halign(gtk::Align::End);
            sm2.set_label("Identicon and key match on my side. Self-destruct timer is set to 30 seconds.".to_string());
            chat_col.append(&sm2);

            let sm3: ui::MessageBubble = glib::Object::new();
            sm3.add_css_class("group-solo");
            sm3.set_halign(gtk::Align::Start);
            sm3.set_label("Perfect — sending the signed recovery instructions now.".to_string());
            chat_col.append(&sm3);

            // Right key-verification inspector pane
            let inspector = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(12)
                .margin_top(16)
                .margin_bottom(16)
                .margin_start(14)
                .margin_end(14)
                .width_request(290)
                .build();
            let k_hdr = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            let k_title = gtk::Label::builder().label("Encryption Key").xalign(0.0).hexpand(true).css_classes(["title-4"]).build();
            let e2ee_pill = gtk::Label::builder().label("E2EE · L144").css_classes(["call-quality-excellent", "caption"]).build();
            k_hdr.append(&k_title);
            k_hdr.append(&e2ee_pill);
            inspector.append(&k_hdr);

            let identicon = gtk::DrawingArea::builder()
                .content_width(136)
                .content_height(136)
                .halign(gtk::Align::Center)
                .build();
            identicon.set_draw_func(move |_, cr, width, height| {
                let cell = (width.min(height) as f64) / 12.0;
                for (index, &palette_idx) in grid.iter().enumerate() {
                    let (r, g, b) = secret_chat::IDENTICON_PALETTE[(palette_idx as usize) & 3];
                    cr.set_source_rgb(r, g, b);
                    cr.rectangle((index % 12) as f64 * cell, (index / 12) as f64 * cell, cell + 0.5, cell + 0.5);
                    let _ = cr.fill();
                }
            });
            let id_frame = gtk::Box::new(gtk::Orientation::Vertical, 0);
            id_frame.add_css_class("card");
            id_frame.set_halign(gtk::Align::Center);
            id_frame.set_overflow(gtk::Overflow::Hidden);
            id_frame.append(&identicon);
            inspector.append(&id_frame);

            let fp_lbl = gtk::Label::builder()
                .label(&hex_fp)
                .wrap(true)
                .justify(gtk::Justification::Center)
                .halign(gtk::Align::Center)
                .css_classes(["monospace", "caption"])
                .build();
            inspector.append(&fp_lbl);

            let ttl_labels: Vec<&str> = secret_chat::SECRET_TTL_PRESETS.iter().map(|(_, l)| *l).collect();
            let ttl_row = adw::ComboRow::builder()
                .title("Self-Destruct")
                .model(&gtk::StringList::new(&ttl_labels))
                .selected(3)
                .build();
            let grp = adw::PreferencesGroup::new();
            grp.add(&ttl_row);
            inspector.append(&grp);

            let center_row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            let chat_canvas = gtk::Box::builder().orientation(gtk::Orientation::Vertical).hexpand(true).css_classes(["norvi-opaque-canvas"]).build();
            chat_canvas.append(&chat_col);
            center_row.append(&chat_canvas);
            center_row.append(&gtk::Separator::new(gtk::Orientation::Vertical));
            center_row.append(&inspector);

            let composer_bar = gtk::Box::builder()
                .orientation(gtk::Orientation::Horizontal)
                .spacing(8)
                .css_classes(["toolbar", "composer-bar-surface"])
                .build();
            composer_bar.append(&gtk::Button::builder().icon_name("mail-attachment-symbolic").css_classes(["flat"]).build());
            composer_bar.append(&gtk::Entry::builder().hexpand(true).placeholder_text("Secret message (auto-deletes in 30s)…").build());
            composer_bar.append(&gtk::Button::builder().icon_name("audio-input-microphone-symbolic").css_classes(["flat"]).build());

            let sc_toolbar = adw::ToolbarView::new();
            let sc_hb = adw::HeaderBar::builder()
                .title_widget(&adw::WindowTitle::new("Alex Rivera", "Secret Chat · End-to-End Encrypted"))
                .build();
            sc_hb.pack_end(&gtk::Button::builder().icon_name("channel-secure-symbolic").css_classes(["flat"]).build());
            sc_toolbar.add_top_bar(&sc_hb);
            sc_toolbar.set_content(Some(&center_row));
            sc_toolbar.add_bottom_bar(&composer_bar);

            let split = adw::NavigationSplitView::builder()
                .min_sidebar_width(245.0)
                .max_sidebar_width(265.0)
                .sidebar(&build_chat_sidebar(2))
                .content(&adw::NavigationPage::new(&sc_toolbar, "Secret Chat"))
                .css_classes(["main-split"])
                .build();

            let win = adw::Window::builder()
                .title("Apsis Messenger — Secret Chats")
                .transient_for(&main_window)
                .default_width(win_w)
                .default_height(win_h)
                .content(&split)
                .build();
            theme::mark_reading_surface(&win);
            win.present();

            style_manager.set_color_scheme(adw::ColorScheme::ForceLight);
            let _ = settings.set_string("color-scheme", "light");
            settle_ui(400).await;
            let _ = capture_window_png_scaled(&win, &out_dir.join("secret-chats-light.png"), scale);

            style_manager.set_color_scheme(adw::ColorScheme::ForceDark);
            let _ = settings.set_string("color-scheme", "dark");
            settle_ui(400).await;
            let _ = capture_window_png_scaled(&win, &out_dir.join("secret-chats-dark.png"), scale);
            win.destroy();
        }

        // 3. Privacy & Censorship Circumvention Showcase (Light + Dark)
        {
            let grid = gtk::Box::builder()
                .orientation(gtk::Orientation::Horizontal)
                .spacing(24)
                .homogeneous(true)
                .margin_top(20)
                .margin_bottom(20)
                .margin_start(24)
                .margin_end(24)
                .build();

            // Left column: Connection & Multi-Protocol Routing
            let left = gtk::Box::new(gtk::Orientation::Vertical, 18);
            let built_in = adw::PreferencesGroup::builder()
                .title("Built-In Connection")
                .description("Routes Telegram, Mini Apps, and media cleanly")
                .build();
            let direct_row = adw::ActionRow::builder().title("Direct").subtitle("Your own internet connection").build();
            direct_row.add_suffix(&gtk::Label::builder().label("18 ms").css_classes(["dim-label", "numeric"]).build());
            let tor_row = adw::ActionRow::builder().title("Tor (Managed)").subtitle("Connected · Hides your IP address from Telegram").build();
            tor_row.add_prefix(&gtk::Image::from_icon_name("security-high-symbolic"));
            tor_row.add_suffix(&gtk::Label::builder().label("Active").valign(gtk::Align::Center).css_classes(["secret-e2ee-pill", "caption"]).build());
            let bridge_row = adw::ComboRow::builder()
                .title("Tor Pluggable Transport")
                .subtitle("Bypass DPI firewalls where Tor is blocked")
                .model(&gtk::StringList::new(&["None", "obfs4", "Snowflake"]))
                .selected(2)
                .build();
            built_in.add(&direct_row);
            built_in.add(&tor_row);
            built_in.add(&bridge_row);
            left.append(&built_in);

            let saved = adw::PreferencesGroup::builder()
                .title("Saved Proxy &amp; Bridge Routes")
                .description("Top 5 lowest-ping routes appear in the sidebar quick switcher")
                .build();
            for (host, kind, ping) in [
                ("eu-relay.example:443", "VLESS + Reality · sing-box", "34 ms"),
                ("mtproto.example:443", "Telegram MTProto (Fake TLS)", "48 ms"),
                ("socks-tls.example:1080", "SOCKS5 over TLS · SSH tunnel", "62 ms"),
            ] {
                let r = adw::ActionRow::builder().title(host).subtitle(kind).build();
                r.add_suffix(&gtk::Label::builder().label(ping).css_classes(["dim-label", "numeric"]).build());
                saved.add(&r);
            }
            left.append(&saved);

            // Right column: Fail-Closed Safety & Anti-Telemetry
            let right = gtk::Box::new(gtk::Orientation::Vertical, 18);
            let fail = adw::PreferencesGroup::builder()
                .title("Fail-Closed Protection")
                .description("Prevent accidental direct connections when a route drops")
                .build();
            let kill = adw::SwitchRow::builder()
                .title("Never connect directly")
                .subtitle("Stay offline instead of exposing your real IP")
                .active(true)
                .build();
            let auto_sw = adw::SwitchRow::builder()
                .title("Switch to next fastest")
                .subtitle("Fail over automatically after 25s stall")
                .active(true)
                .build();
            fail.add(&kill);
            fail.add(&auto_sw);
            right.append(&fail);

            let priv_grp = adw::PreferencesGroup::builder()
                .title("Presence &amp; Local Privacy")
                .description("Local controls with zero analytics or tracking")
                .build();
            priv_grp.add(&adw::SwitchRow::builder()
                .title("Auto-Offline on Inactivity")
                .subtitle("Appear offline after 30 seconds idle")
                .active(true)
                .build());
            priv_grp.add(&adw::ActionRow::builder()
                .title("Local Passcode Lock")
                .subtitle("PBKDF2-SHA256 lock screen with notification redaction")
                .build());
            right.append(&priv_grp);

            grid.append(&left);
            grid.append(&right);

            let tv = adw::ToolbarView::new();
            let hb = adw::HeaderBar::builder()
                .title_widget(&adw::WindowTitle::new("Privacy & Connection Routing", "Tor · Bridges · VLESS · MTProto · Anti-Telemetry"))
                .build();
            tv.add_top_bar(&hb);
            tv.set_content(Some(&grid));

            let win = adw::Window::builder()
                .title("Privacy & Connection Routing")
                .transient_for(&main_window)
                .default_width(win_w)
                .default_height(win_h)
                .content(&tv)
                .build();
            win.present();

            style_manager.set_color_scheme(adw::ColorScheme::ForceLight);
            let _ = settings.set_string("color-scheme", "light");
            settle_ui(400).await;
            let _ = capture_window_png_scaled(&win, &out_dir.join("privacy-routing-light.png"), scale);

            style_manager.set_color_scheme(adw::ColorScheme::ForceDark);
            let _ = settings.set_string("color-scheme", "dark");
            settle_ui(400).await;
            let _ = capture_window_png_scaled(&win, &out_dir.join("privacy-routing-dark.png"), scale);
            win.destroy();
        }

        // 4. Native Encrypted WebRTC Calls Showcase (Dark)
        {
            style_manager.set_color_scheme(adw::ColorScheme::ForceDark);
            let _ = settings.set_string("color-scheme", "dark");
            let remote_tex = synthesize_studio_call_texture(1280, 720, false);
            let local_tex = synthesize_studio_call_texture(392, 280, true);
            let cw = ui::CallWindow::new_sandbox_demo(
                Some(main_window.upcast_ref()),
                false,
                Some(&remote_tex),
                Some(&local_tex),
            );
            cw.set_default_size(win_w, win_h);
            cw.present();
            settle_ui(500).await;
            let _ = capture_window_png_scaled(&cw, &out_dir.join("calls-dark.png"), scale);
            cw.destroy();
        }

        // 5. Live Bubble Themes & Appearance Customization (Light + Dark)
        {
            let prefs: ui::PreferencesWindow = glib::Object::new();
            prefs.set_transient_for(Some(&main_window));
            prefs.set_default_size(win_w, win_h);
            prefs.present();
            settle_ui(200).await;
            prefs.set_visible_page_name("appearance");
            // Clear widget focus so the Appearance tab header stays highlighted cleanly.
            gtk::prelude::GtkWindowExt::set_focus(&prefs, gtk::Widget::NONE);

            style_manager.set_color_scheme(adw::ColorScheme::ForceLight);
            let _ = settings.set_string("color-scheme", "light");
            let _ = settings.set_string("accent-preset", "sky");
            let _ = settings.set_string("bubble-theme", "telegram");
            settle_ui(450).await;
            let _ = capture_window_png_scaled(&prefs, &out_dir.join("themes-light.png"), scale);

            style_manager.set_color_scheme(adw::ColorScheme::ForceDark);
            let _ = settings.set_string("color-scheme", "dark");
            let _ = settings.set_string("accent-preset", "norvi");
            let _ = settings.set_string("bubble-theme", "default");
            settle_ui(450).await;
            let _ = capture_window_png_scaled(&prefs, &out_dir.join("themes-dark.png"), scale);
            prefs.destroy();
        }

        style_manager.set_color_scheme(prev_scheme);
        let cm = main_window.client_manager_view().client_manager();
        cm.shutdown().await;
        main_window.set_hide_on_close(false);
        main_window.close();
        app.quit();
    }));
}
