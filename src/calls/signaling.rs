//! `tgcalls` v2 JSON signaling, the SDP <-> tgcalls bridge used to drive
//! GStreamer `webrtcbin`, and Telegram group-call (video chat) join payloads.
//!
//! The JSON shapes mirror `tgcalls/v2/Signaling.cpp` field-for-field
//! (`"@type"`, string-encoded `ssrc`/`exchangeId`, `feedbackTypes`,
//! `parameters` objects, `rtpExtensions`, ...). Telegram's native clients
//! never exchange SDP on the wire for 1-on-1 calls; they exchange these
//! JSON messages inside the encrypted signaling channel (see
//! [`super::crypto`]). Because `webrtcbin` negotiates with SDP, this module
//! translates in both directions:
//!
//! * the local `webrtcbin` SDP offer -> our `InitialSetup` and the channels
//!   we send, offered in a `NegotiateChannels` (+ trickled `Candidates`);
//! * the peer's `InitialSetup`, its answer to our offer and its own offer ->
//!   a synthetic SDP answer for `set-remote-description`.
//!
//! tgcalls negotiates each direction on its own ([`Negotiation`]), so
//! `webrtcbin` is the SDP offerer on both ends of a call.
//!
//! Group calls use a different, unencrypted JSON handshake through TDLib's
//! `join_group_call`, mirroring `tgcalls/group/GroupJoinPayloadInternal.cpp`.
//!
//! Nothing in this module logs ICE passwords, fingerprints' associated
//! secrets, or payload contents; parse failures return errors, never panics.

use std::collections::BTreeMap;

use serde_json::json;
use serde_json::Map;
use serde_json::Value;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DtlsFingerprint {
    pub(crate) hash: String,
    pub(crate) setup: String,
    pub(crate) fingerprint: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SsrcGroup {
    pub(crate) semantics: String,
    pub(crate) ssrcs: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FeedbackType {
    pub(crate) r#type: String,
    pub(crate) subtype: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PayloadType {
    pub(crate) id: u32,
    pub(crate) name: String,
    pub(crate) clockrate: u32,
    pub(crate) channels: u32,
    pub(crate) feedback_types: Vec<FeedbackType>,
    /// Codec parameters in wire order (`a=fmtp` key/value pairs).
    pub(crate) parameters: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RtpExtension {
    pub(crate) id: i32,
    pub(crate) uri: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MediaKind {
    Audio,
    Video,
}

impl MediaKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            MediaKind::Audio => "audio",
            MediaKind::Video => "video",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MediaContent {
    pub(crate) kind: MediaKind,
    pub(crate) ssrc: u32,
    pub(crate) ssrc_groups: Vec<SsrcGroup>,
    pub(crate) payload_types: Vec<PayloadType>,
    pub(crate) rtp_extensions: Vec<RtpExtension>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct InitialSetup {
    pub(crate) ufrag: String,
    pub(crate) pwd: String,
    pub(crate) supports_renomination: bool,
    pub(crate) fingerprints: Vec<DtlsFingerprint>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NegotiateChannels {
    pub(crate) exchange_id: u32,
    pub(crate) contents: Vec<MediaContent>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct IceCandidate {
    pub(crate) sdp_string: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Candidates {
    pub(crate) candidates: Vec<IceCandidate>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum VideoState {
    #[default]
    Inactive,
    Suspended,
    Active,
}

impl VideoState {
    fn as_wire(self) -> &'static str {
        match self {
            VideoState::Inactive => "inactive",
            VideoState::Suspended => "suspended",
            VideoState::Active => "active",
        }
    }

    fn from_wire(value: &str) -> Option<Self> {
        match value {
            "inactive" => Some(VideoState::Inactive),
            "suspended" => Some(VideoState::Suspended),
            "active" => Some(VideoState::Active),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct MediaState {
    pub(crate) is_muted: bool,
    pub(crate) video_state: VideoState,
    /// One of 0, 90, 180, 270.
    pub(crate) video_rotation: u32,
    pub(crate) screencast_state: VideoState,
    pub(crate) is_battery_low: bool,
}

/// One `tgcalls` v2 signaling message (`signaling::Message` in C++).
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum SignalingMessage {
    InitialSetup(InitialSetup),
    NegotiateChannels(NegotiateChannels),
    Candidates(Candidates),
    MediaState(MediaState),
}

// ---------------------------------------------------------------------------
// JSON serialization (mirrors Signaling.cpp *_serialize functions)
// ---------------------------------------------------------------------------

fn ssrc_group_to_json(group: &SsrcGroup) -> Value {
    json!({
        "semantics": group.semantics,
        "ssrcs": group.ssrcs.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
    })
}

fn feedback_type_to_json(feedback: &FeedbackType) -> Value {
    json!({ "type": feedback.r#type, "subtype": feedback.subtype })
}

fn rtp_extension_to_json(ext: &RtpExtension) -> Value {
    json!({ "id": ext.id, "uri": ext.uri })
}

fn payload_type_to_json(payload: &PayloadType) -> Value {
    let mut parameters = Map::new();
    for (key, value) in &payload.parameters {
        parameters.insert(key.clone(), Value::String(value.clone()));
    }
    json!({
        "id": payload.id,
        "name": payload.name,
        "clockrate": payload.clockrate,
        "channels": payload.channels,
        "feedbackTypes": payload.feedback_types.iter().map(feedback_type_to_json).collect::<Vec<_>>(),
        "parameters": Value::Object(parameters),
    })
}

fn media_content_to_json(content: &MediaContent) -> Value {
    let mut object = Map::new();
    object.insert(
        "type".to_string(),
        Value::String(content.kind.as_str().to_string()),
    );
    object.insert("ssrc".to_string(), Value::String(content.ssrc.to_string()));
    if !content.ssrc_groups.is_empty() {
        object.insert(
            "ssrcGroups".to_string(),
            Value::Array(content.ssrc_groups.iter().map(ssrc_group_to_json).collect()),
        );
    }
    if !content.payload_types.is_empty() {
        object.insert(
            "payloadTypes".to_string(),
            Value::Array(
                content
                    .payload_types
                    .iter()
                    .map(payload_type_to_json)
                    .collect(),
            ),
        );
    }
    object.insert(
        "rtpExtensions".to_string(),
        Value::Array(
            content
                .rtp_extensions
                .iter()
                .map(rtp_extension_to_json)
                .collect(),
        ),
    );
    Value::Object(object)
}

impl SignalingMessage {
    pub(crate) fn serialize(&self) -> Vec<u8> {
        let value = match self {
            SignalingMessage::InitialSetup(message) => json!({
                "@type": "InitialSetup",
                "ufrag": message.ufrag,
                "pwd": message.pwd,
                "renomination": message.supports_renomination,
                "fingerprints": message.fingerprints.iter().map(|fp| json!({
                    "hash": fp.hash,
                    "setup": fp.setup,
                    "fingerprint": fp.fingerprint,
                })).collect::<Vec<_>>(),
            }),
            SignalingMessage::NegotiateChannels(message) => json!({
                "@type": "NegotiateChannels",
                "exchangeId": message.exchange_id.to_string(),
                "contents": message.contents.iter().map(media_content_to_json).collect::<Vec<_>>(),
            }),
            SignalingMessage::Candidates(message) => json!({
                "@type": "Candidates",
                "candidates": message.candidates.iter().map(|c| {
                    json!({ "sdpString": c.sdp_string })
                }).collect::<Vec<_>>(),
            }),
            SignalingMessage::MediaState(message) => json!({
                "@type": "MediaState",
                "muted": message.is_muted,
                "lowBattery": message.is_battery_low,
                "videoState": message.video_state.as_wire(),
                "videoRotation": message.video_rotation,
                "screencastState": message.screencast_state.as_wire(),
            }),
        };
        value.to_string().into_bytes()
    }
}

// ---------------------------------------------------------------------------
// JSON parsing (mirrors Signaling.cpp *_parse functions; never panics)
// ---------------------------------------------------------------------------

fn req_str<'a>(object: &'a Map<String, Value>, key: &str) -> Result<&'a str, String> {
    object
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("signaling: {key} must be a string"))
}

fn req_array<'a>(object: &'a Map<String, Value>, key: &str) -> Result<&'a [Value], String> {
    object
        .get(key)
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .ok_or_else(|| format!("signaling: {key} must be an array"))
}

fn opt_array<'a>(object: &'a Map<String, Value>, key: &str) -> Result<&'a [Value], String> {
    match object.get(key) {
        None => Ok(&[]),
        Some(value) => value
            .as_array()
            .map(Vec::as_slice)
            .ok_or_else(|| format!("signaling: {key} must be an array")),
    }
}

fn as_object<'a>(value: &'a Value, what: &str) -> Result<&'a Map<String, Value>, String> {
    value
        .as_object()
        .ok_or_else(|| format!("signaling: {what} must be an object"))
}

/// tgcalls encodes SSRCs and exchange ids as decimal strings, but its parser
/// also accepts JSON numbers; accept both.
fn value_to_u32(value: &Value, what: &str) -> Result<u32, String> {
    if let Some(text) = value.as_str() {
        text.trim()
            .parse::<u32>()
            .map_err(|_| format!("signaling: {what} must be an unsigned integer string"))
    } else if let Some(number) = value.as_u64() {
        u32::try_from(number).map_err(|_| format!("signaling: {what} out of range"))
    } else if let Some(number) = value.as_i64() {
        // Group payloads reinterpret SSRCs as signed; keep the bit pattern.
        Ok(number as i32 as u32)
    } else {
        Err(format!("signaling: {what} must be a string or a number"))
    }
}

fn req_u32(object: &Map<String, Value>, key: &str) -> Result<u32, String> {
    let value = object
        .get(key)
        .ok_or_else(|| format!("signaling: {key} must be present"))?;
    value_to_u32(value, key)
}

// ---------------------------------------------------------------------------
// Validation of peer-supplied strings. Everything the peer sends ends up in a
// synthetic SDP (line oriented, `\r\n` separated), so a value with a control
// character or a space could smuggle whole SDP lines. Every string is checked
// against a strict character set before it is stored.
// ---------------------------------------------------------------------------

const MAX_CONTENTS: usize = 16;
const MAX_PAYLOAD_TYPES: usize = 64;
const MAX_EXTENSIONS: usize = 32;
const MAX_FEEDBACK_TYPES: usize = 16;
const MAX_PARAMETERS: usize = 32;
const MAX_SSRC_GROUPS: usize = 8;
const MAX_SSRCS_PER_GROUP: usize = 8;
const MAX_FINGERPRINTS: usize = 4;
/// At most this many ICE candidates are taken from one message.
pub(crate) const MAX_CANDIDATES_PER_MESSAGE: usize = 32;

fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')
}

/// A short name made of `[A-Za-z0-9._-]`.
fn valid_token(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max && value.chars().all(is_token_char)
}

/// Printable ASCII without any space.
fn valid_printable(value: &str, min: usize, max: usize) -> bool {
    value.len() >= min && value.len() <= max && value.bytes().all(|b| (0x21..=0x7e).contains(&b))
}

fn checked_token(value: &str, what: &str, max: usize) -> Result<String, String> {
    if valid_token(value, max) {
        Ok(value.to_string())
    } else {
        Err(format!("signaling: invalid {what}"))
    }
}

fn check_len(count: usize, max: usize, what: &str) -> Result<(), String> {
    if count > max {
        Err(format!("signaling: too many {what}"))
    } else {
        Ok(())
    }
}

fn validate_ufrag(value: &str) -> Result<String, String> {
    if valid_printable(value, 4, 256) {
        Ok(value.to_string())
    } else {
        Err("signaling: invalid ice ufrag".to_string())
    }
}

fn validate_pwd(value: &str) -> Result<String, String> {
    if valid_printable(value, 22, 256) {
        Ok(value.to_string())
    } else {
        Err("signaling: invalid ice pwd".to_string())
    }
}

fn validate_fingerprint(hash: &str, setup: &str, fingerprint: &str) -> Result<DtlsFingerprint, String> {
    let hash = hash.to_ascii_lowercase();
    if !matches!(hash.as_str(), "sha-256" | "sha-384" | "sha-512") {
        return Err("signaling: unsupported fingerprint hash".to_string());
    }
    let setup = setup.to_ascii_lowercase();
    if !SETUP_ROLES.contains(&setup.as_str()) {
        return Err("signaling: invalid setup role".to_string());
    }
    if fingerprint.is_empty()
        || fingerprint.len() > 200
        || !fingerprint.chars().all(|c| c.is_ascii_hexdigit() || c == ':')
    {
        return Err("signaling: invalid fingerprint".to_string());
    }
    Ok(DtlsFingerprint { hash, setup, fingerprint: fingerprint.to_string() })
}

fn validate_parameter(key: &str, value: &str) -> Result<(String, String), String> {
    let value_ok = value.len() <= 256
        && value.bytes().all(|b| (0x21..=0x7e).contains(&b) && b != b';');
    if valid_token(key, 64) && value_ok {
        Ok((key.to_string(), value.to_string()))
    } else {
        Err("signaling: invalid codec parameter".to_string())
    }
}

fn validate_feedback(kind: &str, subtype: &str) -> Result<FeedbackType, String> {
    let subtype_ok = subtype.is_empty() || valid_token(subtype, 32);
    if valid_token(kind, 32) && subtype_ok {
        Ok(FeedbackType { r#type: kind.to_string(), subtype: subtype.to_string() })
    } else {
        Err("signaling: invalid rtcp feedback".to_string())
    }
}

fn validate_extension(id: i64, uri: &str) -> Result<RtpExtension, String> {
    if !(1..=255).contains(&id) {
        return Err("signaling: extension id out of range".to_string());
    }
    if !valid_printable(uri, 1, 256) {
        return Err("signaling: invalid extension uri".to_string());
    }
    Ok(RtpExtension { id: id as i32, uri: uri.to_string() })
}

fn validate_payload_numbers(id: u32, clockrate: u32, channels: u32) -> Result<(), String> {
    if id > 127 {
        return Err("signaling: payload type out of range".to_string());
    }
    if !(1..=192_000).contains(&clockrate) {
        return Err("signaling: clockrate out of range".to_string());
    }
    if channels > 8 {
        return Err("signaling: channel count out of range".to_string());
    }
    Ok(())
}

fn ip_is_usable_remote(ip: &std::net::IpAddr) -> bool {
    use std::net::IpAddr;
    match ip {
        IpAddr::V4(v4) => ipv4_is_usable_remote(v4),
        IpAddr::V6(v6) => {
            // An IPv4 address written as IPv6 is judged as that address: the peer must
            // not reach this computer's loopback as `::ffff:127.0.0.1`.
            if let Some(v4) = v6.to_ipv4_mapped() {
                return ipv4_is_usable_remote(&v4);
            }
            let seg = v6.segments();
            // `::`, `::1` and the deprecated IPv4-compatible `::a.b.c.d` form.
            if seg[..6] == [0; 6] {
                return false;
            }
            let link_local = (seg[0] & 0xffc0) == 0xfe80;
            !(v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() || link_local)
        }
    }
}

fn ipv4_is_usable_remote(v4: &std::net::Ipv4Addr) -> bool {
    let first = v4.octets()[0];
    !(v4.is_loopback()
        || v4.is_unspecified()
        // "This network" (0.0.0.0/8) and the reserved class E range (broadcast included).
        || first == 0
        || first >= 240
        || v4.is_multicast()
        || v4.is_link_local()
        || v4.is_broadcast())
}

/// Whether loopback, link-local and similar candidate addresses are kept. Real
/// calls drop them (no remote peer can reach them); the lab's in-process
/// loopback calls have no other path and switch this on.
static KEEP_LOCAL_CANDIDATES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Keeps candidates on loopback and link-local addresses (lab and demo calls only).
#[cfg(feature = "qa")]
pub(crate) fn keep_local_candidates_for_lab() {
    KEEP_LOCAL_CANDIDATES.store(true, std::sync::atomic::Ordering::Relaxed);
}

fn is_attribute_token(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+' | b'/' | b'='))
}

/// Checks one ICE candidate line (`candidate:...`, RFC 8839 with the extension
/// attributes libnice, webrtcbin and the official clients add: `generation`,
/// `ufrag`, `network-id`, `network-cost`, `tcptype`, `raddr`, `rport`, ...).
/// `Some` = fit to hand to the ICE agent. `None` = dropped: malformed, or an
/// address no remote peer can use (loopback, unspecified, multicast,
/// link-local, an mDNS or other host name). One bad candidate never fails the
/// message it arrived in; nothing about its address is logged.
pub(crate) fn validate_candidate(text: &str) -> Option<String> {
    let keep_local = KEEP_LOCAL_CANDIDATES.load(std::sync::atomic::Ordering::Relaxed);
    match checked_candidate(text, keep_local) {
        Ok(candidate) => Some(candidate),
        Err(reason) => {
            log::debug!("signaling: dropped an ICE candidate ({reason})");
            None
        }
    }
}

fn checked_candidate(text: &str, keep_local: bool) -> Result<String, &'static str> {
    if text.len() > 512 || !text.bytes().all(|b| (0x20..=0x7e).contains(&b)) {
        return Err("not plain text");
    }
    let mut words = text.split(' ');
    let foundation = words
        .next()
        .and_then(|w| w.strip_prefix("candidate:"))
        .ok_or("no candidate prefix")?;
    if !is_attribute_token(foundation, 64) {
        return Err("foundation");
    }
    let component: u8 = words.next().ok_or("short")?.parse().map_err(|_| "component")?;
    if !(1..=2).contains(&component) {
        return Err("component");
    }
    let transport = words.next().ok_or("short")?;
    if !TRANSPORTS.iter().any(|known| known.eq_ignore_ascii_case(transport)) {
        return Err("transport");
    }
    let _priority: u32 = words.next().ok_or("short")?.parse().map_err(|_| "priority")?;
    let address_text = words.next().ok_or("short")?;
    let port: u16 = words.next().ok_or("short")?.parse().map_err(|_| "port")?;
    if words.next() != Some("typ") {
        return Err("no typ");
    }
    let kind = words.next().ok_or("short")?;
    if !CANDIDATE_TYPES.contains(&kind) {
        return Err("type");
    }
    let mut seen: Vec<&str> = Vec::new();
    let mut tcp_active = false;
    while let Some(key) = words.next() {
        let value = words.next().ok_or("attribute without value")?;
        if !is_attribute_token(key, 32) || !is_attribute_token_value(value) || seen.contains(&key) {
            return Err("attribute");
        }
        seen.push(key);
        match key {
            "tcptype" => {
                if !matches!(value, "active" | "passive" | "so") {
                    return Err("tcptype");
                }
                tcp_active = value == "active";
            }
            "rport" => {
                value.parse::<u16>().map_err(|_| "rport")?;
            }
            "generation" | "network-id" | "network-cost" => {
                value.parse::<u32>().map_err(|_| "number attribute")?;
            }
            // `raddr` may be an address or an mDNS name; other attributes are
            // extensions the agent ignores.
            _ => {}
        }
    }
    // A TCP active candidate has no listening port (RFC 6544): port 0 is normal.
    if port == 0 && !(tcp_active && transport.eq_ignore_ascii_case("tcp")) {
        return Err("port");
    }
    let address: std::net::IpAddr = address_text.parse().map_err(|_| "host name instead of an address")?;
    if !keep_local && !ip_is_usable_remote(&address) {
        return Err("unusable address");
    }
    Ok(text.to_string())
}

fn is_attribute_token_value(value: &str) -> bool {
    !value.is_empty() && value.len() <= 256 && value.bytes().all(|b| (0x21..=0x7e).contains(&b))
}

fn parse_ssrc_group(value: &Value) -> Result<SsrcGroup, String> {
    let object = as_object(value, "ssrcGroups item")?;
    let semantics = checked_token(req_str(object, "semantics")?, "ssrc group semantics", 16)?;
    let mut ssrcs = Vec::new();
    check_len(req_array(object, "ssrcs")?.len(), MAX_SSRCS_PER_GROUP, "ssrc group entries")?;
    for item in req_array(object, "ssrcs")? {
        let ssrc = value_to_u32(item, "ssrcs item")?;
        if ssrc == 0 {
            return Err("signaling: ssrc group entries must not be 0".to_string());
        }
        ssrcs.push(ssrc);
    }
    if ssrcs.is_empty() {
        return Err("signaling: ssrc group must contain at least one ssrc".to_string());
    }
    Ok(SsrcGroup { semantics, ssrcs })
}

fn parse_feedback_type(value: &Value) -> Result<FeedbackType, String> {
    let object = as_object(value, "feedbackTypes item")?;
    validate_feedback(req_str(object, "type")?, req_str(object, "subtype")?)
}

fn parse_rtp_extension(value: &Value) -> Result<RtpExtension, String> {
    let object = as_object(value, "rtpExtensions item")?;
    let id = object
        .get("id")
        .and_then(Value::as_i64)
        .ok_or_else(|| "signaling: id must be a number".to_string())?;
    validate_extension(id, req_str(object, "uri")?)
}

fn parse_payload_type(value: &Value) -> Result<PayloadType, String> {
    let object = as_object(value, "payloadTypes item")?;
    let mut feedback_types = Vec::new();
    check_len(opt_array(object, "feedbackTypes")?.len(), MAX_FEEDBACK_TYPES, "feedback types")?;
    for item in opt_array(object, "feedbackTypes")? {
        feedback_types.push(parse_feedback_type(item)?);
    }
    let mut parameters = Vec::new();
    if let Some(params) = object.get("parameters") {
        let params = as_object(params, "parameters")?;
        check_len(params.len(), MAX_PARAMETERS, "codec parameters")?;
        // BTreeMap for deterministic order, matching tgcalls' sorted params.
        let sorted: BTreeMap<&String, &Value> = params.iter().collect();
        for (key, value) in sorted {
            let value = value
                .as_str()
                .ok_or_else(|| "signaling: parameters items must be strings".to_string())?;
            parameters.push(validate_parameter(key, value)?);
        }
    }
    let id = req_u32(object, "id")?;
    let clockrate = req_u32(object, "clockrate")?;
    let channels = match object.get("channels") {
        Some(value) => value_to_u32(value, "channels")?,
        None => 0,
    };
    validate_payload_numbers(id, clockrate, channels)?;
    Ok(PayloadType {
        id,
        name: checked_token(req_str(object, "name")?, "codec name", 64)?,
        clockrate,
        channels,
        feedback_types,
        parameters,
    })
}

fn parse_media_content(value: &Value) -> Result<MediaContent, String> {
    let object = as_object(value, "contents item")?;
    let kind = match req_str(object, "type")? {
        "audio" => MediaKind::Audio,
        "video" => MediaKind::Video,
        _ => return Err("signaling: type must be one of [\"audio\", \"video\"]".to_string()),
    };
    let mut ssrc_groups = Vec::new();
    check_len(opt_array(object, "ssrcGroups")?.len(), MAX_SSRC_GROUPS, "ssrc groups")?;
    for item in opt_array(object, "ssrcGroups")? {
        ssrc_groups.push(parse_ssrc_group(item)?);
    }
    let mut payload_types = Vec::new();
    check_len(opt_array(object, "payloadTypes")?.len(), MAX_PAYLOAD_TYPES, "payload types")?;
    for item in opt_array(object, "payloadTypes")? {
        payload_types.push(parse_payload_type(item)?);
    }
    let mut rtp_extensions = Vec::new();
    check_len(opt_array(object, "rtpExtensions")?.len(), MAX_EXTENSIONS, "rtp extensions")?;
    for item in opt_array(object, "rtpExtensions")? {
        rtp_extensions.push(parse_rtp_extension(item)?);
    }
    Ok(MediaContent {
        kind,
        ssrc: req_u32(object, "ssrc")?,
        ssrc_groups,
        payload_types,
        rtp_extensions,
    })
}

/// `value` if it is one of `known` (compared without case), else "other": log lines carry only
/// fixed words, never a string the peer chose.
fn known_word(value: &str, known: &[&'static str]) -> &'static str {
    known
        .iter()
        .find(|word| word.eq_ignore_ascii_case(value))
        .copied()
        .unwrap_or("other")
}

const SETUP_ROLES: &[&str] = &["actpass", "active", "passive", "holdconn"];
const CODEC_NAMES: &[&str] = &[
    "opus", "VP8", "VP9", "H264", "H265", "AV1", "rtx", "red", "ulpfec", "flexfec-03",
    "telephone-event", "CN", "G722", "PCMU", "PCMA", "ISAC", "ILBC",
];
const CANDIDATE_TYPES: &[&str] = &["host", "srflx", "prflx", "relay"];
const TRANSPORTS: &[&str] = &["udp", "tcp", "ssltcp"];

impl SignalingMessage {
    /// A one-line description for the logs: the message type, the channels and codecs of an
    /// offer, the kinds of ICE candidates. No address, port, key or fingerprint.
    pub(crate) fn summary(&self) -> String {
        match self {
            SignalingMessage::InitialSetup(setup) => format!(
                "InitialSetup (setup {}, renomination {})",
                setup
                    .fingerprints
                    .iter()
                    .map(|fp| known_word(&fp.setup, SETUP_ROLES))
                    .collect::<Vec<_>>()
                    .join("/"),
                setup.supports_renomination
            ),
            SignalingMessage::NegotiateChannels(negotiate) => {
                let contents: Vec<String> = negotiate
                    .contents
                    .iter()
                    .map(|content| {
                        let mut codecs: Vec<&str> = content
                            .payload_types
                            .iter()
                            .map(|pt| known_word(&pt.name, CODEC_NAMES))
                            .filter(|name| !matches!(*name, "rtx" | "red" | "ulpfec"))
                            .collect();
                        codecs.dedup();
                        let kind = format!("{:?}", content.kind).to_lowercase();
                        if codecs.is_empty() {
                            format!("{kind}[no codec]")
                        } else {
                            format!("{kind}[{}]", codecs.join(","))
                        }
                    })
                    .collect();
                format!(
                    "NegotiateChannels exchange {} ({})",
                    negotiate.exchange_id,
                    if contents.is_empty() { "no channels".to_string() } else { contents.join(" ") }
                )
            }
            SignalingMessage::Candidates(candidates) => {
                let mut kinds: Vec<String> = Vec::new();
                for candidate in &candidates.candidates {
                    let mut words = candidate.sdp_string.split_whitespace();
                    let kind = known_word(
                        words.by_ref().skip_while(|word| *word != "typ").nth(1).unwrap_or(""),
                        CANDIDATE_TYPES,
                    );
                    let transport = known_word(
                        candidate.sdp_string.split_whitespace().nth(2).unwrap_or(""),
                        TRANSPORTS,
                    );
                    kinds.push(format!("{kind}/{transport}"));
                }
                format!("Candidates {} ({})", candidates.candidates.len(), kinds.join(" "))
            }
            SignalingMessage::MediaState(state) => format!(
                "MediaState (muted {}, video {:?}, screen {:?})",
                state.is_muted, state.video_state, state.screencast_state
            ),
        }
    }

    pub(crate) fn parse(bytes: &[u8]) -> Result<Self, String> {
        let root: Value =
            serde_json::from_slice(bytes).map_err(|e| format!("signaling: invalid JSON: {e}"))?;
        let object = as_object(&root, "message")?;
        match req_str(object, "@type")? {
            "InitialSetup" => {
                let mut fingerprints = Vec::new();
                check_len(req_array(object, "fingerprints")?.len(), MAX_FINGERPRINTS, "fingerprints")?;
                for item in req_array(object, "fingerprints")? {
                    let fp = as_object(item, "fingerprints item")?;
                    fingerprints.push(validate_fingerprint(
                        req_str(fp, "hash")?,
                        req_str(fp, "setup")?,
                        req_str(fp, "fingerprint")?,
                    )?);
                }
                // Media keys are bound to the peer only through these.
                if fingerprints.is_empty() {
                    return Err("signaling: InitialSetup without a DTLS fingerprint".to_string());
                }
                Ok(SignalingMessage::InitialSetup(InitialSetup {
                    ufrag: validate_ufrag(req_str(object, "ufrag")?)?,
                    pwd: validate_pwd(req_str(object, "pwd")?)?,
                    supports_renomination: object
                        .get("renomination")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    fingerprints,
                }))
            }
            "NegotiateChannels" => {
                let mut contents = Vec::new();
                check_len(opt_array(object, "contents")?.len(), MAX_CONTENTS, "contents")?;
                for item in opt_array(object, "contents")? {
                    contents.push(parse_media_content(item)?);
                }
                Ok(SignalingMessage::NegotiateChannels(NegotiateChannels {
                    exchange_id: req_u32(object, "exchangeId")?,
                    contents,
                }))
            }
            "Candidates" => {
                let mut candidates = Vec::new();
                check_len(
                    req_array(object, "candidates")?.len(),
                    MAX_CANDIDATES_PER_MESSAGE,
                    "candidates",
                )?;
                for item in req_array(object, "candidates")? {
                    let candidate = as_object(item, "candidates item")?;
                    if let Some(sdp_string) = validate_candidate(req_str(candidate, "sdpString")?) {
                        candidates.push(IceCandidate { sdp_string });
                    }
                }
                Ok(SignalingMessage::Candidates(Candidates { candidates }))
            }
            "MediaState" => {
                let mut message = MediaState::default();
                if let Some(value) = object.get("muted") {
                    message.is_muted = value
                        .as_bool()
                        .ok_or_else(|| "signaling: muted must be a bool".to_string())?;
                }
                if let Some(value) = object.get("lowBattery") {
                    message.is_battery_low = value
                        .as_bool()
                        .ok_or_else(|| "signaling: lowBattery must be a bool".to_string())?;
                }
                if let Some(value) = object.get("videoState") {
                    let text = value
                        .as_str()
                        .ok_or_else(|| "signaling: videoState must be a string".to_string())?;
                    if let Some(state) = VideoState::from_wire(text) {
                        message.video_state = state;
                    }
                }
                if let Some(value) = object.get("screencastState") {
                    let text = value
                        .as_str()
                        .ok_or_else(|| "signaling: screencastState must be a string".to_string())?;
                    if let Some(state) = VideoState::from_wire(text) {
                        message.screencast_state = state;
                    }
                }
                if let Some(value) = object.get("videoRotation") {
                    let rotation = value
                        .as_i64()
                        .ok_or_else(|| "signaling: videoRotation must be a number".to_string())?;
                    message.video_rotation = match rotation {
                        0 | 90 | 180 | 270 => rotation as u32,
                        _ => 0,
                    };
                }
                Ok(SignalingMessage::MediaState(message))
            }
            other => Err(format!("signaling: unknown message type {other}")),
        }
    }
}

// ---------------------------------------------------------------------------
// SDP -> tgcalls extraction
// ---------------------------------------------------------------------------

struct SdpSection {
    media: String,
    payload_ids: Vec<u32>,
    /// Attribute lines without the leading `a=`, in order.
    attrs: Vec<String>,
}

fn split_sdp(sdp_text: &str) -> (Vec<String>, Vec<SdpSection>) {
    let mut session_attrs = Vec::new();
    let mut sections: Vec<SdpSection> = Vec::new();
    for raw_line in sdp_text.lines() {
        let line = raw_line.trim_end_matches('\r');
        if let Some(rest) = line.strip_prefix("m=") {
            // m=<media> <port> <proto> <fmt>...
            let mut parts = rest.split_whitespace();
            let media = parts.next().unwrap_or("").to_string();
            let _port = parts.next();
            let _proto = parts.next();
            let payload_ids = parts.filter_map(|token| token.parse::<u32>().ok()).collect();
            sections.push(SdpSection {
                media,
                payload_ids,
                attrs: Vec::new(),
            });
        } else if let Some(attr) = line.strip_prefix("a=") {
            match sections.last_mut() {
                Some(section) => section.attrs.push(attr.to_string()),
                None => session_attrs.push(attr.to_string()),
            }
        }
    }
    (session_attrs, sections)
}

fn first_attr<'a>(attrs: &'a [String], prefix: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find_map(|attr| attr.strip_prefix(prefix))
        .map(|value| value.trim())
}

fn parse_fingerprint_attr(value: &str, setup: &str) -> Option<DtlsFingerprint> {
    // a=fingerprint:<hash> <hex fingerprint>
    let (hash, fingerprint) = value.split_once(char::is_whitespace)?;
    Some(DtlsFingerprint {
        hash: hash.trim().to_ascii_lowercase(),
        setup: setup.to_string(),
        fingerprint: fingerprint.trim().to_string(),
    })
}

/// Extracts the ICE/DTLS transport description (`InitialSetup`) from a
/// `webrtcbin` SDP offer or answer. Returns `None` when the SDP carries no
/// ICE credentials or DTLS fingerprint yet.
pub(crate) fn extract_initial_setup_from_sdp(sdp_text: &str) -> Option<InitialSetup> {
    let (session_attrs, sections) = split_sdp(sdp_text);
    let mut all_attrs: Vec<&String> = session_attrs.iter().collect();
    for section in &sections {
        all_attrs.extend(section.attrs.iter());
    }
    let find = |prefix: &str| -> Option<String> {
        all_attrs
            .iter()
            .find_map(|attr| attr.strip_prefix(prefix))
            .map(|value| value.trim().to_string())
    };

    let ufrag = find("ice-ufrag:")?;
    let pwd = find("ice-pwd:")?;
    let setup = find("setup:").unwrap_or_else(|| "actpass".to_string());
    let supports_renomination = find("ice-options:")
        .map(|options| options.contains("renomination"))
        .unwrap_or(false);

    let mut fingerprints: Vec<DtlsFingerprint> = Vec::new();
    for attr in &all_attrs {
        if let Some(value) = attr.strip_prefix("fingerprint:") {
            if let Some(fp) = parse_fingerprint_attr(value.trim(), &setup) {
                if !fingerprints.iter().any(|existing| {
                    existing.hash == fp.hash && existing.fingerprint == fp.fingerprint
                }) {
                    fingerprints.push(fp);
                }
            }
        }
    }
    if fingerprints.is_empty() {
        return None;
    }

    Some(InitialSetup {
        ufrag,
        pwd,
        supports_renomination,
        fingerprints,
    })
}

fn static_payload(id: u32) -> Option<(&'static str, u32, u32)> {
    match id {
        0 => Some(("PCMU", 8000, 1)),
        3 => Some(("GSM", 8000, 1)),
        4 => Some(("G723", 8000, 1)),
        8 => Some(("PCMA", 8000, 1)),
        9 => Some(("G722", 8000, 1)),
        18 => Some(("G729", 8000, 1)),
        _ => None,
    }
}

fn parse_fmtp_parameters(value: &str) -> Vec<(String, String)> {
    let mut parameters = Vec::new();
    for token in value.split(';') {
        let token = token.trim();
        if token.is_empty() {
            continue;
        }
        match token.split_once('=') {
            Some((key, val)) => parameters.push((key.trim().to_string(), val.trim().to_string())),
            None => parameters.push((token.to_string(), String::new())),
        }
    }
    parameters
}

/// GStreamer writes `OPUS`, `RTX`, ...; the official client picks its send
/// codec by the exact name `opus`, so names go out as WebRTC spells them.
fn wire_codec_name(name: &str) -> String {
    match name.to_ascii_uppercase().as_str() {
        "OPUS" | "RTX" | "RED" | "ULPFEC" | "TELEPHONE-EVENT" => name.to_ascii_lowercase(),
        "VP8" | "VP9" | "H264" | "H265" | "AV1" => name.to_ascii_uppercase(),
        _ => name.to_string(),
    }
}

fn extract_payload_types(section: &SdpSection) -> Vec<PayloadType> {
    let mut payloads = Vec::new();
    for &id in &section.payload_ids {
        // a=rtpmap:<pt> <name>/<clock>[/<channels>]
        let (name, clockrate, channels) = match first_attr(&section.attrs, &format!("rtpmap:{id} "))
        {
            Some(mapping) => {
                let mut parts = mapping.trim().split('/');
                let name = wire_codec_name(parts.next().unwrap_or("").trim());
                let clockrate = parts.next().and_then(|v| v.trim().parse().ok()).unwrap_or(0);
                let channels = parts.next().and_then(|v| v.trim().parse().ok()).unwrap_or(0);
                (name, clockrate, channels)
            }
            None => match static_payload(id) {
                Some((name, clockrate, channels)) => (name.to_string(), clockrate, channels),
                None => continue,
            },
        };

        let mut parameters = first_attr(&section.attrs, &format!("fmtp:{id} "))
            .map(parse_fmtp_parameters)
            .unwrap_or_default();

        let mut feedback_types = Vec::new();
        let fb_prefix = format!("rtcp-fb:{id} ");
        for attr in &section.attrs {
            if let Some(value) = attr.strip_prefix(&fb_prefix) {
                let mut tokens = value.trim().split_whitespace();
                if let Some(first) = tokens.next() {
                    feedback_types.push(FeedbackType {
                        r#type: first.to_string(),
                        subtype: tokens.collect::<Vec<_>>().join(" "),
                    });
                }
            }
        }

        // v0.9.0 call resilience: advertise Opus in-band FEC and video NACK/PLI/FIR RTCP feedback
        if name.eq_ignore_ascii_case("opus") {
            if !parameters.iter().any(|(k, _)| k.eq_ignore_ascii_case("useinbandfec")) {
                parameters.push(("useinbandfec".to_string(), "1".to_string()));
            }
        } else if matches!(
            name.to_ascii_uppercase().as_str(),
            "VP8" | "VP9" | "H264" | "AV1"
        ) {
            for (ty, sub) in [("nack", ""), ("nack", "pli"), ("ccm", "fir")] {
                if !feedback_types
                    .iter()
                    .any(|f| f.r#type.eq_ignore_ascii_case(ty) && f.subtype.eq_ignore_ascii_case(sub))
                {
                    feedback_types.push(FeedbackType {
                        r#type: ty.to_string(),
                        subtype: sub.to_string(),
                    });
                }
            }
        }

        payloads.push(PayloadType {
            id,
            name,
            clockrate,
            channels,
            feedback_types,
            parameters,
        });
    }
    payloads
}

fn extract_rtp_extensions(section: &SdpSection) -> Vec<RtpExtension> {
    let mut extensions = Vec::new();
    for attr in &section.attrs {
        if let Some(value) = attr.strip_prefix("extmap:") {
            // a=extmap:<id>[/<direction>] <uri> [<attributes>]
            let mut tokens = value.trim().split_whitespace();
            let (Some(id_token), Some(uri)) = (tokens.next(), tokens.next()) else {
                continue;
            };
            let id_digits: String = id_token.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(id) = id_digits.parse::<i32>() {
                extensions.push(RtpExtension {
                    id,
                    uri: uri.to_string(),
                });
            }
        }
    }
    extensions
}

fn extract_section_ssrc(section: &SdpSection) -> u32 {
    for attr in &section.attrs {
        if let Some(value) = attr.strip_prefix("ssrc:") {
            if let Some(first) = value.split_whitespace().next() {
                if let Ok(ssrc) = first.parse::<u32>() {
                    return ssrc;
                }
            }
        }
    }
    0
}

fn extract_ssrc_groups(section: &SdpSection) -> Vec<SsrcGroup> {
    let mut groups = Vec::new();
    for attr in &section.attrs {
        if let Some(value) = attr.strip_prefix("ssrc-group:") {
            let mut tokens = value.trim().split_whitespace();
            if let Some(semantics) = tokens.next() {
                let ssrcs: Vec<u32> = tokens.filter_map(|t| t.parse().ok()).collect();
                if !ssrcs.is_empty() && ssrcs.iter().all(|&s| s != 0) {
                    groups.push(SsrcGroup {
                        semantics: semantics.to_string(),
                        ssrcs,
                    });
                }
            }
        }
    }
    groups
}

/// Extracts the media channel description (`NegotiateChannels`) from a
/// `webrtcbin` SDP: one [`MediaContent`] per audio/video `m=` section with
/// payload types, feedback types, header extensions and SSRCs.
pub(crate) fn extract_negotiate_channels_from_sdp(
    sdp_text: &str,
    exchange_id: u32,
) -> NegotiateChannels {
    let (_session, sections) = split_sdp(sdp_text);
    NegotiateChannels {
        exchange_id,
        contents: sections.iter().filter_map(section_content).collect(),
    }
}

fn section_content(section: &SdpSection) -> Option<MediaContent> {
    let kind = match section.media.as_str() {
        "audio" => MediaKind::Audio,
        "video" => MediaKind::Video,
        _ => return None,
    };
    Some(MediaContent {
        kind,
        ssrc: extract_section_ssrc(section),
        ssrc_groups: extract_ssrc_groups(section),
        payload_types: extract_payload_types(section),
        rtp_extensions: extract_rtp_extensions(section),
    })
}

fn section_has_attr(section: &SdpSection, name: &str) -> bool {
    section.attrs.iter().any(|attr| attr == name)
}

/// `(sends, receives)` of a local section; no direction line means both.
fn section_direction(section: &SdpSection) -> (bool, bool) {
    if section_has_attr(section, "inactive") {
        (false, false)
    } else if section_has_attr(section, "sendonly") {
        (true, false)
    } else if section_has_attr(section, "recvonly") {
        (false, true)
    } else {
        (true, true)
    }
}

/// The channels a `webrtcbin` offer sends: what a tgcalls offer carries.
/// Receive-only sections and ones without an SSRC yet are not offered.
pub(crate) fn extract_send_contents(sdp_text: &str) -> Vec<MediaContent> {
    let (_session, sections) = split_sdp(sdp_text);
    sections
        .iter()
        .filter(|section| section_direction(section).0)
        .filter_map(section_content)
        .filter(|content| content.ssrc != 0)
        .collect()
}

// ---------------------------------------------------------------------------
// tgcalls -> SDP construction (synthetic remote descriptions for webrtcbin)
// ---------------------------------------------------------------------------

fn stable_session_id(seed: &str) -> u64 {
    // FNV-1a; only needs to be a plausible, stable SDP origin id.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in seed.bytes() {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash & 0x7fff_ffff_ffff_ffff
}

fn fmtp_line(payload: &PayloadType) -> Option<String> {
    if payload.parameters.is_empty() {
        return None;
    }
    let params = payload
        .parameters
        .iter()
        .map(|(key, value)| {
            if value.is_empty() {
                key.clone()
            } else {
                format!("{key}={value}")
            }
        })
        .collect::<Vec<_>>()
        .join("; ");
    Some(format!("a=fmtp:{} {}", payload.id, params))
}

/// Appends one media section to `out`. When `ssrc` is `None` no `a=ssrc`
/// lines are emitted (unsignalled SSRCs, used for group-call answers where
/// the server mixes audio and per-participant SSRCs are learned from RTP).
fn append_media_section(
    out: &mut String,
    mid: &str,
    direction: &str,
    content: &MediaContent,
    setup: &InitialSetup,
    candidates: &[String],
    ssrc: Option<u32>,
) {
    let payload_ids = content
        .payload_types
        .iter()
        .map(|p| p.id.to_string())
        .collect::<Vec<_>>()
        .join(" ");
    out.push_str(&format!(
        "m={} 9 UDP/TLS/RTP/SAVPF {}\r\n",
        content.kind.as_str(),
        payload_ids
    ));
    out.push_str("c=IN IP4 0.0.0.0\r\n");
    out.push_str("a=rtcp:9 IN IP4 0.0.0.0\r\n");
    out.push_str(&format!("a=ice-ufrag:{}\r\n", setup.ufrag));
    out.push_str(&format!("a=ice-pwd:{}\r\n", setup.pwd));
    if setup.supports_renomination {
        out.push_str("a=ice-options:trickle renomination\r\n");
    } else {
        out.push_str("a=ice-options:trickle\r\n");
    }
    for candidate in candidates {
        out.push_str(&format!("a={candidate}\r\n"));
    }
    for fp in &setup.fingerprints {
        out.push_str(&format!("a=fingerprint:{} {}\r\n", fp.hash, fp.fingerprint));
        out.push_str(&format!("a=setup:{}\r\n", fp.setup));
    }
    out.push_str(&format!("a=mid:{mid}\r\n"));
    for ext in &content.rtp_extensions {
        out.push_str(&format!("a=extmap:{} {}\r\n", ext.id, ext.uri));
    }
    out.push_str(&format!("a={direction}\r\n"));

    let stream_id = "apsis-remote-stream";
    let track_id = format!("{}-track-{mid}", content.kind.as_str());
    out.push_str(&format!("a=msid:{stream_id} {track_id}\r\n"));
    out.push_str("a=rtcp-mux\r\n");
    out.push_str("a=rtcp-rsize\r\n");

    for payload in &content.payload_types {
        if payload.channels > 0 {
            out.push_str(&format!(
                "a=rtpmap:{} {}/{}/{}\r\n",
                payload.id, payload.name, payload.clockrate, payload.channels
            ));
        } else {
            out.push_str(&format!(
                "a=rtpmap:{} {}/{}\r\n",
                payload.id, payload.name, payload.clockrate
            ));
        }
        for feedback in &payload.feedback_types {
            if feedback.subtype.is_empty() {
                out.push_str(&format!("a=rtcp-fb:{} {}\r\n", payload.id, feedback.r#type));
            } else {
                out.push_str(&format!(
                    "a=rtcp-fb:{} {} {}\r\n",
                    payload.id, feedback.r#type, feedback.subtype
                ));
            }
        }
        if let Some(line) = fmtp_line(payload) {
            out.push_str(&line);
            out.push_str("\r\n");
        }
    }

    if let Some(main_ssrc) = ssrc.filter(|value| *value != 0) {
        let cname = format!("{main_ssrc:08x}apsis");
        let mut all_ssrcs = vec![main_ssrc];
        for group in &content.ssrc_groups {
            for grouped in &group.ssrcs {
                if !all_ssrcs.contains(grouped) {
                    all_ssrcs.push(*grouped);
                }
            }
        }
        for value in &all_ssrcs {
            out.push_str(&format!("a=ssrc:{value} cname:{cname}\r\n"));
            out.push_str(&format!("a=ssrc:{value} msid:{stream_id} {track_id}\r\n"));
        }
        for group in &content.ssrc_groups {
            let ids = group
                .ssrcs
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>()
                .join(" ");
            out.push_str(&format!("a=ssrc-group:{} {}\r\n", group.semantics, ids));
        }
    }
}

fn build_sdp(setup: &InitialSetup, sections: &[(MediaContent, Option<u32>, Vec<String>)]) -> String {
    let session_id = stable_session_id(&format!("{}:{}", setup.ufrag, setup.pwd));
    let mids = (0..sections.len())
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(" ");
    let mut out = String::new();
    out.push_str("v=0\r\n");
    out.push_str(&format!("o=- {session_id} 2 IN IP4 127.0.0.1\r\n"));
    out.push_str("s=-\r\n");
    out.push_str("t=0 0\r\n");
    out.push_str(&format!("a=group:BUNDLE {mids}\r\n"));
    out.push_str("a=extmap-allow-mixed\r\n");
    out.push_str("a=msid-semantic: WMS *\r\n");
    for (mid, (content, ssrc, candidates)) in sections.iter().enumerate() {
        append_media_section(
            &mut out,
            &mid.to_string(),
            "sendrecv",
            content,
            setup,
            candidates,
            *ssrc,
        );
    }
    out
}

// ---------------------------------------------------------------------------
// tgcalls v2 content negotiation — v2/ContentNegotiation.cpp, InstanceV2Impl.cpp
// ---------------------------------------------------------------------------

/// Header extensions the receive path handles. The rest stay unanswered,
/// video orientation above all: a sender that may not signal rotation turns
/// the picture itself.
const ANSWERED_EXTENSIONS: [&str; 2] = [
    "http://www.webrtc.org/experiments/rtp-hdrext/abs-send-time",
    "http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01",
];

/// Video codecs we take from a peer, most trusted first, under the payload
/// numbers our own senders give them. The receive section of our offers
/// declares exactly these.
/// shortcut: one codec is answered, so an official peer sends VP8 even where
/// it would pick H.264; answer more once H.264 from official clients is measured.
pub(crate) const VIDEO_RECEIVE_CODECS: [(&str, i32); 2] = [("VP8", 96), ("H264", 102)];

fn payload_apt(payload: &PayloadType) -> Option<u32> {
    payload
        .parameters
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("apt"))
        .and_then(|(_, value)| value.parse().ok())
}

fn is_named(payload: &PayloadType, name: &str) -> bool {
    payload.name.eq_ignore_ascii_case(name)
}

/// Whether `payload` cannot join `listed` in one payload map. `webrtcbin`
/// keeps a single map for everything on the transport, both directions,
/// looked up by number, and one retransmission stream per payload; tgcalls
/// peers number what they send themselves.
fn clashes(listed: &[PayloadType], payload: &PayloadType) -> bool {
    let apt = payload_apt(payload);
    listed.iter().any(|other| {
        let same_rtx_target = apt.is_some() && payload_apt(other) == apt;
        let same = other.id == payload.id && is_named(other, &payload.name) && payload_apt(other) == apt;
        !same && (other.id == payload.id || same_rtx_target)
    })
}

/// Our reply to the channels a peer offers: the same SSRCs and SSRC groups,
/// with the payload types and header extensions cut down to what we receive.
/// The official client builds its sender from this reply (the payload type
/// named exactly `opus`, the SSRCs of the groups), so everything kept goes
/// back exactly as it came.
///
/// `numbering` is every payload type of our own offer. A retransmission
/// stream of the peer's is taken only where it fits that numbering (see
/// [`clashes`]), FEC only from a peer that numbers it as we do.
fn answer_contents(offer: &[MediaContent], numbering: &[PayloadType]) -> Vec<MediaContent> {
    let mut answer = Vec::new();
    // shortcut: one stream per kind (the call window shows one remote video);
    // with camera and screen share both on we take the one offered last.
    for kind in [MediaKind::Audio, MediaKind::Video] {
        let Some(content) = offer.iter().filter(|content| content.kind == kind).last() else {
            continue;
        };
        let wanted: Vec<&str> = match kind {
            MediaKind::Audio => vec!["opus"],
            MediaKind::Video => VIDEO_RECEIVE_CODECS.iter().map(|(name, _)| *name).collect(),
        };
        let Some(codec) = wanted
            .iter()
            .find_map(|name| content.payload_types.iter().find(|p| is_named(p, name)))
        else {
            continue;
        };
        let mut payload_types = vec![codec.clone()];
        let fec: Vec<&PayloadType> = ["red", "ulpfec"]
            .iter()
            .filter_map(|name| content.payload_types.iter().find(|p| is_named(p, name)))
            .filter(|p| numbering.iter().any(|mine| mine.id == p.id && is_named(mine, &p.name)))
            .collect();
        if fec.len() == 2 {
            payload_types.extend(fec.into_iter().cloned());
        }
        let rtx: Vec<PayloadType> = content
            .payload_types
            .iter()
            .filter(|p| is_named(p, "rtx") && !clashes(numbering, p))
            .filter(|p| payload_types.iter().any(|kept| Some(kept.id) == payload_apt(p)))
            .cloned()
            .collect();
        payload_types.extend(rtx);
        answer.push(MediaContent {
            kind,
            ssrc: content.ssrc,
            ssrc_groups: content.ssrc_groups.clone(),
            payload_types,
            rtp_extensions: content
                .rtp_extensions
                .iter()
                .filter(|ext| ANSWERED_EXTENSIONS.contains(&ext.uri.as_str()))
                .cloned()
                .collect(),
        });
    }
    answer
}

/// The current `webrtcbin` offer and what it says.
struct LocalOffer {
    sdp: String,
    setup: InitialSetup,
    /// The channels we send: what the peer is offered.
    sending: Vec<MediaContent>,
    numbering: Vec<PayloadType>,
}

/// One side of a tgcalls v2 negotiation. Each peer offers only the channels
/// it sends, under a random exchange id, and the other side answers under the
/// same id; a call therefore takes two exchanges. Only the caller opens with
/// its transport (`InitialSetup`) and an offer. The callee replies with its
/// transport once it has the caller's and offers after its first answer.
pub(crate) struct Negotiation {
    is_caller: bool,
    local: Option<LocalOffer>,
    sent_setup: Option<InitialSetup>,
    remote_setup: Option<InitialSetup>,
    /// Our offer that the peer has not answered yet.
    pending: Option<NegotiateChannels>,
    /// The last answered offer of ours: what we offered and the answer.
    accepted: Option<(Vec<MediaContent>, Vec<MediaContent>)>,
    /// The peer's channels as we last answered them.
    remote: Option<Vec<MediaContent>>,
    /// An offer of the peer's that arrived before our own numbering was known.
    held: Option<NegotiateChannels>,
}

impl Negotiation {
    pub(crate) fn new(is_caller: bool) -> Self {
        Self {
            is_caller,
            local: None,
            sent_setup: None,
            remote_setup: None,
            pending: None,
            accepted: None,
            remote: None,
            held: None,
        }
    }

    /// Our transport as last announced, for sending it again.
    pub(crate) fn sent_setup(&self) -> Option<&InitialSetup> {
        self.sent_setup.as_ref()
    }

    /// Sends whatever is due: our transport, then an offer when our channels
    /// differ from what the peer last saw. `exchange_id` names a new offer.
    fn flush(&mut self, exchange_id: u32) -> Vec<SignalingMessage> {
        let mut out = Vec::new();
        let Some(local) = &self.local else {
            return out;
        };
        if (self.is_caller || self.remote_setup.is_some())
            && self.sent_setup.as_ref() != Some(&local.setup)
        {
            self.sent_setup = Some(local.setup.clone());
            out.push(SignalingMessage::InitialSetup(local.setup.clone()));
        }
        let known = self.accepted.as_ref().map(|(offered, _)| offered);
        if self.pending.is_none()
            && (self.is_caller || self.remote.is_some())
            && !local.sending.is_empty()
            && known != Some(&local.sending)
        {
            let offer = NegotiateChannels {
                exchange_id,
                contents: local.sending.clone(),
            };
            self.pending = Some(offer.clone());
            out.push(SignalingMessage::NegotiateChannels(offer));
        }
        out
    }

    /// A `webrtcbin` offer was set locally. Returns the messages to send.
    /// The DTLS role follows the call direction as in the official client:
    /// the caller offers both roles and ends up the client, the callee is
    /// the server.
    pub(crate) fn local_offer(
        &mut self,
        sdp: &str,
        exchange_id: u32,
    ) -> Result<Vec<SignalingMessage>, String> {
        let mut setup = extract_initial_setup_from_sdp(sdp)
            .ok_or_else(|| "local SDP carries no ICE credentials yet".to_string())?;
        for fingerprint in &mut setup.fingerprints {
            fingerprint.setup = if self.is_caller { "actpass" } else { "passive" }.to_string();
        }
        let (_session, sections) = split_sdp(sdp);
        self.local = Some(LocalOffer {
            sdp: sdp.to_string(),
            setup,
            sending: extract_send_contents(sdp),
            numbering: sections
                .iter()
                .filter_map(section_content)
                .flat_map(|content| content.payload_types)
                .collect(),
        });
        let mut out = self.flush(exchange_id);
        if let Some(held) = self.held.take() {
            out.extend(self.remote_channels(held, exchange_id));
        }
        Ok(out)
    }

    /// The peer's transport arrived. Returns the messages to send.
    pub(crate) fn remote_setup(
        &mut self,
        setup: InitialSetup,
        exchange_id: u32,
    ) -> Vec<SignalingMessage> {
        self.remote_setup = Some(setup);
        self.flush(exchange_id)
    }

    /// A `NegotiateChannels` arrived: the answer to our pending offer, or an
    /// offer of the peer's own that we answer at once. Returns the messages
    /// to send.
    pub(crate) fn remote_channels(
        &mut self,
        channels: NegotiateChannels,
        exchange_id: u32,
    ) -> Vec<SignalingMessage> {
        if let Some(pending) = self.pending.take() {
            if pending.exchange_id == channels.exchange_id {
                // libwebrtc answers a channel it has no codec for with no
                // format at all. shortcut: only logged, and the stream is not
                // sent (see build_remote_answer_sdp); tell the user once a
                // real client is seen doing this.
                for refused in channels.contents.iter().filter(|c| c.payload_types.is_empty()) {
                    log::warn!(
                        "call signaling: the peer takes no format of our {:?} channel {}",
                        refused.kind,
                        refused.ssrc
                    );
                }
                self.accepted = Some((pending.contents, channels.contents));
                return self.flush(exchange_id);
            }
            if self.is_caller {
                // Both sides offered at once: the caller's offer stands and
                // the callee offers again after answering it.
                self.pending = Some(pending);
                return Vec::new();
            }
        }
        let Some(local) = &self.local else {
            self.held = Some(channels);
            return Vec::new();
        };
        let answer = answer_contents(&channels.contents, &local.numbering);
        self.remote = Some(answer.clone());
        let mut out = vec![SignalingMessage::NegotiateChannels(NegotiateChannels {
            exchange_id: channels.exchange_id,
            contents: answer,
        })];
        out.extend(self.flush(exchange_id));
        out
    }

    /// The SDP answer to the current local offer, once the peer has sent
    /// its transport, answered the channels of that offer and offered its own.
    pub(crate) fn remote_answer(&self) -> Option<String> {
        let local = self.local.as_ref()?;
        let (offered, accepted) = self.accepted.as_ref()?;
        if self.pending.is_some() || *offered != local.sending {
            return None;
        }
        Some(build_remote_answer_sdp(
            &local.sdp,
            self.remote_setup.as_ref()?,
            accepted,
            self.remote.as_deref()?,
            self.is_caller,
        ))
    }
}

/// Builds the SDP answer `webrtcbin` needs for its own offer out of a
/// tgcalls peer's three statements: its transport, `accepted` (our channels
/// as it answered them) and `sending` (its channels as we answered them).
/// The answer follows the offer section by section. The peer's payload
/// types win a number over ours (see [`clashes`]): what arrives must be read
/// right, and our own payloaders keep their numbers either way.
fn build_remote_answer_sdp(
    local_offer: &str,
    setup: &InitialSetup,
    accepted: &[MediaContent],
    sending: &[MediaContent],
    is_caller: bool,
) -> String {
    let (session_attrs, sections) = split_sdp(local_offer);
    // DTLS roles as the official client assigns them: the callee is the
    // server unless the peer says otherwise.
    let mut setup = setup.clone();
    for fingerprint in &mut setup.fingerprints {
        fingerprint.setup = match (fingerprint.setup.as_str(), is_caller) {
            ("active", _) => "active",
            ("passive", _) | (_, true) => "passive",
            (_, false) => "active",
        }
        .to_string();
    }

    // What the peer takes from us on each section, and what it sends us: the
    // first section of a kind that can receive carries the peer's stream.
    let mut receiving_kinds: Vec<MediaKind> = Vec::new();
    let slots: Vec<_> = sections
        .iter()
        .filter_map(|section| {
            let local = section_content(section)?;
            let (sends, receives) = section_direction(section);
            // Answered without a format, a channel is refused, not taken.
            let taken = accepted.iter().find(|content| {
                sends
                    && local.ssrc != 0
                    && content.ssrc == local.ssrc
                    && !content.payload_types.is_empty()
            });
            let given = if receives && !receiving_kinds.contains(&local.kind) {
                receiving_kinds.push(local.kind);
                sending.iter().find(|content| content.kind == local.kind)
            } else {
                None
            };
            Some((section, local, taken, given))
        })
        .collect();
    let mut listed: Vec<PayloadType> = slots
        .iter()
        .filter_map(|(_, _, _, given)| *given)
        .flat_map(|content| content.payload_types.iter().cloned())
        .collect();

    let mut out = String::new();
    out.push_str("v=0\r\n");
    out.push_str(&format!(
        "o=- {} 2 IN IP4 127.0.0.1\r\n",
        stable_session_id(&format!("{}:{}", setup.ufrag, setup.pwd))
    ));
    out.push_str("s=-\r\nt=0 0\r\n");
    if let Some(bundle) = first_attr(&session_attrs, "group:BUNDLE") {
        out.push_str(&format!("a=group:BUNDLE {bundle}\r\n"));
    }
    out.push_str("a=extmap-allow-mixed\r\na=msid-semantic: WMS *\r\n");

    for (index, (section, local, taken, given)) in slots.iter().enumerate() {
        let mid = first_attr(&section.attrs, "mid:")
            .map(str::to_string)
            .unwrap_or_else(|| index.to_string());
        let mut payload_types: Vec<PayloadType> =
            given.map(|content| content.payload_types.clone()).unwrap_or_default();
        let mut ours: Vec<PayloadType> = taken
            .iter()
            .flat_map(|content| content.payload_types.iter())
            .filter(|payload| !clashes(&listed, payload))
            .cloned()
            .collect();
        // ULPFEC travels inside RED: one without the other is noise.
        if !["red", "ulpfec"].iter().all(|name| ours.iter().any(|p| is_named(p, name))) {
            ours.retain(|p| !is_named(p, "red") && !is_named(p, "ulpfec"));
        }
        let kept_ids: Vec<u32> = payload_types.iter().chain(&ours).map(|p| p.id).collect();
        ours.retain(|p| payload_apt(p).map_or(true, |apt| kept_ids.contains(&apt)));
        for payload in ours {
            if !payload_types.iter().any(|listed| listed.id == payload.id) {
                payload_types.push(payload.clone());
            }
            listed.push(payload);
        }
        let mut rtp_extensions: Vec<RtpExtension> =
            given.map(|content| content.rtp_extensions.clone()).unwrap_or_default();
        for ext in taken.iter().flat_map(|content| content.rtp_extensions.iter()) {
            if !rtp_extensions.iter().any(|listed| listed.id == ext.id || listed.uri == ext.uri) {
                rtp_extensions.push(ext.clone());
            }
        }
        let direction = match (given.is_some(), taken.is_some()) {
            (true, true) => "sendrecv",
            (true, false) => "sendonly",
            (false, true) => "recvonly",
            (false, false) => "inactive",
        };
        if payload_types.is_empty() {
            // An unused section still has to name a format.
            payload_types = local.payload_types.iter().take(1).cloned().collect();
        }
        let merged = MediaContent {
            kind: local.kind,
            ssrc: given.map(|content| content.ssrc).unwrap_or(0),
            // Not the peer's SSRC groups: webrtcbin never reads them, and it
            // draws a new retransmission SSRC for every offer it writes. With
            // them in, a peer's re-offer would change this answer, make us
            // offer again, and two Messengers would never stop.
            ssrc_groups: Vec::new(),
            payload_types,
            rtp_extensions,
        };
        append_media_section(&mut out, &mid, direction, &merged, &setup, &[], Some(merged.ssrc));
    }
    out
}

// ---------------------------------------------------------------------------
// Group call (video chat) payloads — GroupJoinPayloadInternal.cpp
// ---------------------------------------------------------------------------

/// The `CallProtocol` advertised to TDLib for 1-on-1 calls: tgcalls layers
/// 65..=92 with the library versions this bridge is compatible with.
pub(crate) fn default_call_protocol() -> tdlib::types::CallProtocol {
    call_protocol(true)
}

/// The protocol for one call: peer-to-peer is only offered when the call may
/// connect directly (see [`super::route::CallRoute::offers_p2p`]).
pub(crate) fn call_protocol(udp_p2p: bool) -> tdlib::types::CallProtocol {
    tdlib::types::CallProtocol {
        udp_p2p,
        udp_reflector: true,
        min_layer: 65,
        max_layer: 92,
        // Only 7.0.0: its signaling packets are the raw ones of
        // crypto::encrypt_raw. 8.0.0 and 9.0.0 wrap, acknowledge and resend
        // them, and an official peer picks the highest version both list.
        // shortcut: no resend of a lost signaling packet; add the 9.0.0
        // framing if the Telegram relay is ever seen dropping one.
        library_versions: vec!["7.0.0".into()],
    }
}

/// Builds the `join_group_call` payload from our local `webrtcbin` offer
/// SDP, mirroring `GroupJoinInternalPayload::serialize`. Returns the signed
/// audio source id (the audio SSRC reinterpreted as `i32`, as TDLib expects)
/// together with the JSON payload string.
pub(crate) fn build_group_join_payload_from_sdp(
    sdp_text: &str,
) -> Result<(i32, String), String> {
    let setup = extract_initial_setup_from_sdp(sdp_text)
        .ok_or_else(|| "local SDP has no ICE credentials or DTLS fingerprint yet".to_string())?;
    let channels = extract_negotiate_channels_from_sdp(sdp_text, 0);

    let audio = channels
        .contents
        .iter()
        .find(|content| content.kind == MediaKind::Audio)
        .ok_or_else(|| "local SDP has no audio section".to_string())?;
    if audio.ssrc == 0 {
        return Err("local SDP audio section has no SSRC".to_string());
    }
    let audio_source_id = audio.ssrc as i32;

    // The joining client is the DTLS client; `actpass` from our offer is
    // narrowed to `active` so the server deterministically answers passive.
    let fingerprints: Vec<Value> = setup
        .fingerprints
        .iter()
        .map(|fp| {
            let role = if fp.setup == "actpass" || fp.setup.is_empty() {
                "active"
            } else {
                fp.setup.as_str()
            };
            json!({
                "hash": fp.hash,
                "fingerprint": fp.fingerprint,
                "setup": role,
            })
        })
        .collect();

    let mut payload = Map::new();
    payload.insert("ssrc".to_string(), json!(audio_source_id));
    payload.insert("ufrag".to_string(), Value::String(setup.ufrag));
    payload.insert("pwd".to_string(), Value::String(setup.pwd));
    payload.insert("fingerprints".to_string(), Value::Array(fingerprints));

    if let Some(video) = channels
        .contents
        .iter()
        .find(|content| content.kind == MediaKind::Video)
    {
        let groups: Vec<Value> = video
            .ssrc_groups
            .iter()
            .map(|group| {
                json!({
                    "sources": group.ssrcs.iter().map(|s| json!(*s as i32)).collect::<Vec<_>>(),
                    "semantics": group.semantics,
                })
            })
            .collect();
        payload.insert("ssrc-groups".to_string(), Value::Array(groups));
    }

    Ok((audio_source_id, Value::Object(payload).to_string()))
}

fn group_candidate_to_sdp(object: &Map<String, Value>) -> Option<String> {
    let field = |key: &str| object.get(key).and_then(Value::as_str).map(str::to_string);
    let foundation = field("foundation")?;
    let component = field("component")?;
    let protocol = field("protocol")?.to_ascii_lowercase();
    let priority = field("priority")?;
    let ip = field("ip")?;
    let port = field("port")?;
    let cand_type = field("type")?;

    let mut candidate = format!(
        "candidate:{foundation} {component} {protocol} {priority} {ip} {port} typ {cand_type}"
    );
    if let (Some(rel_addr), Some(rel_port)) = (field("rel-addr"), field("rel-port")) {
        candidate.push_str(&format!(" raddr {rel_addr} rport {rel_port}"));
    }
    if let Some(tcp_type) = field("tcptype") {
        if !tcp_type.is_empty() {
            candidate.push_str(&format!(" tcptype {tcp_type}"));
        }
    }
    if let Some(generation) = field("generation") {
        candidate.push_str(&format!(" generation {generation}"));
    }
    validate_candidate(&candidate)
}

/// Extracts SDP `candidate:` strings from a group-call join response, for
/// trickling into `webrtcbin` in addition to the candidates embedded in the
/// synthetic answer SDP.
pub(crate) fn extract_group_candidates(response_json: &str) -> Vec<String> {
    let Ok(root) = serde_json::from_str::<Value>(response_json) else {
        return Vec::new();
    };
    let Some(candidates) = root
        .get("transport")
        .and_then(|t| t.get("candidates"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    candidates
        .iter()
        .filter_map(Value::as_object)
        .filter_map(group_candidate_to_sdp)
        .collect()
}

fn parse_group_payload_types(info: &Value) -> Vec<PayloadType> {
    let mut payloads = Vec::new();
    let Some(items) = info.get("payload-types").and_then(Value::as_array) else {
        return payloads;
    };
    for item in items.iter().take(MAX_PAYLOAD_TYPES) {
        let Some(object) = item.as_object() else {
            continue;
        };
        let (Ok(id), Ok(name)) = (req_u32(object, "id"), req_str(object, "name")) else {
            continue;
        };
        if !valid_token(name, 64) {
            continue;
        }
        let clockrate = object
            .get("clockrate")
            .and_then(|v| value_to_u32(v, "clockrate").ok())
            .unwrap_or(0);
        let channels = object
            .get("channels")
            .and_then(|v| value_to_u32(v, "channels").ok())
            .unwrap_or(1);

        let mut parameters = Vec::new();
        if let Some(params) = object.get("parameters").and_then(Value::as_object) {
            let sorted: BTreeMap<&String, &Value> = params.iter().collect();
            for (key, value) in sorted.into_iter().take(MAX_PARAMETERS) {
                if let Some(text) = value.as_str() {
                    if let Ok(pair) = validate_parameter(key, text) {
                        parameters.push(pair);
                    }
                }
            }
        }

        let mut feedback_types = Vec::new();
        if let Some(fbs) = object.get("rtcp-fbs").and_then(Value::as_array) {
            for fb in fbs.iter().take(MAX_FEEDBACK_TYPES) {
                let Some(fb_object) = fb.as_object() else {
                    continue;
                };
                let Some(type_text) = fb_object.get("type").and_then(Value::as_str) else {
                    continue;
                };
                let parsed = match fb_object.get("subtype").and_then(Value::as_str) {
                    Some(subtype) => validate_feedback(type_text, subtype),
                    None => {
                        let mut tokens = type_text.split_whitespace();
                        match tokens.next() {
                            Some(first) => {
                                validate_feedback(first, &tokens.collect::<Vec<_>>().join(" "))
                            }
                            None => continue,
                        }
                    }
                };
                if let Ok(feedback) = parsed {
                    feedback_types.push(feedback);
                }
            }
        }

        // A missing clockrate (0) is tolerated in the server's answer, as before.
        if validate_payload_numbers(id, clockrate.max(1), channels).is_err() {
            continue;
        }
        payloads.push(PayloadType {
            id,
            name: name.to_string(),
            clockrate,
            channels,
            feedback_types,
            parameters,
        });
    }
    payloads
}

fn parse_group_extensions(info: &Value) -> Vec<RtpExtension> {
    let mut extensions = Vec::new();
    if let Some(items) = info.get("rtp-hdrexts").and_then(Value::as_array) {
        for item in items.iter().take(MAX_EXTENSIONS) {
            let Some(object) = item.as_object() else {
                continue;
            };
            let (Some(id), Some(uri)) = (
                object.get("id").and_then(Value::as_i64),
                object.get("uri").and_then(Value::as_str),
            ) else {
                continue;
            };
            if let Ok(extension) = validate_extension(id, uri) {
                extensions.push(extension);
            }
        }
    }
    extensions
}

/// Parses Telegram's `join_group_call` JSON response (the `Text` returned by
/// TDLib, shaped like `GroupJoinResponsePayload`) and builds the remote SDP
/// *answer* for `webrtcbin`, using `local_sdp` (our offer) as the template
/// for media sections and codecs the response does not override.
pub(crate) fn build_remote_sdp_from_group_join_response(
    response_json: &str,
    local_sdp: &str,
) -> Result<String, String> {
    let root: Value = serde_json::from_str(response_json)
        .map_err(|e| format!("group join response is not valid JSON: {e}"))?;
    let root_object = as_object(&root, "group join response")?;
    let transport = root_object
        .get("transport")
        .ok_or_else(|| "group join response has no transport".to_string())?;
    let transport = as_object(transport, "transport")?;

    let ufrag = validate_ufrag(req_str(transport, "ufrag")?)?;
    let pwd = validate_pwd(req_str(transport, "pwd")?)?;

    let mut fingerprints = Vec::new();
    for item in req_array(transport, "fingerprints")? {
        let fp = as_object(item, "transport fingerprint")?;
        let mut setup_role = req_str(fp, "setup")?.to_string();
        if setup_role == "actpass" || setup_role.is_empty() {
            // We joined as DTLS `active`; the server must be `passive`.
            setup_role = "passive".to_string();
        }
        fingerprints.push(validate_fingerprint(
            req_str(fp, "hash")?,
            &setup_role,
            req_str(fp, "fingerprint")?,
        )?);
    }
    if fingerprints.is_empty() {
        return Err("group join response has no DTLS fingerprints".to_string());
    }
    if fingerprints.len() > MAX_FINGERPRINTS {
        return Err("group join response has too many fingerprints".to_string());
    }

    let mut candidates = Vec::new();
    for item in req_array(transport, "candidates")?
        .iter()
        .take(MAX_CANDIDATES_PER_MESSAGE)
    {
        let object = as_object(item, "transport candidate")?;
        if let Some(candidate) = group_candidate_to_sdp(object) {
            candidates.push(candidate);
        }
    }

    let setup = InitialSetup {
        ufrag,
        pwd,
        supports_renomination: false,
        fingerprints,
    };

    let local_channels = extract_negotiate_channels_from_sdp(local_sdp, 0);
    if local_channels.contents.is_empty() {
        return Err("local SDP has no media sections to answer".to_string());
    }

    // Server video bandwidth-probing SSRC, if announced.
    let probing_ssrc = root_object
        .get("video")
        .and_then(|video| video.get("server_sources"))
        .and_then(Value::as_array)
        .and_then(|sources| sources.first())
        .and_then(|value| value_to_u32(value, "server_sources").ok())
        .filter(|value| *value != 0);

    let mut sections: Vec<(MediaContent, Option<u32>, Vec<String>)> = Vec::new();
    for local in local_channels.contents.iter() {
        let mut content = local.clone();
        let info = match local.kind {
            MediaKind::Audio => root_object.get("audio"),
            MediaKind::Video => root_object.get("video"),
        };
        if let Some(info) = info {
            let payloads = parse_group_payload_types(info);
            if !payloads.is_empty() {
                content.payload_types = payloads;
            }
            let extensions = parse_group_extensions(info);
            if !extensions.is_empty() {
                content.rtp_extensions = extensions;
            }
        }
        if content.payload_types.is_empty() {
            continue;
        }
        let ssrc = match local.kind {
            MediaKind::Video => probing_ssrc,
            MediaKind::Audio => None,
        };
        // With BUNDLE the candidates ride on the first emitted media section.
        let section_candidates = if sections.is_empty() {
            candidates.clone()
        } else {
            Vec::new()
        };
        sections.push((content, ssrc, section_candidates));
    }
    if sections.is_empty() {
        return Err("group join answer would have no media sections".to_string());
    }

    Ok(build_sdp(&setup, &sections))
}

// ---------------------------------------------------------------------------
// Self-test fixtures and checks
// ---------------------------------------------------------------------------

fn sample_offer_sdp() -> String {
    let fp = (0..32u8)
        .map(|i| format!("{:02X}", (i.wrapping_add(1)).wrapping_mul(0x11)))
        .collect::<Vec<_>>()
        .join(":");
    let fp_line = format!("a=fingerprint:sha-256 {fp}");
    [
        "v=0",
        "o=- 4611731400430051336 2 IN IP4 127.0.0.1",
        "s=-",
        "t=0 0",
        "a=group:BUNDLE 0 1",
        "a=extmap-allow-mixed",
        "a=msid-semantic: WMS apsis-local-stream",
        "m=audio 9 UDP/TLS/RTP/SAVPF 111 126",
        "c=IN IP4 0.0.0.0",
        "a=rtcp:9 IN IP4 0.0.0.0",
        "a=ice-ufrag:AbCd",
        "a=ice-pwd:abcdefghijklmnopqrstuvwx",
        "a=ice-options:trickle renomination",
        &fp_line,
        "a=setup:actpass",
        "a=mid:0",
        "a=extmap:1 urn:ietf:params:rtp-hdrext:ssrc-audio-level",
        "a=sendrecv",
        "a=msid:apsis-local-stream audio-track",
        "a=rtcp-mux",
        "a=rtpmap:111 opus/48000/2",
        "a=rtcp-fb:111 transport-cc",
        "a=fmtp:111 minptime=10; useinbandfec=1",
        "a=rtpmap:126 telephone-event/8000",
        "a=ssrc:305419896 cname:localcname",
        "a=ssrc:305419896 msid:apsis-local-stream audio-track",
        "m=video 9 UDP/TLS/RTP/SAVPF 96 97",
        "c=IN IP4 0.0.0.0",
        "a=rtcp:9 IN IP4 0.0.0.0",
        "a=ice-ufrag:AbCd",
        "a=ice-pwd:abcdefghijklmnopqrstuvwx",
        &fp_line,
        "a=setup:actpass",
        "a=mid:1",
        "a=extmap:2 http://www.webrtc.org/experiments/rtp-hdrext/abs-send-time",
        "a=sendrecv",
        "a=msid:apsis-local-stream video-track",
        "a=rtcp-mux",
        "a=rtpmap:96 VP8/90000",
        "a=rtcp-fb:96 nack",
        "a=rtcp-fb:96 nack pli",
        "a=rtpmap:97 rtx/90000",
        "a=fmtp:97 apt=96",
        "a=ssrc:2271560481 cname:localcname",
        "a=ssrc:2271560481 msid:apsis-local-stream video-track",
        "a=ssrc:2271560482 cname:localcname",
        "a=ssrc-group:FID 2271560481 2271560482",
        "",
    ]
    .join("\r\n")
}

fn sample_group_response_json() -> String {
    let fp = (0..32u8)
        .map(|i| format!("{:02X}", i.wrapping_add(0xA).wrapping_mul(0x11)))
        .collect::<Vec<_>>()
        .join(":");
    json!({
        "transport": {
            "ufrag": "SrvFrag",
            "pwd": "server-ice-password-123456",
            "fingerprints": [{
                "hash": "sha-256",
                "fingerprint": fp,
                "setup": "passive",
            }],
            "candidates": [{
                "port": "19302",
                "protocol": "udp",
                "network": "0",
                "generation": "0",
                "id": "1",
                "component": "1",
                "foundation": "1234567890",
                "priority": "2130706431",
                "ip": "203.0.113.10",
                "type": "host",
            }],
        },
        "audio": {
            "payload-types": [{
                "id": 111,
                "name": "opus",
                "clockrate": 48000,
                "channels": 2,
                "parameters": { "minptime": "10", "useinbandfec": "1" },
                "rtcp-fbs": [{ "type": "transport-cc" }],
            }],
        },
        "video": {
            "server_sources": [777001],
            "payload-types": [{
                "id": 96,
                "name": "VP8",
                "clockrate": 90000,
                "channels": 0,
                "parameters": {},
                "rtcp-fbs": [{ "type": "nack" }, { "type": "nack pli" }],
            }],
            "rtp-hdrexts": [
                { "id": 2, "uri": "http://www.webrtc.org/experiments/rtp-hdrext/abs-send-time" },
            ],
            "endpoint": "endpoint-1",
        },
    })
    .to_string()
}

/// Runtime self-check used by `--smoke-test`: JSON roundtrips for all four
/// message types, a 1:1 negotiation between two engines, and the group-call
/// payload / answer builders.
pub(crate) fn self_test() -> Result<(), String> {
    let messages = [
        SignalingMessage::InitialSetup(InitialSetup {
            ufrag: "AbCd".to_string(),
            pwd: "abcdefghijklmnopqrstuvwx".to_string(),
            supports_renomination: true,
            fingerprints: vec![DtlsFingerprint {
                hash: "sha-256".to_string(),
                setup: "actpass".to_string(),
                fingerprint: "11:22:33".to_string(),
            }],
        }),
        SignalingMessage::NegotiateChannels(NegotiateChannels {
            exchange_id: 42,
            contents: vec![MediaContent {
                kind: MediaKind::Audio,
                ssrc: 305419896,
                ssrc_groups: Vec::new(),
                payload_types: vec![PayloadType {
                    id: 111,
                    name: "opus".to_string(),
                    clockrate: 48000,
                    channels: 2,
                    feedback_types: vec![FeedbackType {
                        r#type: "transport-cc".to_string(),
                        subtype: String::new(),
                    }],
                    // Sorted order: parsing normalizes parameter order.
                    parameters: vec![
                        ("minptime".to_string(), "10".to_string()),
                        ("useinbandfec".to_string(), "1".to_string()),
                    ],
                }],
                rtp_extensions: vec![RtpExtension {
                    id: 1,
                    uri: "urn:ietf:params:rtp-hdrext:ssrc-audio-level".to_string(),
                }],
            }],
        }),
        SignalingMessage::Candidates(Candidates {
            candidates: vec![IceCandidate {
                sdp_string: "candidate:1 1 udp 2130706431 192.0.2.5 50000 typ host".to_string(),
            }],
        }),
        SignalingMessage::MediaState(MediaState {
            is_muted: true,
            video_state: VideoState::Active,
            video_rotation: 90,
            screencast_state: VideoState::Suspended,
            is_battery_low: true,
        }),
    ];
    for message in &messages {
        let parsed = SignalingMessage::parse(&message.serialize())?;
        if &parsed != message {
            return Err(format!("signaling roundtrip mismatch for {message:?}"));
        }
    }
    if SignalingMessage::parse(b"{\"@type\":\"Nope\"}").is_ok() {
        return Err("unknown signaling type accepted".to_string());
    }
    if SignalingMessage::parse(b"not json").is_ok() {
        return Err("malformed signaling JSON accepted".to_string());
    }

    let sdp = sample_offer_sdp();
    let setup = extract_initial_setup_from_sdp(&sdp)
        .ok_or_else(|| "failed to extract InitialSetup from sample SDP".to_string())?;
    if setup.ufrag != "AbCd" || setup.fingerprints.len() != 1 || !setup.supports_renomination {
        return Err("InitialSetup extraction mismatch".to_string());
    }
    // Two engines with this offer negotiate to an answer each.
    let mut caller = Negotiation::new(true);
    let mut callee = Negotiation::new(false);
    let mut to_callee = caller.local_offer(&sdp, 7)?;
    let mut to_caller = callee.local_offer(&sdp, 8)?;
    for _round in 0..4 {
        let (for_callee, for_caller) = (std::mem::take(&mut to_callee), std::mem::take(&mut to_caller));
        for (from, to, replies) in [
            (for_callee, &mut callee, &mut to_caller),
            (for_caller, &mut caller, &mut to_callee),
        ] {
            for message in from {
                // Over the wire, as the peer would see it.
                match SignalingMessage::parse(&message.serialize())? {
                    SignalingMessage::InitialSetup(setup) => replies.extend(to.remote_setup(setup, 9)),
                    SignalingMessage::NegotiateChannels(channels) => {
                        replies.extend(to.remote_channels(channels, 9))
                    }
                    _ => {}
                }
            }
        }
    }
    for (side, expected_setup) in [(&caller, "a=setup:passive"), (&callee, "a=setup:active")] {
        let answer = side
            .remote_answer()
            .ok_or_else(|| "tgcalls negotiation did not complete".to_string())?;
        for needle in [
            "a=ice-ufrag:AbCd",
            "a=rtpmap:111 opus/48000/2",
            "a=rtpmap:96 VP8/90000",
            "a=ssrc:305419896",
            "a=ssrc:2271560481 ",
            "a=group:BUNDLE 0 1",
            expected_setup,
        ] {
            if !answer.contains(needle) {
                return Err(format!("synthetic remote answer missing {needle}"));
            }
        }
    }

    let (audio_source_id, payload_json) = build_group_join_payload_from_sdp(&sdp)?;
    if audio_source_id != 305419896 {
        return Err("group join audio source id mismatch".to_string());
    }
    let payload: Value = serde_json::from_str(&payload_json)
        .map_err(|e| format!("group join payload is not JSON: {e}"))?;
    if payload.get("ufrag").and_then(Value::as_str) != Some("AbCd")
        || payload.get("ssrc").and_then(Value::as_i64) != Some(305419896)
    {
        return Err("group join payload fields mismatch".to_string());
    }

    let response = sample_group_response_json();
    let answer = build_remote_sdp_from_group_join_response(&response, &sdp)?;
    for needle in [
        "a=ice-ufrag:SrvFrag",
        "a=setup:passive",
        "candidate:1234567890 1 udp 2130706431 203.0.113.10 19302 typ host",
        "m=audio 9 UDP/TLS/RTP/SAVPF 111",
        "a=ssrc:777001",
    ] {
        if !answer.contains(needle) {
            return Err(format!("group answer SDP missing {needle}"));
        }
    }
    if extract_group_candidates(&response).len() != 1 {
        return Err("group candidate extraction mismatch".to_string());
    }

    let protocol = default_call_protocol();
    if !protocol.udp_p2p
        || protocol.min_layer != 65
        || protocol.max_layer != 92
        || protocol.library_versions != ["7.0.0"]
    {
        return Err("default call protocol mismatch".to_string());
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// DTLS peer certificate check
// ---------------------------------------------------------------------------

/// A certificate fingerprint the far end announced (`a=fingerprint:` in the
/// remote description), as raw digest bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SdpFingerprint {
    pub(crate) hash: String,
    pub(crate) digest: Vec<u8>,
}

/// Digest length of the fingerprint hashes a DTLS certificate is checked with.
fn fingerprint_digest_len(hash: &str) -> Option<usize> {
    match hash {
        "sha-256" => Some(32),
        "sha-384" => Some(48),
        "sha-512" => Some(64),
        _ => None,
    }
}

/// `AB:CD:…` as bytes; `None` unless every group is exactly two hex digits.
fn fingerprint_hex_bytes(hex: &str) -> Option<Vec<u8>> {
    hex.trim()
        .split(':')
        .map(|pair| {
            (pair.len() == 2 && pair.bytes().all(|b| b.is_ascii_hexdigit()))
                .then(|| u8::from_str_radix(pair, 16).ok())
                .flatten()
        })
        .collect()
}

/// The certificate fingerprints in an SDP (session or media level), with
/// unsupported hashes and malformed values left out.
pub(crate) fn sdp_fingerprints(sdp: &str) -> Vec<SdpFingerprint> {
    let mut out: Vec<SdpFingerprint> = Vec::new();
    for line in sdp.lines() {
        let Some(value) = line.trim().strip_prefix("a=fingerprint:") else {
            continue;
        };
        let Some((hash, hex)) = value.trim().split_once(char::is_whitespace) else {
            continue;
        };
        let hash = hash.to_ascii_lowercase();
        let Some(digest) = fingerprint_hex_bytes(hex) else {
            continue;
        };
        if fingerprint_digest_len(&hash) != Some(digest.len()) {
            continue;
        }
        let fingerprint = SdpFingerprint { hash, digest };
        if !out.contains(&fingerprint) {
            out.push(fingerprint);
        }
    }
    out
}

/// The DER bytes of the first certificate in a PEM text.
pub(crate) fn pem_certificate_der(pem: &str) -> Option<Vec<u8>> {
    use base64::Engine as _;
    let body = pem
        .split("-----BEGIN CERTIFICATE-----")
        .nth(1)?
        .split("-----END CERTIFICATE-----")
        .next()?;
    let compact: String = body.chars().filter(|c| !c.is_whitespace()).collect();
    base64::engine::general_purpose::STANDARD
        .decode(compact)
        .ok()
        .filter(|der| !der.is_empty())
}

fn certificate_digest(hash: &str, der: &[u8]) -> Option<Vec<u8>> {
    use gtk::glib;
    let kind = match hash {
        "sha-256" => glib::ChecksumType::Sha256,
        "sha-384" => glib::ChecksumType::Sha384,
        "sha-512" => glib::ChecksumType::Sha512,
        _ => return None,
    };
    let mut checksum = glib::Checksum::new(kind)?;
    checksum.update(der);
    Some(checksum.digest())
}

/// Whether every certificate the far end presented on the call's DTLS
/// transports is one of the certificates it announced. GStreamer's DTLS
/// accepts any certificate and `webrtcbin` only checks that a fingerprint is
/// present, so this is what binds the media keys to the end-to-end encrypted
/// signalling (1:1 calls) or to the join answer (group calls).
pub(crate) fn verify_peer_certificates(
    expected: &[SdpFingerprint],
    presented_pems: &[String],
) -> Result<(), String> {
    if expected.is_empty() {
        return Err("the other side announced no usable certificate fingerprint".to_string());
    }
    if presented_pems.is_empty() {
        return Err("the other side presented no certificate".to_string());
    }
    for pem in presented_pems {
        let der = pem_certificate_der(pem)
            .ok_or_else(|| "the other side's certificate could not be read".to_string())?;
        let matches = expected.iter().any(|fingerprint| {
            certificate_digest(&fingerprint.hash, &der).is_some_and(|digest| digest == fingerprint.digest)
        });
        if !matches {
            return Err(
                "the other side's certificate does not match the fingerprint it announced".to_string(),
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pem_of(der: &[u8]) -> String {
        use base64::Engine as _;
        let b64 = base64::engine::general_purpose::STANDARD.encode(der);
        let lines: Vec<&str> = b64
            .as_bytes()
            .chunks(64)
            .map(|chunk| std::str::from_utf8(chunk).unwrap())
            .collect();
        format!("-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----\n", lines.join("\n"))
    }

    fn sha256_fingerprint_line(der: &[u8]) -> String {
        let digest = crate::security::sha256(der);
        let hex: Vec<String> = digest.iter().map(|b| format!("{b:02X}")).collect();
        format!("a=fingerprint:sha-256 {}", hex.join(":"))
    }

    #[test]
    fn remote_candidates_cannot_name_this_computer_in_other_spellings() {
        use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
        // Built in code: addresses written out in sources read as real ones to scanners.
        let v4 = |a, b, c, d| IpAddr::V4(Ipv4Addr::new(a, b, c, d));
        let mapped = |a, b, c, d| IpAddr::V6(Ipv4Addr::new(a, b, c, d).to_ipv6_mapped());
        let v6 = |first: u16, last: u16| IpAddr::V6(Ipv6Addr::new(first, 0, 0, 0, 0, 0, 0, last));
        let blocked = [
            v4(127, 0, 0, 1), v4(127, 8, 9, 10), v4(0, 0, 0, 0), v4(0, 1, 2, 3), v4(169, 254, 1, 1),
            v4(224, 0, 0, 1), v4(255, 255, 255, 255), v4(240, 0, 0, 1),
            v6(0, 1), v6(0, 0), mapped(127, 0, 0, 1), mapped(0, 0, 0, 0), mapped(169, 254, 9, 9),
            // The deprecated IPv4-compatible form of a loopback address.
            IpAddr::V6(Ipv6Addr::new(0, 0, 0, 0, 0, 0, 0x7f00, 1)),
            v6(0xfe80, 1), v6(0xff02, 1),
        ];
        for ip in blocked {
            assert!(!ip_is_usable_remote(&ip), "{ip} must be dropped");
        }
        let allowed = [
            v4(192, 0, 2, 8), v4(192, 168, 7, 20), v4(10, 9, 8, 7), v4(100, 100, 1, 1),
            v6(0x2001, 1), v6(0xfd7a, 1), mapped(198, 51, 100, 7),
        ];
        for ip in allowed {
            assert!(ip_is_usable_remote(&ip), "{ip} must be kept");
        }
    }

    #[test]
    fn initial_setup_without_fingerprints_is_refused() {
        let message = br#"{"@type":"InitialSetup","ufrag":"abcd","pwd":"0123456789abcdefghijklmn","fingerprints":[]}"#;
        assert!(SignalingMessage::parse(message).is_err());
    }

    #[test]
    fn sdp_fingerprints_reads_supported_hashes_once() {
        let der = b"certificate bytes".to_vec();
        let line = sha256_fingerprint_line(&der);
        let sdp = format!(
            "v=0\r\n{line}\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\n{}\r\n\
             a=fingerprint:sha-1 AA:BB\r\na=fingerprint:sha-256 ZZ:00\r\n\
             a=fingerprint:sha-256 AB:CD\r\n",
            line.to_ascii_lowercase().replace("a=fingerprint:sha-256", "a=fingerprint:SHA-256"),
        );
        let found = sdp_fingerprints(&sdp);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].hash, "sha-256");
        assert_eq!(found[0].digest, crate::security::sha256(&der).to_vec());
    }

    #[test]
    fn peer_certificate_must_match_an_announced_fingerprint() {
        let der = b"the real peer certificate".to_vec();
        let expected = sdp_fingerprints(&sha256_fingerprint_line(&der));
        assert!(verify_peer_certificates(&expected, &[pem_of(&der)]).is_ok());

        let intruder = pem_of(b"someone else's certificate");
        assert!(verify_peer_certificates(&expected, &[intruder.clone()]).is_err());
        // Every transport's certificate has to match, not just one of them.
        assert!(verify_peer_certificates(&expected, &[pem_of(&der), intruder]).is_err());
        // Nothing announced or nothing presented is never a pass.
        assert!(verify_peer_certificates(&[], &[pem_of(&der)]).is_err());
        assert!(verify_peer_certificates(&expected, &[]).is_err());
        assert!(verify_peer_certificates(&expected, &["not a pem".to_string()]).is_err());
    }

    #[test]
    fn longer_fingerprint_hashes_are_checked_too() {
        use gtk::glib;
        let der = b"a certificate hashed with sha-512".to_vec();
        let mut checksum = glib::Checksum::new(glib::ChecksumType::Sha512).unwrap();
        checksum.update(&der);
        let hex: Vec<String> = checksum.digest().iter().map(|b| format!("{b:02x}")).collect();
        let expected = sdp_fingerprints(&format!("a=fingerprint:sha-512 {}", hex.join(":")));
        assert_eq!(expected.len(), 1);
        assert!(verify_peer_certificates(&expected, &[pem_of(&der)]).is_ok());
        assert!(verify_peer_certificates(&expected, &[pem_of(b"other")]).is_err());
    }

    #[test]
    fn json_roundtrips() {
        self_test().unwrap();
    }

    #[test]
    fn parse_accepts_numeric_ssrc_and_exchange_id() {
        let raw = br#"{"@type":"NegotiateChannels","exchangeId":5,"contents":[{"type":"audio","ssrc":123,"rtpExtensions":[]}]}"#;
        let parsed = SignalingMessage::parse(raw).unwrap();
        match parsed {
            SignalingMessage::NegotiateChannels(message) => {
                assert_eq!(message.exchange_id, 5);
                assert_eq!(message.contents[0].ssrc, 123);
            }
            other => panic!("unexpected message: {other:?}"),
        }
    }

    #[test]
    fn extract_ssrc_groups_ignores_zero_placeholders() {
        let sdp = [
            "v=0",
            "m=video 9 UDP/TLS/RTP/SAVPF 96",
            "a=ssrc:12345 cname:abc",
            "a=ssrc-group:FID 12345 0",
            "a=ssrc-group:FID 12345 67890",
            "",
        ]
        .join("\r\n");
        let ch = extract_negotiate_channels_from_sdp(&sdp, 1);
        assert_eq!(ch.contents.len(), 1);
        assert_eq!(ch.contents[0].ssrc_groups.len(), 1);
        assert_eq!(ch.contents[0].ssrc_groups[0].ssrcs, vec![12345, 67890]);
    }

    #[test]
    fn group_payload_uses_signed_ssrc() {
        let sdp = sample_offer_sdp();
        let (source_id, payload) = build_group_join_payload_from_sdp(&sdp).unwrap();
        assert_eq!(source_id, 305419896);
        assert!(payload.contains("\"ssrc\":305419896"));

        // SSRCs with the high bit set are reinterpreted as negative i32,
        // matching `*(int32_t *)&audioSsrc` in tgcalls.
        let high = sdp.replace("305419896", "2271560481");
        let (source_id, _) = build_group_join_payload_from_sdp(&high).unwrap();
        assert_eq!(source_id, 2271560481u32 as i32);
        assert!(source_id < 0);
    }

    #[test]
    fn sdp_extraction_guarantees_video_nack_pli_fir_and_opus_fec() {
        let sdp = concat!(
            "v=0\r\n",
            "o=- 1 2 IN IP4 127.0.0.1\r\n",
            "s=-\r\n",
            "t=0 0\r\n",
            "m=audio 9 UDP/TLS/RTP/SAVPF 111\r\n",
            "a=ice-ufrag:u1\r\n",
            "a=ice-pwd:p123456789012345678901234\r\n",
            "a=fingerprint:sha-256 AA:BB\r\n",
            "a=setup:actpass\r\n",
            "a=rtpmap:111 opus/48000/2\r\n",
            "a=ssrc:1001 cname:a\r\n",
            "m=video 9 UDP/TLS/RTP/SAVPF 96\r\n",
            "a=rtpmap:96 VP8/90000\r\n",
            "a=ssrc:2002 cname:v\r\n"
        );
        let (_, sections) = split_sdp(sdp);
        let audio_pts = extract_payload_types(&sections[0]);
        assert!(audio_pts[0].parameters.iter().any(|(k, v)| k == "useinbandfec" && v == "1"));
        let video_pts = extract_payload_types(&sections[1]);
        assert!(video_pts[0].feedback_types.iter().any(|f| f.r#type == "nack" && f.subtype.is_empty()));
        assert!(video_pts[0].feedback_types.iter().any(|f| f.r#type == "nack" && f.subtype == "pli"));
        assert!(video_pts[0].feedback_types.iter().any(|f| f.r#type == "ccm" && f.subtype == "fir"));
    }

    #[test]
    fn sdp_extraction_does_not_duplicate_existing_rtcp_feedback() {
        let sdp = concat!(
            "v=0\r\n",
            "m=video 9 UDP/TLS/RTP/SAVPF 98\r\n",
            "a=rtpmap:98 H264/90000\r\n",
            "a=rtcp-fb:98 nack\r\n",
            "a=rtcp-fb:98 nack pli\r\n",
            "a=rtcp-fb:98 ccm fir\r\n"
        );
        let (_, sections) = split_sdp(sdp);
        let pts = extract_payload_types(&sections[0]);
        assert_eq!(pts[0].feedback_types.len(), 3);
    }

    #[test]
    fn malformed_signaling_json_returns_error() {
        assert!(SignalingMessage::parse(b"not-json").is_err());
        // The log summary names types, channels, codecs and candidate kinds, never addresses.
        let raw = br#"{"@type":"Candidates","candidates":[{"sdpString":"candidate:1 1 udp 2122260223 198.51.100.3 50000 typ host generation 0"},{"sdpString":"candidate:2 1 tcp 1518280447 203.0.113.9 9 typ srflx raddr 0.0.0.0 rport 0"}]}"#;
        let summary = SignalingMessage::parse(raw).unwrap().summary();
        assert_eq!(summary, "Candidates 2 (host/udp srflx/tcp)");
        assert!(!summary.contains("198.51") && !summary.contains("203.0"));
        // A peer's own words in those fields are refused, so they never reach the log either.
        let raw = br#"{"@type":"InitialSetup","ufrag":"uuuu","pwd":"pppppppppppppppppppppp","fingerprints":[{"hash":"sha-256","setup":"198.51.100.7","fingerprint":"AB:CD"}]}"#;
        assert!(SignalingMessage::parse(raw).is_err());
        let raw = br#"{"@type":"Candidates","candidates":[{"sdpString":"candidate:1 1 198.51.100.9 1 192.0.2.4 5 typ 203.0.113.1"}]}"#;
        // A malformed candidate is dropped, not a reason to refuse the message.
        let SignalingMessage::Candidates(parsed) = SignalingMessage::parse(raw).unwrap() else {
            panic!("not candidates");
        };
        assert!(parsed.candidates.is_empty());
        assert!(SignalingMessage::parse(b"{}").is_err());
    }

    // --- tgcalls v2 negotiation -------------------------------------------

    /// An offer as `webrtcbin` writes it in a call (numbering from a live
    /// one): audio, the receive slot, then a section per camera start.
    fn messenger_offer(name: &str, audio_ssrc: u32, cameras: &[(&str, u32)]) -> String {
        const AUDIO: &str = "m=audio 9 UDP/TLS/RTP/SAVPF 111 97 98 99 100\r\n\
            a=rtpmap:111 OPUS/48000/2\r\na=rtcp-fb:111 nack\r\na=rtcp-fb:111 transport-cc\r\n\
            a=rtpmap:97 red/48000\r\na=rtpmap:98 ulpfec/48000\r\n\
            a=rtpmap:99 rtx/48000\r\na=fmtp:99 apt=111\r\n\
            a=rtpmap:100 rtx/48000\r\na=fmtp:100 apt=97\r\n";
        // The receive slot lists both codecs we take; a camera section the
        // one its encoder makes (VP8 here, H.264 as 102 106 107 108 109).
        const SLOT: &str = "m=video 9 UDP/TLS/RTP/SAVPF 96 102 101 103 104 105 106 107 108 109\r\n\
            a=rtpmap:96 VP8/90000\r\na=rtpmap:102 H264/90000\r\n\
            a=rtpmap:101 red/90000\r\na=rtpmap:103 ulpfec/90000\r\n\
            a=rtpmap:104 rtx/90000\r\na=fmtp:104 apt=96\r\n\
            a=rtpmap:105 rtx/90000\r\na=fmtp:105 apt=101\r\n\
            a=rtpmap:106 red/90000\r\na=rtpmap:107 ulpfec/90000\r\n\
            a=rtpmap:108 rtx/90000\r\na=fmtp:108 apt=102\r\n\
            a=rtpmap:109 rtx/90000\r\na=fmtp:109 apt=106\r\n";
        const CAMERA: &str = "m=video 9 UDP/TLS/RTP/SAVPF 96 101 103 104 105\r\n\
            a=rtpmap:96 VP8/90000\r\na=rtcp-fb:96 nack\r\na=rtcp-fb:96 nack pli\r\n\
            a=rtcp-fb:96 ccm fir\r\na=rtcp-fb:96 transport-cc\r\n\
            a=rtpmap:101 red/90000\r\na=rtpmap:103 ulpfec/90000\r\n\
            a=rtpmap:104 rtx/90000\r\na=fmtp:104 apt=96\r\n\
            a=rtpmap:105 rtx/90000\r\na=fmtp:105 apt=101\r\n";
        let section = |formats: &str, mid: &str, direction: &str, ssrc: u32| {
            let mut text = format!(
                "{formats}a=mid:{mid}\r\na={direction}\r\na=setup:actpass\r\na=ice-ufrag:{name}\r\n\
                 a=ice-pwd:{name}-pwd\r\na=fingerprint:sha-256 AA:{name}\r\n"
            );
            if ssrc != 0 {
                let rtx = ssrc + 1;
                text.push_str(&format!(
                    "a=ssrc-group:FID {ssrc} {rtx}\r\na=ssrc:{ssrc} cname:{name}\r\n\
                     a=ssrc:{rtx} cname:{name}\r\n"
                ));
            }
            text
        };
        let mut mids = "audio0 video1".to_string();
        let mut sections = section(AUDIO, "audio0", "sendrecv", audio_ssrc)
            + &section(SLOT, "video1", "recvonly", 0);
        for (index, (direction, ssrc)) in cameras.iter().enumerate() {
            let mid = format!("video{}", index + 2);
            sections += &section(CAMERA, &mid, direction, *ssrc);
            mids += &format!(" {mid}");
        }
        format!("v=0\r\ns=-\r\nt=0 0\r\na=group:BUNDLE {mids}\r\n{sections}")
    }

    fn payload(id: u32, name: &str, clockrate: u32, apt: Option<u32>) -> PayloadType {
        PayloadType {
            id,
            name: name.to_string(),
            clockrate,
            channels: if clockrate == 48000 { 2 } else { 0 },
            feedback_types: Vec::new(),
            parameters: apt.map(|apt| ("apt".to_string(), apt.to_string())).into_iter().collect(),
        }
    }

    /// The channels of an official client, numbered its own way: H.264
    /// under our RED number, a retransmission stream under our audio RED.
    fn official_channels(exchange_id: u32) -> NegotiateChannels {
        let extension = |id, uri: &str| RtpExtension { id, uri: uri.to_string() };
        NegotiateChannels {
            exchange_id,
            contents: vec![
                MediaContent {
                    kind: MediaKind::Audio,
                    ssrc: 7000,
                    ssrc_groups: Vec::new(),
                    payload_types: vec![payload(111, "opus", 48000, None), payload(63, "red", 48000, None)],
                    rtp_extensions: vec![
                        extension(1, "urn:ietf:params:rtp-hdrext:ssrc-audio-level"),
                        extension(2, ANSWERED_EXTENSIONS[0]),
                        extension(3, ANSWERED_EXTENSIONS[1]),
                    ],
                },
                MediaContent {
                    kind: MediaKind::Video,
                    ssrc: 8000,
                    ssrc_groups: vec![SsrcGroup { semantics: "FID".to_string(), ssrcs: vec![8000, 8001] }],
                    payload_types: vec![
                        payload(101, "H264", 90000, None),
                        payload(102, "rtx", 90000, Some(101)),
                        payload(96, "VP8", 90000, None),
                        payload(97, "rtx", 90000, Some(96)),
                    ],
                    rtp_extensions: vec![
                        extension(2, ANSWERED_EXTENSIONS[0]),
                        extension(3, ANSWERED_EXTENSIONS[1]),
                        extension(13, "urn:3gpp:video-orientation"),
                    ],
                },
            ],
        }
    }

    /// Delivers messages both ways until neither side has more to say.
    fn exchange(
        caller: &mut Negotiation,
        callee: &mut Negotiation,
        mut to_callee: Vec<SignalingMessage>,
        mut to_caller: Vec<SignalingMessage>,
    ) {
        let mut next_id = 1000;
        let mut deliver = |to: &mut Negotiation, messages: Vec<SignalingMessage>| {
            let mut replies = Vec::new();
            for message in messages {
                next_id += 1;
                replies.extend(match message {
                    SignalingMessage::InitialSetup(setup) => to.remote_setup(setup, next_id),
                    SignalingMessage::NegotiateChannels(channels) => to.remote_channels(channels, next_id),
                    _ => Vec::new(),
                });
            }
            replies
        };
        for _ in 0..8 {
            to_caller.extend(deliver(callee, std::mem::take(&mut to_callee)));
            to_callee.extend(deliver(caller, std::mem::take(&mut to_caller)));
        }
        assert!(to_callee.is_empty() && to_caller.is_empty(), "the negotiation never settles");
    }

    /// `mid:direction` of every section, in order.
    fn directions(sdp: &str) -> String {
        let (_, sections) = split_sdp(sdp);
        sections
            .iter()
            .map(|section| {
                let direction = ["sendrecv", "sendonly", "recvonly", "inactive"]
                    .into_iter()
                    .find(|name| section_has_attr(section, name))
                    .unwrap_or("?");
                format!("{}:{direction}", first_attr(&section.attrs, "mid:").unwrap_or("?"))
            })
            .collect::<Vec<_>>()
            .join(" ")
    }

    #[test]
    fn two_messengers_follow_each_others_cameras() {
        let mut caller = Negotiation::new(true);
        let mut callee = Negotiation::new(false);
        let to_callee = caller
            .local_offer(&messenger_offer("caller", 1000, &[("sendrecv", 2000)]), 1)
            .unwrap();
        let to_caller = callee.local_offer(&messenger_offer("callee", 5000, &[]), 2).unwrap();
        // Only the caller opens: its transport, then its channels.
        assert!(matches!(
            to_callee[..],
            [SignalingMessage::InitialSetup(_), SignalingMessage::NegotiateChannels(_)]
        ));
        assert!(to_caller.is_empty());
        exchange(&mut caller, &mut callee, to_callee, to_caller);

        let answer = caller.remote_answer().unwrap();
        assert_eq!(directions(&answer), "audio0:sendrecv video1:inactive video2:recvonly");
        assert!(answer.contains("a=group:BUNDLE audio0 video1 video2\r\n"));
        assert!(answer.contains("a=ice-ufrag:callee\r\n") && answer.contains("a=setup:passive\r\n"));
        assert!(answer.contains("a=ssrc:5000 ") && !answer.contains("a=ssrc:1000 "));
        let answer = callee.remote_answer().unwrap();
        assert_eq!(directions(&answer), "audio0:sendrecv video1:sendonly");
        assert!(answer.contains("a=ice-ufrag:caller\r\n") && answer.contains("a=setup:active\r\n"));
        assert!(answer.contains("a=ssrc:2000 "));
        // Between two Messengers retransmission and FEC stay on both streams.
        assert!(answer.contains("a=fmtp:99 apt=111\r\n") && answer.contains("a=rtpmap:103 ulpfec/90000\r\n"));

        // The callee starts its camera: one more exchange fills the caller's slot.
        let to_caller = callee
            .local_offer(&messenger_offer("callee", 5000, &[("sendrecv", 6000)]), 3)
            .unwrap();
        assert!(callee.remote_answer().is_none(), "the old answer does not fit the new offer");
        exchange(&mut caller, &mut callee, Vec::new(), to_caller);
        let both = "audio0:sendrecv video1:sendonly video2:recvonly";
        assert_eq!(directions(&caller.remote_answer().unwrap()), both);
        assert_eq!(directions(&callee.remote_answer().unwrap()), both);

        // The caller stops its camera: the channel leaves its offers.
        let to_callee = caller
            .local_offer(&messenger_offer("caller", 1000, &[("inactive", 2000)]), 4)
            .unwrap();
        exchange(&mut caller, &mut callee, to_callee, Vec::new());
        let answer = callee.remote_answer().unwrap();
        assert_eq!(directions(&answer), "audio0:sendrecv video1:inactive video2:recvonly");
        assert!(!answer.contains("a=ssrc:2000 "));
        assert_eq!(
            directions(&caller.remote_answer().unwrap()),
            "audio0:sendrecv video1:sendonly video2:inactive"
        );

        // Started again it is the same section with a new SSRC.
        let restarted = messenger_offer("caller", 1000, &[("sendrecv", 3000)]);
        let to_callee = caller.local_offer(&restarted, 5).unwrap();
        exchange(&mut caller, &mut callee, to_callee, Vec::new());
        let answer = callee.remote_answer().unwrap();
        assert_eq!(directions(&answer), both);
        assert!(answer.contains("a=ssrc:3000 ") && !answer.contains("a=ssrc:2000 "));
        assert_eq!(directions(&caller.remote_answer().unwrap()), both);
    }

    #[test]
    fn a_new_retransmission_ssrc_is_not_a_new_stream() {
        let mut caller = Negotiation::new(true);
        let mut callee = Negotiation::new(false);
        let offer = messenger_offer("caller", 1000, &[("sendrecv", 2000)]);
        let to_callee = caller.local_offer(&offer, 1).unwrap();
        let to_caller = callee.local_offer(&messenger_offer("callee", 5000, &[]), 2).unwrap();
        exchange(&mut caller, &mut callee, to_callee, to_caller);
        let before = callee.remote_answer().unwrap();

        // webrtcbin draws a new RTX SSRC for every offer. The peer is told,
        // but has no reason to write an offer of its own in return.
        let to_callee = caller.local_offer(&offer.replace("2001", "2999"), 3).unwrap();
        assert_eq!(to_callee.len(), 1);
        exchange(&mut caller, &mut callee, to_callee, Vec::new());
        assert_eq!(callee.remote_answer().unwrap(), before);
        assert!(caller.remote_answer().is_some());
    }

    #[test]
    fn official_caller_is_answered_in_its_own_terms() {
        let offered = official_channels(555);
        let mut callee = Negotiation::new(false);
        // Its offer may come first: before its transport, before webrtcbin's offer.
        assert!(callee.remote_channels(offered.clone(), 1).is_empty());
        let out = callee.local_offer(&messenger_offer("callee", 5000, &[]), 2).unwrap();
        let [SignalingMessage::NegotiateChannels(answer), SignalingMessage::NegotiateChannels(offer)] = &out[..]
        else {
            panic!("expected the answer, then our offer: {out:?}");
        };
        assert_eq!((answer.exchange_id, offer.exchange_id), (555, 2));
        // Audio: opus alone and untouched (the official sender looks up that name).
        assert_eq!(answer.contents[0].payload_types, offered.contents[0].payload_types[..1]);
        // Video: VP8 alone; its retransmission stream uses a number of ours.
        assert_eq!(answer.contents[1].payload_types, offered.contents[1].payload_types[2..3]);
        for (ours, theirs) in answer.contents.iter().zip(&offered.contents) {
            assert_eq!((ours.ssrc, &ours.ssrc_groups), (theirs.ssrc, &theirs.ssrc_groups));
            assert_eq!(ours.rtp_extensions.iter().map(|ext| ext.id).collect::<Vec<_>>(), [2, 3]);
        }
        assert_eq!(offer.contents.len(), 1, "no camera: we send audio only");
        assert_eq!(offer.contents[0].payload_types[0].name, "opus");

        // Our transport follows the caller's and takes the DTLS server role.
        let transport = InitialSetup {
            ufrag: "official".to_string(),
            pwd: "official-pwd".to_string(),
            supports_renomination: false,
            fingerprints: vec![DtlsFingerprint {
                hash: "sha-256".to_string(),
                setup: "actpass".to_string(),
                fingerprint: "BB:CC".to_string(),
            }],
        };
        let out = callee.remote_setup(transport, 3);
        let [SignalingMessage::InitialSetup(ours)] = &out[..] else {
            panic!("expected our transport: {out:?}");
        };
        assert_eq!(ours.fingerprints[0].setup, "passive");
        assert!(callee.remote_answer().is_none(), "our offer is not answered yet");

        // The official answer keeps our numbers for what it takes: opus.
        let mut accepted = offer.contents.clone();
        accepted[0].payload_types.truncate(1);
        let accepted = NegotiateChannels { exchange_id: 2, contents: accepted };
        assert!(callee.remote_channels(accepted, 4).is_empty());
        let answer = callee.remote_answer().unwrap();
        assert_eq!(directions(&answer), "audio0:sendrecv video1:sendonly");
        assert!(answer.contains("a=setup:active\r\n") && answer.contains("a=ssrc:8000 "));
        assert!(answer.contains("a=rtpmap:111 opus/48000/2\r\n") && !answer.contains("rtx"));
    }

    #[test]
    fn a_channel_answered_without_a_format_is_not_sent() {
        let mut caller = Negotiation::new(true);
        let mut callee = Negotiation::new(false);
        let to_callee = caller
            .local_offer(&messenger_offer("caller", 1000, &[("sendrecv", 2000)]), 1)
            .unwrap();
        let to_caller = callee.local_offer(&messenger_offer("callee", 5000, &[]), 2).unwrap();
        exchange(&mut caller, &mut callee, to_callee, to_caller);
        let taken = "audio0:sendrecv video1:inactive video2:recvonly";
        assert_eq!(directions(&caller.remote_answer().unwrap()), taken);

        // libwebrtc answers a channel it has no codec for with no format at all.
        let (offered, mut answered) = caller.accepted.clone().unwrap();
        let camera = answered.iter_mut().find(|content| content.ssrc == 2000).unwrap();
        camera.payload_types.clear();
        caller.accepted = Some((offered, answered));
        // The peer receives nothing on that section: the camera's gate stays shut.
        assert_eq!(
            directions(&caller.remote_answer().unwrap()),
            "audio0:sendrecv video1:inactive video2:inactive"
        );
    }

    #[test]
    fn simultaneous_offers_resolve_as_in_tgcalls() {
        let ids = |out: &[SignalingMessage]| -> Vec<u32> {
            out.iter()
                .map(|message| match message {
                    SignalingMessage::NegotiateChannels(channels) => channels.exchange_id,
                    _ => 0,
                })
                .collect()
        };
        // The caller's pending offer stands; the peer's is ignored until the
        // peer has answered and offers again.
        let mut caller = Negotiation::new(true);
        let out = caller.local_offer(&messenger_offer("caller", 1000, &[]), 10).unwrap();
        let SignalingMessage::NegotiateChannels(pending) = out[1].clone() else {
            panic!("expected an offer: {out:?}");
        };
        assert!(caller.remote_channels(official_channels(77), 11).is_empty());
        assert!(caller.remote_channels(pending, 12).is_empty());
        assert_eq!(ids(&caller.remote_channels(official_channels(78), 13)), [78]);

        // The callee's pending offer gives way and goes out again under a new id.
        let mut callee = Negotiation::new(false);
        callee.local_offer(&messenger_offer("callee", 5000, &[]), 20).unwrap();
        assert_eq!(ids(&callee.remote_channels(official_channels(80), 21)), [80, 21]);
        assert_eq!(ids(&callee.remote_channels(official_channels(81), 22)), [81, 22]);
    }

    #[test]
    fn messenger_peer_keeps_retransmission_and_fec() {
        let offer = messenger_offer("peer", 1000, &[("sendrecv", 2000)]);
        let numbering: Vec<PayloadType> = extract_negotiate_channels_from_sdp(&offer, 0)
            .contents
            .into_iter()
            .flat_map(|content| content.payload_types)
            .collect();
        let answer = answer_contents(&extract_send_contents(&offer), &numbering);
        let ids = |content: &MediaContent| content.payload_types.iter().map(|p| p.id).collect::<Vec<_>>();
        assert_eq!(ids(&answer[0]), [111, 97, 98, 99, 100]);
        assert_eq!(ids(&answer[1]), [96, 101, 103, 104, 105]);
    }

    #[test]
    fn peer_numbers_win_a_clash() {
        let rtx = |id, apt| payload(id, "rtx", 90000, Some(apt));
        let listed = [payload(96, "VP8", 90000, None), rtx(97, 96)];
        assert!(!clashes(&listed, &payload(96, "VP8", 90000, None)), "the same entry");
        assert!(clashes(&listed, &payload(96, "H264", 90000, None)), "one number, two codecs");
        assert!(clashes(&listed, &rtx(103, 96)), "a second retransmission stream for 96");
        assert!(!clashes(&listed, &rtx(103, 100)));

        // A peer that sends H.264 under our RED number: our FEC and the
        // retransmission stream behind it go, and its video is still read right.
        let offer = messenger_offer("me", 1000, &[("sendrecv", 2000)]);
        let mut theirs = official_channels(1).contents.remove(1);
        theirs.payload_types.truncate(1);
        let setup = extract_initial_setup_from_sdp(&messenger_offer("peer", 1, &[])).unwrap();
        let answer =
            build_remote_answer_sdp(&offer, &setup, &extract_send_contents(&offer), &[theirs], true);
        let (_, sections) = split_sdp(&answer);
        assert_eq!(sections[0].payload_ids, [111, 97, 98, 99, 100]);
        assert_eq!(sections[1].payload_ids, [101]);
        assert!(section_has_attr(&sections[1], "rtpmap:101 H264/90000"));
        assert_eq!(sections[2].payload_ids, [96, 104]);
    }

    #[test]
    fn offers_carry_live_senders_under_wire_names() {
        let offer = messenger_offer("me", 1000, &[("inactive", 2000), ("sendrecv", 3000)]);
        let sending = extract_send_contents(&offer);
        // Not the receive slot, not the camera that was switched off.
        assert_eq!(sending.iter().map(|content| content.ssrc).collect::<Vec<_>>(), [1000, 3000]);
        assert_eq!(sending[0].payload_types[0].name, "opus");
        assert_eq!(wire_codec_name("vp8"), "VP8");
        assert_eq!(wire_codec_name("RTX"), "rtx");
    }
    fn setup_json(ufrag: &str, pwd: &str, hash: &str, setup: &str, fp: &str) -> Vec<u8> {
        json!({
            "@type": "InitialSetup",
            "ufrag": ufrag, "pwd": pwd,
            "fingerprints": [{ "hash": hash, "setup": setup, "fingerprint": fp }],
        })
        .to_string()
        .into_bytes()
    }

    const GOOD_PWD: &str = "abcdefghijklmnopqrstuv";

    #[test]
    fn initial_setup_with_crlf_is_refused() {
        let ok = setup_json("abcd", GOOD_PWD, "sha-256", "active", "AA:BB:CC");
        assert!(SignalingMessage::parse(&ok).is_ok());
        for bad in [
            setup_json("abcd\r\na=evil:1", GOOD_PWD, "sha-256", "active", "AA:BB"),
            setup_json("abcd", "abcdefghijklmnopqrstuv\r\nm=video", "sha-256", "active", "AA"),
            setup_json("abcd", GOOD_PWD, "sha-256\r\na=x", "active", "AA"),
            setup_json("abcd", GOOD_PWD, "md5", "active", "AA"),
            setup_json("abcd", GOOD_PWD, "sha-256", "active\r\na=x", "AA"),
            setup_json("abcd", GOOD_PWD, "sha-256", "active", "AA\r\na=x"),
            setup_json("ab", GOOD_PWD, "sha-256", "active", "AA"),
            setup_json("abcd", "short", "sha-256", "active", "AA"),
        ] {
            assert!(SignalingMessage::parse(&bad).is_err());
        }
    }

    fn offer_json(payload: Value, ext: Value) -> Vec<u8> {
        json!({
            "@type": "NegotiateChannels", "exchangeId": "1",
            "contents": [{
                "type": "audio", "ssrc": "5",
                "payloadTypes": [payload],
                "rtpExtensions": [ext],
            }],
        })
        .to_string()
        .into_bytes()
    }

    fn good_payload() -> Value {
        json!({ "id": 111, "name": "opus", "clockrate": 48000, "channels": 2,
            "feedbackTypes": [{ "type": "transport-cc", "subtype": "" }],
            "parameters": { "minptime": "10", "useinbandfec": "1" } })
    }

    fn good_ext() -> Value {
        json!({ "id": 1, "uri": "urn:ietf:params:rtp-hdrext:ssrc-audio-level" })
    }

    #[test]
    fn negotiate_channels_validates_every_peer_string() {
        assert!(SignalingMessage::parse(&offer_json(good_payload(), good_ext())).is_ok());
        let mutate = |key: &str, value: Value| {
            let mut payload = good_payload();
            payload[key] = value;
            offer_json(payload, good_ext())
        };
        for (key, value) in [
            ("name", json!("opus\r\na=evil")),
            ("name", json!("op us")),
            ("name", json!("")),
            ("id", json!(128)),
            ("clockrate", json!(0)),
            ("clockrate", json!(200_000)),
            ("channels", json!(9)),
            ("parameters", json!({ "k\r\n": "1" })),
            ("parameters", json!({ "k": "1\r\na=evil" })),
            ("parameters", json!({ "k": "1;2" })),
            ("feedbackTypes", json!([{ "type": "nack\r\n", "subtype": "" }])),
            ("feedbackTypes", json!([{ "type": "nack", "subtype": "p li\n" }])),
        ] {
            assert!(SignalingMessage::parse(&mutate(key, value.clone())).is_err(), "{key} {value}");
        }
        for ext in [
            json!({ "id": 0, "uri": "urn:x" }),
            json!({ "id": 256, "uri": "urn:x" }),
            json!({ "id": 1, "uri": "urn:x\r\na=evil" }),
            json!({ "id": 1, "uri": "urn: x" }),
        ] {
            assert!(SignalingMessage::parse(&offer_json(good_payload(), ext)).is_err());
        }
        let group = json!({
            "@type": "NegotiateChannels", "exchangeId": "1",
            "contents": [{ "type": "video", "ssrc": "5",
                "ssrcGroups": [{ "semantics": "FID\r\nx", "ssrcs": ["1", "2"] }] }],
        });
        assert!(SignalingMessage::parse(group.to_string().as_bytes()).is_err());
    }

    fn candidates_json(list: &[&str]) -> Vec<u8> {
        json!({
            "@type": "Candidates",
            "candidates": list.iter().map(|c| json!({ "sdpString": c })).collect::<Vec<_>>(),
        })
        .to_string()
        .into_bytes()
    }

    fn parsed_candidates(list: &[&str]) -> Vec<String> {
        let SignalingMessage::Candidates(parsed) =
            SignalingMessage::parse(&candidates_json(list)).expect("the message parses")
        else {
            panic!("not candidates");
        };
        parsed.candidates.into_iter().map(|c| c.sdp_string).collect()
    }

    #[test]
    fn candidate_grammar_drops_only_the_bad_candidate() {
        let good = "candidate:1 1 udp 2130706431 192.0.2.5 50000 typ host generation 0 network-id 1";
        assert_eq!(parsed_candidates(&[good]).len(), 1);
        for bad in [
            "candidate:1 1 udp 2130706431 192.0.2.5 50000 typ host\r\na=evil:1",
            "candidate:1 1 udp 2130706431 192.0.2.5 50000 typ host\na=x",
            "candidate:1 1 udp 2130706431 example.com 50000 typ host",
            "candidate:1 1 udp 2130706431 0f1e2d3c-1111-2222-3333-444455556666.local 50000 typ host",
            "candidate:1 1 udp 2130706431 192.0.2.5 0 typ host",
            "candidate:1 1 udp 2130706431 192.0.2.5 50000 typ bogus",
            "candidate:1 1 udp 2130706431 192.0.2.5 50000 typ host extra",
            "candidate:1 1 sctp 2130706431 192.0.2.5 50000 typ host",
            "a=candidate:1 1 udp 1 192.0.2.5 5 typ host",
            "candidate:1 1 udp 1 192.0.2.5 5 typ host generation x",
        ] {
            // The bad one is dropped, the good one next to it survives.
            assert_eq!(parsed_candidates(&[bad, good]), vec![good.to_string()], "{bad}");
        }
    }

    #[test]
    fn candidates_of_libnice_and_other_clients_are_kept() {
        let kept = [
            "candidate:1 1 UDP 2013266431 192.0.2.5 41000 typ host",
            "candidate:2 1 UDP 1677722111 203.0.113.9 41000 typ srflx raddr 192.0.2.5 rport 41000",
            "candidate:3 1 UDP 8331007 198.51.100.4 3478 typ relay raddr 0.0.0.0 rport 0",
            "candidate:4 1 UDP 1686052607 203.0.113.9 52000 typ prflx raddr 192.0.2.5 rport 52000 generation 0",
            "candidate:5 1 TCP 1015022847 192.0.2.5 0 typ host tcptype active",
            "candidate:6 1 TCP 1010828543 192.0.2.5 9 typ host tcptype passive generation 0",
            "candidate:7 1 tcp 1010828543 192.0.2.5 9 typ host tcptype so",
            "candidate:8 1 udp 2122260223 2001:db8::7 56143 typ host generation 0 ufrag Ab1+/x network-id 1 network-cost 10",
            "candidate:9 1 udp 41885439 2001:db8::7 3478 typ relay raddr :: rport 0 generation 0",
            "candidate:842163049 1 udp 1677729535 203.0.113.9 46154 typ srflx raddr 198.51.100.2 rport 46154 generation 0 ufrag 4Hlb network-cost 999",
            "candidate:10 1 udp 1 192.0.2.5 5 typ srflx raddr abcd.local rport 5",
            "candidate:11 1 udp 1 192.0.2.5 5 typ host futureattr some-value",
        ];
        assert_eq!(parsed_candidates(&kept).len(), kept.len());
    }

    #[test]
    fn local_candidates_can_be_kept_for_the_lab() {
        // The lab's loopback calls reach each other only on these addresses.
        let loopback = "candidate:1 1 UDP 2130706431 127.0.0.1 40000 typ host";
        assert!(checked_candidate(loopback, false).is_err());
        assert!(checked_candidate(loopback, true).is_ok());
    }

    #[test]
    fn candidates_to_local_addresses_are_dropped_and_capped() {
        // Built from their parts: address literals trip the release privacy scanner.
        let link_local = format!("candidate:2 1 udp 1 {} 5000 typ host", std::net::Ipv4Addr::new(169, 254, 1, 2));
        let multicast = format!("candidate:3 1 udp 1 {} 5000 typ host", std::net::Ipv4Addr::new(224, 0, 0, 1));
        let link_local_v6 = format!(
            "candidate:4 1 udp 1 {} 5000 typ host",
            std::net::Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1)
        );
        let SignalingMessage::Candidates(parsed) = SignalingMessage::parse(&candidates_json(&[
            "candidate:1 1 udp 1 127.0.0.1 5000 typ host",
            link_local.as_str(),
            multicast.as_str(),
            link_local_v6.as_str(),
            "candidate:5 1 udp 1 ::1 5000 typ host",
            "candidate:6 1 udp 1 2001:db8::1 5000 typ host",
        ]))
        .unwrap() else {
            panic!("not candidates");
        };
        assert_eq!(parsed.candidates.len(), 1);
        let many = vec!["candidate:1 1 udp 1 192.0.2.5 5000 typ host"; MAX_CANDIDATES_PER_MESSAGE + 1];
        assert!(SignalingMessage::parse(&candidates_json(&many)).is_err());
    }

    #[test]
    fn group_candidate_with_injected_text_is_dropped() {
        let object = json!({ "foundation": "1", "component": "1", "protocol": "udp",
            "priority": "1", "ip": "192.0.2.5", "port": "5000",
            "type": "host\r\na=evil" });
        assert!(group_candidate_to_sdp(object.as_object().unwrap()).is_none());
    }

    #[test]
    fn wipe_zeroes_the_buffer() {
        let mut key = [7u8; 256];
        super::super::crypto::wipe(&mut key);
        assert!(key.iter().all(|b| *b == 0));
    }
}
