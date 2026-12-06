// Local media probing and circular video-note recording helpers.
//! All temp files are created inside `crate::TEMP_DIR` with 0600 permissions.

use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::process::Stdio;
use std::time::Duration;
use std::time::Instant;

use crate::utils;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MediaKind {
    Photo,
    Video,
    Document,
}

pub(crate) fn classify_media_path(path: &str) -> MediaKind {
    let ext = Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "mp4" | "m4v" | "mov" | "mkv" | "webm" | "avi" | "ogv" | "3gp" => {
            return MediaKind::Video;
        }
        "jpg" | "jpeg" | "png" | "webp" | "bmp" => {
            return MediaKind::Photo;
        }
        // Formats neither TDLib nor this build can decode as a photo go as plain files rather
        // than as a broken photo.
        "tif" | "tiff" | "avif" | "heic" | "heif" => {
            return MediaKind::Document;
        }
        _ => {}
    }
    // Fallback: if GDK can decode it as a texture, treat it as a photo.
    if gtk::gdk::Texture::from_filename(path).is_ok() {
        return MediaKind::Photo;
    }
    MediaKind::Document
}

#[derive(Debug, Clone)]
pub(crate) struct VideoMetadata {
    pub duration: i32,
    pub width: i32,
    pub height: i32,
    pub thumbnail_path: Option<String>,
    pub thumbnail_width: i32,
    pub thumbnail_height: i32,
}

impl Default for VideoMetadata {
    fn default() -> Self {
        Self {
            duration: 0,
            width: 1280,
            height: 720,
            thumbnail_path: None,
            thumbnail_width: 0,
            thumbnail_height: 0,
        }
    }
}

pub(crate) fn format_duration(seconds: i32) -> String {
    let s = seconds.max(0);
    format!("{}:{:02}", s / 60, s % 60)
}

/// Creates a private (`0o600`, unpredictable name) output file in the app temp directory.
fn temp_file_path(stem_prefix: &str, extension: &str) -> Option<PathBuf> {
    utils::create_private_temp_file(stem_prefix, extension)
}

/// Makes the kernel kill `cmd`'s child when the thread that spawned it goes away, so a crash of
/// the app never leaves a camera or microphone recorder running. The signal follows the spawning
/// *thread*: spawn from a thread that outlives the child (see [`spawn_tied`]).
pub(crate) fn die_with_parent(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: only async-signal-safe calls (prctl, getppid, _exit) run between fork and exec.
    unsafe {
        let parent = libc::getpid();
        cmd.pre_exec(move || {
            if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            // The parent may already be gone: do not outlive it.
            if libc::getppid() != parent {
                libc::_exit(1);
            }
            Ok(())
        });
    }
}

/// Keeps the spawning thread of a [`spawn_tied`] child alive; drop it after the child is reaped.
pub(crate) struct ParentGuard(#[allow(dead_code)] std::sync::mpsc::Sender<()>);

/// Spawns `cmd` from a dedicated thread that stays alive until the returned guard is dropped,
/// with `PR_SET_PDEATHSIG` set. `gio::spawn_blocking` worker threads exit when idle, which would
/// kill a long-running child spawned from one of them.
pub(crate) fn spawn_tied(mut cmd: Command) -> std::io::Result<(std::process::Child, ParentGuard)> {
    let (res_tx, res_rx) = std::sync::mpsc::channel();
    let (keep_tx, keep_rx) = std::sync::mpsc::channel::<()>();
    std::thread::Builder::new()
        .name("child-parent".into())
        .spawn(move || {
            die_with_parent(&mut cmd);
            match cmd.spawn() {
                Ok(child) => {
                    let _ = res_tx.send(Ok(child));
                    // Blocks until the guard is dropped.
                    let _ = keep_rx.recv();
                }
                Err(e) => {
                    let _ = res_tx.send(Err(e));
                }
            }
        })?;
    let child = res_rx
        .recv()
        .map_err(|_| std::io::Error::other("spawner thread ended"))??;
    Ok((child, ParentGuard(keep_tx)))
}

/// Asks a child to finish cleanly (SIGINT: `gst-launch-1.0 -e` then sends EOS).
pub(crate) fn interrupt_child(child: &std::process::Child) {
    if let Ok(pid) = i32::try_from(child.id()) {
        // SAFETY: plain kill(2) on a child this process owns and has not reaped.
        unsafe {
            libc::kill(pid, libc::SIGINT);
        }
    }
}

/// Waits up to `deadline` for the child, then SIGKILLs and reaps it. `true` = it exited by itself.
pub(crate) fn wait_or_kill(child: &mut std::process::Child, deadline: Duration) -> bool {
    let end = Instant::now() + deadline;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

/// Reads `reader` to the end, keeping at most the first `cap` bytes (the rest is discarded so
/// the writer never blocks on a full pipe).
pub(crate) fn drain_capped(mut reader: impl std::io::Read, cap: usize) -> Vec<u8> {
    let mut kept = Vec::new();
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let room = cap.saturating_sub(kept.len());
                kept.extend_from_slice(&buf[..n.min(room)]);
            }
        }
    }
    kept
}

/// Runs a helper to completion within `deadline` (SIGKILL after that). stdout is captured up to
/// `max_stdout` bytes; stdout and stderr are always drained so the child cannot block on a pipe.
/// Returns `None` when it fails to spawn, times out, or exits unsuccessfully.
pub(crate) fn run_bounded(mut cmd: Command, deadline: Duration, max_stdout: usize) -> Option<Vec<u8>> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    die_with_parent(&mut cmd);
    let mut child = cmd.spawn().ok()?;
    let stdout = child.stdout.take()?;
    let stderr = child.stderr.take()?;
    let out = std::thread::spawn(move || drain_capped(stdout, max_stdout));
    let err = std::thread::spawn(move || drain_capped(stderr, 0));
    let end = Instant::now() + deadline;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                log::warn!("Media helper timed out or failed; killing it");
                let _ = child.kill();
                let _ = child.wait();
                // The drain threads end by themselves once the pipes close; a stray
                // grandchild holding them open must not hold this call up.
                return None;
            }
        }
    };
    let stdout = out.join().unwrap_or_default();
    let _ = err.join();
    status.success().then_some(stdout)
}

/// `file:` makes ffmpeg treat the argument as a local path, never as a URL or protocol.
pub(crate) fn ffmpeg_file_arg(path: impl AsRef<Path>) -> std::ffi::OsString {
    let mut arg = std::ffi::OsString::from("file:");
    arg.push(path.as_ref().as_os_str());
    arg
}

const PROBE_DEADLINE: Duration = Duration::from_secs(20);
const THUMBNAIL_DEADLINE: Duration = Duration::from_secs(30);
const REMUX_DEADLINE: Duration = Duration::from_secs(60);

/// Demuxers a downloaded GIF-repository clip (mp4/webm/gif) can legitimately need.
/// Anything else, such as HLS or concat playlists that read further local files,
/// is refused.
pub(crate) const REMOTE_MEDIA_DEMUXERS: &str = "mov,mp4,m4a,3gp,3g2,mj2,matroska,webm,gif";

/// `-format_whitelist <demuxers>` input options, empty when `formats` is `None`.
fn format_whitelist_args(formats: Option<&str>) -> Vec<String> {
    formats
        .map(|f| vec!["-format_whitelist".to_string(), f.to_string()])
        .unwrap_or_default()
}

fn probe_via_ffprobe(path: &str, formats: Option<&str>) -> Option<(i32, i32, i32)> {
    let mut cmd = Command::new("ffprobe");
    cmd.args(["-v", "quiet", "-protocol_whitelist", "file"])
        .args(format_whitelist_args(formats))
        .args([
        "-print_format",
        "json",
        "-show_streams",
        "-show_format",
        "-i",
    ])
    .arg(ffmpeg_file_arg(path));
    let stdout = run_bounded(cmd, PROBE_DEADLINE, 4 * 1024 * 1024)?;
    let value: serde_json::Value = serde_json::from_slice(&stdout).ok()?;

    let mut width = 0i32;
    let mut height = 0i32;
    let mut duration = 0i32;

    if let Some(streams) = value.get("streams").and_then(|v| v.as_array()) {
        for stream in streams {
            if stream.get("codec_type").and_then(|v| v.as_str()) == Some("video") {
                width = stream
                    .get("width")
                    .and_then(serde_json::Value::as_i64)
                    .unwrap_or(0) as i32;
                height = stream
                    .get("height")
                    .and_then(serde_json::Value::as_i64)
                    .unwrap_or(0) as i32;
                if let Some(d) = stream
                    .get("duration")
                    .and_then(serde_json::Value::as_str)
                    .and_then(|s| s.parse::<f64>().ok())
                {
                    duration = d.round() as i32;
                }
                break;
            }
        }
    }
    if duration <= 0 {
        if let Some(d) = value
            .get("format")
            .and_then(|f| f.get("duration"))
            .and_then(serde_json::Value::as_str)
            .and_then(|s| s.parse::<f64>().ok())
        {
            duration = d.round() as i32;
        }
    }
    if width <= 0 {
        width = 1280;
    }
    if height <= 0 {
        height = 720;
    }
    Some((duration.max(0), width, height))
}

fn generate_thumbnail(
    path: &str,
    max_width: i32,
    formats: Option<&str>,
) -> Option<(String, i32, i32)> {
    let thumb_path = temp_file_path("video_thumb", "jpg")?;
    let thumb_str = thumb_path.to_str()?.to_owned();
    let scale = format!("scale='min({max_width},iw)':-2");

    let run = |seek: &str| -> bool {
        let mut cmd = Command::new("ffmpeg");
        cmd.args(["-y", "-protocol_whitelist", "file"])
            .args(format_whitelist_args(formats))
            .args(["-ss", seek, "-i"])
            .arg(ffmpeg_file_arg(path))
            .args(["-frames:v", "1", "-vf", &scale, "-q:v", "4"])
            .arg(ffmpeg_file_arg(&thumb_path));
        run_bounded(cmd, THUMBNAIL_DEADLINE, 0).is_some()
            && std::fs::metadata(&thumb_path).map(|m| m.len() > 0).unwrap_or(false)
    };

    if !run("00:00:00.5") && !run("00:00:00") {
        let _ = std::fs::remove_file(&thumb_path);
        return None;
    }
    let (tw, th) = image::image_dimensions(&thumb_path)
        .map(|(w, h)| (w as i32, h as i32))
        .unwrap_or((320, 180));
    Some((thumb_str, tw, th))
}

pub(crate) fn probe_video_and_thumbnail(path: &str) -> VideoMetadata {
    probe_video_and_thumbnail_with(path, None)
}

/// Like [`probe_video_and_thumbnail`] for a file downloaded from a remote GIF
/// repository: ffmpeg may only use the demuxers in [`REMOTE_MEDIA_DEMUXERS`].
pub(crate) fn probe_remote_video_and_thumbnail(path: &str) -> VideoMetadata {
    probe_video_and_thumbnail_with(path, Some(REMOTE_MEDIA_DEMUXERS))
}

fn probe_video_and_thumbnail_with(path: &str, formats: Option<&str>) -> VideoMetadata {
    let (duration, width, height) = probe_via_ffprobe(path, formats).unwrap_or((0, 1280, 720));
    let (thumbnail_path, thumbnail_width, thumbnail_height) =
        match generate_thumbnail(path, 320, formats) {
            Some((p, w, h)) => (Some(p), w, h),
            None => (None, 0, 0),
        };
    VideoMetadata {
        duration,
        width,
        height,
        thumbnail_path,
        thumbnail_width,
        thumbnail_height,
    }
}

pub(crate) struct VideoNoteRecorder {
    child: std::process::Child,
    _parent: ParentGuard,
    output_path: PathBuf,
    started: Instant,
    /// Set once the recording has been handed to the caller; otherwise `Drop` discards it.
    keep_output: bool,
}

impl Drop for VideoNoteRecorder {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if !self.keep_output {
            let _ = std::fs::remove_file(&self.output_path);
        }
    }
}

/// Spawns a `gst-launch-1.0` pipeline and gives it a moment to fail on missing elements or an
/// unavailable device. stderr is drained so a chatty pipeline can never block.
fn spawn_pipeline_checked(args: &[String]) -> Result<(std::process::Child, ParentGuard), String> {
    let mut cmd = Command::new("gst-launch-1.0");
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let (mut child, guard) = spawn_tied(cmd).map_err(|e| e.to_string())?;
    let stderr = child.stderr.take();
    let drain = std::thread::spawn(move || stderr.map(|e| drain_capped(e, 2048)).unwrap_or_default());
    std::thread::sleep(Duration::from_millis(250));
    match child.try_wait() {
        Ok(None) => Ok((child, guard)),
        Ok(Some(status)) => {
            let text = String::from_utf8_lossy(&drain.join().unwrap_or_default()).into_owned();
            let detail = text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim().to_owned();
            Err(format!("Camera pipeline exited immediately ({status}); check camera/microphone {detail}")
                .trim_end()
                .to_owned())
        }
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            Err(e.to_string())
        }
    }
}

impl VideoNoteRecorder {
    pub fn start(device: Option<&str>) -> Result<Self, String> {
        let output_path = temp_file_path("video_note", "mp4")
            .ok_or_else(|| "Private temporary directory is unavailable".to_string())?;
        let result = Self::start_into(device, &output_path);
        if result.is_err() {
            let _ = std::fs::remove_file(&output_path);
        }
        result
    }

    fn start_into(device: Option<&str>, output_path: &Path) -> Result<Self, String> {
        let out_str = output_path
            .to_str()
            .ok_or_else(|| "Temporary path is not valid UTF-8".to_string())?
            .to_owned();

        let configured = utils::setting_string("call-video-device", "");
        let device_owned;
        let device_str = match device {
            Some(d) if !d.trim().is_empty() => d,
            _ if !configured.trim().is_empty() => {
                device_owned = configured;
                device_owned.as_str()
            }
            _ => "/dev/video0",
        };
        let video_src = format!("device={device_str}");

        // Crop center square then scale to 384x384 for Telegram circular notes.
        let video_branch: Vec<String> = vec![
            "v4l2src".into(),
            video_src,
            "!".into(),
            "videoconvert".into(),
            "!".into(),
            "videocrop".into(),
            "left=0".into(),
            "right=0".into(),
            "top=0".into(),
            "bottom=0".into(),
            "!".into(),
            "videoscale".into(),
            "!".into(),
            "video/x-raw,width=384,height=384".into(),
            "!".into(),
            "x264enc".into(),
            "tune=zerolatency".into(),
            "bitrate=800".into(),
            "speed-preset=veryfast".into(),
            "!".into(),
            "queue".into(),
            "!".into(),
            "mux.".into(),
        ];

        let audio_variants: [(&str, &str); 3] = [
            ("pipewiresrc", "voaacenc"),
            ("pulsesrc", "voaacenc"),
            ("pulsesrc", "avenc_aac"),
        ];

        let mut last_err = String::from("Failed to start camera recorder");
        let mut spawned = None;

        for (audio_src, audio_enc) in audio_variants {
            let mut args: Vec<String> = vec!["-e".into(), "-q".into()];
            args.extend(video_branch.iter().cloned());
            args.push(audio_src.into());
            args.push("!".into());
            args.push("audioconvert".into());
            args.push("!".into());
            args.push("audioresample".into());
            args.push("!".into());
            args.push(audio_enc.into());
            args.push("!".into());
            args.push("queue".into());
            args.push("!".into());
            args.push("mux.".into());
            args.push("mp4mux".into());
            args.push("name=mux".into());
            args.push("!".into());
            args.push("filesink".into());
            args.push(format!("location={out_str}"));

            match spawn_pipeline_checked(&args) {
                Ok(pair) => {
                    spawned = Some(pair);
                    break;
                }
                Err(e) => last_err = e,
            }
        }

        // Final fallback: video-only pipeline (still a valid video note).
        if spawned.is_none() {
            let args: Vec<String> = vec![
                "-e".into(),
                "-q".into(),
                "v4l2src".into(),
                format!("device={device_str}"),
                "!".into(),
                "videoconvert".into(),
                "!".into(),
                "videoscale".into(),
                "!".into(),
                "video/x-raw,width=384,height=384".into(),
                "!".into(),
                "x264enc".into(),
                "tune=zerolatency".into(),
                "bitrate=800".into(),
                "speed-preset=veryfast".into(),
                "!".into(),
                "mp4mux".into(),
                "!".into(),
                "filesink".into(),
                format!("location={out_str}"),
            ];
            match spawn_pipeline_checked(&args) {
                Ok(pair) => spawned = Some(pair),
                Err(e) => last_err = e,
            }
        }

        let (child, parent) = spawned.ok_or(last_err)?;
        Ok(Self {
            child,
            _parent: parent,
            output_path: output_path.to_path_buf(),
            started: Instant::now(),
            keep_output: false,
        })
    }

    pub fn elapsed_secs(&self) -> u64 {
        self.started.elapsed().as_secs()
    }

    pub fn stop_and_finalize(mut self) -> Result<(String, VideoMetadata), String> {
        // SIGINT lets `gst-launch-1.0 -e` send EOS and finalize the MP4 moov atom.
        interrupt_child(&self.child);
        wait_or_kill(&mut self.child, Duration::from_secs(5));

        let valid = std::fs::metadata(&self.output_path)
            .map(|m| m.len() > 1024)
            .unwrap_or(false);
        if !valid {
            // Fallback: try remuxing with ffmpeg to repair the container.
            if let Some(fixed) = temp_file_path("video_note_fixed", "mp4") {
                let mut cmd = Command::new("ffmpeg");
                cmd.args(["-y", "-protocol_whitelist", "file", "-i"])
                    .arg(ffmpeg_file_arg(&self.output_path))
                    .args(["-c", "copy"])
                    .arg(ffmpeg_file_arg(&fixed));
                let ok = run_bounded(cmd, REMUX_DEADLINE, 0).is_some();
                if ok
                    && std::fs::metadata(&fixed)
                        .map(|m| m.len() > 1024)
                        .unwrap_or(false)
                {
                    let _ = std::fs::remove_file(&self.output_path);
                    self.output_path = fixed;
                } else {
                    let _ = std::fs::remove_file(&fixed);
                }
            }
        }

        let still_valid = std::fs::metadata(&self.output_path)
            .map(|m| m.len() > 1024)
            .unwrap_or(false);
        if !still_valid {
            // `Drop` removes the file.
            return Err("Recorded video note was empty — check camera access".to_string());
        }

        let path_str = self
            .output_path
            .to_str()
            .ok_or_else(|| "Recorded path is not valid UTF-8".to_string())?
            .to_owned();
        let mut meta = probe_video_and_thumbnail(&path_str);
        if meta.duration <= 0 {
            meta.duration = self.started.elapsed().as_secs().clamp(1, 60) as i32;
        }
        meta.width = 384;
        meta.height = 384;
        // Square 320x320-style thumbnail for video notes.
        if meta.thumbnail_path.is_none() {
            if let Some((p, w, h)) = generate_thumbnail(&path_str, 320, None) {
                meta.thumbnail_path = Some(p);
                meta.thumbnail_width = w;
                meta.thumbnail_height = h;
            }
        }
        self.keep_output = true;
        Ok((path_str, meta))
    }

    /// Stops the recorder and discards the recording (also what dropping it does).
    pub fn cancel(self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_media_gets_a_demuxer_whitelist() {
        assert!(format_whitelist_args(None).is_empty());
        assert_eq!(
            format_whitelist_args(Some(REMOTE_MEDIA_DEMUXERS)),
            ["-format_whitelist", REMOTE_MEDIA_DEMUXERS]
        );
        for refused in ["hls", "concat", "applehttp", "mpegts", "image2"] {
            assert!(!REMOTE_MEDIA_DEMUXERS.split(',').any(|d| d == refused), "{refused}");
        }
    }

    fn sh(script: &str) -> Command {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", script]);
        cmd
    }

    #[test]
    fn run_bounded_collects_stdout_and_never_blocks_on_stderr() {
        // 300 KB on stderr would fill the pipe and hang a reader that stops early.
        let out = run_bounded(
            sh("head -c 300000 /dev/zero >&2; echo ok"),
            Duration::from_secs(10),
            1024,
        );
        assert_eq!(out.as_deref(), Some(&b"ok\n"[..]));
    }

    #[test]
    fn run_bounded_caps_stdout_and_reports_failure() {
        let out = run_bounded(sh("head -c 100000 /dev/zero"), Duration::from_secs(10), 16)
            .expect("success");
        assert_eq!(out.len(), 16);
        assert!(run_bounded(sh("exit 3"), Duration::from_secs(10), 16).is_none());
    }

    #[test]
    fn run_bounded_kills_a_hung_helper_at_the_deadline() {
        let started = Instant::now();
        assert!(run_bounded(sh("sleep 30"), Duration::from_millis(300), 16).is_none());
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn spawn_tied_child_dies_with_its_parent_thread() {
        let mut cmd = Command::new("sleep");
        cmd.arg("30").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        let (mut child, guard) = spawn_tied(cmd).expect("spawn");
        assert!(child.try_wait().expect("wait").is_none());
        drop(guard);
        // The spawning thread ends with the guard, and the kernel then kills the child.
        assert!(wait_or_kill(&mut child, Duration::from_secs(5)));
        let status = child.try_wait().expect("wait").expect("exited");
        assert!(!status.success());
    }

    #[test]
    fn ffmpeg_inputs_are_marked_as_local_files() {
        assert_eq!(ffmpeg_file_arg("/tmp/a.mp4"), std::ffi::OsString::from("file:/tmp/a.mp4"));
        assert_eq!(ffmpeg_file_arg("http://x/y"), std::ffi::OsString::from("file:http://x/y"));
    }

    #[test]
    fn classify_photos() {
        assert_eq!(classify_media_path("/tmp/a.jpg"), MediaKind::Photo);
        assert_eq!(classify_media_path("/tmp/a.jpeg"), MediaKind::Photo);
        assert_eq!(classify_media_path("/tmp/a.png"), MediaKind::Photo);
        assert_eq!(classify_media_path("/tmp/a.webp"), MediaKind::Photo);
        assert_eq!(classify_media_path("/tmp/a.bmp"), MediaKind::Photo);
    }

    #[test]
    fn undecodable_image_formats_are_documents() {
        for ext in ["tif", "tiff", "avif", "heic", "heif", "HEIC"] {
            assert_eq!(classify_media_path(&format!("/tmp/a.{ext}")), MediaKind::Document);
        }
    }

    #[test]
    fn classify_videos() {
        assert_eq!(classify_media_path("/tmp/a.mp4"), MediaKind::Video);
        assert_eq!(classify_media_path("/tmp/a.m4v"), MediaKind::Video);
        assert_eq!(classify_media_path("/tmp/a.mov"), MediaKind::Video);
        assert_eq!(classify_media_path("/tmp/a.mkv"), MediaKind::Video);
        assert_eq!(classify_media_path("/tmp/a.webm"), MediaKind::Video);
        assert_eq!(classify_media_path("/tmp/a.avi"), MediaKind::Video);
        assert_eq!(classify_media_path("/tmp/a.ogv"), MediaKind::Video);
        assert_eq!(classify_media_path("/tmp/a.3gp"), MediaKind::Video);
    }

    #[test]
    fn classify_documents_and_edges() {
        assert_eq!(classify_media_path("/tmp/a.pdf"), MediaKind::Document);
        assert_eq!(classify_media_path("/tmp/a.zip"), MediaKind::Document);
        assert_eq!(classify_media_path("/tmp/a.txt"), MediaKind::Document);
        assert_eq!(classify_media_path("/tmp/noextension"), MediaKind::Document);
        assert_eq!(classify_media_path("/tmp/a.tar.gz"), MediaKind::Document);
        assert_eq!(classify_media_path(""), MediaKind::Document);
    }

    #[test]
    fn classify_uppercase_extensions() {
        assert_eq!(classify_media_path("/tmp/A.JPG"), MediaKind::Photo);
        assert_eq!(classify_media_path("/tmp/A.PNG"), MediaKind::Photo);
        assert_eq!(classify_media_path("/tmp/A.MP4"), MediaKind::Video);
        assert_eq!(classify_media_path("/tmp/A.MoV"), MediaKind::Video);
        assert_eq!(classify_media_path("/tmp archive/photo.JPEG"), MediaKind::Photo);
    }

    #[test]
    fn format_duration_cases() {
        assert_eq!(format_duration(0), "0:00");
        assert_eq!(format_duration(5), "0:05");
        assert_eq!(format_duration(65), "1:05");
        assert_eq!(format_duration(42), "0:42");
    }
}
