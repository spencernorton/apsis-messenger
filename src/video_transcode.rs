//! Optional "send smaller" video compression using the best working H.264
//! encoder on this machine (NVENC, VA-API, Quick Sync, else libx264).
//!
//! Everything here is blocking and GTK-free: call it from `gio::spawn_blocking`.
//! ffmpeg is always spawned with separate argv entries (never a shell).

use std::ffi::OsString;
use std::io::BufRead;
use std::io::Read;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Stdio;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::sync::Arc;
use std::sync::OnceLock;
use std::time::Duration;

const MAX_FPS: f64 = 60.0;
const AUDIO_KBPS: u64 = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Preset {
    Original,
    P1080,
    P720,
    P480,
}

impl Preset {
    pub(crate) const ALL: [Preset; 4] = [Preset::Original, Preset::P1080, Preset::P720, Preset::P480];

    /// Target length of the shorter side; `None` for `Original`.
    fn short_side(self) -> Option<i32> {
        match self {
            Preset::Original => None,
            Preset::P1080 => Some(1080),
            Preset::P720 => Some(720),
            Preset::P480 => Some(480),
        }
    }

    /// Video bitrate target in kbit/s.
    fn video_kbps(self) -> u64 {
        match self {
            Preset::Original | Preset::P1080 => 5000,
            Preset::P720 => 2500,
            Preset::P480 => 1000,
        }
    }

    /// Offered only when it does not upscale the source.
    pub(crate) fn applies_to(self, info: &SourceInfo) -> bool {
        self.short_side()
            .is_some_and(|s| info.width.min(info.height) >= s)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SourceInfo {
    /// Displayed size (rotation applied).
    pub width: i32,
    pub height: i32,
    pub fps: f64,
    pub duration: f64,
}

/// Target size for `preset`: aspect kept, never upscaled, both sides even.
pub(crate) fn target_dims(width: i32, height: i32, preset: Preset) -> Option<(i32, i32)> {
    let side = preset.short_side()?;
    let short = width.min(height);
    if short <= 0 {
        return None;
    }
    let scale = (f64::from(side) / f64::from(short)).min(1.0);
    let even = |v: i32| ((f64::from(v) * scale).round() as i32 & -2).max(2);
    Some((even(width), even(height)))
}

/// Rough output size, shown before compressing.
pub(crate) fn estimate_bytes(info: &SourceInfo, preset: Preset) -> Option<u64> {
    preset.short_side()?;
    Some(((preset.video_kbps() + AUDIO_KBPS) as f64 * 125.0 * info.duration.max(0.0)) as u64)
}

/// Up-front rule: the preset applies and its size cap is at least 20 % below the source.
pub(crate) fn worth_compressing(info: &SourceInfo, source_bytes: u64, preset: Preset) -> bool {
    preset.applies_to(info)
        && estimate_bytes(info, preset)
            .is_some_and(|est| est > 0 && u128::from(est) * 5 <= u128::from(source_bytes) * 4)
}

/// True when a known-size clip could be compressed to a preset but none would save enough.
pub(crate) fn already_compact(info: &SourceInfo, source_bytes: u64) -> bool {
    source_bytes > 0
        && Preset::ALL.into_iter().any(|p| p != Preset::Original && p.applies_to(info))
        && !Preset::ALL.into_iter().any(|p| worth_compressing(info, source_bytes, p))
}

/// A compressed file is only worth sending when it is smaller.
pub(crate) fn keep_compressed(original_len: u64, compressed_len: u64) -> bool {
    compressed_len > 0 && compressed_len < original_len
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Backend {
    Nvenc,
    Vaapi,
    Qsv,
    Software,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Encoder {
    pub backend: Backend,
    /// DRM render node for VA-API / QSV.
    node: Option<PathBuf>,
}

impl Encoder {
    fn new(backend: Backend, node: Option<PathBuf>) -> Self {
        Self { backend, node }
    }

    pub(crate) fn label(&self) -> &'static str {
        match self.backend {
            Backend::Nvenc => "NVENC",
            Backend::Vaapi => "VA-API",
            Backend::Qsv => "Quick Sync",
            Backend::Software => "Software",
        }
    }

    pub(crate) fn is_hardware(&self) -> bool {
        self.backend != Backend::Software
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new("ffmpeg");
        // The session may export a decode-only or wrong-GPU driver; let libva
        // pick the driver that belongs to this render node.
        cmd.env_remove("LIBVA_DRIVER_NAME")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        crate::media_probe::die_with_parent(&mut cmd);
        cmd
    }
}

/// What to encode: output size, frame-rate cap, bitrate.
#[derive(Debug, Clone, PartialEq)]
struct Spec {
    scale: Option<(i32, i32)>,
    fps_cap: Option<u32>,
    kbps: u64,
}

fn plan(info: &SourceInfo, preset: Preset) -> Option<Spec> {
    let (w, h) = target_dims(info.width, info.height, preset)?;
    Some(Spec {
        scale: ((w, h) != (info.width, info.height)).then_some((w, h)),
        fps_cap: (info.fps > MAX_FPS + 0.5).then_some(MAX_FPS as u32),
        kbps: preset.video_kbps(),
    })
}

fn os(s: &str) -> OsString {
    OsString::from(s)
}

fn base_args(enc: &Encoder) -> Vec<OsString> {
    let mut a: Vec<OsString> = ["-nostdin", "-hide_banner", "-v", "error", "-nostats"]
        .iter()
        .map(|s| os(s))
        .collect();
    let node = enc.node.as_deref().map(Path::as_os_str);
    match (enc.backend, node) {
        (Backend::Vaapi, Some(node)) => {
            let mut dev = os("vaapi=va:");
            dev.push(node);
            a.extend([os("-init_hw_device"), dev, os("-filter_hw_device"), os("va")]);
        }
        (Backend::Qsv, Some(node)) => {
            let mut dev = os("vaapi=va:");
            dev.push(node);
            a.extend([
                os("-init_hw_device"),
                dev,
                os("-init_hw_device"),
                os("qsv=qs@va"),
                os("-filter_hw_device"),
                os("qs"),
            ]);
        }
        _ => {}
    }
    a
}

fn video_args(enc: &Encoder, spec: &Spec) -> Vec<OsString> {
    let mut chain: Vec<String> = Vec::new();
    if let Some((w, h)) = spec.scale {
        chain.push(format!("scale={w}:{h}:flags=bicubic"));
    }
    if let Some(fps) = spec.fps_cap {
        chain.push(format!("fps={fps}"));
    }
    let (codec, extra): (&str, Vec<String>) = match enc.backend {
        Backend::Software => {
            chain.push("format=yuv420p".into());
            ("libx264", vec!["-preset".into(), "veryfast".into(), "-crf".into(), "23".into()])
        }
        Backend::Nvenc => {
            chain.push("format=yuv420p".into());
            ("h264_nvenc", vec!["-preset".into(), "p4".into(), "-rc".into(), "vbr".into(), "-cq".into(), "25".into()])
        }
        Backend::Vaapi => {
            chain.push("format=nv12".into());
            chain.push("hwupload".into());
            ("h264_vaapi", vec![])
        }
        Backend::Qsv => {
            chain.push("format=nv12".into());
            chain.push("hwupload=extra_hw_frames=64".into());
            ("h264_qsv", vec![])
        }
    };
    let mut a: Vec<String> = vec!["-vf".into(), chain.join(","), "-c:v".into(), codec.into()];
    a.extend(extra);
    let k = spec.kbps;
    // Software and NVENC aim at a quality under the cap. VA-API and QSV need a target; b:v equal to maxrate makes
    // FFmpeg pick CBR, so the target sits at four fifths of the cap to stay VBR.
    if matches!(enc.backend, Backend::Vaapi | Backend::Qsv) {
        a.extend(["-b:v".into(), format!("{}k", k * 4 / 5)]);
    } else if enc.backend == Backend::Nvenc {
        a.extend(["-b:v".into(), format!("{k}k")]);
    }
    a.extend([
        "-maxrate".into(),
        format!("{k}k"),
        "-bufsize".into(),
        format!("{}k", k * 2),
    ]);
    a.into_iter().map(OsString::from).collect()
}

fn transcode_args(enc: &Encoder, input: &Path, output: &Path, spec: &Spec) -> Vec<OsString> {
    let mut a = base_args(enc);
    a.extend([
        os("-y"),
        os("-protocol_whitelist"),
        os("file"),
        os("-i"),
        crate::media_probe::ffmpeg_file_arg(input),
    ]);
    a.extend(["-map", "0:v:0", "-map", "0:a:0?", "-sn", "-dn"].iter().map(|s| os(s)));
    a.extend(video_args(enc, spec));
    a.extend(
        ["-c:a", "aac", "-b:a", "128k", "-movflags", "+faststart", "-progress", "pipe:1"]
            .iter()
            .map(|s| os(s)),
    );
    a.push(output.as_os_str().to_owned());
    a
}

fn test_encode_args(enc: &Encoder) -> Vec<OsString> {
    let mut a = base_args(enc);
    a.extend(
        ["-f", "lavfi", "-i", "testsrc=size=640x360:rate=15:duration=1"]
            .iter()
            .map(|s| os(s)),
    );
    let spec = Spec { scale: None, fps_cap: None, kbps: 1000 };
    a.extend(video_args(enc, &spec));
    a.extend(["-frames:v", "5", "-f", "null", "-"].iter().map(|s| os(s)));
    a
}

fn test_encode(enc: &Encoder) -> bool {
    let mut cmd = enc.command();
    cmd.args(test_encode_args(enc));
    let Ok(mut child) = cmd.spawn() else {
        return false;
    };
    // A wedged driver must not hang detection: five frames take well under a second.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

/// Sent copies have to outlive the send window, because TDLib uploads from the
/// path. They are removed here a day later, or with the temp directory on exit.
fn remove_stale_outputs(out_dir: &Path) {
    let day = Duration::from_secs(24 * 60 * 60);
    for entry in std::fs::read_dir(out_dir).into_iter().flatten().flatten() {
        let name = entry.file_name();
        let ours = name.to_str().is_some_and(|n| n.starts_with("compressed_") && n.ends_with(".mp4"));
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .is_ok_and(|at| at.elapsed().is_ok_and(|age| age > day));
        if ours && old {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

fn render_nodes() -> Vec<PathBuf> {
    let mut nodes: Vec<PathBuf> = std::fs::read_dir("/dev/dri")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("renderD"))
        .map(|e| e.path())
        .collect();
    nodes.sort();
    nodes
}

fn detect() -> Vec<Encoder> {
    let nodes = render_nodes();
    let mut candidates = vec![Encoder::new(Backend::Nvenc, None)];
    candidates.extend(nodes.iter().map(|n| Encoder::new(Backend::Vaapi, Some(n.clone()))));
    candidates.extend(nodes.iter().map(|n| Encoder::new(Backend::Qsv, Some(n.clone()))));
    candidates.push(Encoder::new(Backend::Software, None));

    // One working encoder per backend is enough; the first hit wins overall.
    let mut found: Vec<Encoder> = Vec::new();
    for c in candidates {
        if found.iter().any(|f| f.backend == c.backend) {
            continue;
        }
        if test_encode(&c) {
            found.push(c);
        }
    }
    found
}

/// Working encoders, best first (software last when present). The first call
/// runs real test encodes (about a second), so call it off the GTK thread.
pub(crate) fn available_encoders() -> &'static [Encoder] {
    static CACHE: OnceLock<Vec<Encoder>> = OnceLock::new();
    CACHE.get_or_init(detect)
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub(crate) fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

#[derive(Debug)]
pub(crate) enum Error {
    Cancelled,
    NoEncoder,
    Failed(String),
}

#[derive(Debug)]
pub(crate) enum Outcome {
    Compressed { path: PathBuf, encoder: Encoder },
    KeepOriginal,
}

/// `out_time_us=<n>` line of `-progress` output, in microseconds.
fn parse_out_time_us(line: &str) -> Option<u64> {
    line.trim().strip_prefix("out_time_us=")?.parse().ok()
}

pub(crate) fn progress_fraction(out_time_us: u64, duration: f64) -> f64 {
    if duration <= 0.0 {
        return 0.0;
    }
    (out_time_us as f64 / 1e6 / duration).clamp(0.0, 1.0)
}

static ENCODES_STARTED: AtomicU64 = AtomicU64::new(0);

/// Number of transcode processes started so far (QA checks that none ran).
#[cfg(feature = "qa")]
pub(crate) fn encodes_started() -> u64 {
    ENCODES_STARTED.load(Ordering::Relaxed)
}

fn run_ffmpeg(
    enc: &Encoder,
    input: &Path,
    output: &Path,
    spec: &Spec,
    duration: f64,
    cancel: &Cancel,
    progress: &mut dyn FnMut(f64),
) -> Result<(), Error> {
    ENCODES_STARTED.fetch_add(1, Ordering::Relaxed);
    let mut cmd = enc.command();
    cmd.args(transcode_args(enc, input, output, spec))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| Error::Failed(format!("ffmpeg: {e}")))?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let (tx, rx) = mpsc::channel::<String>();
    let out_thread = std::thread::spawn(move || {
        if let Some(out) = stdout {
            for line in std::io::BufReader::new(out).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        }
    });
    // Keep reading after the first 16 KiB: a full pipe would stall ffmpeg.
    let err_thread = std::thread::spawn(move || {
        let mut tail: Vec<u8> = Vec::new();
        if let Some(mut err) = stderr {
            let mut buf = [0u8; 4096];
            while let Ok(n) = err.read(&mut buf) {
                if n == 0 {
                    break;
                }
                tail.extend_from_slice(&buf[..n]);
                if tail.len() > 16 * 1024 {
                    tail.drain(..tail.len() - 8 * 1024);
                }
            }
        }
        String::from_utf8_lossy(&tail).into_owned()
    });

    // A wedged encoder must not hold the send flow forever.
    let deadline = std::time::Instant::now()
        + Duration::from_secs_f64((duration.max(1.0) * 8.0).clamp(300.0, 4.0 * 3600.0));
    let mut cancelled = false;
    let mut timed_out = false;
    loop {
        if cancel.is_cancelled() {
            cancelled = true;
            let _ = child.kill();
            break;
        }
        if std::time::Instant::now() >= deadline {
            timed_out = true;
            let _ = child.kill();
            break;
        }
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(line) => {
                if let Some(us) = parse_out_time_us(&line) {
                    progress(progress_fraction(us, duration));
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    let status = child.wait();
    let _ = out_thread.join();
    let err_text = err_thread.join().unwrap_or_default();

    if cancelled {
        let _ = std::fs::remove_file(output);
        return Err(Error::Cancelled);
    }
    if timed_out {
        let _ = std::fs::remove_file(output);
        return Err(Error::Failed("ffmpeg timed out".to_string()));
    }
    match status {
        Ok(s) if s.success() => Ok(()),
        other => {
            let _ = std::fs::remove_file(output);
            let tail: String = err_text.lines().rev().take(3).collect::<Vec<_>>().join(" | ");
            Err(Error::Failed(format!("ffmpeg {other:?}: {tail}")))
        }
    }
}

/// Compresses `input` into `out_dir` (a private directory). A hardware failure
/// is retried once with the software encoder. Blocking; `progress` gets 0..1.
pub(crate) fn compress(
    input: &Path,
    out_dir: &Path,
    info: &SourceInfo,
    preset: Preset,
    cancel: &Cancel,
    mut progress: impl FnMut(f64),
) -> Result<Outcome, Error> {
    let original = std::fs::metadata(input).map(|m| m.len()).unwrap_or(0);
    let Some(spec) = plan(info, preset).filter(|_| worth_compressing(info, original, preset)) else {
        return Ok(Outcome::KeepOriginal);
    };
    let encoders = available_encoders();
    let first = encoders.first().ok_or(Error::NoEncoder)?;
    remove_stale_outputs(out_dir);

    static SEQ: AtomicU64 = AtomicU64::new(0);
    let output = out_dir.join(format!(
        "compressed_{}_{}.mp4",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));

    let mut used = first;
    let mut result = run_ffmpeg(first, input, &output, &spec, info.duration, cancel, &mut progress);
    if let Err(Error::Failed(msg)) = &result {
        if let Some(sw) = encoders.iter().find(|e| !e.is_hardware()).filter(|_| first.is_hardware()) {
            log::warn!("{} encode failed, retrying in software: {msg}", first.label());
            progress(0.0);
            used = sw;
            result = run_ffmpeg(sw, input, &output, &spec, info.duration, cancel, &mut progress);
        }
    }
    result?;

    let compressed = std::fs::metadata(&output).map(|m| m.len()).unwrap_or(0);
    if !keep_compressed(original, compressed) {
        let _ = std::fs::remove_file(&output);
        return Ok(Outcome::KeepOriginal);
    }
    crate::utils::set_file_mode(&output, 0o600);
    Ok(Outcome::Compressed { path: output, encoder: used.clone() })
}

fn parse_rate(s: &str) -> Option<f64> {
    match s.split_once('/') {
        Some((n, d)) => {
            let (n, d) = (n.parse::<f64>().ok()?, d.parse::<f64>().ok()?);
            (d > 0.0).then_some(n / d)
        }
        None => s.parse().ok(),
    }
}

fn parse_probe(value: &serde_json::Value) -> Option<SourceInfo> {
    let stream = value.get("streams")?.as_array()?.first()?;
    let int = |k: &str| stream.get(k).and_then(serde_json::Value::as_i64).map(|v| v as i32);
    let (mut width, mut height) = (int("width")?, int("height")?);
    let rotation = stream
        .get("side_data_list")
        .and_then(|l| l.as_array())
        .and_then(|l| l.iter().find_map(|d| d.get("rotation")?.as_f64()))
        .or_else(|| stream.get("tags")?.get("rotate")?.as_str()?.parse().ok())
        .unwrap_or(0.0);
    if (rotation.abs().round() as i64) % 180 == 90 {
        std::mem::swap(&mut width, &mut height);
    }
    let text = |v: Option<&serde_json::Value>| -> Option<f64> { v?.as_str()?.parse().ok() };
    let duration = text(stream.get("duration")).or_else(|| text(value.get("format")?.get("duration")))
        .unwrap_or(0.0);
    let fps = stream
        .get("r_frame_rate")
        .and_then(|r| r.as_str())
        .and_then(parse_rate)
        .unwrap_or(30.0);
    (width > 0 && height > 0).then_some(SourceInfo { width, height, fps, duration })
}

/// Displayed size, frame rate and duration (0 when the file does not say) of the first video
/// stream.
/// `formats` names the only demuxers a file of remote origin may use.
pub(crate) fn probe_source(path: &Path, formats: Option<&str>) -> Option<SourceInfo> {
    let mut cmd = Command::new("ffprobe");
    cmd.args(["-v", "quiet", "-protocol_whitelist", "file"])
        .args(crate::media_probe::format_whitelist_args(formats))
        .args([
        "-select_streams",
        "v:0",
        "-show_entries",
        "stream=width,height,r_frame_rate,duration:stream_side_data=rotation:stream_tags=rotate:format=duration",
        "-of",
        "json",
        "-i",
    ])
    .arg(crate::media_probe::ffmpeg_file_arg(path));
    let stdout = crate::media_probe::run_bounded(cmd, Duration::from_secs(20), 1024 * 1024)?;
    parse_probe(&serde_json::from_slice(&stdout).ok()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(w: i32, h: i32) -> SourceInfo {
        SourceInfo { width: w, height: h, fps: 30.0, duration: 20.0 }
    }

    fn strs(args: &[OsString]) -> Vec<String> {
        args.iter().map(|a| a.to_string_lossy().into_owned()).collect()
    }

    fn has_seq(args: &[String], seq: &[&str]) -> bool {
        args.windows(seq.len()).any(|w| w.iter().zip(seq).all(|(a, b)| a == b))
    }

    #[test]
    fn dims_landscape_portrait_never_upscale_and_even() {
        assert_eq!(target_dims(3840, 2160, Preset::P1080), Some((1920, 1080)));
        assert_eq!(target_dims(3840, 2160, Preset::P720), Some((1280, 720)));
        assert_eq!(target_dims(1080, 1920, Preset::P720), Some((720, 1280)));
        assert_eq!(target_dims(1280, 720, Preset::P1080), Some((1280, 720)));
        assert_eq!(target_dims(640, 360, Preset::P720), Some((640, 360)));
        assert_eq!(target_dims(1280, 720, Preset::Original), None);
        // 4:3 and odd-ish ratios stay even.
        let (w, h) = target_dims(1000, 563, Preset::P480).expect("dims");
        assert!(w % 2 == 0 && h % 2 == 0 && w <= 1000 && h <= 563, "{w}x{h}");
        let (w, h) = target_dims(1919, 1079, Preset::P1080).expect("dims");
        assert!(w % 2 == 0 && h % 2 == 0 && w <= 1919 && h <= 1079, "{w}x{h}");
    }

    #[test]
    fn presets_that_upscale_are_hidden() {
        let i = info(1280, 720);
        assert!(!Preset::P1080.applies_to(&i));
        assert!(Preset::P720.applies_to(&i));
        assert!(Preset::P480.applies_to(&i));
        assert!(!Preset::Original.applies_to(&i));
        assert!(!Preset::P480.applies_to(&info(640, 360)));
    }

    #[test]
    fn plan_caps_fps_and_skips_noop_scale() {
        let mut i = info(1920, 1080);
        i.fps = 120.0;
        let s = plan(&i, Preset::P1080).expect("plan");
        assert_eq!(s.scale, None);
        assert_eq!(s.fps_cap, Some(60));
        i.fps = 59.94;
        assert_eq!(plan(&i, Preset::P720).expect("plan").fps_cap, None);
        assert!(plan(&i, Preset::Original).is_none());
    }

    #[test]
    fn argv_per_encoder() {
        let spec = Spec { scale: Some((1280, 720)), fps_cap: Some(60), kbps: 2500 };
        let input = Path::new("/tmp/in put; rm -rf.mp4");
        let output = Path::new("/tmp/out.mp4");
        let render = |b, n: Option<&str>| {
            strs(&transcode_args(&Encoder::new(b, n.map(PathBuf::from)), input, output, &spec))
        };

        let sw = render(Backend::Software, None);
        assert!(has_seq(&sw, &["-i", "file:/tmp/in put; rm -rf.mp4"]), "path stays one argv entry, as a file");
        assert!(has_seq(&sw, &["-c:v", "libx264"]) && has_seq(&sw, &["-crf", "23"]));
        assert!(has_seq(&sw, &["-vf", "scale=1280:720:flags=bicubic,fps=60,format=yuv420p"]));
        assert!(has_seq(&sw, &["-c:a", "aac"]) && has_seq(&sw, &["-movflags", "+faststart"]));
        assert!(has_seq(&sw, &["-progress", "pipe:1"]) && sw.contains(&"-nostdin".to_string()));
        assert_eq!(sw.last().map(String::as_str), Some("/tmp/out.mp4"));
        assert!(!sw.contains(&"-b:v".to_string()));

        let nv = render(Backend::Nvenc, None);
        assert!(has_seq(&nv, &["-c:v", "h264_nvenc"]) && has_seq(&nv, &["-b:v", "2500k"]));
        assert!(has_seq(&nv, &["-rc", "vbr", "-cq", "25"]));
        assert!(has_seq(&nv, &["-maxrate", "2500k", "-bufsize", "5000k"]));
        assert!(has_seq(&sw, &["-maxrate", "2500k", "-bufsize", "5000k"]));
        assert!(!nv.contains(&"-init_hw_device".to_string()));

        let va = render(Backend::Vaapi, Some("/dev/dri/renderD129"));
        assert!(has_seq(&va, &["-init_hw_device", "vaapi=va:/dev/dri/renderD129"]));
        assert!(has_seq(&va, &["-filter_hw_device", "va"]) && has_seq(&va, &["-c:v", "h264_vaapi"]));
        assert!(has_seq(&va, &["-b:v", "2000k", "-maxrate", "2500k"]), "target below the cap keeps VBR");
        assert!(va.iter().any(|a| a.ends_with("format=nv12,hwupload")));

        let qs = render(Backend::Qsv, Some("/dev/dri/renderD129"));
        assert!(has_seq(&qs, &["-init_hw_device", "qsv=qs@va"]) && has_seq(&qs, &["-c:v", "h264_qsv"]));
        assert!(has_seq(&qs, &["-filter_hw_device", "qs"]));
        assert!(has_seq(&qs, &["-b:v", "2000k", "-maxrate", "2500k"]));
    }

    #[test]
    fn test_encode_is_a_real_encode() {
        let a = strs(&test_encode_args(&Encoder::new(Backend::Nvenc, None)));
        assert!(has_seq(&a, &["-f", "lavfi"]) && has_seq(&a, &["-frames:v", "5"]));
        assert!(has_seq(&a, &["-f", "null", "-"]));
    }

    #[test]
    fn progress_parsing() {
        assert_eq!(parse_out_time_us("out_time_us=1500000"), Some(1_500_000));
        assert_eq!(parse_out_time_us("out_time_us=N/A"), None);
        assert_eq!(parse_out_time_us("frame=12"), None);
        assert_eq!(progress_fraction(5_000_000, 20.0), 0.25);
        assert_eq!(progress_fraction(99_000_000, 20.0), 1.0);
        assert_eq!(progress_fraction(1, 0.0), 0.0);
    }

    #[test]
    fn worth_compressing_needs_a_real_saving() {
        let i = info(1920, 1080); // 20 s
        let bytes = |mbit: u64| mbit * 125_000 * 20;
        let worth = |mbit: u64| {
            [Preset::P1080, Preset::P720, Preset::P480].map(|p| worth_compressing(&i, bytes(mbit), p))
        };
        assert_eq!(worth(1), [false; 3]);
        assert_eq!(worth(4), [false, true, true]);
        assert_eq!(worth(8), [true; 3]);
        assert!(!worth_compressing(&i, bytes(8), Preset::Original));
        assert!(!worth_compressing(&i, 0, Preset::P480));
        let no_duration = SourceInfo { duration: 0.0, ..i.clone() };
        assert!(!worth_compressing(&no_duration, bytes(8), Preset::P480));
        assert!(!worth_compressing(&info(1280, 720), bytes(8), Preset::P1080));
    }

    #[test]
    fn already_compact_only_for_known_size_with_an_applicable_preset() {
        let bytes = |mbit: u64| mbit * 125_000 * 20;
        assert!(already_compact(&info(1920, 1080), bytes(1)));
        assert!(!already_compact(&info(1920, 1080), bytes(8)));
        assert!(!already_compact(&info(1920, 1080), 0));
        assert!(!already_compact(&info(640, 360), bytes(25)), "no preset applies");
    }

    #[test]
    fn not_smaller_keeps_original() {
        assert!(keep_compressed(100, 99));
        assert!(!keep_compressed(100, 100));
        assert!(!keep_compressed(100, 120));
        assert!(!keep_compressed(100, 0));
    }

    #[test]
    fn probe_json_handles_rotation_and_rates() {
        let v = serde_json::json!({
            "streams": [{"width": 1920, "height": 1080, "r_frame_rate": "30000/1001",
                          "duration": "12.5", "side_data_list": [{"rotation": -90}]}],
            "format": {"duration": "12.6"}
        });
        let i = parse_probe(&v).expect("info");
        assert_eq!((i.width, i.height), (1080, 1920));
        assert!((i.fps - 29.97).abs() < 0.01 && i.duration == 12.5);
        let v = serde_json::json!({"streams": [{"width": 640, "height": 360}], "format": {"duration": "3.0"}});
        assert_eq!(parse_probe(&v).map(|i| i.duration), Some(3.0));
        // A clip recorded in a browser has no duration, but a size.
        let v = serde_json::json!({"streams": [{"width": 640, "height": 360}], "format": {}});
        assert_eq!(parse_probe(&v).map(|i| (i.width, i.duration)), Some((640, 0.0)));
        assert!(parse_probe(&serde_json::json!({"streams": []})).is_none());
    }

    fn ffmpeg_present() -> bool {
        Command::new("ffmpeg").arg("-version").output().is_ok_and(|o| o.status.success())
    }

    fn make_sample(dir: &Path) -> PathBuf {
        let p = dir.join("in.mp4");
        let ok = Command::new("ffmpeg")
            .args(["-nostdin", "-v", "error", "-y", "-f", "lavfi", "-i"])
            .arg("testsrc2=size=1280x720:rate=30:duration=2")
            .args(["-f", "lavfi", "-i", "sine=duration=2", "-c:v", "libx264", "-b:v", "6M", "-c:a", "aac", "-shortest"])
            .arg(&p)
            .status()
            .is_ok_and(|s| s.success());
        assert!(ok, "sample generation");
        p
    }

    #[test]
    fn software_encode_and_cancel_roundtrip() {
        if !ffmpeg_present() {
            return;
        }
        let tmp = crate::utils::PrivateTempDir::with_prefix("pp-vt").expect("tmp");
        let input = make_sample(tmp.path());
        let info = probe_source(&input, None).expect("probe");
        assert_eq!((info.width, info.height), (1280, 720));
        let spec = plan(&info, Preset::P480).expect("plan");
        let sw = Encoder::new(Backend::Software, None);

        let out = tmp.path().join("out.mp4");
        let mut last = -1.0;
        run_ffmpeg(&sw, &input, &out, &spec, info.duration, &Cancel::default(), &mut |f| last = f)
            .expect("encode");
        assert!(last > 0.0, "progress was reported");
        let out_info = probe_source(&out, None).expect("probe out");
        assert_eq!((out_info.width, out_info.height), (852, 480));

        let cancelled = Cancel::default();
        cancelled.cancel();
        let out2 = tmp.path().join("out2.mp4");
        let r = run_ffmpeg(&sw, &input, &out2, &spec, info.duration, &cancelled, &mut |_| {});
        assert!(matches!(r, Err(Error::Cancelled)));
        assert!(!out2.exists(), "partial file removed");
    }

    /// Manual measurement: `VT_SAMPLE=/path/in.mp4 cargo test bench -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn bench_available_encoders() {
        let Ok(sample) = std::env::var("VT_SAMPLE") else { return };
        let tmp = crate::utils::PrivateTempDir::with_prefix("pp-vt-bench").expect("tmp");
        let input = PathBuf::from(sample);
        let info = probe_source(&input, None).expect("probe");
        for preset in [Preset::P1080, Preset::P720, Preset::P480] {
            let Some(spec) = plan(&info, preset) else { continue };
            for enc in available_encoders() {
                let out = tmp.path().join(format!("{}-{preset:?}.mp4", enc.label()));
                let t = std::time::Instant::now();
                let r = run_ffmpeg(enc, &input, &out, &spec, info.duration, &Cancel::default(), &mut |_| {});
                let wall = t.elapsed().as_secs_f64();
                let size = std::fs::metadata(&out).map(|m| m.len()).unwrap_or(0);
                println!(
                    "BENCH {:<10} {preset:?} ok={} wall={wall:.2}s speed={:.1}x size={size} {:?}",
                    enc.label(), r.is_ok(), info.duration / wall, enc
                );
                if r.is_ok() {
                    println!("BENCHFILE {}", out.display());
                    std::fs::copy(&out, std::env::temp_dir().join(format!("vt-keep-{}-{preset:?}.mp4", enc.label()))).ok();
                }
            }
        }
    }
    #[test]
    fn only_old_compressed_outputs_are_swept() {
        let dir = std::env::temp_dir().join(format!("vt-sweep-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let two_days_ago = std::time::SystemTime::now() - Duration::from_secs(2 * 24 * 60 * 60);
        for (name, aged) in [
            ("compressed_1_1.mp4", true),
            ("compressed_1_2.mp4", false),
            ("holiday.mp4", true),
        ] {
            let file = std::fs::File::create(dir.join(name)).unwrap();
            if aged {
                file.set_modified(two_days_ago).unwrap();
            }
        }
        remove_stale_outputs(&dir);
        assert!(!dir.join("compressed_1_1.mp4").exists());
        assert!(dir.join("compressed_1_2.mp4").exists());
        assert!(dir.join("holiday.mp4").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
