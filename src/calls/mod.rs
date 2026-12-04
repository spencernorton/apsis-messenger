//! Native in-app voice calls, video calls and group voice/video chats.
//!
//! * [`crypto`] — bit-exact `tgcalls` v2 signaling encryption
//!   (MTProto 2.0 AES-256-CTR with sequence anti-replay).
//! * [`signaling`] — `tgcalls` v2 JSON messages, the SDP <-> tgcalls bridge
//!   for `webrtcbin`, and Telegram group-call join payloads.
//! * [`engine`] — the live GStreamer `webrtcbin` pipeline (mic / camera /
//!   screen senders, remote audio/video receivers, private recording).
//!
//! The user interface lives in `crate::ui::session::call_window`.

pub(crate) mod adapt;
pub(crate) mod crypto;
pub(crate) mod engine;
pub(crate) mod ringtone;
pub(crate) mod route;
pub(crate) mod screencast;
pub(crate) mod signaling;

/// Runs the call-stack self-checks used by the headless `--smoke-test`
/// path: signaling crypto roundtrips, JSON/SDP conversions, and a
/// GStreamer/WebRTC plugin probe.
pub(crate) fn run_self_test() -> Result<String, String> {
    crypto::self_test().map_err(|e| format!("calls crypto self-test failed: {e}"))?;
    signaling::self_test().map_err(|e| format!("calls signaling self-test failed: {e}"))?;
    ringtone::probe_ringtone_elements()
        .map_err(|e| format!("calls ringtone probe failed: {e}"))?;
    let probe = engine::probe_gstreamer_webrtc()
        .map_err(|e| format!("calls engine probe failed: {e}"))?;
    Ok(format!(
        "calls self-test ok (crypto + signaling + {probe})"
    ))
}
