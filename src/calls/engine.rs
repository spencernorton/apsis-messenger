//! Live GStreamer `webrtcbin` media engine for 1-on-1 and group calls.
//!
//! One [`CallEngine`] owns one `gst::Pipeline`:
//!
//! * send audio: PipeWire/Pulse mic (silence fallback) -> echo canceller ->
//!   Opus -> webrtcbin
//! * send video (optional): V4L2 camera (from the Flatpak, over PipeWire) -> tee ->
//!   local PiP `appsink` + VP8 (or VA-API H.264) -> webrtcbin; screen share adds an
//!   `ximagesrc` VP8 sender
//! * receive: webrtcbin `pad-added` -> Opus decode -> echo-canceller
//!   reference -> speaker (+ private recording branch), VP8/VP9/H264
//!   decode -> remote video `appsink`
//!
//! Bitrates and the receive buffer follow live RTCP statistics through the
//! policy in [`super::adapt`].
//!
//! Signaling never touches the network here: local descriptions and ICE
//! candidates are reported as [`EngineEvent`]s, translated to/from the
//! `tgcalls` JSON protocol with [`super::signaling`], and the caller
//! (`CallWindow`) encrypts/relays them through TDLib. TURN passwords from
//! TDLib `CallServer`s are handed to `webrtcbin` and never logged.
//!
//! Video frames are converted to `gdk::MemoryTexture` on the GTK main
//! thread (appsink callbacks run on streaming threads and only move raw
//! RGBA bytes across).

use std::os::fd::AsRawFd;
use std::os::fd::OwnedFd;
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicU32;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::OnceLock;

use gstreamer as gst;
use gstreamer::prelude::*;
use gstreamer_app as gst_app;
use gstreamer_sdp as gst_sdp;
use gstreamer_video as gst_video;
use gstreamer_webrtc as gst_webrtc;
use gtk::gdk;
use gtk::glib;

use super::adapt;
use super::adapt::NetworkSample;
use super::route;
use super::signaling;
use super::signaling::SignalingMessage;
use crate::portal;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CallQuality {
    Excellent,
    Good,
    Fair,
    Poor,
}

impl CallQuality {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Excellent => "Excellent",
            Self::Good => "Good",
            Self::Fair => "Fair",
            Self::Poor => "Poor",
        }
    }

    pub(crate) fn css_class(self) -> &'static str {
        match self {
            Self::Excellent => "call-quality-excellent",
            Self::Good => "call-quality-good",
            Self::Fair => "call-quality-fair",
            Self::Poor => "call-quality-poor",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct AudioDspConfig {
    pub(crate) echo_cancel: bool,
    pub(crate) noise_suppression: bool,
    pub(crate) auto_gain: bool,
}

impl Default for AudioDspConfig {
    fn default() -> Self {
        Self {
            echo_cancel: true,
            noise_suppression: true,
            auto_gain: true,
        }
    }
}

impl AudioDspConfig {
    pub(crate) fn from_settings() -> Self {
        Self {
            echo_cancel: crate::utils::setting_bool("call-echo-cancel", true),
            noise_suppression: crate::utils::setting_bool("call-noise-suppression", true),
            auto_gain: crate::utils::setting_bool("call-auto-gain", true),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct NetworkImpairment {
    pub(crate) drop_probability: f32,
    pub(crate) min_delay_ms: i32,
    pub(crate) max_delay_ms: i32,
}

impl NetworkImpairment {
    #[cfg(any(test, feature = "qa"))]
    pub(crate) fn degraded_mobile() -> Self {
        Self {
            drop_probability: 0.05,
            min_delay_ms: 40,
            max_delay_ms: 80,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct CallStatsSnapshot {
    pub(crate) rtt_ms: Option<u32>,
    pub(crate) jitter_ms: Option<f64>,
    pub(crate) packet_loss_pct: Option<f64>,
    pub(crate) bitrate_kbps: Option<u32>,
    /// Depth of the receive (jitter) buffer currently applied.
    pub(crate) playout_ms: u32,
    #[cfg_attr(not(feature = "qa"), allow(dead_code))] // read by the QA sandbox only
    pub(crate) audio_target_kbps: u32,
    #[cfg_attr(not(feature = "qa"), allow(dead_code))] // read by the QA sandbox only
    pub(crate) video_target_kbps: u32,
    pub(crate) audio_codec: String,
    pub(crate) video_codec: String,
    pub(crate) hw_encoder: bool,
    pub(crate) ice_candidate_type: String,
    pub(crate) ice_state: String,
    pub(crate) quality: CallQuality,
}

/// Events reported by the media engine to the call window.
pub(crate) enum EngineEvent {
    /// Raw unencrypted tgcalls JSON signaling bytes to relay to the peer.
    LocalSignaling(Vec<u8>),
    /// Local offer is ready to join a Telegram group call via TDLib.
    LocalGroupJoinPayload {
        audio_source_id: i32,
        payload_json: String,
    },
    /// Live local camera preview frame for the PiP view.
    LocalVideoFrame(gdk::MemoryTexture),
    /// The camera failed, in the preview or in the call. The sound goes on without it.
    CameraFailed(String),
    /// The screen share failed. The call goes on without it.
    ScreenShareFailed(String),
    /// Live remote video frame for the main stage.
    RemoteVideoFrame(gdk::MemoryTexture),
    /// Human-readable transport state, e.g. "Connected (DTLS-SRTP)".
    ConnectionState(String),
    /// Periodic WebRTC statistics snapshot.
    StatsUpdate(CallStatsSnapshot),
    /// Real-time normalized microphone and remote audio VU levels (`0.0..=1.0`).
    AudioLevels {
        local_level: f64,
        remote_level: f64,
        /// Which chain this reading came from; the other level is the last one cached.
        fresh: LevelSource,
    },
    /// A recording that was waiting for the other person's audio has started.
    RecordingStarted(String),
    /// What the peer told us about its microphone and camera.
    PeerMediaState(signaling::MediaState),
    /// Non-fatal media error worth surfacing in the UI.
    Error(String),
    /// The far end's DTLS certificate is not the one its signalling announced:
    /// someone else may be on the media path. Nothing of ours was sent; the
    /// call has to end.
    EncryptionUnverified(String),
}

pub(crate) struct P2pCallConfig {
    pub(crate) servers: Vec<tdlib::types::CallServer>,
    pub(crate) is_outgoing: bool,
    pub(crate) with_video: bool,
    pub(crate) audio_input_device: Option<String>,
    pub(crate) audio_output_device: Option<String>,
    pub(crate) video_device: Option<String>,
    pub(crate) dsp: AudioDspConfig,
    pub(crate) prefer_hw_h264: bool,
    pub(crate) impairment: Option<NetworkImpairment>,
    /// How the call's media may leave this machine (see [`route`]).
    pub(crate) route: route::CallRoute,
    /// Telegram's peer-to-peer privacy result for this call.
    pub(crate) allow_p2p: bool,
}

/// The ICE restrictions of one engine.
#[derive(Clone, Debug, Default)]
pub(crate) struct IceSetup {
    /// Only relayed candidates are offered or used.
    pub(crate) relay_only: bool,
    /// The relay connections go through this proxy.
    pub(crate) proxy: Option<route::RelayProxy>,
}

#[derive(Default)]
pub(crate) struct GroupCallConfig {
    pub(crate) with_video: bool,
    pub(crate) audio_input_device: Option<String>,
    pub(crate) audio_output_device: Option<String>,
    pub(crate) video_device: Option<String>,
    pub(crate) dsp: AudioDspConfig,
}

/// The kernel's `struct v4l2_capability`: driver[16], card[32], bus_info[32], version,
/// capabilities, device_caps, reserved[3] (104 bytes).
#[repr(C)]
struct V4l2Capability {
    driver: [u8; 16],
    card: [u8; 32],
    bus_info: [u8; 32],
    version: u32,
    capabilities: u32,
    device_caps: u32,
    reserved: [u32; 3],
}

/// Whether the V4L2 node at `path` captures video (`VIDIOC_QUERYCAP`). Metadata nodes, output
/// devices and nodes that cannot be opened do not.
fn is_video_capture_device(path: &str) -> bool {
    const VIDIOC_QUERYCAP: std::ffi::c_ulong = 0x8068_5600; // _IOR('V', 0, struct v4l2_capability)
    const V4L2_CAP_VIDEO_CAPTURE: u32 = 0x0000_0001;
    const V4L2_CAP_VIDEO_CAPTURE_MPLANE: u32 = 0x0000_1000;
    const V4L2_CAP_DEVICE_CAPS: u32 = 0x8000_0000;
    extern "C" {
        fn ioctl(fd: std::ffi::c_int, request: std::ffi::c_ulong, ...) -> std::ffi::c_int;
    }
    let Ok(file) = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .or_else(|_| std::fs::File::open(path))
    else {
        return false;
    };
    // SAFETY: the struct matches the kernel's `v4l2_capability` (104 bytes, checked in a test);
    // the kernel writes into it and the fd lives until the end of this function.
    let mut cap: V4l2Capability = unsafe { std::mem::zeroed() };
    let rc = unsafe { ioctl(file.as_raw_fd(), VIDIOC_QUERYCAP, &mut cap as *mut V4l2Capability) };
    if rc != 0 {
        return false;
    }
    let caps = if cap.capabilities & V4L2_CAP_DEVICE_CAPS != 0 {
        cap.device_caps
    } else {
        cap.capabilities
    };
    caps & (V4L2_CAP_VIDEO_CAPTURE | V4L2_CAP_VIDEO_CAPTURE_MPLANE) != 0
}

/// The audio chain a level reading came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LevelSource {
    Microphone,
    Speaker,
}

pub(crate) fn ensure_gst_init() -> Result<(), String> {
    static GST_INIT: OnceLock<Result<(), String>> = OnceLock::new();
    GST_INIT
        .get_or_init(|| gst::init().map_err(|e| format!("failed to initialise GStreamer: {e}")))
        .clone()
}

// Device enumeration

/// How long a helper program (`pactl`, `snapctl`) may take before it is given up on.
const HELPER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// Runs a helper and returns its output, or `None` when it fails or takes
/// longer than [`HELPER_TIMEOUT`] (a sound server that hangs must not hang the
/// caller). Blocking: call it from a worker thread, never from the main loop.
fn run_capture(program: &str, args: &[&str]) -> Option<String> {
    run_helper(program, args).and_then(|(success, text)| success.then_some(text))
}

/// As [`run_capture`], but a helper that fails counts as an answer too.
fn run_helper(program: &str, args: &[&str]) -> Option<(bool, String)> {
    use std::io::Read;

    let mut child = std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut text = Vec::new();
        let _ = stdout.read_to_end(&mut text);
        text
    });
    let started = std::time::Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < HELPER_TIMEOUT => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = reader.join();
                return None;
            }
        }
    };
    let bytes = reader.join().ok()?;
    Some((status.success(), String::from_utf8_lossy(&bytes).into_owned()))
}

/// Whether this is the Snap and it may not use the microphone ("audio-record") or the "camera":
/// snapd leaves both off until the user allows them. Blocking, like `run_capture`.
pub(crate) fn snap_denies(plug: &str) -> bool {
    // No answer in time, as while snapd restarts, is not a "no".
    crate::utils::in_snap()
        && run_helper("snapctl", &["is-connected", plug]).is_some_and(|(connected, _)| !connected)
}

/// Parses `pactl list short sources|sinks` output into (name, label) pairs.
fn parse_pactl_short(text: &str, monitors: bool) -> Vec<(String, String)> {
    let mut devices = Vec::new();
    for line in text.lines() {
        let mut fields = line.split('\t');
        let _index = fields.next();
        let Some(name) = fields.next().map(|value| value.trim().to_string()) else {
            continue;
        };
        if name.is_empty() || (!monitors && name.ends_with(".monitor")) {
            continue;
        }
        let label = name
            .trim_start_matches("alsa_output.")
            .trim_start_matches("alsa_input.")
            .replace('_', " ");
        devices.push((name, label));
    }
    devices
}

/// Enriches (name, label) pairs with human descriptions from the long
/// `pactl list` form when available.
fn pactl_descriptions(kind: &str) -> Vec<(String, String)> {
    let Some(text) = run_capture("pactl", &["list", kind]) else {
        return Vec::new();
    };
    let mut pairs = Vec::new();
    let mut current_name: Option<String> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(name) = trimmed.strip_prefix("Name:") {
            current_name = Some(name.trim().to_string());
        } else if let Some(description) = trimmed.strip_prefix("Description:") {
            if let Some(name) = current_name.take() {
                pairs.push((name, description.trim().to_string()));
            }
        }
    }
    pairs
}

fn enumerate_pactl(short_kind: &str, long_kind: &str) -> Vec<(String, String)> {
    let Some(short) = run_capture("pactl", &["list", "short", short_kind]) else {
        return Vec::new();
    };
    let mut devices = parse_pactl_short(&short, false);
    let descriptions = pactl_descriptions(long_kind);
    for (name, label) in &mut devices {
        if let Some((_, description)) = descriptions.iter().find(|(n, _)| n == name) {
            if !description.is_empty() {
                *label = description.clone();
            }
        }
    }
    devices
}

fn percent_encode(value: &str) -> String {
    crate::utils::percent_encode(value)
}

#[cfg(test)]
fn build_turn_uri(username: &str, password: &str, host: &str, port: i32) -> String {
    format!(
        "turn://{}:{}@{host}:{port}",
        percent_encode(username),
        percent_encode(password)
    )
}

fn build_turn_fallback_uris(username: &str, password: &str, host: &str, port: i32) -> Vec<String> {
    let u = percent_encode(username);
    let p = percent_encode(password);
    let mut uris = vec![
        format!("turn://{u}:{p}@{host}:{port}"),
        format!("turn://{u}:{p}@{host}:{port}?transport=tcp"),
    ];
    if port == 443 || port == 5349 {
        uris.push(format!("turns://{u}:{p}@{host}:{port}"));
    } else {
        uris.push(format!("turns://{u}:{p}@{host}:{port}?transport=tcp"));
    }
    uris
}

fn server_host(server: &tdlib::types::CallServer) -> Option<String> {
    if !server.ip_address.is_empty() {
        Some(server.ip_address.clone())
    } else if !server.ipv6_address.is_empty() {
        Some(format!("[{}]", server.ipv6_address))
    } else {
        None
    }
}

/// Derives `webrtcbin` STUN/TURN(S) URIs (UDP, TCP, and TLS relay fallback) from TDLib call servers.
fn ice_uris_from_servers(servers: &[tdlib::types::CallServer]) -> (Option<String>, Vec<String>) {
    let mut stun = None;
    let mut turns = Vec::new();
    for server in servers {
        let tdlib::enums::CallServerType::Webrtc(webrtc) = &server.r#type else {
            continue;
        };
        let Some(host) = server_host(server) else {
            continue;
        };
        if webrtc.supports_stun && stun.is_none() {
            stun = Some(format!("stun://{host}:{}", server.port));
        }
        if webrtc.supports_turn {
            turns.extend(build_turn_fallback_uris(
                &webrtc.username,
                &webrtc.password,
                &host,
                server.port,
            ));
        }
    }
    (stun, turns)
}

// Engine internals

#[derive(Clone, Copy, PartialEq, Eq)]
enum EngineMode {
    P2p,
    Group,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NegotiationState {
    Stable,
    CreatingOffer,
    HaveLocalOffer,
    SettingRemote,
}

struct RawVideoFrame {
    width: i32,
    height: i32,
    stride: usize,
    data: Vec<u8>,
    local: bool,
}

struct RecordingState {
    path: PathBuf,
    /// What records it. A group call builds such a branch for every speaker, so by the time it
    /// stops, the newest one can be another.
    branch: Vec<gst::Element>,
}

struct Inner {
    pipeline: gst::Pipeline,
    webrtcbin: gst::Element,
    mode: EngineMode,
    /// Only relayed ICE candidates may be sent (see [`IceSetup`]).
    relay_only: bool,
    is_caller: bool,
    event_tx: async_channel::Sender<EngineEvent>,
    raw_frame_tx: async_channel::Sender<RawVideoFrame>,
    bus_watch: Mutex<Option<gst::bus::BusWatchGuard>>,
    mic_source: gst::Element,
    mic_dsp: Option<gst::Element>,
    mic_opus: gst::Element,
    mic_volume: gst::Element,
    /// Volume and sound card output of each remote audio stream; a group call has one stream
    /// per speaker.
    speakers: Mutex<Vec<(gst::Element, gst::Element)>>,
    speaker_muted: AtomicBool,
    audio_output_device: Mutex<Option<String>>,
    video_device: Mutex<Option<String>>,
    camera_op: Mutex<()>,
    screen_op: Mutex<()>,
    camera_elements: Mutex<Vec<gst::Element>>,
    camera_encoder: Mutex<Option<(gst::Element, String, bool)>>,
    screen_elements: Mutex<Vec<gst::Element>>,
    camera_enabled: AtomicBool,
    screen_enabled: AtomicBool,
    prefer_hw_h264: bool,
    impairment: Option<NetworkImpairment>,
    /// Far-end reference for the echo canceller, waiting for the first
    /// remote audio stream to be spliced in front of the speaker.
    aec_probe: Mutex<Option<gst::Element>>,
    /// The mixer in front of the echo probe (see link_aec_reference).
    aec_ref_mixer: Mutex<Option<gst::Element>>,
    /// Streams that have joined the echo reference mix.
    aec_ref_streams: Arc<AtomicUsize>,
    /// `AEC_REFERENCE_LEAD`, which only the QA sandbox changes.
    aec_ref_lead_ms: Arc<AtomicU64>,
    last_ice_restart: Mutex<Option<std::time::Instant>>,
    /// Cumulative (lost, received, bytes) of the previous stats reply.
    stats_totals: Mutex<Option<((u64, u64, u64), std::time::Instant)>>,
    rtt_baseline: Mutex<adapt::RttBaseline>,
    playout: Mutex<adapt::Playout>,
    active_video_codec: Mutex<(String, bool)>,
    negotiation: Mutex<NegotiationState>,
    /// An offer was asked for while a round was open. `webrtcbin` asks once,
    /// so the round's end has to make it (see `sync_remote`).
    offer_wanted: AtomicBool,
    /// What a 1:1 call's two sides have told each other so far.
    tgcalls: Mutex<signaling::Negotiation>,
    /// The remote description `webrtcbin` was last given.
    applied_remote: Mutex<Option<String>>,
    /// Whether the far end's DTLS certificate matched what it announced.
    peer_certificate: Mutex<PeerCertificateCheck>,
    pending_remote_candidates: Mutex<Vec<String>>,
    remote_description_set: AtomicBool,
    group_payload_emitted: AtomicBool,
    group_local_sdp: Mutex<Option<String>>,
    /// The newest stream's recording branch, from its valve to its file sink.
    record_branch: Mutex<Option<Vec<gst::Element>>>,
    recording: Mutex<Option<RecordingState>>,
    /// Recording was asked for before the other person's audio arrived; it
    /// starts with that audio.
    record_armed: AtomicBool,
    /// Serializes arming, starting, cancelling and publishing a recording, so a
    /// cancel can never interleave with a start and leave the valve open.
    record_op: Mutex<()>,
    /// The last recording's tail is still being flushed to its file.
    record_finishing: Arc<AtomicBool>,
    local_vu_milli: AtomicU32,
    remote_vu_milli: AtomicU32,
    outgoing_candidates: Mutex<Vec<signaling::IceCandidate>>,
    candidate_flush_scheduled: AtomicBool,
    remote_pad_seq: AtomicU32,
    remote_candidates_added: AtomicU32,
}

impl Inner {
    fn send(&self, event: EngineEvent) {
        let _ = self.event_tx.try_send(event);
    }

    fn send_error(&self, message: impl Into<String>) {
        let message = message.into();
        log::warn!("call engine: {message}");
        self.send(EngineEvent::Error(message));
    }

    fn set_negotiation_state(&self, state: NegotiationState) {
        *self
            .negotiation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = state;
    }
}

fn make_element(factory: &str, name: &str) -> Result<gst::Element, String> {
    gst::ElementFactory::make(factory)
        .name(name)
        .build()
        .map_err(|_| format!("GStreamer element {factory} is not available"))
}

fn try_make(factories: &[&str], name: &str) -> Result<gst::Element, String> {
    for factory in factories {
        if let Ok(element) = make_element(factory, name) {
            return Ok(element);
        }
    }
    Err(format!(
        "none of the GStreamer elements {factories:?} are available"
    ))
}

fn add_all(pipeline: &gst::Pipeline, elements: &[&gst::Element]) -> Result<(), String> {
    for element in elements {
        pipeline
            .add(*element)
            .map_err(|_| format!("failed to add element '{}' to call pipeline", element.name()))?;
    }
    Ok(())
}

fn link_all(elements: &[&gst::Element]) -> Result<(), String> {
    gst::Element::link_many(elements).map_err(|_| "failed to link call pipeline".to_string())
}

fn sync_all(elements: &[&gst::Element]) {
    for element in elements {
        let _ = element.sync_state_with_parent();
    }
}

/// Removes a camera or screen sender chain. In a 1:1 call its section also
/// leaves our offers, as an official client's does: left in, the peer would
/// keep a channel for it and could pick it over a live one.
fn remove_sender(inner: &Inner, elements: Vec<gst::Element>) {
    let pad = elements
        .iter()
        .filter_map(|element| element.static_pad("src")?.peer())
        .find(|pad| pad.parent().is_some_and(|parent| parent == inner.webrtcbin));
    teardown_elements(&inner.pipeline, elements);
    let Some(pad) = pad else {
        return;
    };
    // webrtcbin offers nothing, the sound neither, while one of its pads has no caps: a camera
    // that never gave a picture leaves such a pad.
    let nothing_came = pad.current_caps().is_none();
    if inner.mode == EngineMode::Group {
        if nothing_came {
            inner.webrtcbin.release_request_pad(&pad);
        }
        return;
    }
    if let Some(transceiver) = pad.property::<Option<gst_webrtc::WebRTCRTPTransceiver>>("transceiver") {
        // webrtcbin asks for a new offer when a direction changes.
        transceiver.set_property(
            "direction",
            gst_webrtc::WebRTCRTPTransceiverDirection::Inactive,
        );
    }
    if nothing_came {
        // Not given back here: webrtcbin keeps the section and would ask for an offer forever.
        // With any format it is like that of a camera that ran and was stopped.
        let (encoding, payload) = signaling::VIDEO_RECEIVE_CODECS[0];
        let caps = gst::Caps::builder("application/x-rtp")
            .field("media", "video")
            .field("encoding-name", encoding)
            .field("clock-rate", 90_000i32)
            .field("payload", payload)
            .build();
        pad.send_event(gst::event::StreamStart::new("call-no-picture"));
        pad.send_event(gst::event::Caps::new(&caps));
    }
}

/// Brings a sender started again back into our offers. `link` puts it on the
/// pad the stopped one left, whose section `remove_sender` took out. The
/// section returns with the first buffer at the sender's gate: by then
/// webrtcbin holds the new stream's caps (the gate passes those on at once)
/// and writes its SSRC into the offer, not the old one.
fn offer_when_flowing(inner: &Arc<Inner>, gate: &gst::Element) {
    let Some(pad) = gate.static_pad("sink") else {
        return;
    };
    let inner = Arc::downgrade(inner);
    pad.add_probe(
        gst::PadProbeType::BUFFER | gst::PadProbeType::BUFFER_LIST,
        move |pad, _info| {
            use gst_webrtc::WebRTCRTPTransceiverDirection as Direction;
            let Some(inner) = inner.upgrade() else {
                return gst::PadProbeReturn::Remove;
            };
            let transceiver = pad.parent_element().and_then(|gate| sender_transceiver(&gate));
            if let Some(transceiver) = transceiver {
                if transceiver.property::<Direction>("direction") == Direction::Inactive {
                    // Asked for here as well: stopped and started inside one
                    // round, the section is as the open offer has it, and
                    // webrtcbin sees nothing to offer. The SSRC is new though.
                    inner.offer_wanted.store(true, Ordering::SeqCst);
                    transceiver.set_property("direction", Direction::Sendrecv);
                }
            }
            // webrtcbin asks for an offer only where it sees a difference, and
            // not at all after a round that failed (see `round_failed`).
            sync_remote(&inner);
            gst::PadProbeReturn::Remove
        },
    );
}

fn teardown_elements(pipeline: &gst::Pipeline, elements: Vec<gst::Element>) {
    // Lock each element before stopping it so the live PLAYING parent pipeline
    // cannot re-promote an element out of NULL between set_state and removal/drop.
    for element in &elements {
        element.set_locked_state(true);
    }
    // From the source down: an encoder still being fed while what follows it
    // is gone reports a pipeline error (vah264enc: "Failed to push one frame").
    for element in &elements {
        let _ = element.set_state(gst::State::Null);
    }
    for element in &elements {
        let _ = element.state(Some(gst::ClockTime::from_seconds(2)));
    }
    for element in elements.iter().rev() {
        let _ = pipeline.remove(element);
    }
}

fn non_empty(value: &Option<String>) -> Option<String> {
    value
        .as_ref()
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
}

/// The one audio format both ends of the echo canceller work in.
fn dsp_audio_caps() -> gst::Caps {
    gst::Caps::builder("audio/x-raw")
        .field("format", "S16LE")
        .field("rate", 48_000i32)
        .field("channels", 1i32)
        .build()
}

/// QA stand-ins for a microphone, picked like the `videotestsrc` camera.
fn make_test_audio_source(device: &str) -> Option<gst::Element> {
    if device == "audiotestsrc" {
        return gst::ElementFactory::make("audiotestsrc")
            .name("call-mic")
            .property("is-live", true)
            .property("volume", 0.3f64)
            .property_from_str("wave", "pink-noise")
            .build()
            .ok();
    }
    gst::ElementFactory::make("interaudiosrc")
        .name("call-mic")
        .property("channel", device.strip_prefix("interaudiosrc:")?)
        // The loop is a FIFO: a burst at call start would otherwise sit in it
        // as up to a second of echo delay, which no sound card has.
        .property("buffer-time", 200_000_000u64)
        .build()
        .ok()
}

/// QA stand-ins for a speaker. Both stay clock-synced so playout timing is real.
fn make_test_audio_sink(device: &str, name: &str) -> Option<gst::Element> {
    let builder = if device == "fakesink" {
        gst::ElementFactory::make("fakesink")
    } else {
        gst::ElementFactory::make("interaudiosink")
            .property("channel", device.strip_prefix("interaudiosink:")?)
    };
    builder
        .name(name)
        .property("sync", true)
        .property("async", false)
        .build()
        .ok()
}

fn make_audio_source(preferred: &Option<String>) -> gst::Element {
    if let Some(device) = non_empty(preferred) {
        if let Some(source) = make_test_audio_source(&device) {
            return source;
        }
        if let Ok(source) = gst::ElementFactory::make("pulsesrc")
            .name("call-mic")
            .property("device", &device)
            .build()
        {
            return source;
        }
    }
    if let Ok(source) = make_element("pulsesrc", "call-mic") {
        return source;
    }
    if let Ok(source) = make_element("pipewiresrc", "call-mic") {
        return source;
    }
    // Last resort keeps the call (and its receive path) alive without a mic.
    log::warn!("call engine: no microphone source available, sending silence");
    gst::ElementFactory::make("audiotestsrc")
        .name("call-mic-silence")
        .property("is-live", true)
        .property_from_str("wave", "silence")
        .build()
        .unwrap_or_else(|_| {
            gst::ElementFactory::make("fakesink")
                .build()
                .expect("fakesink is a core GStreamer element")
        })
}

/// Holds a sender's packets back until the call is connected. Media queued
/// while connecting would go out as one stale burst, which the far end reads
/// as a late stream: delayed playout, drifting timestamps and no echo
/// reference for the first seconds of the call. A camera or screen share of
/// a 1:1 call is held longer (see [`open_send_gates`]).
fn make_send_gate(
    webrtcbin: &gst::Element,
    mode: EngineMode,
    name: &str,
    verified: bool,
) -> Result<gst::Element, String> {
    let connected = webrtcbin
        .property::<gst_webrtc::WebRTCPeerConnectionState>("connection-state")
        == gst_webrtc::WebRTCPeerConnectionState::Connected;
    let name = format!("{SEND_GATE_PREFIX}{name}");
    // A sender added mid-call opens only once the far end's certificate passed
    // (`open_send_gates` decides that for every gate).
    let gate = gst::ElementFactory::make("valve")
        .property("drop", !connected || !verified || gate_follows_offers(mode, &name))
        .name(name)
        // Caps still have to reach webrtcbin, or it never starts negotiating.
        .property_from_str("drop-mode", "forward-sticky-events")
        .build()
        .map_err(|_| "GStreamer element valve is not available".to_string())?;
    // A device that fails ends its stream. webrtcbin takes that for the end of the whole call: it
    // says goodbye for every stream in it, and none can start on this pad again.
    if let Some(pad) = gate.static_pad("sink") {
        pad.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, |_pad, info| match info.event() {
            Some(event) if event.type_() == gst::EventType::Eos => gst::PadProbeReturn::Drop,
            _ => gst::PadProbeReturn::Ok,
        });
    }
    Ok(gate)
}

const SEND_GATE_PREFIX: &str = "call-send-gate-";

/// The microphone runs for the whole call and a group call negotiates once.
/// A camera or screen share of a 1:1 call stops and starts within it.
fn gate_follows_offers(mode: EngineMode, gate_name: &str) -> bool {
    mode == EngineMode::P2p && gate_name != "call-send-gate-mic"
}

/// The transceiver a gate feeds, when it is the last element of its chain.
fn sender_transceiver(gate: &gst::Element) -> Option<gst_webrtc::WebRTCRTPTransceiver> {
    let pad = gate.static_pad("src")?.peer()?;
    pad.find_property("transceiver")?;
    pad.property("transceiver")
}

/// Where the far end's DTLS certificate stands against the fingerprints it
/// announced in its end-to-end encrypted signalling (1:1) or the join answer
/// (group calls).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PeerCertificateCheck {
    Pending,
    Verified,
    Rejected,
}

/// The certificates the far end presented on the call's DTLS transports.
fn presented_peer_certificates(webrtcbin: &gst::Element) -> Vec<String> {
    let Some(bin) = webrtcbin.downcast_ref::<gst::Bin>() else {
        return Vec::new();
    };
    bin.iterate_recurse()
        .into_iter()
        .flatten()
        .filter(|element| element.factory().is_some_and(|f| f.name() == "dtlssrtpdec"))
        .filter_map(|element| element.property::<Option<String>>("peer-pem"))
        .filter(|pem| !pem.trim().is_empty())
        .collect()
}

/// GStreamer's DTLS accepts whatever certificate the far end presents, and
/// `webrtcbin` only checks that the answer carries a fingerprint at all. Without
/// this check anyone on the media path, a relay included, could complete the
/// handshake in the peer's place and read or alter the call. It runs when the
/// call connects, before any send gate opens, so nothing of ours goes out first;
/// a mismatch keeps every gate shut and ends the call.
fn peer_certificate_verified(inner: &Inner) -> bool {
    let mut check = inner
        .peer_certificate
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match *check {
        PeerCertificateCheck::Verified => return true,
        PeerCertificateCheck::Rejected => return false,
        PeerCertificateCheck::Pending => {}
    }
    let expected = inner
        .applied_remote
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_deref()
        .map(signaling::sdp_fingerprints)
        .unwrap_or_default();
    let presented = presented_peer_certificates(&inner.webrtcbin);
    match signaling::verify_peer_certificates(&expected, &presented) {
        Ok(()) => {
            *check = PeerCertificateCheck::Verified;
            log::info!("call engine: the far end's DTLS certificate matches its announced fingerprint");
            true
        }
        Err(reason) => {
            *check = PeerCertificateCheck::Rejected;
            drop(check);
            close_send_gates(inner);
            log::warn!("call engine: refusing the call's media: {reason}");
            inner.send(EngineEvent::EncryptionUnverified(reason));
            false
        }
    }
}

fn peer_certificate_passed(inner: &Inner) -> bool {
    *inner
        .peer_certificate
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        == PeerCertificateCheck::Verified
}

/// Shuts every sender's gate.
fn close_send_gates(inner: &Inner) {
    for gate in inner
        .pipeline
        .iterate_elements()
        .into_iter()
        .flatten()
        .filter(|element| element.name().starts_with(SEND_GATE_PREFIX))
    {
        gate.set_property("drop", true);
    }
}

/// Opens the gates of senders the far end is ready for: all of them once the
/// call is connected, except that a camera or screen share of a 1:1 call
/// also waits for the answer to an offer that has its stream in it. One
/// started again would otherwise send on what the answer before left behind,
/// with a retransmission SSRC nobody was told, and, where forward error
/// correction was on, into the late answer to "stopped": that turns the
/// correction off under the running stream, `rtpulpfecenc` stops renumbering,
/// sequence numbers repeat and SRTP refuses them ("Unable to protect buffer",
/// code 9), which ends the sender. A channel the peer refused stays shut.
fn open_send_gates(inner: &Inner) {
    use gst_webrtc::WebRTCRTPTransceiverDirection as Direction;
    let connected = inner
        .webrtcbin
        .property::<gst_webrtc::WebRTCPeerConnectionState>("connection-state")
        == gst_webrtc::WebRTCPeerConnectionState::Connected;
    if !connected || !peer_certificate_verified(inner) {
        return;
    }
    // An open round or an owed offer ends in another call of this function.
    let settled = *inner
        .negotiation
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        == NegotiationState::Stable
        && !inner.offer_wanted.load(Ordering::SeqCst);
    let sends = |direction| matches!(direction, Direction::Sendonly | Direction::Sendrecv);
    for gate in inner
        .pipeline
        .iterate_elements()
        .into_iter()
        .flatten()
        .filter(|element| element.name().starts_with(SEND_GATE_PREFIX))
    {
        if !gate.property::<bool>("drop") {
            continue;
        }
        if gate_follows_offers(inner.mode, &gate.name()) {
            // Both what we want and what the last answer took: the first is
            // "inactive" until a restarted stream's first packet, the second
            // until its own answer.
            let answered = sender_transceiver(&gate).is_some_and(|transceiver| {
                sends(transceiver.property::<Direction>("direction"))
                    && sends(transceiver.property::<Direction>("current-direction"))
            });
            if !(settled && answered) {
                continue;
            }
        }
        gate.set_property("drop", false);
        // Video has to restart from a keyframe; audio ignores the request.
        if let Some(pad) = gate.static_pad("sink") {
            pad.push_event(
                gst_video::UpstreamForceKeyUnitEvent::builder()
                    .all_headers(true)
                    .build(),
            );
        }
    }
}

/// pulsesink reports its buffer as latency, and its default of 200 ms is
/// 200 ms of delay on everything the other side says. 80 ms still rides out
/// scheduling hiccups on a busy desktop.
/// shortcut: one value for every sound device, chosen without a listening test
/// on real hardware; lower it or make it follow underruns once that is done.
const SPEAKER_BUFFER_US: i64 = 80_000;

fn trim_speaker_buffer(sink: &gst::Element) {
    if sink
        .find_property("buffer-time")
        .is_some_and(|spec| spec.value_type() == glib::Type::I64)
    {
        sink.set_property("buffer-time", SPEAKER_BUFFER_US);
    }
}

fn make_audio_sink(preferred: &Option<String>, name: &str) -> gst::Element {
    if let Some(device) = non_empty(preferred) {
        if let Some(sink) = make_test_audio_sink(&device, name) {
            return sink;
        }
        if let Ok(sink) = gst::ElementFactory::make("pulsesink")
            .name(name)
            .property("device", &device)
            .property("async", false)
            .build()
        {
            trim_speaker_buffer(&sink);
            return sink;
        }
    }
    for factory in ["pulsesink", "autoaudiosink", "pipewiresink"] {
        if let Ok(sink) = gst::ElementFactory::make(factory)
            .name(name)
            .property("async", false)
            .build()
            .or_else(|_| make_element(factory, name))
        {
            trim_speaker_buffer(&sink);
            return sink;
        }
    }
    log::warn!("call engine: no audio sink available, remote audio discarded");
    gst::ElementFactory::make("fakesink")
        .name(name)
        .property("async", false)
        .build()
        .expect("fakesink is a core GStreamer element")
}

fn make_frame_appsink(
    name: &str,
    local: bool,
    raw_frame_tx: async_channel::Sender<RawVideoFrame>,
) -> Result<gst::Element, String> {
    let element = gst::ElementFactory::make("appsink")
        .name(name)
        .property("emit-signals", false)
        // A sink that waits for its first picture holds up the whole pipeline, and one a failed
        // camera leaves waiting cannot be taken down: the window would freeze.
        .property("async", false)
        .property("sync", false)
        .property("max-buffers", 2u32)
        .property("drop", true)
        .build()
        .map_err(|_| "GStreamer element appsink is not available".to_string())?;
    let appsink = element
        .clone()
        .dynamic_cast::<gst_app::AppSink>()
        .map_err(|_| "appsink element has an unexpected type".to_string())?;

    appsink.set_callbacks(
        gst_app::AppSinkCallbacks::builder()
            .new_sample(move |sink| {
                let sample = sink.pull_sample().map_err(|_| gst::FlowError::Eos)?;
                let buffer = sample.buffer().ok_or(gst::FlowError::Error)?;
                let caps = sample.caps().ok_or(gst::FlowError::Error)?;
                let info = gst_video::VideoInfo::from_caps(caps).map_err(|_| gst::FlowError::Error)?;
                if !local && !remote_frame_size_ok(info.width(), info.height()) {
                    // Never copy a frame a peer made enormous.
                    return Ok(gst::FlowSuccess::Ok);
                }
                let map = buffer.map_readable().map_err(|_| gst::FlowError::Error)?;
                let frame = RawVideoFrame {
                    width: info.width() as i32,
                    height: info.height() as i32,
                    stride: info.stride()[0] as usize,
                    data: map.as_slice().to_vec(),
                    local,
                };
                // Dropping frames when the UI is behind is preferable to
                // stalling the streaming thread.
                let _ = raw_frame_tx.try_send(frame);
                Ok(gst::FlowSuccess::Ok)
            })
            .build(),
    );
    Ok(element)
}

/// The largest remote video picture that is decoded and shown.
const MAX_REMOTE_VIDEO_WIDTH: u32 = 1920;
const MAX_REMOTE_VIDEO_HEIGHT: u32 = 1080;

fn remote_frame_size_ok(width: u32, height: u32) -> bool {
    width > 0
        && height > 0
        && width <= MAX_REMOTE_VIDEO_WIDTH
        && height <= MAX_REMOTE_VIDEO_HEIGHT
}

/// A scaler and a size limit in front of the colour conversion, so a peer
/// that sends a huge picture is shrunk before the RGBA copy is made.
fn remote_video_limit(seq: u32) -> Result<[gst::Element; 2], String> {
    let scale = make_element("videoscale", &format!("call-remote-video-scale-{seq}"))?;
    let caps = gst::Caps::builder("video/x-raw")
        .field("width", gst::IntRange::new(1, MAX_REMOTE_VIDEO_WIDTH as i32))
        .field("height", gst::IntRange::new(1, MAX_REMOTE_VIDEO_HEIGHT as i32))
        .build();
    let limit = gst::ElementFactory::make("capsfilter")
        .name(format!("call-remote-video-limit-{seq}"))
        .property("caps", &caps)
        .build()
        .map_err(|_| "GStreamer element capsfilter is not available".to_string())?;
    Ok([scale, limit])
}

fn video_caps_filter(
    name: &str,
    width: i32,
    height: i32,
    framerate: i32,
    format: Option<&str>,
) -> Result<gst::Element, String> {
    let mut builder = gst::Caps::builder("video/x-raw")
        .field("width", width)
        .field("height", height)
        .field("framerate", gst::Fraction::new(framerate, 1));
    if let Some(format) = format {
        builder = builder.field("format", format);
    }
    let caps = builder.build();
    gst::ElementFactory::make("capsfilter")
        .name(name)
        .property("caps", &caps)
        .build()
        .map_err(|_| "GStreamer element capsfilter is not available".to_string())
}

fn rgba_caps_filter(name: &str) -> Result<gst::Element, String> {
    let caps = gst::Caps::builder("video/x-raw").field("format", "RGBA").build();
    gst::ElementFactory::make("capsfilter")
        .name(name)
        .property("caps", &caps)
        .build()
        .map_err(|_| "GStreamer element capsfilter is not available".to_string())
}

/// The one H.264 profile every WebRTC receiver takes. Left to itself the
/// hardware encoder picks High, which an official desktop client's answer
/// drops (libwebrtc matches H.264 by profile).
fn h264_call_profile() -> gst::Caps {
    gst::Caps::builder("video/x-h264")
        .field("profile", "constrained-baseline")
        .build()
}

fn probe_hw_vah264_available() -> bool {
    static HW_H264_OK: OnceLock<bool> = OnceLock::new();
    *HW_H264_OK.get_or_init(|| {
        let Ok(enc) = gst::ElementFactory::make("vah264enc").build() else {
            return false;
        };
        let ok = enc.set_state(gst::State::Ready).is_ok()
            // A driver without the call profile sends VP8 instead.
            && enc
                .static_pad("src")
                .is_some_and(|pad| pad.query_caps(None).can_intersect(&h264_call_profile()));
        let _ = enc.set_state(gst::State::Null);
        ok
    })
}

fn make_vp8_encoder(name: &str, bitrate: i32) -> Result<gst::Element, String> {
    let enc = gst::ElementFactory::make("vp8enc")
        .name(name)
        .property("deadline", 1i64)
        .property("lag-in-frames", 0i32)
        .property("keyframe-max-dist", 60i32)
        .property("target-bitrate", bitrate)
        .build()
        .map_err(|_| "GStreamer element vp8enc is not available".to_string())?;
    enc.set_property_from_str("error-resilient", "partitions");
    enc.set_property_from_str("end-usage", "cbr");
    Ok(enc)
}

fn make_video_encode_pay_chain(
    prefix: &str,
    bitrate_bps: i32,
    prefer_hw_h264: bool,
    pt_vp8: u32,
) -> Result<(Vec<gst::Element>, gst::Element, String, bool), String> {
    if prefer_hw_h264 && probe_hw_vah264_available() {
        if let (Ok(enc), Ok(profile), Ok(parse), Ok(pay)) = (
            gst::ElementFactory::make("vah264enc")
                .name(format!("{prefix}-vah264"))
                .property("bitrate", (bitrate_bps / 1000).max(250) as u32)
                .property("key-int-max", 30u32)
                .property("b-frames", 0u32)
                .build(),
            gst::ElementFactory::make("capsfilter")
                .name(format!("{prefix}-h264profile"))
                .property("caps", h264_call_profile())
                .build(),
            gst::ElementFactory::make("h264parse")
                .name(format!("{prefix}-h264parse"))
                .property("config-interval", -1i32)
                .build(),
            gst::ElementFactory::make("rtph264pay")
                .name(format!("{prefix}-h264pay"))
                .property("pt", 102u32)
                .property("config-interval", 1i32)
                .build(),
        ) {
            return Ok((
                vec![enc.clone(), profile, parse, pay],
                enc,
                "H.264 (VA-API)".to_string(),
                true,
            ));
        }
    }
    let enc = make_vp8_encoder(&format!("{prefix}-vp8"), bitrate_bps)?;
    let pay = gst::ElementFactory::make("rtpvp8pay")
        .name(format!("{prefix}-pay"))
        .property("pt", pt_vp8)
        .build()
        .map_err(|_| "GStreamer element rtpvp8pay is not available".to_string())?;
    Ok((vec![enc.clone(), pay], enc, "VP8".to_string(), false))
}

fn make_netsim_element(name: &str, imp: NetworkImpairment) -> Option<gst::Element> {
    let elem = gst::ElementFactory::make("netsim")
        .name(name)
        .property("drop-probability", imp.drop_probability)
        .property("delay-probability", 1.0f32)
        .property("min-delay", imp.min_delay_ms)
        .property("max-delay", imp.max_delay_ms)
        .build()
        .ok()?;
    elem.set_property_from_str("delay-distribution", "uniform");
    Some(elem)
}

/// Discovers primary route-backed local IP addresses (plus loopback) for `libnice`
/// without enumerating virtual Docker/container bridges (`br-*`, `veth*`, `docker*`).
/// Prevents `libnice` from hitting `NICE_CANDIDATE_MAX_LOCAL_ADDRESSES` (64) SIGABRT
/// on container hosts and stops internal container subnet IPs from leaking in SDP.
pub(crate) fn discover_safe_ice_local_ips() -> Vec<String> {
    // RFC 8445 Section 5.1.1 + libnice: never mix 127.0.0.1 with non-loopback host
    // addresses (triggers libnice `nice_candidate_ice_local_preference_full` assert).
    // Route-backed UDP probes discover real LAN/VPN/IPv6 IPs while completely bypassing
    // Docker/Kubernetes virtual bridges (`br-*`, `veth*`, `docker*`).
    let mut ips = Vec::new();
    let v4_public = std::net::SocketAddr::from((std::net::Ipv4Addr::new(1, 1, 1, 1), 80));
    let v4_cgnat = std::net::SocketAddr::from((std::net::Ipv4Addr::new(100, 64, 0, 1), 80));
    let v6_public = std::net::SocketAddr::from((
        std::net::Ipv6Addr::new(0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1111),
        80,
    ));
    let probes = [
        ("0.0.0.0:0", v4_public),
        ("0.0.0.0:0", v4_cgnat),
        ("[::]:0", v6_public),
    ];
    for (bind_addr, target) in probes {
        if let Ok(sock) = std::net::UdpSocket::bind(bind_addr) {
            if sock.connect(target).is_ok() {
                if let Ok(local) = sock.local_addr() {
                    let ip = local.ip();
                    if !ip.is_unspecified() && !ip.is_multicast() && !ip.is_loopback() {
                        let ip_str = ip.to_string();
                        if !ips.contains(&ip_str) {
                            ips.push(ip_str);
                        }
                    }
                }
            }
        }
    }
    ips
}

/// `webrtcbin`'s ICE object and the libnice agent inside it.
fn ice_objects(webrtcbin: &gst::Element) -> Option<(glib::Object, Option<glib::Object>)> {
    webrtcbin.find_property("ice-agent")?;
    let ice = webrtcbin.property::<Option<glib::Object>>("ice-agent")?;
    let agent = ice
        .find_property("agent")
        .and_then(|_| ice.property::<Option<glib::Object>>("agent"));
    Some((ice, agent))
}

/// Makes this end the controlled ICE agent, as the callee is on the official
/// client; `webrtcbin` takes whoever writes the SDP offer for the controller.
fn set_ice_controlled(webrtcbin: &gst::Element) {
    if let Some(agent) = ice_objects(webrtcbin)
        .and_then(|(_, agent)| agent)
        .filter(|agent| agent.find_property("controlling-mode").is_some())
    {
        agent.set_property("controlling-mode", false);
    }
}

/// Whether the ICE library can send its relay connections through a proxy. The answer
/// depends only on the installed libraries, so the `webrtcbin` (and its ICE agent) built to
/// find out is built once, not for every route decision.
pub(crate) fn library_supports_proxy() -> bool {
    static SUPPORTS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SUPPORTS.get_or_init(|| {
        if ensure_gst_init().is_err() {
            return false;
        }
        let Ok(webrtcbin) = gst::ElementFactory::make("webrtcbin").build() else {
            return false;
        };
        ice_objects(&webrtcbin)
            .and_then(|(_, agent)| agent)
            .is_some_and(|agent| agent.find_property("proxy-type").is_some())
    })
}

/// libnice's numeric `NICE_PROXY_TYPE_*` value for a proxy scheme.
fn proxy_type_value(scheme: route::ProxyScheme) -> u32 {
    match scheme {
        route::ProxyScheme::Socks5 => 1,
        route::ProxyScheme::Http => 2,
    }
}

/// Points the ICE agent's TCP connections (TCP and TLS relays) at `proxy`.
fn apply_agent_proxy(webrtcbin: &gst::Element, proxy: &route::RelayProxy) -> Result<(), String> {
    let agent = ice_objects(webrtcbin)
        .and_then(|(_, agent)| agent)
        .filter(|agent| agent.find_property("proxy-type").is_some())
        .ok_or_else(|| "this GStreamer build cannot route calls through a proxy".to_string())?;
    let ip = proxy
        .ip()
        .ok_or_else(|| "the proxy address is not an IP address".to_string())?;
    // `proxy-type` is a plain guint in libnice (NiceProxyType: 1 = SOCKS5, 2 = HTTP),
    // not a registered enum, so it cannot be set from a string.
    agent.set_property("proxy-type", proxy_type_value(proxy.scheme));
    agent.set_property("proxy-ip", ip.to_string());
    agent.set_property("proxy-port", u32::from(proxy.port));
    if let Some(user) = &proxy.username {
        agent.set_property("proxy-username", user);
    }
    if let Some(pass) = &proxy.password {
        agent.set_property("proxy-password", pass);
    }
    log::info!("call engine: relay connections go through the app's proxy");
    Ok(())
}

fn configure_ice_local_addresses(webrtcbin: &gst::Element, relay_only: bool) {
    let Some((ice, agent)) = ice_objects(webrtcbin) else {
        return;
    };
    // libnice's UPnP discovery opens sockets on every interface (hundreds on a
    // host with container bridges) and keeps them after the call ends, so a
    // few calls exhaust the process's file limit. Calls connect through STUN
    // and the relays without it.
    if let Some(agent) = agent.filter(|agent| agent.find_property("upnp").is_some()) {
        agent.set_property("upnp", false);
    }
    let mut ips = discover_safe_ice_local_ips();
    if relay_only {
        // Only the route-backed address the relays are reached from: no
        // further LAN or VPN address is gathered.
        ips.truncate(1);
    }
    let mut added = 0usize;
    for ip in &ips {
        if ice.emit_by_name::<bool>("add-local-ip-address", &[ip]) {
            added += 1;
        }
    }
    log::info!(
        "call engine: scoped libnice ICE agent to {added}/{} safe local IP(s) (bypassing virtual bridges)",
        ips.len()
    );
}

fn configure_webrtc_transceivers(webrtcbin: &gst::Element) {
    for idx in 0i32..8 {
        let Some(tr) = webrtcbin
            .emit_by_name::<Option<gst_webrtc::WebRTCRTPTransceiver>>("get-transceiver", &[&idx])
        else {
            break;
        };
        if tr.find_property("do-nack").is_some() {
            tr.set_property("do-nack", true);
        }
        // Enable ULPFEC (rtpulpfecenc/rtpulpfecdec) on video transceivers (mlineindex > 0).
        if tr.mlineindex() > 0 {
            if tr.find_property("fec-type").is_some() {
                tr.set_property_from_str("fec-type", "ulp-red");
            }
            if tr.find_property("fec-percentage").is_some() {
                tr.set_property("fec-percentage", 25u32);
            }
        }
    }
}

/// The capture devices in `/dev` as (path, name) pairs. Blocking.
pub(crate) fn v4l2_cameras() -> Vec<(String, String)> {
    let mut devices = Vec::new();
    let Ok(entries) = std::fs::read_dir("/dev") else {
        return devices;
    };
    let mut names: Vec<String> = entries
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| {
            name.strip_prefix("video")
                .is_some_and(|suffix| suffix.chars().all(|c| c.is_ascii_digit()))
        })
        .collect();
    // /dev/video2 before /dev/video10.
    names.sort_by_key(|name| name[5..].parse::<u32>().unwrap_or(u32::MAX));
    for name in names {
        let path = format!("/dev/{name}");
        // A camera also has metadata nodes; those give no picture.
        if !is_video_capture_device(&path) {
            continue;
        }
        let label = std::fs::read_to_string(format!("/sys/class/video4linux/{name}/name"))
            .ok()
            .map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| path.clone());
        devices.push((path, label));
    }
    devices
}

/// A camera picked for use.
pub(crate) enum Camera {
    /// A `/dev/videoN` path.
    Device(String),
    /// One of the desktop's, for the Flatpak: the connection it is read from, and what follows
    /// `pipewiresrc fd=…` in a pipeline that reads it.
    Portal(OwnedFd, String),
}

/// The `configured` camera, or the first one if that is missing or none is configured, with a
/// label for the logs. Blocking.
pub(crate) fn choose_camera(configured: Option<&str>) -> Result<(Camera, String), String> {
    if let Some(path) = configured.filter(|path| Path::new(path).exists()) {
        return Ok((Camera::Device(path.to_string()), path.to_string()));
    }
    let (camera, id, label) = match v4l2_cameras().into_iter().next() {
        Some((path, label)) => (Camera::Device(path.clone()), path, label),
        None if portal::in_flatpak() => {
            let (fd, mut cameras) = portal_cameras()?;
            if cameras.is_empty() {
                return Err("no camera was found".to_string());
            }
            let index = cameras.iter().position(|camera| Some(&*camera.id) == configured);
            let camera = cameras.swap_remove(index.unwrap_or(0));
            (Camera::Portal(fd, camera.source), camera.id, camera.label)
        }
        None if crate::utils::in_snap() => {
            return Err("no camera was found, or it is not allowed yet: see Settings › Apps".to_string());
        }
        None => return Err("no camera was found".to_string()),
    };
    if let Some(missing) = configured.filter(|configured| *configured != id) {
        log::warn!("camera: configured device {missing} is missing, using the first camera");
    }
    Ok((camera, format!("{id} ({label})")))
}

struct PortalCamera {
    id: String,
    label: String,
    /// See [`Camera::Portal`].
    source: String,
}

/// The cameras the desktop shares with the Flatpak, the preferred one first, and the connection
/// they are on. Blocking.
fn portal_cameras() -> Result<(OwnedFd, Vec<PortalCamera>), String> {
    // GStreamer has a single one of these providers for the whole program.
    static PROVIDER_IN_USE: Mutex<()> = Mutex::new(());
    let _guard = PROVIDER_IN_USE.lock().unwrap_or_else(|poisoned| poisoned.into_inner());

    ensure_gst_init()?;
    let provider = gst::DeviceProviderFactory::by_name("pipewiredeviceprovider")
        .ok_or("GStreamer's PipeWire plugin is not available")?;
    let fd = portal::open_camera()?;
    provider.set_property("fd", fd.as_raw_fd());
    provider.start().map_err(|_| "the desktop's cameras could not be listed")?;
    // The session manager may take a moment to show the cameras to a new connection.
    let mut devices = provider.devices();
    for _ in 0..40 {
        if !devices.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
        devices = provider.devices();
    }
    provider.stop();

    let mut cameras: Vec<PortalCamera> = Vec::new();
    for device in devices.iter().filter(|device| device.has_classes("Video/Source")) {
        let property = |name| device.properties()?.get::<String>(name).ok();
        let (Some(id), Some(Ok(serial))) =
            (property("node.name"), property("object.serial").map(|serial| serial.parse::<u64>()))
        else {
            continue;
        };
        // The provider can list a camera twice.
        if cameras.iter().any(|known| known.id == id) {
            continue;
        }
        let caps = portal_camera_caps(&device.caps().unwrap_or_else(gst::Caps::new_empty));
        // Copied frames, as for the screen share; and never the clock of a pipeline whose camera
        // can go at any time.
        let source = format!(
            "target-object={serial} always-copy=true do-timestamp=true provide-clock=false ! {caps}"
        );
        cameras.push(PortalCamera { id, label: device.display_name().to_string(), source });
    }
    Ok((fd, cameras))
}

/// Which of the pictures a PipeWire camera `offered` to ask for: the one nearest to what is sent.
/// It has to be one of them, because PipeWire does not look for another size or rate. After it any
/// picture will do, for a camera that another program has already started with a different one.
fn portal_camera_caps(offered: &gst::Caps) -> String {
    let any = "video/x-raw";
    let nearest = offered
        .intersect(&gst::Caps::new_empty_simple(any))
        .iter()
        .filter_map(|picture| {
            let mut picture = picture.to_owned();
            for (field, wanted) in [("width", 640), ("height", 480)] {
                if picture.has_field(field) {
                    picture.fixate_field_nearest_int(field, wanted);
                }
            }
            if picture.has_field("framerate") {
                picture.fixate_field_nearest_fraction("framerate", gst::Fraction::new(30, 1));
            }
            picture.fixate();
            let format = picture.get::<String>("format").ok()?;
            let width = picture.get::<i32>("width").ok()?;
            let height = picture.get::<i32>("height").ok()?;
            // Not every camera lists a rate.
            let rate = picture.get::<gst::Fraction>("framerate").ok();
            let slow = rate.is_some_and(|rate| rate < gst::Fraction::new(24, 1));
            let rate = rate.map_or_else(String::new, |rate| {
                format!(",framerate={}/{}", rate.numer(), rate.denom())
            });
            let distance = (width - 640).abs() + (height - 480).abs();
            let caps = format!("{any},format={format},width={width},height={height}{rate};{any}");
            Some(((slow, distance), caps))
        })
        .min_by_key(|(score, _)| *score);
    nearest.map_or_else(|| any.to_string(), |(_, caps)| caps)
}

/// The source for the camera `device` names, with a label for the logs (see [`choose_camera`]).
/// A test picture only for the QA sandbox, which asks for it by name: nobody without a camera
/// sends one.
fn camera_source(device: Option<&str>, name: &str) -> Result<(gst::Element, String), String> {
    match device {
        Some("videotestsrc") => {
            let test = make_element("videotestsrc", name)?;
            test.set_property("is-live", true);
            return Ok((test, "videotestsrc".into()));
        }
        // It opens and then fails without a picture, as one that another program holds.
        #[cfg(test)]
        Some("busy") => {
            let busy = "fakesrc is-live=true name=call-camera-busy ! identity error-after=1 name=call-camera-fails";
            let bin = gst::parse::bin_from_description_with_name(busy, true, name).unwrap();
            return Ok((bin.upcast(), "busy".into()));
        }
        // It does not even start, as a portal camera that another program holds.
        #[cfg(test)]
        Some("refuses") => {
            let refuses = "fakesrc is-live=true fakesink name=call-camera-refuses state-error=ready-to-paused";
            let bin = gst::parse::bin_from_description_with_name(refuses, true, name).unwrap();
            return Ok((bin.upcast(), "refuses".into()));
        }
        _ => {}
    }
    let (camera, label) = choose_camera(device)?;
    let source = match camera {
        Camera::Device(path) => {
            let source = make_element("v4l2src", name)?;
            source.set_property("device", path);
            source
        }
        Camera::Portal(fd, source) => {
            // The chains behind it take 30 pictures a second, whatever this camera gives. PipeWire
            // says nothing about a camera that was unplugged; the watchdog does, after five seconds.
            // Known gap: it starts on the caller's thread. A media server that hangs holds that up for
            // 30 s, as it does when the microphone starts.
            let source = format!(
                "pipewiresrc name={name}-pipewire fd={} {source} \
                 ! watchdog name={name}-watchdog timeout=5000 ! videorate skip-to-first=true",
                fd.as_raw_fd()
            );
            let source = gst::parse::bin_from_description_with_name(&source, true, name)
                .map_err(|e| e.message().to_string())?;
            // The connection stays open for as long as the source is there.
            source.add_weak_ref_notify(move || drop(fd));
            source.upcast()
        }
    };
    Ok((source, label))
}

/// Why a camera that is there does not start.
const CAMERA_REFUSED: &str = "another program may be using it";

/// What the window says about a camera that failed.
fn camera_failure(error: &glib::Error) -> String {
    if error.matches(gst::StreamError::Failed) {
        // GStreamer's own words: "Watchdog triggered", "Internal data stream error."
        return "it sends no picture".to_string();
    }
    error.to_string()
}

/// Turns the RGBA frames an appsink hands over into textures on the GTK main thread and sends
/// them as `LocalVideoFrame` or `RemoteVideoFrame` events.
fn spawn_frame_bridge(
    raw_frame_rx: async_channel::Receiver<RawVideoFrame>,
    event_tx: async_channel::Sender<EngineEvent>,
) {
    glib::spawn_future_local(async move {
        while let Ok(frame) = raw_frame_rx.recv().await {
            if frame.width <= 0 || frame.height <= 0 {
                continue;
            }
            let bytes = glib::Bytes::from_owned(frame.data);
            let texture = gdk::MemoryTexture::new(
                frame.width,
                frame.height,
                gdk::MemoryFormat::R8g8b8a8,
                &bytes,
                frame.stride,
            );
            let event = if frame.local {
                EngineEvent::LocalVideoFrame(texture)
            } else {
                EngineEvent::RemoteVideoFrame(texture)
            };
            if event_tx.send(event).await.is_err() {
                break;
            }
        }
    });
}

/// The camera on its own, shown before a call's media runs: while a video call rings, or when
/// the camera is switched on before the call is connected. It must be stopped before the call
/// engine opens the same device, since a V4L2 camera streams to one pipeline at a time.
pub(crate) struct CameraPreview {
    pipeline: gst::Pipeline,
    /// Removes the bus watch when the preview goes.
    _bus_watch: gst::bus::BusWatchGuard,
}

impl CameraPreview {
    pub(crate) fn start(
        video_device: Option<String>,
        event_tx: async_channel::Sender<EngineEvent>,
    ) -> Result<Self, String> {
        ensure_gst_init()?;
        let pipeline = gst::Pipeline::with_name("call-camera-preview");
        let (source, label) = camera_source(non_empty(&video_device).as_deref(), "call-preview-camera")?;
        let (raw_frame_tx, raw_frame_rx) = async_channel::bounded::<RawVideoFrame>(4);
        let elements = [
            source,
            make_element("videoconvert", "call-preview-convert")?,
            make_element("videoscale", "call-preview-scale")?,
            video_caps_filter("call-preview-caps", 640, 480, 30, None)?,
            make_element("videoconvert", "call-preview-rgba-convert")?,
            rgba_caps_filter("call-preview-rgba")?,
            make_frame_appsink("call-preview-sink", true, raw_frame_tx)?,
        ];
        let refs: Vec<&gst::Element> = elements.iter().collect();
        add_all(&pipeline, &refs)?;
        link_all(&refs)?;
        spawn_frame_bridge(raw_frame_rx, event_tx.clone());

        let bus = pipeline.bus().ok_or("camera preview pipeline has no bus")?;
        let watch_label = label.clone();
        let weak_pipeline = pipeline.downgrade();
        let watch = bus
            .add_watch_local(move |_, message| {
                if let gst::MessageView::Error(err) = message.view() {
                    log::warn!(
                        "call camera: preview of {watch_label} failed: {} ({:?})",
                        err.error(),
                        err.debug()
                    );
                    // GStreamer does not stop a pipeline on an error: free the camera here.
                    if let Some(pipeline) = weak_pipeline.upgrade() {
                        let _ = pipeline.set_state(gst::State::Null);
                    }
                    let _ = event_tx.try_send(EngineEvent::CameraFailed(camera_failure(&err.error())));
                    return glib::ControlFlow::Break;
                }
                glib::ControlFlow::Continue
            })
            .map_err(|e| format!("camera preview bus watch failed: {e}"))?;
        // Before it starts: dropped after a refusal, it lets go of the camera.
        let preview = Self { pipeline, _bus_watch: watch };
        let pipeline = &preview.pipeline;
        pipeline
            .set_state(gst::State::Ready)
            .map_err(|_| format!("{label} could not be opened"))?;
        pipeline.set_state(gst::State::Playing).map_err(|_| CAMERA_REFUSED)?;
        log::info!("call camera: preview from {label}");
        Ok(preview)
    }
}

impl Drop for CameraPreview {
    fn drop(&mut self) {
        let _ = self.pipeline.set_state(gst::State::Null);
        log::info!("call camera: preview stopped");
    }
}

/// Builds, adds and links the camera sender chain, returning its elements
/// so the chain can be torn down when the camera is toggled off.
fn build_camera(inner: &Arc<Inner>) -> Result<Vec<gst::Element>, String> {
    let device = inner
        .video_device
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    let device = non_empty(&device);

    let (source, label) = camera_source(device.as_deref(), "call-camera")?;
    log::info!("call camera: sending from {label}");

    let convert = make_element("videoconvert", "call-camera-convert")?;
    let scale = make_element("videoscale", "call-camera-scale")?;
    let caps = video_caps_filter("call-camera-caps", 640, 480, 30, None)?;
    let tee = gst::ElementFactory::make("tee")
        .name("call-camera-tee")
        .property("allow-not-linked", true)
        .build()
        .map_err(|_| "GStreamer element tee is not available".to_string())?;
    let preview_queue = make_element("queue", "call-camera-preview-queue")?;
    let preview_convert = make_element("videoconvert", "call-camera-preview-convert")?;
    let preview_caps = rgba_caps_filter("call-camera-preview-caps")?;
    let preview_sink = make_frame_appsink("call-local-preview", true, inner.raw_frame_tx.clone())?;
    let send_queue = make_element("queue", "call-camera-send-queue")?;
    let (enc_chain, primary_enc, codec_name, is_hw) =
        make_video_encode_pay_chain("call-camera", 900_000, inner.prefer_hw_h264, 96)?;
    let out_queue = make_element("queue", "call-camera-out-queue")?;

    let mut encode_branch: Vec<gst::Element> = vec![send_queue];
    encode_branch.extend(enc_chain);
    let gate = make_send_gate(&inner.webrtcbin, inner.mode, "camera", peer_certificate_passed(inner))?;
    encode_branch.push(out_queue);
    encode_branch.push(gate.clone());

    let mut elements = vec![
        source,
        convert,
        scale,
        caps,
        tee.clone(),
        preview_queue,
        preview_convert,
        preview_caps,
        preview_sink,
    ];
    elements.extend(encode_branch.iter().cloned());

    let refs: Vec<&gst::Element> = elements.iter().collect();
    let wire_result = (|| -> Result<(), String> {
        add_all(&inner.pipeline, &refs)?;
        // Opened before it is offered: a camera that cannot be opened stops here, and not the
        // pipeline with the sound in it.
        elements[0]
            .set_state(gst::State::Ready)
            .map_err(|_| format!("{label} could not be opened"))?;
        link_all(&refs[0..5])?;
        link_all(&[&elements[4], &elements[5], &elements[6], &elements[7], &elements[8]])?;
        let mut enc_refs: Vec<&gst::Element> = vec![&tee];
        enc_refs.extend(encode_branch.iter());
        link_all(&enc_refs)?;
        gate.link(&inner.webrtcbin)
            .map_err(|_| "failed to link camera to webrtcbin".to_string())?;
        Ok(())
    })();
    if let Err(error) = wire_result {
        teardown_elements(&inner.pipeline, elements);
        return Err(error);
    }
    offer_when_flowing(inner, &gate);
    // The camera last, when all that takes its pictures runs. It can still refuse.
    sync_all(&refs[1..]);
    if elements[0].sync_state_with_parent().is_err() {
        remove_sender(inner, elements);
        return Err(CAMERA_REFUSED.to_string());
    }
    configure_webrtc_transceivers(&inner.webrtcbin);
    *inner
        .camera_encoder
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = Some((primary_enc, codec_name.clone(), is_hw));
    *inner
        .active_video_codec
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = (codec_name, is_hw);
    Ok(elements)
}

/// Where a screen share is read from.
#[derive(Clone, Copy, Debug)]
pub(crate) enum ScreenSource {
    /// An X11 session: the root window.
    X11,
    /// A Wayland session: a PipeWire stream the desktop portal opened (the
    /// descriptor stays open for as long as the share runs).
    Portal { fd: i32, node_id: u32 },
}

fn build_screen_share(inner: &Arc<Inner>, origin: ScreenSource) -> Result<Vec<gst::Element>, String> {
    let source = match origin {
        ScreenSource::X11 => gst::ElementFactory::make("ximagesrc")
            .name("call-screen")
            .property("use-damage", false)
            .build()
            .map_err(|_| "GStreamer element ximagesrc is not available".to_string())?,
        ScreenSource::Portal { fd, node_id } => {
            let source = make_element("pipewiresrc", "call-screen")?;
            source.set_property("fd", fd);
            source.set_property("path", node_id.to_string());
            // Shared-memory frames, not DMA buffers the scaler cannot read.
            if source.find_property("always-copy").is_some() {
                source.set_property("always-copy", true);
            }
            if source.find_property("do-timestamp").is_some() {
                source.set_property("do-timestamp", true);
            }
            source
        }
    };
    let convert = make_element("videoconvert", "call-screen-convert")?;
    let scale = make_element("videoscale", "call-screen-scale")?;
    let caps = video_caps_filter("call-screen-caps", 1280, 720, 15, None)?;
    let encoder = make_vp8_encoder("call-screen-vp8", 1_500_000)?;
    let payloader = gst::ElementFactory::make("rtpvp8pay")
        .name("call-screen-pay")
        .property("pt", 98u32)
        .build()
        .map_err(|_| "GStreamer element rtpvp8pay is not available".to_string())?;
    let queue = make_element("queue", "call-screen-queue")?;

    let gate = make_send_gate(&inner.webrtcbin, inner.mode, "screen", peer_certificate_passed(inner))?;
    // Scaled to the sent size first, so the colour conversion handles 1280x720 frames
    // rather than every pixel of the shared screen (a 4K monitor is nine times as many).
    let elements = vec![source, scale, convert, caps, encoder, payloader, queue, gate.clone()];
    let refs: Vec<&gst::Element> = elements.iter().collect();
    let wire_result = (|| -> Result<(), String> {
        add_all(&inner.pipeline, &refs)?;
        link_all(&refs)?;
        gate.link(&inner.webrtcbin)
            .map_err(|_| "failed to link screen share to webrtcbin".to_string())?;
        Ok(())
    })();
    if let Err(error) = wire_result {
        teardown_elements(&inner.pipeline, elements);
        return Err(error);
    }
    offer_when_flowing(inner, &gate);
    sync_all(&refs);
    Ok(elements)
}

// Call recordings (private 0700 directory, 0600 files)

pub(crate) fn recordings_dir() -> PathBuf {
    glib::user_data_dir().join("apsis-messenger/call-recordings")
}

fn ensure_recordings_dir() -> Result<PathBuf, String> {
    use std::os::unix::fs::PermissionsExt;

    let dir = recordings_dir();
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("could not create call recordings directory: {e}"))?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("could not secure call recordings directory: {e}"))?;
    Ok(dir)
}

/// `call-<milliseconds>[-<n>].ogg`: unique per attempt, never a name that exists.
fn recording_file_name(stamp_ms: u128, attempt: u32) -> String {
    if attempt == 0 {
        format!("call-{stamp_ms}.ogg")
    } else {
        format!("call-{stamp_ms}-{attempt}.ogg")
    }
}

fn new_recording_path() -> Result<PathBuf, String> {
    new_recording_path_in(&ensure_recordings_dir()?)
}

fn new_recording_path_in(dir: &Path) -> Result<PathBuf, String> {
    use std::os::unix::fs::OpenOptionsExt;

    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or(0);
    for attempt in 0..1000 {
        let path = dir.join(recording_file_name(stamp, attempt));
        // Created with 0600 up-front, and only if it is new: an earlier
        // recording is never truncated. GStreamer's filesink then writes
        // into this (empty) file.
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(_) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("could not create call recording file: {e}")),
        }
    }
    Err("could not find a free call recording file name".to_string())
}

// Remote (receive) chains, built from webrtcbin's pad-added signal

fn caps_structure(pad: &gst::Pad) -> Option<gst::Structure> {
    let caps = pad
        .current_caps()
        .filter(|caps| caps.structure(0).is_some())
        .unwrap_or_else(|| pad.query_caps(None));
    caps.structure(0).map(|structure| structure.to_owned())
}

/// Drops what the peer sends over the call's DTLS link that is not media,
/// while nothing of ours reads it. An official client always opens an SCTP data
/// channel there. `webrtcbin` has a pad for that data and links it only when a
/// data channel is negotiated; unlinked, the first such packet returns
/// not-linked all the way up to the socket source and nothing is received any
/// more ("nicesrc: Internal data stream error", seen with GStreamer 1.28.2).
/// shortcut: the peer's data channel stays closed, so its mute and camera
/// state do not arrive; answer the SCTP association to get them.
fn drop_unclaimed_dtls_data(webrtcbin: &gst::Element) {
    let Some(bin) = webrtcbin.downcast_ref::<gst::Bin>() else {
        return;
    };
    bin.connect_deep_element_added(|_bin, _sub_bin, element| {
        if element.type_().name() != "TransportReceiveBin" {
            return;
        }
        let Some(pad) = element.static_pad("data_src") else {
            return;
        };
        log::debug!("call engine: guarding the data pad of {}", element.name());
        pad.add_probe(
            gst::PadProbeType::BUFFER | gst::PadProbeType::BUFFER_LIST,
            |pad, _info| {
                if pad.is_linked() {
                    gst::PadProbeReturn::Ok
                } else {
                    gst::PadProbeReturn::Drop
                }
            },
        );
    });
}

/// Answers `webrtcbin` when it asks what the branch behind a receive pad
/// takes. Asked while it writes an offer, the real answer (the one codec
/// flowing) would cut the section down to that codec and renumber the
/// retransmission and FEC streams of everything else in the call.
fn keep_declared_formats(pad: &gst::Pad) {
    pad.add_probe(gst::PadProbeType::QUERY_DOWNSTREAM, |_pad, info| {
        if let Some(gst::PadProbeData::Query(query)) = &mut info.data {
            if let gst::QueryViewMut::Caps(query) = query.view_mut() {
                let anything = query
                    .filter()
                    .map(|filter| filter.to_owned())
                    .unwrap_or_else(gst::Caps::new_any);
                query.set_result(&anything);
                return gst::PadProbeReturn::Handled;
            }
        }
        gst::PadProbeReturn::Ok
    });
}

fn handle_remote_pad(inner: &Arc<Inner>, pad: &gst::Pad) {
    if pad.direction() != gst::PadDirection::Src {
        return;
    }
    let Some(structure) = caps_structure(pad) else {
        log::debug!("call engine: ignoring webrtcbin pad without caps");
        return;
    };
    let media = structure.get::<String>("media").unwrap_or_default();
    let encoding = structure
        .get::<String>("encoding-name")
        .unwrap_or_default()
        .to_ascii_uppercase();

    let result = if media == "audio" || encoding == "OPUS" {
        build_remote_audio(inner, pad)
    } else if media == "video" || ["VP8", "VP9", "H264"].contains(&encoding.as_str()) {
        if inner.mode == EngineMode::P2p {
            keep_declared_formats(pad);
        }
        build_remote_video(inner, pad, &encoding)
    } else {
        log::debug!("call engine: ignoring remote {media}/{encoding} pad");
        return;
    };
    if let Err(error) = result {
        inner.send_error(format!("could not set up remote media: {error}"));
    }
}

fn link_remote_pad(pad: &gst::Pad, first: &gst::Element) -> Result<(), String> {
    let sink_pad = first
        .static_pad("sink")
        .ok_or_else(|| "decode chain has no sink pad".to_string())?;
    pad.link(&sink_pad)
        .map(|_| ())
        .map_err(|_| "failed to link remote pad to decode chain".to_string())
}

/// Length in milliseconds of one Opus packet, from its TOC byte (RFC 6716, 3.1).
fn opus_packet_ms(packet: &[u8]) -> Option<u32> {
    let toc = *packet.first()?;
    // Frame length in units of 2.5 ms: SILK, hybrid, then CELT configurations.
    let frame = match toc >> 3 {
        config @ 0..=11 => [4, 8, 16, 24][usize::from(config % 4)],
        config @ 12..=15 => [4, 8][usize::from(config % 2)],
        config => [1, 2, 4, 8][usize::from(config % 4)],
    };
    let frames = match toc & 3 {
        0 => 1,
        1 | 2 => 2,
        _ => u32::from(*packet.get(1)? & 0x3F),
    };
    Some(frame * frames * 5 / 2)
}

/// What the decoder really holds back with in-band FEC: one packet, which
/// WebRTC senders keep at 60 ms or less.
const OPUS_FEC_HOLD_MS: u64 = 60;

/// opusdec declares 120 ms of latency whenever in-band FEC is on, whatever
/// the packet length, but all it holds back is one packet (it waits for the
/// next one to repair a loss). The rest is delay added to every call for
/// nothing. The latency answer is cut down to `OPUS_FEC_HOLD_MS`, and put
/// back if a sender turns out to use longer packets.
fn trim_opus_fec_latency(decoder: &gst::Element) {
    const DECLARED_MS: u64 = 120;
    if !decoder.property::<bool>("use-inband-fec") {
        return;
    }
    let (Some(sink_pad), Some(src_pad)) = (decoder.static_pad("sink"), decoder.static_pad("src"))
    else {
        return;
    };
    let hold_ms = Arc::new(std::sync::atomic::AtomicU64::new(OPUS_FEC_HOLD_MS));
    let seen = hold_ms.clone();
    let weak_decoder = decoder.downgrade();
    sink_pad.add_probe(gst::PadProbeType::BUFFER, move |_pad, info| {
        if seen.load(Ordering::Relaxed) < DECLARED_MS {
            let long_packet = info
                .buffer()
                .and_then(|buffer| buffer.map_readable().ok())
                .and_then(|map| opus_packet_ms(&map))
                .is_some_and(|ms| u64::from(ms) > OPUS_FEC_HOLD_MS);
            if long_packet {
                seen.store(DECLARED_MS, Ordering::Relaxed);
                if let Some(decoder) = weak_decoder.upgrade() {
                    // The bus watch redistributes the pipeline latency on this.
                    let _ = decoder
                        .post_message(gst::message::Latency::builder().src(&decoder).build());
                }
            }
        }
        gst::PadProbeReturn::Ok
    });
    // PULL on a query probe means: after the element has answered.
    src_pad.add_probe(
        gst::PadProbeType::QUERY_UPSTREAM | gst::PadProbeType::PULL,
        move |_pad, info| {
            if let Some(gst::PadProbeData::Query(ref mut query)) = info.data {
                if let gst::QueryViewMut::Latency(ref mut latency) = query.view_mut() {
                    let excess = gst::ClockTime::from_mseconds(
                        DECLARED_MS - hold_ms.load(Ordering::Relaxed),
                    );
                    let (live, min, max) = latency.result();
                    latency.set(
                        live,
                        min.saturating_sub(excess),
                        max.map(|max| max.saturating_sub(excess)),
                    );
                }
            }
            gst::PadProbeReturn::Ok
        },
    );
}

/// shortcut: 100 ms is tuned on the lab's loopback, not on a real microphone
/// and speaker; revisit with a listening test.
const AEC_REFERENCE_LEAD: gst::ClockTime = gst::ClockTime::from_mseconds(100);

/// The lead, one 10 ms mix block and 30 ms to spare, less the 80 ms speaker
/// buffer (`SPEAKER_BUFFER_US`).
const AEC_MIX_HEADROOM: gst::ClockTime = gst::ClockTime::from_mseconds(60);

/// Feeds one remote stream into the echo canceller's reference: every stream
/// joins one mix that ends in the echo probe, so a group call's canceller
/// hears all its speakers. Playback is a separate branch and is not touched.
///
/// The probe hands the canceller the sample due `pipeline latency - latency
/// declared ahead of the probe` after it was stamped, and silence if that
/// sample has not arrived yet. In front of the speaker that margin is only
/// the sound card buffer, so a jittery link starved the canceller for whole
/// calls. This branch declares `AEC_REFERENCE_LEAD` at most, which makes the
/// margin the pipeline latency less that lead: it grows with the receive
/// buffer, as the speaker's own tolerance does. The lead cannot be zero, the
/// canceller needs the reference ahead of the echo.
///
/// With several streams the mix waits for every one of them, and a member who
/// is connected and silent (most of a group call, most of the time) makes it
/// wait the whole receive latency for each block. That is later than the probe
/// accepts once the speaker buffer is under the lead plus one block, so the
/// canceller got silence for as long as anyone was silent. From the second
/// stream on, the mix is told `AEC_MIX_HEADROOM` less latency than the streams
/// have and gives up on a silent one that much sooner. The price: a talker's
/// packet later than `receive latency - 80 ms` misses the mix.
/// shortcut: the silent member is a lab stand-in (`qa_add_idle_speaker`, run at
/// the margin of an 80 ms sound card buffer); no real group call yet.
fn link_aec_reference(inner: &Arc<Inner>, tee: &gst::Element, seq: u32) -> Result<(), String> {
    let mut mixer_slot = inner
        .aec_ref_mixer
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if mixer_slot.is_none() {
        let mixer = make_element("audiomixer", "call-aec-ref-mixer")?;
        // Begin at the first speaker's time; the default mixes silence for
        // every second the call ran before anyone was heard.
        mixer.set_property_from_str("start-time-selection", "first");
        let caps = gst::ElementFactory::make("capsfilter")
            .name("call-aec-ref-caps")
            .property("caps", dsp_audio_caps())
            .build()
            .map_err(|_| "GStreamer element capsfilter is not available".to_string())?;
        if let Some(pad) = caps.static_pad("src") {
            let lead_ms = inner.aec_ref_lead_ms.clone();
            // PULL on a query probe means: after the elements have answered.
            pad.add_probe(
                gst::PadProbeType::QUERY_UPSTREAM | gst::PadProbeType::PULL,
                move |_pad, info| {
                    if let Some(gst::PadProbeData::Query(ref mut query)) = info.data {
                        if let gst::QueryViewMut::Latency(ref mut latency) = query.view_mut() {
                            let lead = gst::ClockTime::from_mseconds(lead_ms.load(Ordering::Relaxed));
                            let (live, min, max) = latency.result();
                            latency.set(live, min.min(lead), max);
                        }
                    }
                    gst::PadProbeReturn::Ok
                },
            );
        }
        let sink = gst::ElementFactory::make("fakesink")
            .name("call-aec-ref-sink")
            .property("async", false)
            .build()
            .map_err(|_| "GStreamer element fakesink is not available".to_string())?;
        // Taken last, so a missing element above does not cost the probe.
        let probe = inner
            .aec_probe
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        // No probe: this build has no echo canceller to feed.
        let Some(probe) = probe else { return Ok(()) };
        let chain = [&mixer, &caps, &probe, &sink];
        if let Err(error) = add_all(&inner.pipeline, &chain).and_then(|()| link_all(&chain)) {
            teardown_elements(&inner.pipeline, chain.iter().map(|element| (*element).clone()).collect());
            return Err(error);
        }
        sync_all(&chain);
        *mixer_slot = Some(mixer);
    }
    let Some(mixer) = mixer_slot.as_ref() else { return Ok(()) };
    // Leaky: whatever happens to the mix, this branch must never hold up the tee
    // that also feeds the speaker.
    let queue = gst::ElementFactory::make("queue")
        .name(format!("call-aec-ref-queue-{seq}"))
        .property_from_str("leaky", "downstream")
        .build()
        .map_err(|_| "GStreamer element queue is not available".to_string())?;
    if let Some(pad) = queue.static_pad("src") {
        // One speaker leaving must not end the mix for the others.
        pad.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, |_pad, info| match info.data {
            Some(gst::PadProbeData::Event(ref event)) if event.type_() == gst::EventType::Eos => {
                gst::PadProbeReturn::Drop
            }
            _ => gst::PadProbeReturn::Ok,
        });
        let streams = inner.aec_ref_streams.clone();
        pad.add_probe(
            gst::PadProbeType::QUERY_UPSTREAM | gst::PadProbeType::PULL,
            move |_pad, info| {
                if let Some(gst::PadProbeData::Query(ref mut query)) = info.data {
                    if let gst::QueryViewMut::Latency(ref mut latency) = query.view_mut() {
                        if streams.load(Ordering::Relaxed) > 1 {
                            let (live, min, max) = latency.result();
                            latency.set(live, min.saturating_sub(AEC_MIX_HEADROOM), max);
                        }
                    }
                }
                gst::PadProbeReturn::Ok
            },
        );
    }
    add_all(&inner.pipeline, &[&queue])?;
    if let Err(error) = link_all(&[tee, &queue, mixer]) {
        // A half-linked queue would stop the tee, and with it the speaker.
        teardown_elements(&inner.pipeline, vec![queue]);
        return Err(error);
    }
    sync_all(&[&queue]);
    if inner.aec_ref_streams.fetch_add(1, Ordering::Relaxed) == 1 {
        // The second stream: have the mix ask for its (now shorter) latency again.
        let _ = mixer.post_message(gst::message::Latency::builder().src(mixer).build());
    }
    Ok(())
}

fn build_remote_audio(inner: &Arc<Inner>, pad: &gst::Pad) -> Result<(), String> {
    let seq = inner.remote_pad_seq.fetch_add(1, Ordering::Relaxed);
    let queue = make_element("queue", &format!("call-remote-audio-queue-{seq}"))?;
    let depay = make_element("rtpopusdepay", &format!("call-remote-opus-depay-{seq}"))?;
    let decoder = gst::ElementFactory::make("opusdec")
        .name(format!("call-remote-opus-dec-{seq}"))
        .property("plc", true)
        .property("use-inband-fec", true)
        .build()
        .or_else(|_| make_element("opusdec", &format!("call-remote-opus-dec-{seq}")))?;
    trim_opus_fec_latency(&decoder);
    let convert = make_element("audioconvert", &format!("call-remote-audio-convert-{seq}"))?;
    let resample = make_element("audioresample", &format!("call-remote-audio-resample-{seq}"))?;
    let volume = make_element("volume", &format!("call-speaker-volume-{seq}"))?;
    let tee = gst::ElementFactory::make("tee")
        .name(format!("call-remote-audio-tee-{seq}"))
        .property("allow-not-linked", true)
        .build()
        .map_err(|_| "GStreamer element tee is not available".to_string())?;
    let play_queue = make_element("queue", &format!("call-playback-queue-{seq}"))?;
    let output_device = inner
        .audio_output_device
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    let sink = make_audio_sink(&output_device, &format!("call-speaker-{seq}"));

    let remote_level = gst::ElementFactory::make("level")
        .name(format!("call-remote-level-{seq}"))
        .property("post-messages", true)
        .property("interval", 120_000_000u64)
        .build()
        .ok();

    let mut pre_tee: Vec<gst::Element> = vec![queue.clone()];
    if let Some(imp) = inner.impairment {
        if let Some(ns) = make_netsim_element(&format!("call-remote-audio-netsim-{seq}"), imp) {
            pre_tee.push(ns);
        }
        if let Ok(jb) = gst::ElementFactory::make("rtpjitterbuffer")
            .name(format!("call-remote-audio-jb-{seq}"))
            .property("latency", 100u32)
            .property("do-lost", true)
            .build()
        {
            pre_tee.push(jb);
        }
    }
    pre_tee.extend([depay, decoder, convert, resample, volume.clone()]);
    if let Some(lvl) = remote_level {
        pre_tee.push(lvl);
    }
    pre_tee.push(tee.clone());

    {
        let mut speakers = inner.speakers.lock().unwrap_or_else(|p| p.into_inner());
        volume.set_property("mute", inner.speaker_muted.load(Ordering::Relaxed));
        // The output may have been changed while this sink was made; the next change finds it
        // in the list.
        let current = inner
            .audio_output_device
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if current != output_device && sink.find_property("device").is_some() {
            sink.set_property("device", non_empty(&current).as_deref());
        }
        speakers.push((volume, sink.clone()));
    }
    // The echo canceller's reference is taken from the tee on a branch of its
    // own (link_aec_reference), never from this one.
    let play_branch: Vec<gst::Element> = vec![play_queue, sink.clone()];

    // Best-effort recording branch, gated by a valve that drops audio until
    // the user explicitly starts recording. async=false prevents the gated
    // filesink from stalling pipeline preroll while valve drop=true.
    let record_branch = (|| -> Result<Vec<gst::Element>, String> {
        let valve = gst::ElementFactory::make("valve")
            .name(format!("call-record-valve-{seq}"))
            .property("drop", true)
            .build()
            .map_err(|_| "valve unavailable".to_string())?;
        let queue = make_element("queue", &format!("call-record-queue-{seq}"))?;
        let convert = make_element("audioconvert", &format!("call-record-convert-{seq}"))?;
        let encoder = make_element("opusenc", &format!("call-record-opus-{seq}"))?;
        let mux = gst::ElementFactory::make("oggmux")
            .name(format!("call-record-ogg-{seq}"))
            .property("max-delay", 100_000_000u64)
            .property("max-page-delay", 100_000_000u64)
            .build()
            .or_else(|_| make_element("oggmux", &format!("call-record-ogg-{seq}")))?;
        let filesink = gst::ElementFactory::make("filesink")
            .name(format!("call-record-file-{seq}"))
            .property("location", "/dev/null")
            .property("async", false)
            .property("sync", false)
            .build()
            .map_err(|_| "filesink unavailable".to_string())?;
        Ok(vec![valve, queue, convert, encoder, mux, filesink])
    })()
    .ok();

    let mut all_elements: Vec<gst::Element> = Vec::new();
    all_elements.extend(pre_tee.iter().cloned());
    all_elements.extend(play_branch.iter().cloned());
    if let Some(ref branch) = record_branch {
        all_elements.extend(branch.iter().cloned());
        *inner
            .record_branch
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(branch.clone());
    }

    let refs: Vec<&gst::Element> = all_elements.iter().collect();
    add_all(&inner.pipeline, &refs)?;
    // queue -> depay -> dec -> convert -> resample -> volume -> [remote_level] -> tee
    let pre_tee_refs: Vec<&gst::Element> = pre_tee.iter().collect();
    link_all(&pre_tee_refs)?;
    // tee -> playback
    let mut play_refs: Vec<&gst::Element> = vec![&tee];
    play_refs.extend(play_branch.iter());
    link_all(&play_refs)?;
    if let Some(ref branch) = record_branch {
        // tee -> recording branch
        let mut branch_refs: Vec<&gst::Element> = vec![&tee];
        branch_refs.extend(branch.iter());
        link_all(&branch_refs)?;
    }

    sync_all(&refs);
    // Losing the reference costs echo cancelling, never the call's audio.
    if let Err(error) = link_aec_reference(inner, &tee, seq) {
        log::warn!("call engine: no echo reference for remote stream {seq}: {error}");
    }
    link_remote_pad(pad, &queue)?;
    // The new speaker and echo reference only learn the pipeline latency when
    // it is redistributed; the bus watch does that on this message.
    let _ = sink.post_message(gst::message::Latency::builder().src(&sink).build());
    {
        // Holding the lock from consuming the flag to publishing the state means
        // a cancel either comes first (nothing is armed) or finds the recording.
        let _op = inner.record_op.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if inner.record_armed.swap(false, Ordering::AcqRel) {
            match start_recording(inner) {
                Ok(Some(path)) => inner.send(EngineEvent::RecordingStarted(path.to_string_lossy().into_owned())),
                Ok(None) => {}
                Err(error) => inner.send_error(error),
            }
        }
    }
    Ok(())
}

fn build_remote_video(inner: &Arc<Inner>, pad: &gst::Pad, encoding: &str) -> Result<(), String> {
    let seq = inner.remote_pad_seq.fetch_add(1, Ordering::Relaxed);
    let queue = make_element("queue", &format!("call-remote-video-queue-{seq}"))?;
    let mut mid: Vec<gst::Element> = match encoding {
        "VP9" => vec![
            make_element("rtpvp9depay", &format!("call-remote-vp9-depay-{seq}"))?,
            make_element("vp9dec", &format!("call-remote-vp9-dec-{seq}"))?,
        ],
        "H264" => vec![
            make_element("rtph264depay", &format!("call-remote-h264-depay-{seq}"))?,
            make_element("h264parse", &format!("call-remote-h264-parse-{seq}"))?,
            try_make(&["avdec_h264", "openh264dec"], &format!("call-remote-h264-dec-{seq}"))?,
        ],
        _ => vec![
            make_element("rtpvp8depay", &format!("call-remote-vp8-depay-{seq}"))?,
            make_element("vp8dec", &format!("call-remote-vp8-dec-{seq}"))?,
        ],
    };
    // After loss, ask the sender for a fresh keyframe instead of showing a
    // broken picture until one happens to arrive.
    for property in ["request-keyframe", "wait-for-keyframe"] {
        if mid[0].find_property(property).is_some() {
            mid[0].set_property(property, true);
        }
    }
    let convert = make_element("videoconvert", &format!("call-remote-video-convert-{seq}"))?;
    let caps = rgba_caps_filter(&format!("call-remote-video-caps-{seq}"))?;
    let sink = make_frame_appsink(&format!("call-remote-video-{seq}"), false, inner.raw_frame_tx.clone())?;

    let mut elements = vec![queue.clone()];
    if let Some(imp) = inner.impairment {
        if let Some(ns) = make_netsim_element(&format!("call-remote-video-netsim-{seq}"), imp) {
            elements.push(ns);
        }
        if let Ok(jb) = gst::ElementFactory::make("rtpjitterbuffer")
            .name(format!("call-remote-video-jb-{seq}"))
            .property("latency", 100u32)
            .property("do-lost", true)
            .build()
        {
            elements.push(jb);
        }
    }
    elements.append(&mut mid);
    elements.extend(remote_video_limit(seq)?);
    elements.extend([convert, caps, sink]);
    let refs: Vec<&gst::Element> = elements.iter().collect();
    add_all(&inner.pipeline, &refs)?;
    link_all(&refs)?;
    sync_all(&refs);
    link_remote_pad(pad, &queue)
}

// SDP negotiation against webrtcbin

fn sdp_text_of(description: &gst_webrtc::WebRTCSessionDescription) -> String {
    description.sdp().as_text().unwrap_or_default()
}

/// An SDP for the debug log, without the ICE password.
fn loggable_sdp(sdp_text: &str) -> String {
    sdp_text
        .lines()
        .filter(|line| !line.starts_with("a=ice-pwd:"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Runs one step of the 1:1 negotiation and sends what it produces. The
/// lock is held while sending: the main loop and `webrtcbin`'s thread both
/// step it, and the peer has to see the messages in order.
fn negotiate(
    inner: &Inner,
    step: impl FnOnce(&mut signaling::Negotiation, u32) -> Vec<SignalingMessage>,
) {
    let mut negotiation = inner
        .tgcalls
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    // tgcalls names every offer with a random id.
    let exchange_id = glib::random_int().max(1);
    for message in step(&mut negotiation, exchange_id) {
        inner.send(EngineEvent::LocalSignaling(message.serialize()));
    }
}

fn on_local_description_set(inner: &Arc<Inner>, sdp_text: String) {
    match inner.mode {
        EngineMode::Group => {
            inner.set_negotiation_state(NegotiationState::HaveLocalOffer);
            *inner
                .group_local_sdp
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(sdp_text.clone());
            if inner.group_payload_emitted.swap(true, Ordering::SeqCst) {
                return;
            }
            match signaling::build_group_join_payload_from_sdp(&sdp_text) {
                Ok((audio_source_id, payload_json)) => {
                    inner.send(EngineEvent::LocalGroupJoinPayload {
                        audio_source_id,
                        payload_json,
                    });
                }
                Err(error) => {
                    inner.send_error(format!("could not build group join payload: {error}"))
                }
            }
        }
        EngineMode::P2p => {
            if !inner.is_caller {
                set_ice_controlled(&inner.webrtcbin);
            }
            log::debug!("call engine: local offer\n{}", loggable_sdp(&sdp_text));
            let mut told = true;
            negotiate(inner, |negotiation, exchange_id| {
                match negotiation.local_offer(&sdp_text, exchange_id) {
                    Ok(messages) => {
                        // Under the negotiation's lock, as sync_remote reads
                        // it: the peer's answer to the offer before this one
                        // must not be taken for the answer to this one.
                        inner.set_negotiation_state(NegotiationState::HaveLocalOffer);
                        messages
                    }
                    Err(error) => {
                        inner.send_error(error);
                        told = false;
                        Vec::new()
                    }
                }
            });
            if told {
                // The peer may already have said all this offer needs.
                sync_remote(inner);
            } else {
                // The peer was not told of this offer, so no answer is its.
                round_failed(inner);
            }
        }
    }
}

/// Ends a round that failed. Its offer stays owed: `webrtcbin` does not ask
/// again after a failure (it is left mid-round, or with its own flag set), so
/// the next sender to start or the peer's next channels make it
/// (`offer_when_flowing`, `sync_remote`). Nothing is retried from here: a
/// failure that repeats would loop.
fn round_failed(inner: &Inner) {
    inner.offer_wanted.store(true, Ordering::SeqCst);
    inner.set_negotiation_state(NegotiationState::Stable);
}

fn set_local_description(inner: &Arc<Inner>, description: gst_webrtc::WebRTCSessionDescription) {
    let sdp_text = sdp_text_of(&description);
    let inner_clone = inner.clone();
    let promise = gst::Promise::with_change_func(move |reply| {
        if let Err(error) = reply {
            inner_clone.send_error(format!("failed to set local description: {error:?}"));
            round_failed(&inner_clone);
            return;
        }
        on_local_description_set(&inner_clone, sdp_text.clone());
    });
    inner
        .webrtcbin
        .emit_by_name::<()>("set-local-description", &[&description, &promise]);
}

/// Starts an offer/answer round. `webrtcbin` writes the SDP offer on both
/// ends of a 1:1 call (see [`signaling::Negotiation`]).
fn create_offer(inner: &Arc<Inner>) {
    {
        let mut state = inner
            .negotiation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *state != NegotiationState::Stable {
            // webrtcbin does not ask again: it asks from inside the task that
            // ends a round, before we are back to stable.
            inner.offer_wanted.store(true, Ordering::SeqCst);
            return;
        }
        *state = NegotiationState::CreatingOffer;
    }
    write_offer(inner);
}

/// Has `webrtcbin` write an offer. The state is `CreatingOffer` already.
fn write_offer(inner: &Arc<Inner>) {
    let inner_clone = inner.clone();
    let promise = gst::Promise::with_change_func(move |reply| {
        // Whatever asked for an offer until now is in this one, or differs
        // from it in a way webrtcbin reports when the round ends.
        inner_clone.offer_wanted.store(false, Ordering::SeqCst);
        let offer = (|| -> Option<gst_webrtc::WebRTCSessionDescription> {
            let reply = reply.ok()??;
            reply.get::<gst_webrtc::WebRTCSessionDescription>("offer").ok()
        })();
        match offer {
            Some(offer) => set_local_description(&inner_clone, offer),
            None => {
                log::warn!("call engine: create-offer replied {reply:?}");
                inner_clone.send_error("failed to create WebRTC offer");
                round_failed(&inner_clone);
            }
        }
    });
    inner
        .webrtcbin
        .emit_by_name::<()>("create-offer", &[&None::<gst::Structure>, &promise]);
}

/// Remote candidates kept while the remote description is not set yet.
const MAX_PENDING_REMOTE_CANDIDATES: usize = 64;
/// Remote candidates one call takes in all; each one costs connectivity checks.
const MAX_REMOTE_CANDIDATES: u32 = 256;

fn add_ice_candidate(inner: &Arc<Inner>, candidate: &str) {
    let candidate = candidate.trim().trim_start_matches("a=").to_string();
    if candidate.is_empty() {
        return;
    }
    if inner.remote_candidates_added.fetch_add(1, Ordering::SeqCst) >= MAX_REMOTE_CANDIDATES {
        log::debug!("call engine: ignoring a remote candidate past the limit");
        return;
    }
    let mline_index: u32 = 0;
    inner
        .webrtcbin
        .emit_by_name::<()>("add-ice-candidate", &[&mline_index, &candidate]);
}

/// Gives `webrtcbin` the answer to its pending offer.
fn set_remote_description(inner: &Arc<Inner>, sdp_text: &str) {
    // Recorded whether or not it applies, so an answer that fails is not
    // tried again on the offer it failed on.
    *inner
        .applied_remote
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(sdp_text.to_string());
    let Ok(sdp) = gst_sdp::SDPMessage::parse_buffer(sdp_text.as_bytes()) else {
        inner.send_error("synthetic remote SDP could not be parsed");
        round_failed(inner);
        return;
    };
    inner.set_negotiation_state(NegotiationState::SettingRemote);
    let description =
        gst_webrtc::WebRTCSessionDescription::new(gst_webrtc::WebRTCSDPType::Answer, sdp);
    let inner_clone = inner.clone();
    let promise = gst::Promise::with_change_func(move |reply| {
        if let Err(error) = reply {
            inner_clone.send_error(format!("failed to set remote description: {error:?}"));
            round_failed(&inner_clone);
            return;
        }
        inner_clone.set_negotiation_state(NegotiationState::Stable);
        inner_clone
            .remote_description_set
            .store(true, Ordering::SeqCst);
        let pending: Vec<String> = {
            let mut buffered = inner_clone
                .pending_remote_candidates
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            std::mem::take(&mut *buffered)
        };
        for candidate in &pending {
            add_ice_candidate(&inner_clone, candidate);
        }
        // The peer may have said more while this answer was on its way in.
        sync_remote(&inner_clone);
        open_send_gates(&inner_clone);
    });
    inner
        .webrtcbin
        .emit_by_name::<()>("set-remote-description", &[&description, &promise]);
}

/// Brings `webrtcbin` in line with what the peer of a 1:1 call has said so
/// far: answers a waiting local offer, or starts another round when the
/// peer's side changed after the last one or an offer of ours is still owed.
fn sync_remote(inner: &Arc<Inner>) {
    let answer = {
        // Both locks, in this order: the main loop and webrtcbin's thread
        // both come here, and only one may take the waiting offer's answer.
        let negotiation = inner
            .tgcalls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(answer) = negotiation.remote_answer() else {
            return;
        };
        let mut state = inner
            .negotiation
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match *state {
            NegotiationState::HaveLocalOffer => {
                *state = NegotiationState::SettingRemote;
                Some(answer)
            }
            NegotiationState::Stable => {
                let applied = inner
                    .applied_remote
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .as_deref()
                    == Some(answer.as_str());
                if applied && !inner.offer_wanted.load(Ordering::SeqCst) {
                    return;
                }
                *state = NegotiationState::CreatingOffer;
                None
            }
            // Looked at again when the offer or answer in flight lands.
            NegotiationState::CreatingOffer | NegotiationState::SettingRemote => return,
        }
    };
    match answer {
        Some(answer) => {
            log::debug!("call engine: remote answer\n{}", loggable_sdp(&answer));
            set_remote_description(inner, &answer);
        }
        None => write_offer(inner),
    }
}

fn on_negotiation_needed(inner: &Arc<Inner>) {
    // Group calls negotiate once, through join_group_call.
    if inner.mode == EngineMode::P2p || !inner.group_payload_emitted.load(Ordering::SeqCst) {
        create_offer(inner);
    }
}

// CallEngine

pub(crate) struct CallEngine {
    inner: Arc<Inner>,
}

impl CallEngine {
    pub(crate) fn enumerate_audio_inputs() -> Vec<(String, String)> {
        enumerate_pactl("sources", "sources")
    }

    pub(crate) fn enumerate_audio_outputs() -> Vec<(String, String)> {
        enumerate_pactl("sinks", "sinks")
    }

    /// Blocking.
    pub(crate) fn enumerate_video_devices() -> Vec<(String, String)> {
        let mut devices = v4l2_cameras();
        if devices.is_empty() && portal::in_flatpak() {
            match portal_cameras() {
                Ok((_, cameras)) => {
                    devices.extend(cameras.into_iter().map(|camera| (camera.id, camera.label)));
                }
                Err(error) => log::info!("camera: none to list: {error}"),
            }
        }
        // Two capture nodes of one camera share its name: tell them apart by path.
        let labels: Vec<String> = devices.iter().map(|(_, label)| label.clone()).collect();
        for (path, label) in &mut devices {
            if labels.iter().filter(|other| *other == label).count() > 1 {
                *label = format!("{label} ({path})");
            }
        }
        devices
    }

    pub(crate) fn start_p2p(
        config: P2pCallConfig,
        event_tx: async_channel::Sender<EngineEvent>,
    ) -> Result<Self, String> {
        let (stun, mut turns) = ice_uris_from_servers(&config.servers);
        let ice = IceSetup {
            relay_only: config.route.relay_only(config.allow_p2p),
            proxy: config.route.proxy.clone(),
        };
        // A STUN reply would reveal the public address for nothing when only
        // relays may be used; a proxy can only carry the TCP and TLS relays.
        let stun = if ice.relay_only { None } else { stun };
        if ice.proxy.is_some() {
            turns = route::keep_tunnelable(turns);
            if turns.is_empty() {
                return Err("Telegram offered no relay that a proxy can carry".to_string());
            }
        }
        Self::start(
            EngineMode::P2p,
            ice,
            config.is_outgoing,
            config.with_video,
            stun,
            turns,
            config.audio_input_device,
            config.audio_output_device,
            config.video_device,
            config.dsp,
            config.prefer_hw_h264,
            config.impairment,
            event_tx,
        )
    }

    pub(crate) fn start_group(
        config: GroupCallConfig,
        event_tx: async_channel::Sender<EngineEvent>,
    ) -> Result<Self, String> {
        Self::start(
            EngineMode::Group,
            IceSetup::default(),
            true,
            config.with_video,
            None,
            Vec::new(),
            config.audio_input_device,
            config.audio_output_device,
            config.video_device,
            config.dsp,
            false,
            None,
            event_tx,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn start(
        mode: EngineMode,
        ice: IceSetup,
        is_caller: bool,
        with_video: bool,
        stun: Option<String>,
        turns: Vec<String>,
        audio_input_device: Option<String>,
        audio_output_device: Option<String>,
        video_device: Option<String>,
        dsp: AudioDspConfig,
        prefer_hw_h264: bool,
        impairment: Option<NetworkImpairment>,
        event_tx: async_channel::Sender<EngineEvent>,
    ) -> Result<Self, String> {
        ensure_gst_init()?;

        let pipeline = gst::Pipeline::new();

        let mut webrtc_builder = gst::ElementFactory::make("webrtcbin")
            .name("call-webrtcbin")
            // Start shallow; adapt_media_for_network deepens it when the path jitters.
            .property("latency", adapt::PLAYOUT_MIN_MS)
            .property_from_str("bundle-policy", "max-bundle");
        if let Some(ref stun) = stun {
            webrtc_builder = webrtc_builder.property("stun-server", stun);
        }
        let webrtcbin = webrtc_builder
            .build()
            .map_err(|_| "GStreamer element webrtcbin is not available".to_string())?;
        configure_ice_local_addresses(&webrtcbin, ice.relay_only);
        if ice.relay_only {
            // Without the policy libnice would check host candidates too and show
            // the peer this computer's address: no relay-only call without it.
            if webrtcbin.find_property("ice-transport-policy").is_none() {
                return Err("This GStreamer cannot keep a call relay-only".to_string());
            }
            webrtcbin.set_property_from_str("ice-transport-policy", "relay");
        }
        if let Some(proxy) = &ice.proxy {
            apply_agent_proxy(&webrtcbin, proxy)?;
        }
        drop_unclaimed_dtls_data(&webrtcbin);
        for turn in &turns {
            let accepted = webrtcbin.emit_by_name::<bool>("add-turn-server", &[turn]);
            if !accepted {
                log::warn!("call engine: webrtcbin rejected a TURN server URI");
            }
        }

        // Raw frames cross from streaming threads; textures are created on
        // the GTK main thread in this bridge future.
        let (raw_frame_tx, raw_frame_rx) = async_channel::bounded::<RawVideoFrame>(4);
        spawn_frame_bridge(raw_frame_rx, event_tx.clone());

        // The echo canceller's far-end reference. webrtcdsp binds it by name
        // when it starts; it joins the pipeline as soon as remote audio
        // arrives (see link_aec_reference).
        static PROBE_SEQ: AtomicU32 = AtomicU32::new(1);
        let aec_probe = gst::ElementFactory::make("webrtcechoprobe")
            .name(format!(
                "call-aec-probe-{}",
                PROBE_SEQ.fetch_add(1, Ordering::Relaxed)
            ))
            .build()
            .ok();

        let mic = make_audio_source(&audio_input_device);
        let mic_convert = make_element("audioconvert", "call-mic-convert")?;
        let mic_resample = make_element("audioresample", "call-mic-resample")?;
        let mic_caps = gst::ElementFactory::make("capsfilter")
            .name("call-mic-dsp-caps")
            .property("caps", dsp_audio_caps())
            .build()
            .map_err(|_| "capsfilter unavailable".to_string())?;

        let mic_dsp = aec_probe.as_ref().and_then(|probe| {
            let probe_name = probe.name();
            gst::ElementFactory::make("webrtcdsp")
                .name("call-mic-dsp")
                .property("probe", probe_name.as_str())
                // Always starts on: webrtcdsp only binds the reference
                // when it starts with echo cancelling enabled. The user's
                // choice is applied by set_audio_dsp.
                .property("echo-cancel", true)
                .property("noise-suppression", dsp.noise_suppression)
                .property("gain-control", dsp.auto_gain)
                .property("high-pass-filter", true)
                .build()
                .ok()
        });
        if let Some(ref d) = mic_dsp {
            d.set_property_from_str("noise-suppression-level", "high");
        }

        let mic_volume = make_element("volume", "call-mic-volume")?;
        let mic_encoder = gst::ElementFactory::make("opusenc")
            .name("call-mic-opus")
            .property("inband-fec", true)
            .property("dtx", true)
            .property("packet-loss-percentage", 10i32)
            .property("complexity", 9i32)
            .property("bitrate", 32_000i32)
            .build()
            .or_else(|_| make_element("opusenc", "call-mic-opus"))?;
        mic_encoder.set_property_from_str("audio-type", "voice");
        mic_encoder.set_property_from_str("bitrate-type", "constrained-vbr");

        let mic_pay = gst::ElementFactory::make("rtpopuspay")
            .name("call-mic-pay")
            .property("pt", 111u32)
            .build()
            .map_err(|_| "GStreamer element rtpopuspay is not available".to_string())?;
        let mic_queue = make_element("queue", "call-mic-queue")?;
        let mic_level = gst::ElementFactory::make("level")
            .name("call-mic-level")
            .property("post-messages", true)
            .property("interval", 120_000_000u64)
            .build()
            .ok();

        let inner = Arc::new(Inner {
            bus_watch: Mutex::new(None),
            pipeline: pipeline.clone(),
            webrtcbin: webrtcbin.clone(),
            mode,
            relay_only: ice.relay_only,
            is_caller,
            event_tx,
            raw_frame_tx,
            mic_source: mic.clone(),
            mic_dsp: mic_dsp.clone(),
            mic_opus: mic_encoder.clone(),
            mic_volume: mic_volume.clone(),
            speakers: Mutex::new(Vec::new()),
            speaker_muted: AtomicBool::new(false),
            audio_output_device: Mutex::new(audio_output_device.clone()),
            video_device: Mutex::new(video_device.clone()),
            camera_op: Mutex::new(()),
            screen_op: Mutex::new(()),
            camera_elements: Mutex::new(Vec::new()),
            camera_encoder: Mutex::new(None),
            screen_elements: Mutex::new(Vec::new()),
            camera_enabled: AtomicBool::new(false),
            screen_enabled: AtomicBool::new(false),
            prefer_hw_h264,
            impairment,
            aec_probe: Mutex::new(aec_probe),
            aec_ref_mixer: Mutex::new(None),
            aec_ref_streams: Arc::new(AtomicUsize::new(0)),
            aec_ref_lead_ms: Arc::new(AtomicU64::new(AEC_REFERENCE_LEAD.mseconds())),
            last_ice_restart: Mutex::new(None),
            stats_totals: Mutex::new(None),
            rtt_baseline: Mutex::new(adapt::RttBaseline::default()),
            playout: Mutex::new(adapt::Playout::new(std::time::Instant::now())),
            active_video_codec: Mutex::new(("Audio only".to_string(), false)),
            negotiation: Mutex::new(NegotiationState::Stable),
            offer_wanted: AtomicBool::new(false),
            tgcalls: Mutex::new(signaling::Negotiation::new(is_caller)),
            applied_remote: Mutex::new(None),
            peer_certificate: Mutex::new(PeerCertificateCheck::Pending),
            pending_remote_candidates: Mutex::new(Vec::new()),
            remote_description_set: AtomicBool::new(false),
            group_payload_emitted: AtomicBool::new(false),
            group_local_sdp: Mutex::new(None),
            record_branch: Mutex::new(None),
            recording: Mutex::new(None),
            record_armed: AtomicBool::new(false),
            record_op: Mutex::new(()),
            record_finishing: Arc::new(AtomicBool::new(false)),
            local_vu_milli: AtomicU32::new(0),
            remote_vu_milli: AtomicU32::new(0),
            outgoing_candidates: Mutex::new(Vec::new()),
            candidate_flush_scheduled: AtomicBool::new(false),
            remote_pad_seq: AtomicU32::new(0),
            remote_candidates_added: AtomicU32::new(0),
        });

        pipeline
            .add(&webrtcbin)
            .map_err(|_| "failed to add webrtcbin to call pipeline".to_string())?;

        // Audio send chain: mic -> convert -> resample -> caps -> [webrtcdsp] -> volume -> [level] -> opusenc -> rtpopuspay -> [netsim] -> queue -> webrtcbin
        let mut audio_chain: Vec<&gst::Element> = vec![
            &mic,
            &mic_convert,
            &mic_resample,
            &mic_caps,
        ];
        if let Some(ref d) = mic_dsp {
            audio_chain.push(d);
        }
        audio_chain.push(&mic_volume);
        if let Some(ref lvl) = mic_level {
            audio_chain.push(lvl);
        }
        audio_chain.push(&mic_encoder);
        audio_chain.push(&mic_pay);
        let mic_gate = make_send_gate(&webrtcbin, mode, "mic", false)?;
        audio_chain.push(&mic_gate);
        audio_chain.push(&mic_queue);
        add_all(&pipeline, &audio_chain)?;
        link_all(&audio_chain)?;
        mic_queue
            .link(&webrtcbin)
            .map_err(|_| "failed to link microphone to webrtcbin".to_string())?;
        if mode == EngineMode::P2p {
            // A tgcalls peer sends video when it likes, without an SDP offer
            // that would make room for it, so our offers always carry a
            // section to receive it on, apart from the camera's own. It names
            // every codec we answer: webrtcbin refuses to write another offer
            // once the stream on a section is none of those it declared.
            let mut caps = gst::Caps::new_empty();
            for (encoding, payload) in signaling::VIDEO_RECEIVE_CODECS {
                caps.make_mut().append_structure(
                    gst::Structure::builder("application/x-rtp")
                        .field("media", "video")
                        .field("encoding-name", encoding)
                        .field("clock-rate", 90_000i32)
                        .field("payload", payload)
                        .build(),
                );
            }
            webrtcbin.emit_by_name::<gst_webrtc::WebRTCRTPTransceiver>(
                "add-transceiver",
                &[&gst_webrtc::WebRTCRTPTransceiverDirection::Recvonly, &caps],
            );
        }
        configure_webrtc_transceivers(&webrtcbin);

        wire_signals(&inner);
        watch_bus(&inner);

        let engine = CallEngine {
            inner: inner.clone(),
        };
        // Attach the camera before going to Playing so the very first
        // offer already carries a video section.
        if with_video {
            if let Err(error) = engine.set_camera_enabled(true) {
                log::warn!("call engine: camera unavailable, continuing audio-only: {error}");
                inner.send(EngineEvent::CameraFailed(error));
            }
        }

        let change_to = |state| {
            pipeline
                .set_state(state)
                .map_err(|_| "failed to start the call media pipeline".to_string())
        };
        // What fails here is the sound: a camera that cannot be opened is not in the pipeline.
        change_to(gst::State::Ready)?;
        if let Err(error) = change_to(gst::State::Playing) {
            // The camera may have refused only now: the call goes on without it. It is left out of
            // the start, and removed from the running call.
            let camera = inner
                .camera_elements
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .first()
                .cloned();
            camera.ok_or(error)?.set_locked_state(true);
            let started = change_to(gst::State::Playing);
            let _ = engine.set_camera_enabled(false);
            started?;
            log::warn!("call engine: the camera refused to start, continuing audio-only");
            inner.send(EngineEvent::CameraFailed(CAMERA_REFUSED.to_string()));
        }
        engine.set_audio_dsp(dsp);

        inner.send(EngineEvent::ConnectionState("Connecting ICE…".to_string()));
        Ok(engine)
    }
}

fn wire_signals(inner: &Arc<Inner>) {
    let webrtcbin = &inner.webrtcbin;

    // Weak references: these handlers live inside webrtcbin, which Inner owns.
    // Strong ones made a cycle that kept every finished call's pipeline, its
    // threads and file descriptors alive until the app quit.
    let negotiation_inner = Arc::downgrade(inner);
    webrtcbin.connect("on-negotiation-needed", false, move |_args| {
        if let Some(inner) = negotiation_inner.upgrade() {
            on_negotiation_needed(&inner);
        }
        None
    });

    let candidate_weak = Arc::downgrade(inner);
    webrtcbin.connect("on-ice-candidate", false, move |args| {
        let candidate_inner = candidate_weak.upgrade()?;
        // args: (element, mlineindex: u32, candidate: String)
        let candidate = args.get(2).and_then(|value| value.get::<String>().ok());
        if let Some(mut candidate) = candidate {
            if candidate_inner.relay_only {
                if !route::is_relay_candidate(&candidate) {
                    // Host and server-reflexive candidates carry this machine's addresses.
                    return None;
                }
                // A relayed candidate still names the local socket it was
                // allocated from in its related address.
                candidate = route::anonymize_related_address(&candidate);
            }
            if candidate_inner.mode == EngineMode::P2p {
                let mut flush_now: Option<Vec<signaling::IceCandidate>> = None;
                {
                    let mut buf = candidate_inner
                        .outgoing_candidates
                        .lock()
                        .unwrap_or_else(|p| p.into_inner());
                    buf.push(signaling::IceCandidate {
                        sdp_string: candidate,
                    });
                    if buf.len() >= 16 {
                        flush_now = Some(std::mem::take(&mut *buf));
                    }
                }
                if let Some(batch) = flush_now {
                    let message = SignalingMessage::Candidates(signaling::Candidates {
                        candidates: batch,
                    });
                    candidate_inner.send(EngineEvent::LocalSignaling(message.serialize()));
                } else if !candidate_inner
                    .candidate_flush_scheduled
                    .swap(true, Ordering::AcqRel)
                {
                    let flush_inner = candidate_inner.clone();
                    glib::timeout_add_once(std::time::Duration::from_millis(60), move || {
                        flush_inner
                            .candidate_flush_scheduled
                            .store(false, Ordering::Release);
                        let batch = {
                            let mut buf = flush_inner
                                .outgoing_candidates
                                .lock()
                                .unwrap_or_else(|p| p.into_inner());
                            std::mem::take(&mut *buf)
                        };
                        if !batch.is_empty() {
                            let message = SignalingMessage::Candidates(signaling::Candidates {
                                candidates: batch,
                            });
                            flush_inner.send(EngineEvent::LocalSignaling(message.serialize()));
                        }
                    });
                }
            }
        }
        None
    });

    let pad_inner = Arc::downgrade(inner);
    webrtcbin.connect_pad_added(move |_element, pad| {
        if let Some(inner) = pad_inner.upgrade() {
            handle_remote_pad(&inner, pad);
        }
    });

    let ice_weak = Arc::downgrade(inner);
    webrtcbin.connect_notify(Some("ice-connection-state"), move |element, _pspec| {
        let Some(ice_inner) = ice_weak.upgrade() else {
            return;
        };
        let state = element.property::<gst_webrtc::WebRTCICEConnectionState>("ice-connection-state");
        let text = match state {
            gst_webrtc::WebRTCICEConnectionState::Checking => "Connecting ICE…",
            gst_webrtc::WebRTCICEConnectionState::Connected
            | gst_webrtc::WebRTCICEConnectionState::Completed => "Connected (DTLS-SRTP)",
            gst_webrtc::WebRTCICEConnectionState::Disconnected => "Reconnecting…",
            gst_webrtc::WebRTCICEConnectionState::Failed => "Connection failed (ICE)",
            gst_webrtc::WebRTCICEConnectionState::Closed => "Disconnected",
            _ => "Connecting ICE…",
        };
        ice_inner.send(EngineEvent::ConnectionState(text.to_string()));
        ice_inner.send(EngineEvent::StatsUpdate(stats_snapshot(
            &ice_inner,
            &NetworkSample::default(),
            None,
            "negotiating".to_string(),
            format!("{state:?}"),
        )));
        match state {
            gst_webrtc::WebRTCICEConnectionState::Failed => restart_ice_if_due(&ice_inner),
            gst_webrtc::WebRTCICEConnectionState::Disconnected => {
                // A stall on a slow path usually heals by itself; restarting
                // at once would only add a second interruption.
                let inner = ice_inner.clone();
                glib::timeout_add_once(ICE_DISCONNECT_GRACE, move || {
                    let state = inner
                        .webrtcbin
                        .property::<gst_webrtc::WebRTCICEConnectionState>("ice-connection-state");
                    if matches!(
                        state,
                        gst_webrtc::WebRTCICEConnectionState::Disconnected
                            | gst_webrtc::WebRTCICEConnectionState::Failed
                    ) {
                        restart_ice_if_due(&inner);
                    }
                });
            }
            _ => {}
        }
    });

    let conn_weak = Arc::downgrade(inner);
    webrtcbin.connect_notify(Some("connection-state"), move |element, _pspec| {
        let Some(conn_inner) = conn_weak.upgrade() else {
            return;
        };
        let state = element.property::<gst_webrtc::WebRTCPeerConnectionState>("connection-state");
        if state == gst_webrtc::WebRTCPeerConnectionState::Connected {
            open_send_gates(&conn_inner);
        }
        let text = match state {
            gst_webrtc::WebRTCPeerConnectionState::Connected => "Connected (DTLS-SRTP)",
            gst_webrtc::WebRTCPeerConnectionState::Disconnected => "Reconnecting…",
            gst_webrtc::WebRTCPeerConnectionState::Failed => "Connection failed",
            gst_webrtc::WebRTCPeerConnectionState::Closed => "Disconnected",
            _ => return,
        };
        conn_inner.send(EngineEvent::ConnectionState(text.to_string()));
    });
}

fn watch_bus(inner: &Arc<Inner>) {
    let Some(bus) = inner.pipeline.bus() else {
        return;
    };
    let bus_weak = Arc::downgrade(inner);
    let mut errors_reported = 0u32;
    if let Ok(guard) = bus.add_watch(move |_bus, message| {
        let Some(bus_inner) = bus_weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        use gst::MessageView;
        match message.view() {
            MessageView::Error(error)
                if message.src().is_some_and(|src| src.name().starts_with("call-camera")) =>
            {
                // One that refused to start or was exchanged can have left a message behind.
                let in_use = message.src().is_some_and(|src| {
                    let elements = bus_inner.camera_elements.lock();
                    elements
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .iter()
                        .any(|element| src == element || src.has_as_ancestor(element))
                });
                if in_use {
                    log::warn!("call camera: {} ({:?})", error.error(), error.debug());
                    bus_inner.send(EngineEvent::CameraFailed(camera_failure(&error.error())));
                } else {
                    log::info!("call camera: {} ({:?}), not in use", error.error(), error.debug());
                }
                glib::ControlFlow::Continue
            }
            MessageView::Error(error)
                if message.src().is_some_and(|src| src.name().starts_with("call-screen")) =>
            {
                log::warn!("call screen share: {} ({:?})", error.error(), error.debug());
                if bus_inner.screen_enabled.load(Ordering::SeqCst) {
                    bus_inner.send(EngineEvent::ScreenShareFailed(error.error().to_string()));
                }
                glib::ControlFlow::Continue
            }
            MessageView::Error(error) if errors_reported >= 8 => {
                log::debug!("call engine: further pipeline error: {}", error.error());
                glib::ControlFlow::Continue
            }
            MessageView::Error(error) => {
                errors_reported += 1;
                bus_inner.send_error(format!(
                    "media pipeline error from {}: {}",
                    message
                        .src()
                        .map(|src| src.path_string().to_string())
                        .unwrap_or_else(|| "pipeline".to_string()),
                    error.error()
                ));
                // The watch stays: later level and latency messages still matter.
                glib::ControlFlow::Continue
            }
            MessageView::Element(elem) => {
                if let Some(structure) = elem.structure() {
                    if structure.name() == "level" {
                        let src_name = message
                            .src()
                            .map(|s| s.name().to_string())
                            .unwrap_or_default();
                        if let Ok(rms_list) = structure.get::<glib::ValueArray>("rms") {
                            if let Some(db) = rms_list.iter().find_map(|v| v.get::<f64>().ok()) {
                                let unit = db_to_unit_level(db);
                                let milli = (unit * 1000.0).round() as u32;
                                let fresh = if src_name == "call-mic-level" {
                                    bus_inner.local_vu_milli.store(milli, Ordering::Relaxed);
                                    LevelSource::Microphone
                                } else if src_name.starts_with("call-remote-level") {
                                    bus_inner.remote_vu_milli.store(milli, Ordering::Relaxed);
                                    LevelSource::Speaker
                                } else {
                                    return glib::ControlFlow::Continue;
                                };
                                let local_level =
                                    f64::from(bus_inner.local_vu_milli.load(Ordering::Relaxed)) / 1000.0;
                                let remote_level =
                                    f64::from(bus_inner.remote_vu_milli.load(Ordering::Relaxed)) / 1000.0;
                                bus_inner.send(EngineEvent::AudioLevels {
                                    local_level,
                                    remote_level,
                                    fresh,
                                });
                            }
                        }
                    }
                }
                glib::ControlFlow::Continue
            }
            // A new speaker or a resized jitterbuffer only takes effect once
            // the pipeline latency is redistributed.
            MessageView::Latency(_) => {
                let _ = bus_inner.pipeline.recalculate_latency();
                glib::ControlFlow::Continue
            }
            _ => glib::ControlFlow::Continue,
        }
    }) {
        *inner
            .bus_watch
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(guard);
    }
}

impl CallEngine {
    pub(crate) fn set_mic_muted(&self, muted: bool) {
        self.inner.mic_volume.set_property("mute", muted);
    }

    pub(crate) fn set_speaker_muted(&self, muted: bool) {
        self.inner.speaker_muted.store(muted, Ordering::Relaxed);
        for (volume, _) in self
            .inner
            .speakers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
        {
            volume.set_property("mute", muted);
        }
    }

    /// Live-updates `webrtcdsp` Echo Cancellation, Noise Suppression, and Auto Gain controls.
    pub(crate) fn set_audio_dsp(&self, dsp: AudioDspConfig) {
        if let Some(ref el) = self.inner.mic_dsp {
            el.set_property("echo-cancel", dsp.echo_cancel);
            el.set_property("noise-suppression", dsp.noise_suppression);
            el.set_property("gain-control", dsp.auto_gain);
            // webrtcdsp reads these only when it is (re)configured, so ask for
            // that; without it the in-call switches change nothing.
            if let Some(pad) = el.static_pad("src") {
                pad.mark_reconfigure();
            }
        }
    }

    /// Triggers an interactive ICE restart offer on the active P2P WebRTC peer connection.
    pub(crate) fn restart_ice(&self) {
        trigger_ice_restart(&self.inner);
    }

    /// Hot-swaps microphone, speaker, and camera devices mid-call without dropping WebRTC.
    pub(crate) fn set_device_preferences(
        &self,
        audio_input: Option<String>,
        audio_output: Option<String>,
        video_device: Option<String>,
    ) {
        // "" is the system default: the device property goes back to unset.
        let dev = non_empty(&audio_input);
        if self.inner.mic_source.find_property("device").is_some() {
            let src = self.inner.mic_source.clone();
            std::thread::spawn(move || {
                let _ = src.set_state(gst::State::Ready);
                src.set_property("device", dev.as_deref());
                let _ = src.sync_state_with_parent();
            });
        }
        let output = non_empty(&audio_output);
        *self
            .inner
            .audio_output_device
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = output.clone();
        let speakers = self.inner.speakers.lock().unwrap_or_else(|p| p.into_inner()).clone();
        std::thread::spawn(move || {
            for (_, sink) in speakers {
                if sink.find_property("device").is_some() {
                    let _ = sink.set_state(gst::State::Ready);
                    sink.set_property("device", output.as_deref());
                    let _ = sink.sync_state_with_parent();
                }
            }
        });
        *self
            .inner
            .video_device
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = video_device;
    }

    #[cfg(feature = "qa")]
    pub(crate) fn active_video_codec_info(&self) -> (String, bool) {
        self.inner
            .active_video_codec
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    pub(crate) fn set_camera_enabled(&self, enabled: bool) -> Result<(), String> {
        let inner = &self.inner;
        let _op = inner
            .camera_op
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if enabled {
            if inner.camera_enabled.swap(true, Ordering::SeqCst) {
                return Ok(());
            }
            match build_camera(inner) {
                Ok(elements) => {
                    let previous = std::mem::replace(
                        &mut *inner
                            .camera_elements
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner()),
                        elements,
                    );
                    if !previous.is_empty() {
                        teardown_elements(&inner.pipeline, previous);
                    }
                    Ok(())
                }
                Err(error) => {
                    inner.camera_enabled.store(false, Ordering::SeqCst);
                    Err(error)
                }
            }
        } else {
            if !inner.camera_enabled.swap(false, Ordering::SeqCst) {
                return Ok(());
            }
            *inner
                .camera_encoder
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
            let elements = std::mem::take(
                &mut *inner
                    .camera_elements
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()),
            );
            remove_sender(inner, elements);
            Ok(())
        }
    }

    pub(crate) fn set_screen_share_enabled(
        &self,
        enabled: bool,
        origin: ScreenSource,
    ) -> Result<(), String> {
        let inner = &self.inner;
        let _op = inner
            .screen_op
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if enabled {
            if inner.screen_enabled.swap(true, Ordering::SeqCst) {
                return Ok(());
            }
            match build_screen_share(inner, origin) {
                Ok(elements) => {
                    let previous = std::mem::replace(
                        &mut *inner
                            .screen_elements
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner()),
                        elements,
                    );
                    if !previous.is_empty() {
                        teardown_elements(&inner.pipeline, previous);
                    }
                    Ok(())
                }
                Err(error) => {
                    inner.screen_enabled.store(false, Ordering::SeqCst);
                    Err(error)
                }
            }
        } else {
            if !inner.screen_enabled.swap(false, Ordering::SeqCst) {
                return Ok(());
            }
            let elements = std::mem::take(
                &mut *inner
                    .screen_elements
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()),
            );
            remove_sender(inner, elements);
            Ok(())
        }
    }

    /// Notifies the peer about our mute / camera / screencast state
    /// (1-on-1 calls only; group calls use TDLib toggles instead).
    pub(crate) fn send_media_state(&self, muted: bool, video_active: bool, screen_active: bool) {
        if self.inner.mode != EngineMode::P2p {
            return;
        }
        let message = SignalingMessage::MediaState(signaling::MediaState {
            is_muted: muted,
            video_state: if video_active {
                signaling::VideoState::Active
            } else {
                signaling::VideoState::Inactive
            },
            video_rotation: 0,
            screencast_state: if screen_active {
                signaling::VideoState::Active
            } else {
                signaling::VideoState::Inactive
            },
            is_battery_low: false,
        });
        self.inner
            .send(EngineEvent::LocalSignaling(message.serialize()));
    }

    pub(crate) fn apply_remote_signaling(&self, message: &SignalingMessage) {
        let inner = &self.inner;
        match message {
            SignalingMessage::InitialSetup(setup) => {
                negotiate(inner, |negotiation, exchange_id| {
                    negotiation.remote_setup(setup.clone(), exchange_id)
                });
                sync_remote(inner);
            }
            SignalingMessage::NegotiateChannels(channels) => {
                negotiate(inner, |negotiation, exchange_id| {
                    negotiation.remote_channels(channels.clone(), exchange_id)
                });
                sync_remote(inner);
            }
            SignalingMessage::Candidates(candidates) => {
                for candidate in &candidates.candidates {
                    if inner.remote_description_set.load(Ordering::SeqCst) {
                        add_ice_candidate(inner, &candidate.sdp_string);
                    } else {
                        let mut pending = inner
                            .pending_remote_candidates
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        if pending.len() < MAX_PENDING_REMOTE_CANDIDATES {
                            pending.push(candidate.sdp_string.clone());
                        }
                    }
                }
            }
            SignalingMessage::MediaState(state) => {
                log::debug!(
                    "call engine: peer media state muted={} video={:?} screencast={:?}",
                    state.is_muted,
                    state.video_state,
                    state.screencast_state
                );
                inner.send(EngineEvent::PeerMediaState(state.clone()));
            }
        }
    }

    pub(crate) fn apply_remote_group_answer(&self, response_json: &str) -> Result<(), String> {
        let inner = &self.inner;
        let local_sdp = inner
            .group_local_sdp
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .ok_or_else(|| "group answer received before the local offer was ready".to_string())?;
        let answer_sdp =
            signaling::build_remote_sdp_from_group_join_response(response_json, &local_sdp)?;
        set_remote_description(inner, &answer_sdp);
        // The answer already carries the candidates; trickling them as well
        // is harmless and helps when they arrive in later responses.
        for candidate in signaling::extract_group_candidates(response_json) {
            add_ice_candidate(inner, &candidate);
        }
        Ok(())
    }

    /// Requests a WebRTC statistics snapshot, adapts bitrates and the receive
    /// buffer to it, and reports [`EngineEvent::StatsUpdate`].
    pub(crate) fn request_stats(&self) {
        let inner = self.inner.clone();
        let promise = gst::Promise::with_change_func(move |reply| {
            let ice_state = format!(
                "{:?}",
                inner
                    .webrtcbin
                    .property::<gst_webrtc::WebRTCICEConnectionState>("ice-connection-state")
            );
            let reading = match reply {
                Ok(Some(reply)) => {
                    log::trace!("call stats: {reply:?}");
                    read_stats(reply)
                }
                _ => StatsReading::default(),
            };
            let now = std::time::Instant::now();
            let totals = (reading.packets_lost, reading.packets_received, reading.bytes);
            let previous = inner
                .stats_totals
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .replace((totals, now));
            let (recv_loss_pct, bitrate_kbps) = previous
                .map(|(before, at)| interval_rates(before, totals, now.duration_since(at)))
                .unwrap_or((None, None));
            let sample = NetworkSample {
                rtt_ms: reading.rtt_ms,
                jitter_ms: reading.jitter_ms,
                send_loss_pct: reading.send_loss_pct,
                recv_loss_pct,
            };
            adapt_media_for_network(&inner, &sample);
            inner.send(EngineEvent::StatsUpdate(stats_snapshot(
                &inner,
                &sample,
                bitrate_kbps,
                reading
                    .candidate_type
                    .unwrap_or_else(|| "negotiating".to_string()),
                ice_state,
            )));
        });
        self.inner
            .webrtcbin
            .emit_by_name::<()>("get-stats", &[&None::<gst::Pad>, &promise]);
    }

    /// Starts or stops recording the other person's call audio to a private
    /// `0600` Ogg/Opus file (the local microphone is not mixed in). Returns
    /// the file's path when it starts and when it is finished. Asked before
    /// the other person's audio has arrived, it waits for it and returns
    /// `None`; [`EngineEvent::RecordingStarted`] then names the file.
    pub(crate) fn toggle_recording(&self, enable: bool) -> Result<Option<String>, String> {
        let inner = &self.inner;
        let _op = inner.record_op.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if !enable {
            inner.record_armed.store(false, Ordering::Release);
            let state = inner
                .recording
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take();
            let Some(state) = state else {
                return Ok(None);
            };
            let path = state.path.to_string_lossy().into_owned();
            finish_recording(inner, state, || {});
            return Ok(Some(path));
        }
        Ok(start_recording(inner)?.map(|path| path.to_string_lossy().into_owned()))
    }

    /// The delay this engine adds between receiving media and playing it
    /// (receive buffer, decoder and speaker buffering), as the pipeline
    /// configured it.
    #[cfg(feature = "qa")]
    pub(crate) fn playout_latency_ms(&self) -> Option<u64> {
        let mut query = gst::query::Latency::new();
        self.inner
            .pipeline
            .query(&mut query)
            .then(|| query.result().1.mseconds())
    }

    /// QA only: the lab's speaker sink reports 120 ms where a sound card buffer is
    /// 80 ms (`SPEAKER_BUFFER_US`), which leaves the echo reference 40 ms more
    /// time than it has on hardware; a lead 40 ms longer takes that back. Without
    /// it a mix that waits for a silent speaker is still in time in the lab.
    #[cfg(feature = "qa")]
    pub(crate) fn qa_copy_hardware_margin(&self) {
        self.inner.aec_ref_lead_ms.fetch_add(40, Ordering::Relaxed);
    }

    /// QA only: the video streams this end really sends that the answer `peer`
    /// last gave its `webrtcbin` does not name. An official receiver reads
    /// video by SSRC alone, so it would show none of them.
    #[cfg(feature = "qa")]
    pub(crate) fn qa_video_unknown_to(&self, peer: &CallEngine) -> Vec<u32> {
        let told = peer
            .inner
            .applied_remote
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .unwrap_or_default();
        self.inner
            .webrtcbin
            .sink_pads()
            .iter()
            .filter(|pad| pad.is_linked())
            .filter_map(|pad| {
                let caps = pad.current_caps()?;
                let stream = caps.structure(0)?;
                (stream.get::<&str>("media") == Ok("video"))
                    .then(|| stream.get::<u32>("ssrc").ok())
                    .flatten()
            })
            .filter(|ssrc| !told.contains(&format!("a=ssrc:{ssrc} ")))
            .collect()
    }

    /// QA only: a second speaker that talks for a moment and then stays connected
    /// and silent, as most members of a group call are most of the time. Its
    /// stream joins the echo reference mix and then delivers nothing.
    #[cfg(feature = "qa")]
    pub(crate) fn qa_add_idle_speaker(&self) -> Result<(), String> {
        let source = gst::ElementFactory::make("audiotestsrc")
            .name("call-qa-idle-src")
            .property("is-live", true)
            .build()
            .map_err(|_| "GStreamer element audiotestsrc is not available".to_string())?;
        source.set_property_from_str("wave", "silence");
        let valve = make_element("valve", "call-qa-idle-valve")?;
        let tee = make_element("tee", "call-qa-idle-tee")?;
        let chain = [&source, &valve, &tee];
        add_all(&self.inner.pipeline, &chain)?;
        link_all(&chain)?;
        link_aec_reference(&self.inner, &tee, u32::MAX)?;
        sync_all(&[&tee, &valve, &source]);
        let valve = valve.downgrade();
        glib::timeout_add_once(std::time::Duration::from_millis(1500), move || {
            if let Some(valve) = valve.upgrade() {
                valve.set_property("drop", true);
            }
        });
        Ok(())
    }

    /// For leak checks: a stopped and dropped engine must free its pipeline.
    #[cfg(feature = "qa")]
    pub(crate) fn pipeline_weak(&self) -> glib::WeakRef<gst::Pipeline> {
        self.inner.pipeline.downgrade()
    }

    pub(crate) fn stop(&self) {
        self.set_mic_muted(true);
        self.set_speaker_muted(true);
        let recording = {
            let _op = self
                .inner
                .record_op
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            self.inner.record_armed.store(false, Ordering::Release);
            self.inner
                .recording
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take()
        };
        let _ = self
            .inner
            .bus_watch
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        let pipeline = self.inner.pipeline.clone();
        let stop_pipeline = move || {
            let _ = pipeline.set_state(gst::State::Null);
        };
        if let Some(recording) = recording {
            // The pipeline keeps running until the recording's end is in its file.
            finish_recording(&self.inner, recording, stop_pipeline);
        } else {
            let finishing = self.inner.record_finishing.clone();
            std::thread::spawn(move || {
                // An earlier recording may still be flushing into its file.
                let waited = std::time::Instant::now();
                while finishing.load(Ordering::Acquire)
                    && waited.elapsed() < RECORDING_FLUSH_TIMEOUT + std::time::Duration::from_secs(1)
                {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                stop_pipeline();
            });
        }
    }
}

impl Drop for CallEngine {
    /// An engine dropped without `stop()` must not leave its pipeline running
    /// with the microphone open. Stopping twice is harmless.
    fn drop(&mut self) {
        self.stop();
    }
}

/// Asked for when the path looks dead.
/// shortcut: there is no ICE restart to run. webrtcbin 1.28 keeps the ICE
/// credentials on a re-offer ("FIXME: deal with ICE restarts") and tgcalls v2
/// has none either, so another offer would restart nothing and cost the peer
/// our retransmission stream (webrtcbin draws a new RTX SSRC per offer). This
/// repeats our transport, which helps a call whose peer never got it (7.0.0
/// signaling is not resent), and reports where the path stands. A real
/// restart needs nice_agent_restart plus a credential exchange with the peer.
/// Starts writing the remote audio to a new file. `Ok(None)`: there is no
/// remote audio yet; recording is armed and starts when it arrives.
fn start_recording(inner: &Arc<Inner>) -> Result<Option<PathBuf>, String> {
    if let Some(state) = inner
        .recording
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
    {
        return Ok(Some(state.path.clone()));
    }
    let branch = inner
        .record_branch
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    let Some(branch) = branch else {
        // Never a fallback that records whatever the sound card plays.
        inner.record_armed.store(true, Ordering::Release);
        return Ok(None);
    };
    if inner.record_finishing.load(Ordering::Acquire) {
        return Err("The previous recording is still being saved".to_string());
    }
    let path = new_recording_path()?;
    // The queue and the converter carry the end-of-stream mark of the last recording until
    // they are reset with the rest.
    let [valve, tail @ .., filesink] = branch.as_slice() else {
        return Err("recording is not available".to_string());
    };
    valve.set_property("drop", true);
    set_recording_file(filesink, &path.to_string_lossy());
    for elem in tail.iter().rev() {
        let _ = elem.set_state(gst::State::Null);
    }
    for elem in tail.iter().chain([filesink]) {
        let _ = elem.sync_state_with_parent();
    }
    valve.set_property("drop", false);
    *inner
        .recording
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) =
        Some(RecordingState { path: path.clone(), branch });
    Ok(Some(path))
}

/// Points a recording's file sink at `location`. Its state is locked meanwhile: the pipeline
/// starts it again when, say, a camera joins, and a file sink empties its file when it starts.
fn set_recording_file(filesink: &gst::Element, location: &str) {
    filesink.set_locked_state(true);
    let _ = filesink.set_state(gst::State::Null);
    filesink.set_property("location", location);
    filesink.set_locked_state(false);
}

/// How long the end of a recording may take to reach its file.
const RECORDING_FLUSH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// Ends the recording stream, waits (off the main thread) until the file has
/// seen the end of it, then releases the elements behind the valve.
fn finish_recording(
    inner: &Arc<Inner>,
    recording: RecordingState,
    then: impl FnOnce() + Send + 'static,
) {
    let branch = recording.branch;
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let sink_pad = branch.last().and_then(|filesink| filesink.static_pad("sink"));
    if let Some(sink_pad) = sink_pad.clone() {
        let done_tx = Mutex::new(done_tx);
        sink_pad.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |_pad, info| {
            if let Some(gst::PadProbeData::Event(ref event)) = info.data {
                if event.type_() == gst::EventType::Eos {
                    if let Ok(tx) = done_tx.lock() {
                        let _ = tx.send(());
                    }
                    return gst::PadProbeReturn::Remove;
                }
            }
            gst::PadProbeReturn::Ok
        });
    }
    if let Some(valve) = branch.first() {
        valve.set_property("drop", true);
        if let Some(peer_sink) = valve.static_pad("src").and_then(|pad| pad.peer()) {
            let _ = peer_sink.send_event(gst::event::Eos::new());
        }
    }
    inner.record_finishing.store(true, Ordering::Release);
    let finishing = inner.record_finishing.clone();
    std::thread::spawn(move || {
        if done_rx.recv_timeout(RECORDING_FLUSH_TIMEOUT).is_err() {
            log::warn!("call engine: a recording did not finish flushing in time");
        } else if let Some(pad) = sink_pad.as_ref() {
            // The probe runs as the end of stream reaches the file sink, before the sink has
            // written out what it buffered. GStreamer holds the pad's stream lock while it
            // handles the event, so taking it here waits until the file is complete; stopping
            // the sink earlier aborts that last write and loses the recording.
            let _complete = pad.stream_lock();
        }
        if let [_valve, tail @ .., filesink] = branch.as_slice() {
            set_recording_file(filesink, "/dev/null");
            for elem in tail.iter().rev() {
                let _ = elem.set_state(gst::State::Null);
            }
        }
        finishing.store(false, Ordering::Release);
        then();
    });
}

fn trigger_ice_restart(inner: &Arc<Inner>) {
    let setup = inner
        .tgcalls
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .sent_setup()
        .cloned();
    if let Some(setup) = setup {
        inner.send(EngineEvent::LocalSignaling(
            SignalingMessage::InitialSetup(setup).serialize(),
        ));
    }
    let state = inner
        .webrtcbin
        .property::<gst_webrtc::WebRTCICEConnectionState>("ice-connection-state");
    let connected = matches!(
        state,
        gst_webrtc::WebRTCICEConnectionState::Connected
            | gst_webrtc::WebRTCICEConnectionState::Completed
    );
    inner.send(EngineEvent::ConnectionState(
        if connected { "Connected (DTLS-SRTP)" } else { "Reconnecting…" }.to_string(),
    ));
}

/// How long a disconnected path gets to recover before ICE is restarted.
const ICE_DISCONNECT_GRACE: std::time::Duration = std::time::Duration::from_secs(4);

/// Runs [`trigger_ice_restart`] on a live 1:1 call, at most once every 8 seconds.
fn restart_ice_if_due(inner: &Arc<Inner>) {
    if inner.mode != EngineMode::P2p
        || !inner.remote_description_set.load(Ordering::SeqCst)
        || inner.pipeline.current_state() != gst::State::Playing
    {
        return;
    }
    let mut last = inner
        .last_ice_restart
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    if last.is_some_and(|at| at.elapsed() < std::time::Duration::from_secs(8)) {
        return;
    }
    *last = Some(std::time::Instant::now());
    drop(last);
    trigger_ice_restart(inner);
}

/// What one `get-stats` reply says about the connection.
#[derive(Debug, Default, PartialEq)]
struct StatsReading {
    rtt_ms: Option<u32>,
    jitter_ms: Option<f64>,
    send_loss_pct: Option<f64>,
    /// Cumulative since the call began; rates come from `interval_rates`.
    packets_lost: u64,
    packets_received: u64,
    bytes: u64,
    candidate_type: Option<String>,
}

fn value_f64(value: &glib::Value) -> Option<f64> {
    value.transform::<f64>().ok()?.get::<f64>().ok()
}

fn keep_max(slot: &mut Option<f64>, new: f64) {
    *slot = Some(slot.map_or(new, |old| old.max(new)));
}

/// Reads webrtcbin's `get-stats` reply: one nested structure per RTC stats
/// object, each named after its type.
fn read_stats(reply: &gst::StructureRef) -> StatsReading {
    let mut reading = StatsReading::default();
    let mut audio_jitter_ms = None;
    let mut any_jitter_ms = None;
    let mut route = 0u8;
    for (_id, value) in reply.iter() {
        let Ok(stats) = value.get::<gst::Structure>() else {
            continue;
        };
        let number = |field: &str| stats.value(field).ok().and_then(|value| value_f64(value));
        match stats.name().as_str() {
            "inbound-rtp" => {
                // A late packet can make the loss counter go negative.
                reading.packets_lost += number("packets-lost").unwrap_or(0.0).max(0.0) as u64;
                reading.packets_received += number("packets-received").unwrap_or(0.0) as u64;
                reading.bytes += number("bytes-received").unwrap_or(0.0) as u64;
                if let Some(jitter_ms) = number("jitter").map(|seconds| seconds * 1000.0) {
                    keep_max(&mut any_jitter_ms, jitter_ms);
                    if stats.get::<&str>("kind").is_ok_and(|kind| kind == "audio") {
                        keep_max(&mut audio_jitter_ms, jitter_ms);
                    }
                }
            }
            "outbound-rtp" => reading.bytes += number("bytes-sent").unwrap_or(0.0) as u64,
            "remote-inbound-rtp" => {
                if let Some(seconds) = number("round-trip-time").filter(|seconds| *seconds > 0.0) {
                    let rtt_ms = (seconds * 1000.0).round() as u32;
                    reading.rtt_ms = Some(reading.rtt_ms.map_or(rtt_ms, |old| old.max(rtt_ms)));
                }
                if let Some(fraction) = number("fraction-lost") {
                    keep_max(&mut reading.send_loss_pct, fraction * 100.0);
                }
            }
            // Only the selected candidate pair is reported.
            "local-candidate" | "remote-candidate" => {
                route = route.max(match stats.get::<&str>("candidate-type").ok() {
                    Some("relay") => 4,
                    Some("srflx") => 3,
                    Some("prflx") => 2,
                    Some(_) => 1,
                    None => 0,
                });
            }
            _ => {}
        }
    }
    // The packets of one video frame share a timestamp, which inflates its
    // jitter figure, so the audio figure wins when there is one.
    reading.jitter_ms = audio_jitter_ms.or(any_jitter_ms);
    reading.candidate_type = match route {
        4 => Some("relay (TURN)"),
        3 => Some("srflx (STUN)"),
        2 => Some("prflx (P2P)"),
        1 => Some("host"),
        _ => None,
    }
    .map(str::to_string);
    reading
}

/// Receive loss in percent and throughput in kbit/s between two stats
/// replies, from their cumulative (lost, received, bytes) counters.
fn interval_rates(
    before: (u64, u64, u64),
    now: (u64, u64, u64),
    elapsed: std::time::Duration,
) -> (Option<f64>, Option<u32>) {
    let lost = now.0.saturating_sub(before.0);
    let received = now.1.saturating_sub(before.1);
    let loss_pct = (lost + received > 0).then(|| lost as f64 * 100.0 / (lost + received) as f64);
    let seconds = elapsed.as_secs_f64();
    let kbps = (seconds > 0.0)
        .then(|| (now.2.saturating_sub(before.2) as f64 * 8.0 / 1000.0 / seconds).round() as u32);
    (loss_pct, kbps)
}

/// Applies the adaptation policy to the encoders and the receive buffer.
fn adapt_media_for_network(inner: &Inner, sample: &NetworkSample) {
    let baseline_rtt_ms = sample.rtt_ms.map(|rtt_ms| {
        inner
            .rtt_baseline
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .observe(rtt_ms)
    });
    let plan = adapt::plan_media(sample, baseline_rtt_ms);
    inner.mic_opus.set_property("bitrate", plan.opus_bps);
    inner
        .mic_opus
        .set_property("packet-loss-percentage", plan.opus_loss_hint);
    if let Some((enc, _name, is_hw)) = inner
        .camera_encoder
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_ref()
    {
        if *is_hw {
            enc.set_property("bitrate", (plan.video_bps / 1000).max(250) as u32);
        } else if enc.find_property("target-bitrate").is_some() {
            enc.set_property("target-bitrate", plan.video_bps);
        }
    }

    let resized = inner
        .playout
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .update(adapt::playout_target_ms(sample), std::time::Instant::now());
    if let Some(depth_ms) = resized {
        // The jitterbuffers post a latency message; the bus watch applies it.
        inner.webrtcbin.set_property("latency", depth_ms);
    }
}

fn stats_snapshot(
    inner: &Inner,
    sample: &NetworkSample,
    bitrate_kbps: Option<u32>,
    ice_candidate_type: String,
    ice_state: String,
) -> CallStatsSnapshot {
    let (video_codec, hw_encoder) = inner
        .active_video_codec
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    // Read back from the encoders, so the report shows what is really applied.
    let video_target_kbps = inner
        .camera_encoder
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .as_ref()
        .and_then(|(enc, _name, is_hw)| {
            if *is_hw {
                value_f64(&enc.property_value("bitrate"))
            } else {
                enc.find_property("target-bitrate")?;
                value_f64(&enc.property_value("target-bitrate")).map(|bps| bps / 1000.0)
            }
        })
        .unwrap_or(0.0) as u32;
    CallStatsSnapshot {
        rtt_ms: sample.rtt_ms,
        jitter_ms: sample.jitter_ms.map(|ms| (ms * 10.0).round() / 10.0),
        packet_loss_pct: sample.loss_pct().map(|pct| (pct * 10.0).round() / 10.0),
        bitrate_kbps,
        playout_ms: inner
            .playout
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .depth_ms(),
        audio_target_kbps: (inner.mic_opus.property::<i32>("bitrate") / 1000) as u32,
        video_target_kbps,
        audio_codec: "Opus FEC+DTX".to_string(),
        video_codec,
        hw_encoder,
        ice_candidate_type,
        quality: adapt::classify_call_quality(sample, &ice_state),
        ice_state,
    }
}

/// Verifies that GStreamer and the WebRTC plugin set this engine needs are
/// present. Used by the headless `--smoke-test` path.
pub(crate) fn probe_gstreamer_webrtc() -> Result<String, String> {
    ensure_gst_init()?;
    let mut checked = Vec::new();
    for factory in ["webrtcbin", "opusenc", "opusdec", "vp8enc", "vp8dec"] {
        let element = gst::ElementFactory::make(factory)
            .build()
            .map_err(|_| format!("GStreamer element {factory} is not available"))?;
        let _ = element.set_state(gst::State::Null);
        checked.push(factory);
    }
    if gst::ElementFactory::find("nicesrc").is_none() {
        return Err("GStreamer element nicesrc is not available".to_string());
    }
    checked.push("nicesrc");
    Ok(format!(
        "{} WebRTC ready ({})",
        gst::version_string(),
        checked.join(", ")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_type_matches_libnice_values() {
        assert_eq!(proxy_type_value(route::ProxyScheme::Socks5), 1);
        assert_eq!(proxy_type_value(route::ProxyScheme::Http), 2);
    }

    #[test]
    fn v4l2_capability_matches_the_kernel_struct() {
        assert_eq!(std::mem::size_of::<V4l2Capability>(), 104);
        // No such node: not a camera.
        assert!(!is_video_capture_device("/dev/video-none"));
    }

    #[test]
    fn turn_uri_percent_encodes_credentials() {
        assert_eq!(
            build_turn_uri("user:name", "p@ss/word", "203.0.113.7", 3478),
            "turn://user%3Aname:p%40ss%2Fword@203.0.113.7:3478"
        );
        assert_eq!(
            build_turn_uri("plainuser", "plainpass123", "[2001:db8::1]", 3478),
            "turn://plainuser:plainpass123@[2001:db8::1]:3478"
        );
    }

    #[test]
    fn pactl_short_parsing_skips_monitors() {
        let sample = "1\talsa_output.pci-0000_00_1f.3.analog-stereo\tmodule-alsa-card.c\ts16le 2ch 48000Hz\tRUNNING\n2\talsa_output.pci-0000_00_1f.3.analog-stereo.monitor\tmodule-alsa-card.c\ts16le 2ch 48000Hz\tIDLE\n";
        let devices = parse_pactl_short(sample, false);
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].0, "alsa_output.pci-0000_00_1f.3.analog-stereo");
    }

    #[test]
    fn stats_reply_is_read_by_object_type() {
        ensure_gst_init().unwrap();
        let stats = |name: &str| gst::Structure::builder(name);
        let reply = gst::Structure::builder("application/x-webrtc-stats")
            .field(
                "rtp-inbound-stream-stats_1",
                stats("inbound-rtp")
                    .field("kind", "audio")
                    .field("jitter", 0.012f64)
                    .field("packets-lost", 3i64)
                    .field("packets-received", 97u64)
                    .field("bytes-received", 5_000u64)
                    .build(),
            )
            .field(
                "rtp-inbound-stream-stats_2",
                stats("inbound-rtp")
                    .field("kind", "video")
                    .field("jitter", 0.050f64)
                    .field("packets-lost", -1i64)
                    .field("packets-received", 400u64)
                    .field("bytes-received", 400_000u64)
                    .build(),
            )
            .field(
                "rtp-outbound-stream-stats_3",
                stats("outbound-rtp").field("bytes-sent", 1_000u64).build(),
            )
            .field(
                "rtp-remote-inbound-stream-stats_3",
                stats("remote-inbound-rtp")
                    .field("round-trip-time", 0.6f64)
                    .field("fraction-lost", 0.02f64)
                    .build(),
            )
            .field(
                "ice-candidate-local_1",
                stats("local-candidate").field("candidate-type", "host").build(),
            )
            .field(
                "ice-candidate-remote_1",
                stats("remote-candidate").field("candidate-type", "relay").build(),
            )
            .build();
        assert_eq!(
            read_stats(&reply),
            StatsReading {
                rtt_ms: Some(600),
                // The audio figure, not the inflated video one.
                jitter_ms: Some(12.0),
                send_loss_pct: Some(2.0),
                packets_lost: 3,
                packets_received: 497,
                bytes: 406_000,
                candidate_type: Some("relay (TURN)".to_string()),
            }
        );
        let empty = gst::Structure::new_empty("application/x-webrtc-stats");
        assert_eq!(read_stats(&empty), StatsReading::default());
    }

    #[test]
    fn remote_video_size_is_capped() {
        assert!(remote_frame_size_ok(1920, 1080));
        assert!(remote_frame_size_ok(640, 360));
        assert!(!remote_frame_size_ok(1921, 1080));
        assert!(!remote_frame_size_ok(7680, 4320));
        assert!(!remote_frame_size_ok(0, 100));
    }

    #[test]
    fn opus_packet_length_from_toc() {
        assert_eq!(opus_packet_ms(&[0x78]), Some(20)); // hybrid fullband 20 ms, one frame
        assert_eq!(opus_packet_ms(&[0x79]), Some(40)); // two frames
        assert_eq!(opus_packet_ms(&[0x18]), Some(60)); // SILK narrowband 60 ms
        assert_eq!(opus_packet_ms(&[0xFF, 0x06]), Some(120)); // CELT 20 ms, six frames
        assert_eq!(opus_packet_ms(&[0x80]), Some(2)); // CELT 2.5 ms, rounded down
        assert_eq!(opus_packet_ms(&[0xFF]), None); // frame count byte missing
        assert_eq!(opus_packet_ms(&[]), None);
    }

    #[test]
    fn interval_rates_use_counter_deltas() {
        let two_seconds = std::time::Duration::from_secs(2);
        // 5 lost of 100 in the interval, 50 kB moved in 2 s.
        assert_eq!(
            interval_rates((10, 1_000, 100_000), (15, 1_095, 150_000), two_seconds),
            (Some(5.0), Some(200))
        );
        // Nothing arrived or went missing: loss is unknown, not 0 or 100.
        assert_eq!(
            interval_rates((10, 1_000, 0), (10, 1_000, 0), two_seconds),
            (None, Some(0))
        );
        // A late packet can lower the loss counter.
        assert_eq!(
            interval_rates((10, 1_000, 0), (9, 1_050, 0), two_seconds).0,
            Some(0.0)
        );
    }

    #[test]
    fn recording_files_never_collide() {
        assert_eq!(recording_file_name(1234, 0), "call-1234.ogg");
        assert_eq!(recording_file_name(1234, 2), "call-1234-2.ogg");
        let dir = std::env::temp_dir().join(format!("apsis-rec-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let first = new_recording_path_in(&dir).unwrap();
        std::fs::write(&first, b"earlier call").unwrap();
        let second = new_recording_path_in(&dir).unwrap();
        assert_ne!(first, second);
        assert_eq!(std::fs::read(&first).unwrap(), b"earlier call");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// In a group call every speaker is a stream of their own. The buttons have to reach all of
    /// them, and a finished recording has to outlive the streams that join later.
    #[test]
    fn buttons_reach_every_speaker_and_a_recording_stays() {
        gst::init().expect("gstreamer init");
        if ["webrtcbin", "rtpopuspay", "opusenc", "oggmux"]
            .iter()
            .any(|name| gst::ElementFactory::find(name).is_none())
        {
            eprintln!("skipped: this machine has no GStreamer call plugins");
            return;
        }
        let pause = |ms| std::thread::sleep(std::time::Duration::from_millis(ms));
        glib::MainContext::new()
            .with_thread_default(|| {
                let config = GroupCallConfig {
                    with_video: false,
                    audio_input_device: Some("audiotestsrc".to_string()),
                    audio_output_device: Some("fakesink".to_string()),
                    video_device: None,
                    dsp: AudioDspConfig::default(),
                };
                let engine =
                    CallEngine::start_group(config, async_channel::unbounded().0).unwrap();
                let inner = &engine.inner;
                let play = |chain: &[(&str, &str)], sink: Option<gst::Element>| {
                    let elements: Vec<_> = chain
                        .iter()
                        .map(|(factory, name)| make_element(factory, name).unwrap())
                        .chain(sink)
                        .collect();
                    elements[0].set_property("is-live", true);
                    let refs: Vec<_> = elements.iter().collect();
                    add_all(&inner.pipeline, &refs).unwrap();
                    link_all(&refs).unwrap();
                    (refs.last().unwrap().static_pad("src"), elements)
                };
                let speak = |names: [&str; 3]| {
                    let chain =
                        [("audiotestsrc", names[0]), ("opusenc", names[1]), ("rtpopuspay", names[2])];
                    let (pad, elements) = play(&chain, None);
                    build_remote_audio(inner, &pad.unwrap()).unwrap();
                    sync_all(&elements.iter().collect::<Vec<_>>());
                };

                speak(["a1", "a2", "a3"]);
                pause(200);
                let path = engine.toggle_recording(true).unwrap().expect("someone speaks");
                pause(700);
                speak(["b1", "b2", "b3"]);
                pause(200);
                engine.toggle_recording(false).unwrap();
                while inner.record_finishing.load(Ordering::Acquire) {
                    pause(20);
                }
                for seq in 0..2 {
                    let valve = inner.pipeline.by_name(&format!("call-record-valve-{seq}"));
                    assert!(valve.unwrap().property::<bool>("drop"), "speaker {seq} is recorded on");
                }
                let saved = std::fs::metadata(&path).unwrap().len();
                assert!(saved > 1000, "{saved} bytes");

                let camera = make_frame_appsink("c3", false, inner.raw_frame_tx.clone()).unwrap();
                let chain = [("videotestsrc", "c1"), ("videoconvert", "c2")];
                let (_, elements) = play(&chain, Some(camera));
                sync_all(&elements.iter().collect::<Vec<_>>());
                pause(700);
                let kept = std::fs::metadata(&path).unwrap().len();
                let _ = std::fs::remove_file(&path);
                assert_eq!(kept, saved, "a camera that joined emptied the recording");

                engine.set_speaker_muted(true);
                speak(["d1", "d2", "d3"]);
                for seq in 0..3 {
                    let volume = inner.pipeline.by_name(&format!("call-speaker-volume-{seq}"));
                    assert!(volume.unwrap().property::<bool>("mute"), "speaker {seq} is still heard");
                }
                engine.stop();
            })
            .unwrap();
    }

    /// A camera another program holds, or that is gone, must not take the sound with it, and the
    /// window has to hear of it.
    #[test]
    fn a_camera_that_cannot_be_opened_leaves_the_sound_on() {
        gst::init().expect("gstreamer init");
        if ["webrtcbin", "rtpopuspay", "opusenc", "v4l2src", "videotestsrc", "vp8enc"]
            .iter()
            .any(|name| gst::ElementFactory::find(name).is_none())
        {
            eprintln!("skipped: this machine has no GStreamer call plugins");
            return;
        }
        glib::MainContext::new()
            .with_thread_default(|| {
                let (events, heard) = async_channel::unbounded();
                let config = GroupCallConfig {
                    with_video: true,
                    audio_input_device: Some("audiotestsrc".to_string()),
                    audio_output_device: Some("fakesink".to_string()),
                    // It exists, and is no camera.
                    video_device: Some("/dev/null".to_string()),
                    dsp: AudioDspConfig::default(),
                };
                let engine = CallEngine::start_group(config, events).expect("the sound goes on");
                let told = std::iter::from_fn(|| heard.try_recv().ok())
                    .any(|event| matches!(event, EngineEvent::CameraFailed(_)));
                assert!(told, "the window does not know that the camera is off");
                assert!(!engine.inner.camera_enabled.load(Ordering::SeqCst));

                // The same for a screen share that the desktop takes away.
                engine.inner.screen_enabled.store(true, Ordering::SeqCst);
                let share = make_element("fakesrc", "call-screen").unwrap();
                let error = gst::message::Error::builder(gst::ResourceError::Read, "gone");
                let bus = engine.inner.pipeline.bus().unwrap();
                bus.post(error.src(&share).build()).unwrap();
                while glib::MainContext::ref_thread_default().iteration(false) {}
                let told = std::iter::from_fn(|| heard.try_recv().ok())
                    .any(|event| matches!(event, EngineEvent::ScreenShareFailed(_)));
                assert!(told, "the window does not know that the screen share is off");

                // What an exchanged camera still says is not about the new one.
                engine.set_device_preferences(None, None, Some("videotestsrc".to_string()));
                let camera = || engine.inner.camera_elements.lock().unwrap()[0].clone();
                engine.set_camera_enabled(true).unwrap();
                let old = camera();
                engine.set_camera_enabled(false).unwrap();
                engine.set_camera_enabled(true).unwrap();
                for (source, counts) in [(old, false), (camera(), true)] {
                    let error = gst::message::Error::builder(gst::ResourceError::NotFound, "gone");
                    bus.post(error.src(&source).build()).unwrap();
                    while glib::MainContext::ref_thread_default().iteration(false) {}
                    let told = std::iter::from_fn(|| heard.try_recv().ok())
                        .any(|event| matches!(event, EngineEvent::CameraFailed(_)));
                    assert_eq!(told, counts);
                }
                engine.stop();
            })
            .unwrap();
    }

    /// A camera that another program holds opens and then fails without a picture, or refuses to
    /// start. The call may not wait for that picture nor end, and the window not freeze when the
    /// camera is switched off.
    #[test]
    fn a_camera_without_a_picture_does_not_hold_up_the_call() {
        use std::time::{Duration, Instant};

        gst::init().expect("gstreamer init");
        if ["webrtcbin", "rtpopuspay", "opusenc", "vp8enc", "fakesrc", "nicesrc"]
            .iter()
            .any(|name| gst::ElementFactory::find(name).is_none())
        {
            eprintln!("skipped: this machine has no GStreamer call plugins");
            return;
        }
        let name = |name: &str| Some(name.to_string());
        let start = move |group: bool, camera: &str, events| {
            let (audio_input_device, audio_output_device) = (name("audiotestsrc"), name("fakesink"));
            let (video_device, dsp) = (name(camera), AudioDspConfig::default());
            if group {
                return CallEngine::start_group(
                    GroupCallConfig {
                        with_video: true,
                        audio_input_device,
                        audio_output_device,
                        video_device,
                        dsp,
                    },
                    events,
                );
            }
            CallEngine::start_p2p(
                P2pCallConfig {
                    servers: vec![],
                    is_outgoing: true,
                    with_video: true,
                    audio_input_device,
                    audio_output_device,
                    video_device,
                    dsp,
                    prefer_hw_h264: false,
                    impairment: None,
                    route: Default::default(),
                    allow_p2p: true,
                },
                events,
            )
        };
        let (done, finished) = std::sync::mpsc::channel();
        for (group, camera) in [(true, "busy"), (false, "busy"), (true, "refuses"), (false, "refuses")] {
            let done = done.clone();
            // A frozen call must fail the test, not hold it.
            std::thread::spawn(move || {
                let context = glib::MainContext::new();
                context
                    .with_thread_default(|| {
                        let (events, heard) = async_channel::unbounded();
                        let engine = start(group, camera, events).expect("the call starts");
                        let until = Instant::now() + Duration::from_secs(10);
                        let (mut failed, mut offered, mut sound) = (false, false, false);
                        while !(failed && offered && sound) && Instant::now() < until {
                            context.iteration(false);
                            match heard.try_recv() {
                                Ok(EngineEvent::CameraFailed(_)) => {
                                    failed = true;
                                    engine.set_camera_enabled(false).unwrap();
                                }
                                Ok(
                                    EngineEvent::LocalGroupJoinPayload { .. }
                                    | EngineEvent::LocalSignaling(_),
                                ) => offered = true,
                                Ok(EngineEvent::AudioLevels { .. }) => sound = true,
                                Ok(_) => {}
                                Err(_) => std::thread::sleep(Duration::from_millis(5)),
                            }
                        }
                        // Switched on once more, one that refuses says so at once.
                        let refused = engine.set_camera_enabled(true).is_err();
                        engine.stop();
                        let _ = done.send((group, camera, [failed, offered, sound], refused));
                    })
                    .unwrap();
            });
        }
        for _ in 0..4 {
            let (group, camera, [failed, offered, sound], refused) = finished
                .recv_timeout(Duration::from_secs(30))
                .expect("the call hangs");
            let call = format!("group={group}, {camera}");
            assert!(failed, "{call}: the window does not know that the camera failed");
            assert!(offered, "{call}: the call never makes its offer");
            assert!(sound, "{call}: the camera took the sound with it");
            assert_eq!(refused, camera == "refuses", "{call}");
        }
    }

    /// webrtcbin takes the end of one stream for the end of the call.
    #[test]
    fn the_end_of_a_camera_does_not_reach_the_call() {
        gst::init().expect("gstreamer init");
        let Ok(webrtcbin) = make_element("webrtcbin", "webrtc") else {
            eprintln!("skipped: this machine has no GStreamer call plugins");
            return;
        };
        let gate = make_send_gate(&webrtcbin, EngineMode::P2p, "camera", true).unwrap();
        let passed = Arc::new(Mutex::new(Vec::new()));
        let seen = passed.clone();
        gate.static_pad("src").unwrap().add_probe(
            gst::PadProbeType::EVENT_DOWNSTREAM,
            move |_pad, info| {
                seen.lock().unwrap().extend(info.event().map(|event| event.type_()));
                gst::PadProbeReturn::Ok
            },
        );
        gate.set_state(gst::State::Playing).unwrap();
        let sink = gate.static_pad("sink").unwrap();
        sink.send_event(gst::event::StreamStart::new("camera"));
        sink.send_event(gst::event::Caps::new(&gst::Caps::new_empty_simple("application/x-rtp")));
        sink.send_event(gst::event::Eos::new());
        gate.set_state(gst::State::Null).unwrap();
        let passed = passed.lock().unwrap();
        assert_eq!(*passed, [gst::EventType::StreamStart, gst::EventType::Caps]);
    }

    #[test]
    fn no_camera_is_not_a_test_picture() {
        gst::init().expect("gstreamer init");
        if let Ok((source, _)) = camera_source(Some("/dev/no-such-camera"), "camera") {
            assert_eq!(source.factory().unwrap().name(), "v4l2src");
        }
    }

    #[test]
    fn a_portal_camera_is_asked_for_one_of_its_own_pictures() {
        gst::init().expect("gstreamer init");
        let chosen = |offered: &str| portal_camera_caps(&offered.parse::<gst::Caps>().unwrap());
        assert_eq!(
            chosen(
                "video/x-raw(memory:DMABuf),format=DMA_DRM,width=640,height=480,framerate=30/1;\
                 image/jpeg,width=640,height=480,framerate=30/1;\
                 video/x-raw,format=YUY2,width=320,height=180,framerate={1/1,30/1};\
                 video/x-raw,format=YUY2,width=640,height=480,framerate={1/1,15/1,30/1,60/1}"
            ),
            "video/x-raw,format=YUY2,width=640,height=480,framerate=30/1;video/x-raw"
        );
        // Smaller, rather than a few pictures a second.
        assert_eq!(
            chosen(
                "video/x-raw,format=YUY2,width=640,height=480,framerate=10/1;\
                 video/x-raw,format=NV12,width=320,height=240,framerate=25/1"
            ),
            "video/x-raw,format=NV12,width=320,height=240,framerate=25/1;video/x-raw"
        );
        assert_eq!(
            chosen("video/x-raw,format={NV12,YUY2},width=[320,1920,2],height=[240,1080,2]"),
            "video/x-raw,format=NV12,width=640,height=480;video/x-raw"
        );
        assert_eq!(chosen("image/jpeg,width=640,height=480,framerate=30/1"), "video/x-raw");
    }

    #[test]
    fn recordings_dir_is_under_the_app_data_dir() {
        let dir = recordings_dir().to_string_lossy().into_owned();
        assert!(dir.ends_with("apsis-messenger/call-recordings"), "got {dir}");
    }
}

pub(crate) fn db_to_unit_level(db: f64) -> f64 {
    if !db.is_finite() || db <= -60.0 {
        0.0
    } else if db >= 0.0 {
        1.0
    } else {
        ((db + 60.0) / 60.0).clamp(0.0, 1.0)
    }
}

#[cfg(test)]
mod vu_tests {
    use super::db_to_unit_level;

    #[test]
    fn db_to_unit_level_maps_expected_range() {
        assert_eq!(db_to_unit_level(-80.0), 0.0);
        assert_eq!(db_to_unit_level(f64::NEG_INFINITY), 0.0);
        assert!((db_to_unit_level(-30.0) - 0.5).abs() < 1e-6);
        assert_eq!(db_to_unit_level(0.0), 1.0);
    }
}

#[cfg(test)]
mod v090_call_quality_tests {
    use super::*;

    #[test]
    fn turn_fallback_generates_udp_tcp_and_turns() {
        let uris = build_turn_fallback_uris("alice", "s3cr3t", "203.0.113.10", 443);
        assert_eq!(uris.len(), 3);
        assert!(uris[0].starts_with("turn://alice:s3cr3t@203.0.113.10:443"));
        assert!(uris[1].ends_with("?transport=tcp"));
        assert!(uris[2].starts_with("turns://alice:s3cr3t@203.0.113.10:443"));
    }

    #[test]
    fn turn_uri_percent_encodes_special_credentials() {
        let uris = build_turn_fallback_uris("user@domain", "p@ss:w/rd#1", "198.51.100.7", 3478);
        assert!(uris[0].contains("user%40domain:p%40ss%3Aw%2Frd%231@198.51.100.7:3478"));
        assert!(uris[1].ends_with("?transport=tcp"));
        assert!(uris[2].starts_with("turns://"));
    }

    #[test]
    fn audio_dsp_config_defaults_all_enabled() {
        let dsp = AudioDspConfig::default();
        assert!(dsp.echo_cancel);
        assert!(dsp.noise_suppression);
        assert!(dsp.auto_gain);
    }

    #[test]
    fn network_impairment_degraded_preset_bounds() {
        let imp = NetworkImpairment::degraded_mobile();
        assert!((imp.drop_probability - 0.05).abs() < 1e-6);
        assert_eq!(imp.min_delay_ms, 40);
        assert_eq!(imp.max_delay_ms, 80);
    }

    #[test]
    fn safe_ice_local_ips_capped_below_libnice_limit() {
        let ips = discover_safe_ice_local_ips();
        assert!(!ips.iter().any(|ip| ip == "127.0.0.1" || ip == "::1"));
        assert!(ips.len() <= 8, "too many ICE local IPs: {ips:?}");
    }

    #[test]
    fn call_quality_labels_and_css_classes_are_distinct() {
        let tiers = [
            CallQuality::Excellent,
            CallQuality::Good,
            CallQuality::Fair,
            CallQuality::Poor,
        ];
        let labels: std::collections::HashSet<_> = tiers.iter().map(|q| q.label()).collect();
        let classes: std::collections::HashSet<_> = tiers.iter().map(|q| q.css_class()).collect();
        assert_eq!(labels.len(), 4);
        assert_eq!(classes.len(), 4);
    }

    #[test]
    fn teardown_elements_locks_and_reaches_null_on_playing_pipeline() {
        gst::init().expect("gstreamer init");
        let pipeline = gst::Pipeline::new();
        let keepalive_src = gst::ElementFactory::make("audiotestsrc")
            .property("is-live", true)
            .build()
            .expect("audiotestsrc");
        let keepalive_sink = gst::ElementFactory::make("fakesink")
            .property("sync", false)
            .build()
            .expect("fakesink");
        pipeline.add_many([&keepalive_src, &keepalive_sink]).unwrap();
        keepalive_src.link(&keepalive_sink).unwrap();
        pipeline.set_state(gst::State::Playing).unwrap();
        let _ = pipeline.state(Some(gst::ClockTime::from_seconds(2)));

        // Rapidly attach, sync to PLAYING, and tear down dynamic branches.
        for round in 0..8 {
            let src = gst::ElementFactory::make("videotestsrc")
                .name(format!("dyn-src-{round}"))
                .property("is-live", true)
                .build()
                .expect("videotestsrc");
            let q = gst::ElementFactory::make("queue")
                .name(format!("dyn-q-{round}"))
                .build()
                .expect("queue");
            let sink = gst::ElementFactory::make("fakesink")
                .name(format!("dyn-sink-{round}"))
                .property("sync", false)
                .build()
                .expect("fakesink");
            let branch = vec![src.clone(), q.clone(), sink.clone()];
            let refs: Vec<&gst::Element> = branch.iter().collect();
            add_all(&pipeline, &refs).unwrap();
            link_all(&refs).unwrap();
            sync_all(&refs);
            std::thread::sleep(std::time::Duration::from_millis(15));

            teardown_elements(&pipeline, branch);
            for elem in [src, q, sink] {
                assert!(elem.is_locked_state());
                assert_eq!(elem.current_state(), gst::State::Null);
                assert!(elem.parent().is_none());
            }
        }

        let _ = pipeline.set_state(gst::State::Null);
    }

}
