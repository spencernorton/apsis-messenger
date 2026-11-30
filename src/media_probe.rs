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
        "jpg" | "jpeg" | "png" | "webp" | "bmp" | "tif" | "tiff" | "avif" | "heic" => {
            return MediaKind::Photo;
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

fn temp_file_path(stem_prefix: &str, extension: &str) -> Option<PathBuf> {
    use std::sync::atomic::AtomicU64;
    use std::sync::atomic::Ordering;
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let base = crate::TEMP_DIR.get()?.clone();
    let ts = gtk::glib::DateTime::now_utc()
        .map(|d| d.to_unix())
        .unwrap_or(0);
    let pid = std::process::id();
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    Some(base.join(format!(
        "{stem_prefix}_{ts}_{pid}_{seq}.{extension}"
    )))
}

fn set_0600(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(path) {
            let mut perms = meta.permissions();
            perms.set_mode(0o600);
            let _ = std::fs::set_permissions(path, perms);
        }
    }
}

fn probe_via_ffprobe(path: &str) -> Option<(i32, i32, i32)> {
    let output = Command::new("ffprobe")
        .args([
            "-v",
            "quiet",
            "-print_format",
            "json",
            "-show_streams",
            "-show_format",
            path,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).ok()?;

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

fn generate_thumbnail(path: &str, max_width: i32) -> Option<(String, i32, i32)> {
    let thumb_path = temp_file_path("video_thumb", "jpg")?;
    let thumb_str = thumb_path.to_str()?.to_owned();
    let scale = format!("scale='min({max_width},iw)':-2");

    let run = |seek: &str| -> bool {
        let status = Command::new("ffmpeg")
            .args([
                "-y",
                "-ss",
                seek,
                "-i",
                path,
                "-frames:v",
                "1",
                "-vf",
                &scale,
                "-q:v",
                "4",
                &thumb_str,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        matches!(status, Ok(s) if s.success())
            && std::fs::metadata(&thumb_path).map(|m| m.len() > 0).unwrap_or(false)
    };

    if !run("00:00:00.5") && !run("00:00:00") {
        let _ = std::fs::remove_file(&thumb_path);
        return None;
    }
    set_0600(&thumb_path);
    let (tw, th) = image::image_dimensions(&thumb_path)
        .map(|(w, h)| (w as i32, h as i32))
        .unwrap_or((320, 180));
    Some((thumb_str, tw, th))
}

pub(crate) fn probe_video_and_thumbnail(path: &str) -> VideoMetadata {
    let (duration, width, height) = probe_via_ffprobe(path).unwrap_or((0, 1280, 720));
    let (thumbnail_path, thumbnail_width, thumbnail_height) =
        match generate_thumbnail(path, 320) {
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
    output_path: PathBuf,
    started: Instant,
}

impl VideoNoteRecorder {
    pub fn start(device: Option<&str>) -> Result<Self, String> {
        let output_path = temp_file_path("video_note", "mp4")
            .ok_or_else(|| "Temporary directory is unavailable".to_string())?;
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
        let mut child_opt: Option<std::process::Child> = None;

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

            match Command::new("gst-launch-1.0")
                .args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn()
            {
                Ok(mut child) => {
                    // Give the pipeline a brief moment to fail on missing
                    // elements so we can try the next audio variant.
                    std::thread::sleep(Duration::from_millis(250));
                    match child.try_wait() {
                        Ok(Some(status)) => {
                            last_err = format!(
                                "Camera pipeline exited immediately ({status}); check camera/microphone"
                            );
                            continue;
                        }
                        Ok(None) => {
                            child_opt = Some(child);
                            break;
                        }
                        Err(e) => {
                            last_err = e.to_string();
                            let _ = child.kill();
                            let _ = child.wait();
                        }
                    }
                }
                Err(e) => {
                    last_err = e.to_string();
                }
            }
        }

        // Final fallback: video-only pipeline (still a valid video note).
        if child_opt.is_none() {
            let mut args: Vec<String> = vec!["-e".into(), "-q".into()];
            // Video-only branch ends at mp4mux directly.
            args.extend([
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
            ]);
            match Command::new("gst-launch-1.0")
                .args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                Ok(child) => child_opt = Some(child),
                Err(e) => last_err = e.to_string(),
            }
        }

        let child = child_opt.ok_or(last_err)?;
        set_0600(&output_path);
        Ok(Self {
            child,
            output_path,
            started: Instant::now(),
        })
    }

    pub fn elapsed_secs(&self) -> u64 {
        self.started.elapsed().as_secs()
    }

    pub fn stop_and_finalize(mut self) -> Result<(String, VideoMetadata), String> {
        let pid = self.child.id();
        // SIGINT lets `gst-launch-1.0 -e` send EOS and finalize the MP4 moov atom.
        let _ = Command::new("kill")
            .args(["-INT", &pid.to_string()])
            .status();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        let _ = self.child.kill();
                        let _ = self.child.wait();
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(_) => break,
            }
        }
        set_0600(&self.output_path);

        let valid = std::fs::metadata(&self.output_path)
            .map(|m| m.len() > 1024)
            .unwrap_or(false);
        if !valid {
            // Fallback: try remuxing with ffmpeg to repair the container.
            if let Some(fixed) = temp_file_path("video_note_fixed", "mp4") {
                if let (Some(src), Some(dst)) = (
                    self.output_path.to_str(),
                    fixed.to_str().map(str::to_owned),
                ) {
                    let ok = Command::new("ffmpeg")
                        .args(["-y", "-i", src, "-c", "copy", &dst])
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status()
                        .map(|s| s.success())
                        .unwrap_or(false);
                    if ok
                        && std::fs::metadata(&fixed)
                            .map(|m| m.len() > 1024)
                            .unwrap_or(false)
                    {
                        set_0600(&fixed);
                        let _ = std::fs::remove_file(&self.output_path);
                        self.output_path = fixed;
                    } else {
                        let _ = std::fs::remove_file(&fixed);
                    }
                }
            }
        }

        let still_valid = std::fs::metadata(&self.output_path)
            .map(|m| m.len() > 1024)
            .unwrap_or(false);
        if !still_valid {
            let _ = std::fs::remove_file(&self.output_path);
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
            if let Some((p, w, h)) = generate_thumbnail(&path_str, 320) {
                meta.thumbnail_path = Some(p);
                meta.thumbnail_width = w;
                meta.thumbnail_height = h;
            }
        }
        Ok((path_str, meta))
    }

    pub fn cancel(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.output_path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_photos() {
        assert_eq!(classify_media_path("/tmp/a.jpg"), MediaKind::Photo);
        assert_eq!(classify_media_path("/tmp/a.jpeg"), MediaKind::Photo);
        assert_eq!(classify_media_path("/tmp/a.png"), MediaKind::Photo);
        assert_eq!(classify_media_path("/tmp/a.webp"), MediaKind::Photo);
        assert_eq!(classify_media_path("/tmp/a.bmp"), MediaKind::Photo);
        assert_eq!(classify_media_path("/tmp/a.tif"), MediaKind::Photo);
        assert_eq!(classify_media_path("/tmp/a.tiff"), MediaKind::Photo);
        assert_eq!(classify_media_path("/tmp/a.avif"), MediaKind::Photo);
        assert_eq!(classify_media_path("/tmp/a.heic"), MediaKind::Photo);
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
        assert_eq!(classify_media_path("/tmp/A.HeIc"), MediaKind::Photo);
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
