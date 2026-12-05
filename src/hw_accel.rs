//! Hardware video decoding for GTK's GStreamer media backend (`gtk::MediaFile`).
//!
//! GtkMediaFile autoplugs decoders purely by GStreamer plugin-feature rank, and
//! the stock order between GPU vendors is accidental: `vah264dec` and
//! `nvh264dec` are both PRIMARY+1 (the name decides) while `vavp9dec` outranks
//! `nvvp9dec`, so on a multi-GPU machine video can be decoded on a GPU GTK does
//! not render with.
//! [`apply`] ranks the decoder family that matches GTK's GL renderer first and
//! drops the other family below software, so software stays the automatic
//! fallback when a hardware decoder fails to start.
//!
//! `--hw-probe` ([`run_probe`]) measures what actually happens on this machine.

use std::ffi::CStr;
use std::path::Path;
use std::sync::Mutex;
use std::sync::OnceLock;
use std::time::Duration;
use std::time::Instant;

use gstreamer as gst;
use gstreamer::prelude::*;
use gtk::gdk;
use gtk::gio;
use gtk::glib;
use gtk::glib::translate::IntoGlib;
use gtk::prelude::*;

use crate::config;

/// GSettings key behind Preferences → Hardware-Accelerated Video Decoding.
pub(crate) const SETTING_KEY: &str = "hw-video-decode";

const MARGINAL: i32 = 64;
const PRIMARY: i32 = 256;
/// Preferred decoders get `max(rank, PRIMARY) + 2`: above every plain software
/// decoder (at most PRIMARY+1, e.g. dav1ddec) yet below the PRIMARY+10 alpha
/// wrapper bins (vp9alphadecodebin), so transparent WebM stickers keep alpha.
const BOOST: i32 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Family {
    Nvcodec,
    Va,
}

impl Family {
    pub(crate) fn of_plugin(plugin: &str) -> Option<Self> {
        match plugin {
            "nvcodec" => Some(Self::Nvcodec),
            "va" | "vaapi" => Some(Self::Va),
            _ => None,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Nvcodec => "NVIDIA NVDEC (nvcodec)",
            Self::Va => "VA-API (va)",
        }
    }
}

/// Hardware decoder family for the GPU named by GTK's GL vendor/renderer;
/// `None` for CPU rasterizers and unknown GPUs (decode stays in software).
pub(crate) fn family_for_gl(vendor: &str, renderer: &str) -> Option<Family> {
    let gl = format!("{vendor} {renderer}").to_ascii_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|needle| gl.contains(needle));
    if is_cpu_rasterizer(vendor, renderer) {
        None
    } else if has(&["nvidia"]) {
        Some(Family::Nvcodec)
    } else if has(&["intel", "amd", "radeon", "ati technologies"]) {
        Some(Family::Va)
    } else {
        None
    }
}

fn is_cpu_rasterizer(vendor: &str, renderer: &str) -> bool {
    let gl = format!("{vendor} {renderer}").to_ascii_lowercase();
    ["llvmpipe", "softpipe", "swrast", "lavapipe"]
        .iter()
        .any(|needle| gl.contains(needle))
}

/// True when the switch is on but the GPU could not be identified.
fn keeps_stock_ranks(enabled: bool, gl: Option<&(String, String)>) -> bool {
    enabled
        && gl.map_or(true, |(vendor, renderer)| {
            family_for_gl(vendor, renderer).is_none() && !is_cpu_rasterizer(vendor, renderer)
        })
}

/// A video decoder factory with its rank as registered (before any change).
#[derive(Clone, Debug)]
pub(crate) struct Decoder {
    pub(crate) name: String,
    pub(crate) plugin: String,
    pub(crate) rank: i32,
}

/// New ranks for every hardware decoder: the `preferred` family above software,
/// every other hardware family (all of them when `None`) below software.
pub(crate) fn rank_plan(decoders: &[Decoder], preferred: Option<Family>) -> Vec<(String, i32)> {
    decoders
        .iter()
        .filter_map(|decoder| {
            let family = Family::of_plugin(&decoder.plugin)?;
            let rank = if Some(family) == preferred {
                decoder.rank.max(PRIMARY) + BOOST
            } else {
                decoder.rank.min(MARGINAL)
            };
            Some((decoder.name.clone(), rank))
        })
        .collect()
}

/// GStreamer's autoplug order: higher rank first, equal ranks by name
/// ascending (`gst_plugin_feature_rank_compare_func`).
pub(crate) fn autoplug_order(a: (i32, &str), b: (i32, &str)) -> std::cmp::Ordering {
    b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1))
}

/// The user's switch; on when the key (or the whole schema) is not installed.
pub(crate) fn setting_enabled() -> bool {
    let schema_installed = gio::SettingsSchemaSource::default()
        .and_then(|source| source.lookup(config::APP_ID, true))
        .is_some();
    !schema_installed || crate::utils::setting_bool(SETTING_KEY, true)
}

#[link(name = "epoxy")]
extern "C" {
    // libepoxy (GTK's GL loader) exports GL entry points as function pointers.
    #[allow(non_upper_case_globals)]
    static epoxy_glGetString: unsafe extern "C" fn(u32) -> *const std::ffi::c_char;
}

/// GL vendor and renderer of a display GL context, i.e. the GPU GTK renders
/// and composites video with (GtkMediaFile's sink creates the same context).
pub(crate) fn gl_info() -> Option<(String, String)> {
    const GL_VENDOR: u32 = 0x1F00;
    const GL_RENDERER: u32 = 0x1F01;
    let context = gdk::Display::default()?.create_gl_context().ok()?;
    context.realize().ok()?;
    context.make_current();
    let get = |name| {
        // SAFETY: a GL context is current; glGetString returns a static string or NULL.
        let ptr = unsafe { epoxy_glGetString(name) };
        (!ptr.is_null()).then(|| {
            unsafe { CStr::from_ptr(ptr) }
                .to_string_lossy()
                .into_owned()
        })
    };
    let info = get(GL_VENDOR).zip(get(GL_RENDERER));
    gdk::GLContext::clear_current();
    info
}

pub(crate) fn video_decoder_factories(min_rank: gst::Rank) -> Vec<gst::ElementFactory> {
    gst::ElementFactory::factories_with_type(
        gst::ElementFactoryType::DECODER | gst::ElementFactoryType::MEDIA_VIDEO,
        min_rank,
    )
    .into_iter()
    .collect()
}

pub(crate) struct Selection {
    pub(crate) gl: Option<(String, String)>,
    pub(crate) family: Option<Family>,
    pub(crate) changes: Vec<(String, i32, i32)>,
}

/// Applies the user's decoder ranking once, when it is first needed: a few seconds after the
/// main window first shows, or before the first media file opens. Asking for the GPU needs a
/// GL context, which loads the GL driver (tens of MB resident), and GStreamer's registry; a
/// start in the background that never shows a window or plays media pays for neither.
/// Main thread.
pub(crate) fn ensure_applied() {
    if !RANKING_TAKEN.swap(true, std::sync::atomic::Ordering::SeqCst) {
        apply(setting_enabled());
    }
}

/// Set once `ensure_applied` has ranked the decoders, or the hardware probe took the ranking
/// over (it plays samples at stock ranks first and applies the user's ranks itself).
static RANKING_TAKEN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Ranks decoders for GTK's GPU (software only when `enabled` is false).
/// Main thread after GTK init; applies to media opened afterwards.
pub(crate) fn apply(enabled: bool) -> Selection {
    static ORIGINAL: OnceLock<Vec<Decoder>> = OnceLock::new();

    // The GPU does not change while the app runs, and asking costs a GL context.
    static GL: OnceLock<Option<(String, String)>> = OnceLock::new();
    let gl = GL.get_or_init(gl_info).clone();
    let family = gl
        .as_ref()
        .filter(|_| enabled)
        .and_then(|(vendor, renderer)| family_for_gl(vendor, renderer));
    let mut selection = Selection {
        gl,
        family,
        changes: Vec::new(),
    };
    if let Err(error) = gst::init() {
        log::warn!("hw-accel: GStreamer init failed: {error}");
        return selection;
    }
    if std::env::var_os("GST_PLUGIN_FEATURE_RANK").is_some() {
        log::info!("hw-accel: GST_PLUGIN_FEATURE_RANK is set; keeping the user's decoder ranks");
        return selection;
    }
    let original = ORIGINAL.get_or_init(|| {
        video_decoder_factories(gst::Rank::NONE)
            .iter()
            .map(|factory| Decoder {
                name: factory.name().to_string(),
                plugin: factory
                    .plugin_name()
                    .map(|p| p.to_string())
                    .unwrap_or_default(),
                rank: factory.rank().into(),
            })
            .collect()
    });
    // A GPU that was not identified keeps GStreamer's own order: demoting
    // every hardware decoder there would take away decode that worked before.
    let plan = if keeps_stock_ranks(enabled, selection.gl.as_ref()) {
        original
            .iter()
            .filter(|decoder| Family::of_plugin(&decoder.plugin).is_some())
            .map(|decoder| (decoder.name.clone(), decoder.rank))
            .collect()
    } else {
        rank_plan(original, family)
    };
    for (name, rank) in plan {
        if let Some(factory) = gst::ElementFactory::find(&name) {
            let old = i32::from(factory.rank());
            if old != rank {
                factory.set_rank(rank.into());
                selection.changes.push((name, old, rank));
            }
        }
    }
    log::info!(
        "hw-accel: GL {:?} -> {:?}; {} decoder rank change(s)",
        selection.gl,
        selection.family,
        selection.changes.len()
    );
    selection
}

// ---------------------------------------------------------------------------
// `--hw-probe`: play generated clips through gtk::MediaFile and report what ran
// ---------------------------------------------------------------------------

/// Every element added to any bin while probing (from "element-added").
static ADDED: Mutex<Vec<gst::Element>> = Mutex::new(Vec::new());

unsafe extern "C" fn element_added_hook(
    _hint: *mut glib::gobject_ffi::GSignalInvocationHint,
    n_values: u32,
    values: *const glib::gobject_ffi::GValue,
    _data: glib::ffi::gpointer,
) -> glib::ffi::gboolean {
    // GstBin::element-added emits (bin, element).
    if n_values >= 2 {
        let value = &*(values.add(1) as *const glib::Value);
        if let (Ok(element), Ok(mut added)) = (value.get::<gst::Element>(), ADDED.lock()) {
            added.push(element);
        }
    }
    glib::ffi::GTRUE
}

/// (name, ffmpeg lavfi size, container, encoder arguments)
const SAMPLES: &[(&str, &str, &str, &[&str])] = &[
    (
        "h264-1080p30",
        "1920x1080",
        "mp4",
        &["-c:v", "libx264", "-preset", "veryfast"],
    ),
    (
        "h264-2160p30",
        "3840x2160",
        "mp4",
        &["-c:v", "libx264", "-preset", "veryfast"],
    ),
    (
        "hevc-1080p30",
        "1920x1080",
        "mp4",
        &[
            "-c:v",
            "libx265",
            "-preset",
            "ultrafast",
            "-tag:v",
            "hvc1",
            "-x265-params",
            "log-level=error",
        ],
    ),
    (
        "vp9-1080p30",
        "1920x1080",
        "webm",
        &[
            "-c:v",
            "libvpx-vp9",
            "-deadline",
            "realtime",
            "-cpu-used",
            "8",
            "-b:v",
            "4M",
        ],
    ),
    (
        "av1-1080p30",
        "1920x1080",
        "mp4",
        &["-c:v", "libsvtav1", "-preset", "10"],
    ),
];

struct Run {
    decoder: String,
    decoder_out: String,
    sink_in: String,
    texture: String,
    frames: u64,
    cpu_per_second: f64,
    error: Option<String>,
}

/// utime + stime ticks from a `/proc/<pid>/stat` line.
fn cpu_ticks(stat: &str) -> Option<u64> {
    // Fields after "(comm)" start at field 3 (state); utime/stime are 14/15.
    let mut fields = stat.rsplit_once(')')?.1.split_whitespace().skip(11);
    Some(fields.next()?.parse::<u64>().ok()? + fields.next()?.parse::<u64>().ok()?)
}

fn process_cpu_seconds() -> f64 {
    // shortcut: assumes USER_HZ = 100 (the Linux ABI on x86/ARM); use sysconf if that ever changes.
    std::fs::read_to_string("/proc/self/stat")
        .ok()
        .and_then(|stat| cpu_ticks(&stat))
        .map_or(0.0, |ticks| ticks as f64 / 100.0)
}

fn memory_of(caps: Option<gst::Caps>) -> String {
    let Some(caps) = caps else {
        return "-".into();
    };
    let feature = caps
        .features(0)
        .and_then(|features| features.iter().next().map(|f| f.to_string()));
    match feature.as_deref().map(|f| f.trim_start_matches("memory:")) {
        None | Some("SystemMemory") => "system".into(),
        Some(other) => other.into(),
    }
}

fn play(path: &Path) -> Run {
    if let Ok(mut added) = ADDED.lock() {
        added.clear();
    }
    let cpu_before = process_cpu_seconds();
    let media = crate::utils::new_silent_media_file(path);
    let frames = std::rc::Rc::new(std::cell::Cell::new(0u64));
    let counter = frames.clone();
    media.connect_invalidate_contents(move |_| counter.set(counter.get() + 1));
    // Wake the loop regularly so the deadline is honoured even if nothing happens.
    let tick = glib::timeout_add_local(Duration::from_millis(100), || glib::ControlFlow::Continue);
    let deadline = Instant::now() + Duration::from_secs(30);
    let context = glib::MainContext::default();
    media.play();
    while !media.is_ended() && media.error().is_none() && Instant::now() < deadline {
        context.iteration(true);
    }
    tick.remove();
    let cpu = process_cpu_seconds() - cpu_before;
    let seconds = match media.duration() {
        micros if micros > 0 => micros as f64 / 1_000_000.0,
        _ => 5.0,
    };

    let added = ADDED
        .lock()
        .map(|mut added| std::mem::take(&mut *added))
        .unwrap_or_default();
    let factory_name = |e: &gst::Element| {
        e.factory()
            .map(|f| f.name().to_string())
            .unwrap_or_default()
    };
    let (active, failed): (Vec<&gst::Element>, Vec<&gst::Element>) = added
        .iter()
        .filter(|e| {
            e.factory().is_some_and(|f| {
                f.has_type(gst::ElementFactoryType::DECODER | gst::ElementFactoryType::MEDIA_VIDEO)
            })
        })
        .partition(|e| e.parent().is_some());
    let mut decoder = active
        .iter()
        .map(|e| factory_name(e))
        .collect::<Vec<_>>()
        .join("+");
    if !failed.is_empty() {
        let tried = failed
            .iter()
            .map(|e| factory_name(e))
            .collect::<Vec<_>>()
            .join(",");
        decoder = format!("{decoder} (failed: {tried})");
    }
    let decoder_out = memory_of(
        active
            .first()
            .and_then(|e| e.static_pad("src"))
            .and_then(|p| p.current_caps()),
    );
    let sink = added.iter().find(|e| e.type_().name() == "GtkGstSink");
    let sink_in = memory_of(
        sink.and_then(|e| e.static_pad("sink"))
            .and_then(|p| p.current_caps()),
    );
    let texture = media
        .current_image()
        .downcast::<gdk::Texture>()
        .map(|t| t.type_().name().to_string())
        .unwrap_or_else(|_| "-".into());
    let run = Run {
        decoder: if decoder.is_empty() {
            "-".into()
        } else {
            decoder
        },
        decoder_out,
        sink_in,
        texture,
        frames: frames.get(),
        cpu_per_second: cpu / seconds,
        error: media.error().map(|e| e.message().to_string()),
    };
    media.pause();
    drop(media);
    drop(added);
    run
}

fn generate_samples(dir: &Path) -> Vec<(&'static str, std::path::PathBuf)> {
    let mut samples = Vec::new();
    for (name, size, container, codec) in SAMPLES {
        let path = dir.join(format!("{name}.{container}"));
        let ok = path.exists()
            || std::process::Command::new("ffmpeg")
                .args([
                    "-nostdin",
                    "-hide_banner",
                    "-loglevel",
                    "error",
                    "-y",
                    "-f",
                    "lavfi",
                    "-i",
                ])
                .arg(format!("testsrc2=size={size}:rate=30:duration=5"))
                .args(["-pix_fmt", "yuv420p"])
                .args(*codec)
                .arg(&path)
                .stdin(std::process::Stdio::null())
                .status()
                .is_ok_and(|status| status.success());
        if ok {
            samples.push((*name, path));
        } else {
            println!(
                "hw-probe: skipping {name}: ffmpeg could not encode it ({})",
                codec[1]
            );
        }
    }
    samples
}

/// `--hw-probe`: plays H.264/HEVC/VP9/AV1 clips with the registry's default
/// ranks and then with [`apply`]'s ranks, reporting decoder, memory path,
/// frames and process CPU. Never maps a window.
pub(crate) fn run_probe() -> i32 {
    if let Err(error) = gst::init() {
        eprintln!("hw-probe: GStreamer init failed: {error}");
        return 1;
    }
    // Ensure GstBin's class (and its signals) exist before looking one up.
    drop(gst::Bin::new());
    let Some(signal) = glib::subclass::SignalId::lookup("element-added", gst::Bin::static_type())
    else {
        eprintln!("hw-probe: GstBin::element-added not found");
        return 1;
    };
    // SAFETY: the hook only reads its arguments and lives for the whole process.
    unsafe {
        glib::gobject_ffi::g_signal_add_emission_hook(
            signal.into_glib(),
            0,
            Some(element_added_hook),
            std::ptr::null_mut(),
            None,
        );
    }

    // Only the app's private temp directory: a shared one could hold planted files.
    let Some(dir) = crate::TEMP_DIR.get().map(|temp| temp.join("hw-probe")) else {
        eprintln!("hw-probe: no private temp directory");
        return 1;
    };
    if let Err(error) = std::fs::create_dir_all(&dir) {
        eprintln!("hw-probe: cannot create {}: {error}", dir.display());
        return 1;
    }
    println!(
        "hw-probe: GStreamer {}, GTK {}.{}.{}, GSK_RENDERER={}, LIBVA_DRIVER_NAME={}",
        gst::version_string(),
        gtk::major_version(),
        gtk::minor_version(),
        gtk::micro_version(),
        std::env::var("GSK_RENDERER").unwrap_or_else(|_| "(unset)".into()),
        std::env::var("LIBVA_DRIVER_NAME").unwrap_or_else(|_| "(unset)".into()),
    );
    let samples = generate_samples(&dir);
    if samples.is_empty() {
        eprintln!("hw-probe: no samples (is ffmpeg installed?)");
        return 1;
    }

    let enabled = setting_enabled();
    // The first pass measures GStreamer's stock ranks: opening its samples must not rank the
    // decoders (`ensure_applied`); the second pass applies the user's ranks itself.
    RANKING_TAKEN.store(true, std::sync::atomic::Ordering::SeqCst);
    let mut results = Vec::new();
    for pass in ["default", "messenger"] {
        if pass == "messenger" {
            let started = Instant::now();
            let selection = apply(enabled);
            println!(
                "hw-probe: GTK GL {:?} -> {} (setting {SETTING_KEY}={enabled}); apply took {} ms",
                selection.gl,
                selection.family.map_or("software", Family::label),
                started.elapsed().as_millis()
            );
            for (name, old, new) in &selection.changes {
                println!("hw-probe:   rank {name}: {old} -> {new}");
            }
        }
        for (name, path) in &samples {
            results.push((pass, *name, play(path)));
        }
    }

    println!(
        "{:<10} {:<13} {:<26} {:<8} {:<9} {:<17} {:>6} {:>8}",
        "ranks", "sample", "decoder", "dec-out", "sink-in", "texture", "frames", "cpu-s/s"
    );
    for (pass, name, run) in &results {
        println!(
            "{:<10} {:<13} {:<26} {:<8} {:<9} {:<17} {:>6} {:>8.3}{}",
            pass,
            name,
            run.decoder,
            run.decoder_out,
            run.sink_in,
            run.texture,
            run.frames,
            run.cpu_per_second,
            run.error
                .as_ref()
                .map(|e| format!("  ERROR: {e}"))
                .unwrap_or_default()
        );
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decoder(name: &str, plugin: &str, rank: i32) -> Decoder {
        Decoder {
            name: name.into(),
            plugin: plugin.into(),
            rank,
        }
    }

    /// Stock GStreamer 1.28 ranks on a dual-GPU desktop (NVIDIA + Intel VA-API).
    fn stock() -> Vec<Decoder> {
        vec![
            decoder("avdec_h264", "libav", 256),
            decoder("nvh264dec", "nvcodec", 257),
            decoder("vah264dec", "va", 257),
            decoder("vp9dec", "vpx", 256),
            decoder("nvvp9dec", "nvcodec", 256),
            decoder("vavp9dec", "va", 257),
            decoder("vp9alphadecodebin", "codecalpha", 266),
            decoder("vavp9alphadecodebin", "va", 267),
            decoder("varenderD129h264dec", "va", 0),
        ]
    }

    /// The decoder autoplugging picks for `codec` after `plan`: plain decoders
    /// accept alpha VP9 too (their templates do), alpha bins only alpha VP9.
    fn winner(plan: &[(String, i32)], codec: &str) -> String {
        let mut candidates: Vec<(i32, String)> = stock()
            .into_iter()
            .filter(|d| match codec {
                "h264" => d.name.contains("h264"),
                "vp9" => d.name.contains("vp9") && !d.name.contains("alpha"),
                _ => d.name.contains("vp9"),
            })
            .map(|d| {
                let rank = plan
                    .iter()
                    .find(|(n, _)| *n == d.name)
                    .map_or(d.rank, |(_, r)| *r);
                (rank, d.name)
            })
            .filter(|(rank, _)| *rank >= MARGINAL)
            .collect();
        candidates.sort_by(|a, b| autoplug_order((a.0, &a.1), (b.0, &b.1)));
        candidates[0].1.clone()
    }

    #[test]
    fn gl_strings_map_to_decoder_families() {
        let cases = [
            (
                "NVIDIA Corporation",
                "NVIDIA GeForce RTX 4070 Ti SUPER/PCIe/SSE2",
                Some(Family::Nvcodec),
            ),
            (
                "Intel",
                "Mesa Intel(R) Arc(tm) B580 Graphics (BMG G21)",
                Some(Family::Va),
            ),
            (
                "AMD",
                "AMD Radeon RX 7800 XT (radeonsi, navi32, LLVM 19.1.1)",
                Some(Family::Va),
            ),
            (
                "X.Org",
                "AMD Radeon RX 580 Series (polaris10, LLVM 15.0.7)",
                Some(Family::Va),
            ),
            ("Mesa", "llvmpipe (LLVM 20.1.2, 256 bits)", None),
            (
                "Mesa",
                "zink Vulkan 1.4(llvmpipe (LLVM 20.1.2, 256 bits) (MESA_LLVMPIPE))",
                None,
            ),
            ("Mesa", "NV194", None),
            ("", "", None),
        ];
        for (vendor, renderer, family) in cases {
            assert_eq!(
                family_for_gl(vendor, renderer),
                family,
                "{vendor} / {renderer}"
            );
        }
    }

    #[test]
    fn stock_ranks_ignore_which_gpu_renders() {
        // Stock order: H.264 goes to NVDEC by name, VP9 to VA by rank, whatever GTK uses.
        assert_eq!(winner(&[], "h264"), "nvh264dec");
        assert_eq!(winner(&[], "vp9"), "vavp9dec");
    }

    #[test]
    fn nvidia_plan_prefers_nvdec_and_keeps_alpha_bins_on_top() {
        let plan = rank_plan(&stock(), Some(Family::Nvcodec));
        assert_eq!(winner(&plan, "h264"), "nvh264dec");
        assert_eq!(winner(&plan, "vp9"), "nvvp9dec");
        assert_eq!(winner(&plan, "vp9-alpha"), "vp9alphadecodebin");
        // The mismatched family falls below software but stays usable; NONE stays NONE.
        assert!(plan.contains(&("vah264dec".into(), MARGINAL)));
        assert!(plan.contains(&("vavp9alphadecodebin".into(), MARGINAL)));
        assert!(plan.contains(&("varenderD129h264dec".into(), 0)));
        assert!(
            !plan.iter().any(|(name, _)| name == "avdec_h264"),
            "software is untouched"
        );
    }

    #[test]
    fn va_plan_prefers_va_including_its_alpha_bin() {
        let plan = rank_plan(&stock(), Some(Family::Va));
        assert_eq!(winner(&plan, "h264"), "vah264dec");
        assert_eq!(winner(&plan, "vp9"), "vavp9dec");
        assert_eq!(winner(&plan, "vp9-alpha"), "vavp9alphadecodebin");
        assert!(plan.contains(&("nvh264dec".into(), MARGINAL)));
    }

    #[test]
    fn no_family_means_software_everywhere() {
        let plan = rank_plan(&stock(), None);
        assert_eq!(winner(&plan, "h264"), "avdec_h264");
        assert_eq!(winner(&plan, "vp9"), "vp9dec");
        assert_eq!(winner(&plan, "vp9-alpha"), "vp9alphadecodebin");
    }

    #[test]
    fn proc_stat_cpu_ticks() {
        let stat =
            "4242 (apsis messenger) S 1 4242 4242 0 -1 4194560 1234 0 5 0 731 89 0 0 20 0 18 0 99 0";
        assert_eq!(cpu_ticks(stat), Some(820));
        assert_eq!(cpu_ticks("garbage"), None);
    }
    #[test]
    fn unidentified_gpu_keeps_stock_ranks() {
        let gl = |vendor: &str, renderer: &str| (vendor.to_string(), renderer.to_string());
        assert!(keeps_stock_ranks(true, None));
        assert!(keeps_stock_ranks(true, Some(&gl("Mesa", "NV194"))));
        assert!(!keeps_stock_ranks(true, Some(&gl("Mesa", "llvmpipe (LLVM 20.1, 256 bits)"))));
        assert!(!keeps_stock_ranks(true, Some(&gl("NVIDIA Corporation", "RTX 4070/PCIe/SSE2"))));
        assert!(!keeps_stock_ranks(false, None));
    }
}
