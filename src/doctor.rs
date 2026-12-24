//! `--doctor`: a plain-language setup checklist. One `OK` / `WARN` / `FAIL`
//! line per check, each problem with a one-line fix. Exits non-zero only on
//! FAIL, works without a display and never prints credential values.

use std::os::unix::fs::MetadataExt;

use gstreamer as gst;
use gstreamer::prelude::*;
use gtk::glib;
use gtk::prelude::*;

use crate::calls::engine::probe_gstreamer_webrtc;
use crate::calls::engine::snap_denies;
use crate::calls::engine::CallEngine;
use crate::config;
use crate::hw_accel;
use crate::hw_accel::Family;

/// Telegram's public test `api_id` (checked only so `--doctor` can warn if a user supplies it).
const TEST_API_ID: i32 = 17349;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Status {
    Ok,
    Warn,
    Fail,
}

struct Check {
    status: Status,
    what: String,
    fix: String,
}

fn ok(what: impl Into<String>) -> Check {
    Check {
        status: Status::Ok,
        what: what.into(),
        fix: String::new(),
    }
}

fn warn(what: impl Into<String>, fix: impl Into<String>) -> Check {
    Check {
        status: Status::Warn,
        what: what.into(),
        fix: fix.into(),
    }
}

fn fail(what: impl Into<String>, fix: impl Into<String>) -> Check {
    Check {
        status: Status::Fail,
        what: what.into(),
        fix: fix.into(),
    }
}

fn format_check(check: &Check) -> String {
    let tag = match check.status {
        Status::Ok => "OK  ",
        Status::Warn => "WARN",
        Status::Fail => "FAIL",
    };
    if check.status == Status::Ok {
        format!("{tag}  {}", check.what)
    } else {
        format!("{tag}  {}\n      fix: {}", check.what, check.fix)
    }
}

fn exit_code(checks: &[Check]) -> i32 {
    i32::from(checks.iter().any(|check| check.status == Status::Fail))
}

/// `top`: the decoder autoplugging would pick (name, hardware family if any).
fn decode_check(
    codec: &str,
    top: Option<(&str, Option<Family>)>,
    wanted: Option<Family>,
    enabled: bool,
    gpu: &str,
) -> Check {
    let Some((name, family)) = top else {
        let what = format!("{codec} video: no decoder installed, these videos will not play");
        let fix =
            "Install gstreamer1.0-libav, gstreamer1.0-plugins-good and gstreamer1.0-plugins-bad";
        return if codec == "H.264" {
            fail(what, fix)
        } else {
            warn(what, fix)
        };
    };
    if family.is_some() && family == wanted {
        return ok(format!("{codec} video: hardware decode ({name})"));
    }
    let kind = if family.is_some() {
        "hardware on another GPU"
    } else {
        "software"
    };
    match wanted {
        // Off is the default: software decode of chat media is cheaper than a GPU decoder.
        _ if !enabled => ok(format!(
            "{codec} video: {kind} decode ({name}); hardware decoding is turned off"
        )),
        None => warn(
            format!("{codec} video: {kind} decode ({name}); GTK is not rendering on a supported GPU ({gpu})"),
            "Install the OpenGL driver for your NVIDIA, Intel or AMD GPU and run this from your desktop session",
        ),
        Some(Family::Nvcodec) => warn(
            format!("{codec} video: {kind} decode ({name}); no NVDEC decoder for {codec}"),
            "Install gstreamer1.0-plugins-bad and the NVIDIA driver's decode library (libnvidia-decode); older GPUs lack some codecs",
        ),
        Some(Family::Va) => warn(
            format!("{codec} video: {kind} decode ({name}); no VA-API decoder for {codec}"),
            "Install gstreamer1.0-plugins-bad and your VA-API driver (intel-media-va-driver or mesa-va-drivers); older GPUs lack some codecs",
        ),
    }
}

/// Why the launcher ignores a per-user api.env (same rule as the launcher).
fn api_env_problem(mode: u32, owner: u32, uid: u32) -> Option<&'static str> {
    if owner != uid {
        Some("is not owned by you")
    } else if mode & 0o7777 != 0o600 {
        Some("is not mode 600")
    } else {
        None
    }
}

/// `source`: where the pair came from (`api_pair` in main.rs).
/// `user_env`: None when the file is absent, else the problem (if any).
fn credentials_check(
    test_pair: bool,
    source: &str,
    user_env: Option<Option<&str>>,
    path: &str,
) -> Check {
    match (test_pair, user_env) {
        (false, _) if source == "built into this binary" => ok(format!(
            "Telegram API credentials: registered app credentials ({source})"
        )),
        (false, _) => ok(format!("Telegram API credentials: your own, not the public test pair ({source})")),
        (true, Some(Some(problem))) => warn(
            format!("Telegram API credentials: public test pair; {path} is ignored because it {problem}"),
            format!("Run `chmod 600 {path}` as its owner, then start Apsis Messenger with `apsis-messenger`"),
        ),
        (true, Some(None)) => warn(
            format!("Telegram API credentials: public test pair; {path} exists but was not used"),
            "Make sure it sets TG_API_ID and TG_API_HASH, then start Apsis Messenger with `apsis-messenger`",
        ),
        (true, None) => warn(
            "Telegram API credentials: public test pair (Telegram may ban accounts using it)",
            format!("Get api_id/api_hash at https://my.telegram.org, put TG_API_ID=... and TG_API_HASH=... in {path}, then `chmod 600` it"),
        ),
    }
}

fn gpu_checks(checks: &mut Vec<Check>) {
    let window = gtk::Window::new();
    // Realized, never mapped: enough to create GSK's renderer, nothing is shown.
    WidgetExt::realize(&window);
    let renderer = window
        .renderer()
        .map(|r| {
            r.type_()
                .name()
                .trim_start_matches("Gsk")
                .trim_end_matches("Renderer")
                .to_string()
        })
        .unwrap_or_else(|| "unknown".into());
    window.destroy();

    let enabled = hw_accel::setting_enabled();
    let selection = hw_accel::apply(enabled);
    let gpu = selection.gl.as_ref().map_or_else(
        || "no OpenGL".to_string(),
        |(vendor, renderer)| format!("{renderer} ({vendor})"),
    );
    let detected = selection
        .gl
        .as_ref()
        .and_then(|(vendor, renderer)| hw_accel::family_for_gl(vendor, renderer));
    let what = format!("GTK renderer: {renderer} on {gpu}");
    checks.push(if renderer == "Cairo" {
        warn(what, "Unset GSK_RENDERER=cairo (or set GSK_RENDERER=gl) so GTK draws on the GPU")
    } else if detected.is_none() {
        warn(what, "Install the OpenGL driver for your GPU; this renderer draws on the CPU or an unsupported GPU")
    } else {
        ok(what)
    });

    let codecs = [
        ("H.264", gst::Caps::new_empty_simple("video/x-h264")),
        ("H.265", gst::Caps::new_empty_simple("video/x-h265")),
        (
            "VP9",
            gst::Caps::builder("video/x-vp9")
                .field("codec-alpha", false)
                .build(),
        ),
        ("AV1", gst::Caps::new_empty_simple("video/x-av1")),
    ];
    let mut decoders = hw_accel::video_decoder_factories(gst::Rank::MARGINAL);
    decoders.sort_by(|a, b| {
        hw_accel::autoplug_order(
            (a.rank().into(), a.name().as_str()),
            (b.rank().into(), b.name().as_str()),
        )
    });
    for (codec, caps) in codecs {
        let top = decoders
            .iter()
            .find(|factory| factory.can_sink_any_caps(&caps));
        let names = top.map(|f| (f.name(), f.plugin_name().unwrap_or_default()));
        let top = names
            .as_ref()
            .map(|(name, plugin)| (name.as_str(), Family::of_plugin(plugin)));
        checks.push(decode_check(codec, top, selection.family, enabled, &gpu));
    }
}

/// `api`: the resolved API id and its source, `Ok(None)` if not configured yet
/// (first-run setup prompt), or `Err` if malformed.
pub(crate) fn run(api: Result<Option<(i32, &str)>, String>) -> i32 {
    println!("Apsis Messenger doctor (apsis-messenger {})", config::VERSION);
    let mut checks = Vec::new();

    let display = gtk::init().is_ok();
    let gst_ok = gst::init().is_ok();
    if !gst_ok {
        checks.push(fail(
            "GStreamer could not start: no video, sound or calls",
            "Install gstreamer1.0-plugins-base and gstreamer1.0-plugins-good",
        ));
    } else if display {
        gpu_checks(&mut checks);
    } else {
        checks.push(warn(
            "No display: skipped the GTK renderer, GPU and hardware video decode checks",
            "Run `apsis-messenger --doctor` from a terminal inside your desktop session",
        ));
    }

    if gst_ok {
        let encoders: Vec<&str> = ["nvh264enc", "vah264enc"]
            .into_iter()
            .filter(|name| gst::ElementFactory::find(name).is_some())
            .collect();
        checks.push(if encoders.is_empty() {
            warn(
                "Hardware H.264 encode: none (no nvh264enc or vah264enc); calls and uploads encode on the CPU",
                "Install gstreamer1.0-plugins-bad plus NVENC (NVIDIA) or a VA-API driver with encode support (Intel/AMD)",
            )
        } else {
            ok(format!("Hardware H.264 encoders available: {}", encoders.join(", ")))
        });
    }

    checks.push(match probe_gstreamer_webrtc() {
        Ok(_) => ok("Calls: GStreamer WebRTC plugins ready (webrtcbin, opus, vp8, nice)"),
        Err(error) => fail(
            format!("Calls: {error}"),
            "Install gstreamer1.0-nice, gstreamer1.0-plugins-good and gstreamer1.0-plugins-bad",
        ),
    });

    let devices = [
        ("Camera", "camera", CallEngine::enumerate_video_devices(), match crate::portal::in_flatpak() {
            true => "Connect a webcam; it is not listed here before the first video call or round video, when the desktop asks whether Apsis may use it",
            false => "Connect a webcam (it shows up as /dev/video*); calls work without one",
        }),
        ("Microphone", "audio-record", CallEngine::enumerate_audio_inputs(), "Connect a microphone and check Settings > Sound; devices are listed with `pactl` (pulseaudio-utils)"),
        ("Speaker", "audio-playback", CallEngine::enumerate_audio_outputs(), "Check Settings > Sound; devices are listed with `pactl` (pulseaudio-utils)"),
    ];
    for (kind, plug, found, fix) in devices {
        checks.push(match found.first() {
            _ if snap_denies(plug) => warn(
                format!("{kind}: the Snap may not use it yet"),
                format!("Turn it on in Settings > Apps > Apsis Messenger, or run `sudo snap connect apsis-messenger:{plug}`"),
            ),
            Some((_, label)) => ok(format!("{kind}: {} found ({label})", found.len())),
            None => warn(format!("{kind}: none found"), fix),
        });
    }

    for tool in ["ffmpeg", "ffprobe"] {
        checks.push(if glib::find_program_in_path(tool).is_some() {
            ok(format!("{tool}: installed"))
        } else {
            warn(
                format!("{tool}: not installed (used to read and repair video files)"),
                "Install the ffmpeg package",
            )
        });
    }

    let reversed = glib::Class::<glib::Object>::from_type(gtk::ListView::static_type())
        .is_some_and(|class| class.find_property("reversed").is_some());
    let gtk_version = format!(
        "{}.{}.{}",
        gtk::major_version(),
        gtk::minor_version(),
        gtk::micro_version()
    );
    checks.push(if reversed {
        ok(format!("Patched GTK {gtk_version}: GtkListView:reversed available"))
    } else {
        fail(
            format!("GTK {gtk_version} lacks GtkListView:reversed: opening a chat will crash"),
            "Reinstall the apsis-messenger package (its private patched libgtk-4 lives in /usr/lib/x86_64-linux-gnu/apsis-messenger) or rebuild with scripts/build-native.sh",
        )
    });

    let user_env_path = crate::api_credentials::user_api_env_path();
    let uid = std::fs::metadata("/proc/self").map(|m| m.uid());
    let user_env = std::fs::symlink_metadata(&user_env_path).ok().map(|m| {
        uid.ok()
            .and_then(|uid| api_env_problem(m.mode(), m.uid(), uid))
    });
    let path = user_env_path.display().to_string();
    checks.push(match api {
        Ok(Some((api_id, source))) => credentials_check(api_id == TEST_API_ID, source, user_env, &path),
        Ok(None) => warn(
            "Telegram API credentials: not configured yet (first-run setup prompt will appear)",
            format!("Launch Apsis Messenger to enter your personal API ID and hash from https://my.telegram.org/apps, or write TG_API_ID and TG_API_HASH to {path}"),
        ),
        Err(problem) => fail(
            format!("Telegram API credentials: {problem}, so Apsis Messenger cannot connect"),
            format!("Set both TG_API_ID (a number) and TG_API_HASH in {path}, or pass both --client-id and --client-secret"),
        ),
    });

    for check in &checks {
        println!("{}", format_check(check));
    }
    let count = |status| checks.iter().filter(|c| c.status == status).count();
    println!(
        "{} OK, {} WARN, {} FAIL",
        count(Status::Ok),
        count(Status::Warn),
        count(Status::Fail)
    );
    exit_code(&checks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_and_exit_code() {
        assert_eq!(
            format_check(&ok("ffmpeg: installed")),
            "OK    ffmpeg: installed"
        );
        assert_eq!(
            format_check(&warn("Camera: none found", "Connect a webcam")),
            "WARN  Camera: none found\n      fix: Connect a webcam"
        );
        assert_eq!(exit_code(&[ok("a"), warn("b", "c")]), 0);
        assert_eq!(exit_code(&[ok("a"), fail("b", "c")]), 1);
    }

    #[test]
    fn decode_lines() {
        let nv = Some(Family::Nvcodec);
        let gpu = "NVIDIA GeForce RTX 4070 Ti SUPER/PCIe/SSE2 (NVIDIA Corporation)";
        assert_eq!(
            decode_check("H.264", Some(("nvh264dec", nv)), nv, true, gpu).status,
            Status::Ok
        );
        let off = decode_check("H.264", Some(("avdec_h264", None)), None, false, gpu);
        assert!(
            off.status == Status::Ok && off.what.contains("turned off"),
            "{}",
            off.what
        );
        let missing = decode_check("VP9", Some(("vp9dec", None)), nv, true, gpu);
        assert!(missing.what.contains("software") && missing.fix.contains("libnvidia-decode"));
        let other_gpu = decode_check("AV1", Some(("vaav1dec", Some(Family::Va))), nv, true, gpu);
        assert!(other_gpu.what.contains("another GPU"), "{}", other_gpu.what);
        assert_eq!(
            decode_check("H.264", None, nv, true, gpu).status,
            Status::Fail
        );
        assert_eq!(
            decode_check("AV1", None, nv, true, gpu).status,
            Status::Warn
        );
    }

    #[test]
    fn api_env_permissions() {
        assert_eq!(api_env_problem(0o100600, 1000, 1000), None);
        assert_eq!(
            api_env_problem(0o100644, 1000, 1000),
            Some("is not mode 600")
        );
        assert_eq!(
            api_env_problem(0o100400, 1000, 1000),
            Some("is not mode 600")
        );
        assert_eq!(
            api_env_problem(0o104600, 1000, 1000),
            Some("is not mode 600")
        );
        assert_eq!(
            api_env_problem(0o100600, 0, 1000),
            Some("is not owned by you")
        );
    }

    #[test]
    fn credential_lines_never_contain_values() {
        let path = "/home/user/.config/apsis-messenger/api.env";
        let own = credentials_check(false, "from the environment", None, path);
        assert!(own.status == Status::Ok && own.what.contains("your own") && own.what.contains("(from the environment)"));
        let builtin = credentials_check(false, "built into this binary", None, path);
        assert!(builtin.status == Status::Ok && builtin.what.contains("registered app credentials") && builtin.what.contains("(built into this binary)"));
        let test_pair = credentials_check(true, "built into this binary", None, path);
        assert!(test_pair.status == Status::Warn && test_pair.fix.contains(path));
        let bad = credentials_check(
            true,
            "built into this binary",
            Some(Some("is not mode 600")),
            path,
        );
        assert!(bad.what.contains("ignored") && bad.fix.contains("chmod 600"));
        for check in [test_pair, bad] {
            assert!(!format_check(&check).contains(&TEST_API_ID.to_string()));
        }
    }
}
