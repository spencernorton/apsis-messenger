//! Telegram Mini Apps (Web Apps) support.
//!
//! Three layers, in order:
//! 1. Pure parsers ([`parse_mini_app_uri`], [`parse_bridge_message`]) that
//!    turn deep links and `TelegramWebviewProxy` JSON into typed values.
//! 2. Theme mapping from the live Norvi/Adwaita palette to the TDLib
//!    `ThemeParameters` object and the `theme_params` JSON a Mini App reads
//!    from `Telegram.WebApp.themeParams`.
//! 3. A native embedded [`webkit6::WebView`] window plus the high-level
//!    TDLib launch helpers for inline buttons, keyboard buttons, bot menu
//!    buttons and `t.me` deep links.
//!
//! Web App launch URLs returned by TDLib carry authentication data, so
//! nothing in this module ever logs a full URL, bridge payload or custom
//! method parameter.

use std::cell::Cell;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::gettext;
use glib::clone;
use gtk::gdk;
use gtk::gio;
use gtk::glib;
use webkit6::prelude::*;

use crate::i18n::gettext_f;
use crate::utils;

/// Reserved first path segments on `t.me` that are never a bot username.
const RESERVED_TME_PATHS: &[&str] = &[
    "addstickers",
    "addemoji",
    "addlist",
    "proxy",
    "socks",
    "joinchat",
    "c",
    "s",
    "share",
    "iv",
    "boost",
];

/// A parsed Mini App deep link (`tg://resolve?...` or `https://t.me/...`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedMiniAppLink {
    pub bot_username: String,
    pub app_short_name: Option<String>,
    pub start_param: String,
}

/// Parses a Mini App deep link, returning `None` for every other URI.
///
/// Accepted shapes:
/// - `tg://resolve?domain=<bot>&appname=<app>[&startapp=<param>]`
/// - `tg://resolve?domain=<bot>&startapp=<param>` (main Mini App)
/// - `https://t.me/<bot>/<app>[?startapp=<param>]` (also `http://`,
///   `telegram.me`, optional `www.`)
/// - `https://t.me/<bot>?startapp=<param>` (main Mini App)
///
/// A purely numeric second path segment is a message link
/// (`t.me/<channel>/<post>`), never a Mini App short name.
pub(crate) fn parse_mini_app_uri(uri: &str) -> Option<ParsedMiniAppLink> {
    let trimmed = uri.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_fragment = trimmed.split('#').next().unwrap_or("");
    let (head, query) = match without_fragment.split_once('?') {
        Some((head, query)) => (head, query),
        None => (without_fragment, ""),
    };
    let params = parse_query_params(query);
    let start_param = params.get("startapp").cloned();
    let head_lower = head.to_ascii_lowercase();

    // tg://resolve?domain=...&appname=...&startapp=...
    if let Some(rest) = head_lower
        .strip_prefix("tg://")
        .or_else(|| head_lower.strip_prefix("tg:"))
    {
        let action = rest.trim_start_matches('/').trim_end_matches('/');
        if action != "resolve" {
            return None;
        }
        let bot_username = params
            .get("domain")?
            .trim()
            .trim_start_matches('@')
            .to_string();
        if !is_valid_bot_username(&bot_username) {
            return None;
        }
        let app_short_name = params
            .get("appname")
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty());
        if app_short_name.is_none() && start_param.is_none() {
            return None;
        }
        if let Some(app) = &app_short_name {
            if !is_valid_app_short_name(app) {
                return None;
            }
        }
        return Some(ParsedMiniAppLink {
            bot_username,
            app_short_name,
            start_param: start_param.unwrap_or_default(),
        });
    }

    // https://t.me/<bot>[/<app>][?startapp=...]
    let after_scheme = head_lower
        .strip_prefix("https://")
        .or_else(|| head_lower.strip_prefix("http://"))?;
    let (host, _path_lower) = after_scheme.split_once('/')?;
    let host = host.strip_prefix("www.").unwrap_or(host);
    if !matches!(host, "t.me" | "telegram.me") {
        return None;
    }
    // Re-split the original head so username/app case is preserved.
    let original_after_scheme = head.split_once("://").map(|(_, rest)| rest)?;
    let (_, path) = original_after_scheme.split_once('/')?;
    let segments: Vec<String> = path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .map(percent_decode)
        .collect();
    if segments.is_empty() || segments.len() > 2 {
        return None;
    }
    let bot_username = segments[0].trim().trim_start_matches('@').to_string();
    if RESERVED_TME_PATHS.contains(&bot_username.to_ascii_lowercase().as_str()) {
        return None;
    }
    if !is_valid_bot_username(&bot_username) {
        return None;
    }
    let app_short_name = if segments.len() == 2 {
        let app = segments[1].trim().to_string();
        if !is_valid_app_short_name(&app) {
            return None;
        }
        Some(app)
    } else if start_param.is_some() {
        None
    } else {
        return None;
    };
    Some(ParsedMiniAppLink {
        bot_username,
        app_short_name,
        start_param: start_param.unwrap_or_default(),
    })
}

/// Bot usernames are at least 3 ASCII alphanumeric/underscore characters.
fn is_valid_bot_username(username: &str) -> bool {
    username.len() >= 3
        && username
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

/// Mini App short names are non-empty and never purely numeric (those are
/// message post ids in `t.me/<channel>/<post>` links).
fn is_valid_app_short_name(app: &str) -> bool {
    !app.is_empty()
        && app
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
        && !app.bytes().all(|byte| byte.is_ascii_digit())
}

fn parse_query_params(query: &str) -> HashMap<String, String> {
    let mut params = HashMap::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (raw_key, raw_value) = pair.split_once('=').unwrap_or((pair, ""));
        let key = percent_decode(raw_key).to_ascii_lowercase();
        if !key.is_empty() {
            params.insert(key, percent_decode(raw_value));
        }
    }
    params
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut decoded: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hi = hex_value(bytes[i + 1]);
                let lo = hex_value(bytes[i + 2]);
                if let (Some(hi), Some(lo)) = (hi, lo) {
                    decoded.push((hi << 4) | lo);
                    i += 3;
                } else {
                    decoded.push(bytes[i]);
                    i += 1;
                }
            }
            byte => {
                decoded.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

// Norvi theme -> TDLib ThemeParameters / WebApp theme_params JSON

/// Resolves an `accent-preset` GSettings value to a concrete `#rrggbb` hex.
/// `default`/unknown presets keep the cobalt fallback used by `crate::theme`.
fn accent_hex_for_preset(preset: &str, custom_color: &str) -> String {
    match preset {
        "norvi" => "#fd8024".to_string(),
        "sky" => "#2aabee".to_string(),
        "cobalt" => "#3584e4".to_string(),
        "emerald" => "#2ec27e".to_string(),
        "violet" => "#9141ac".to_string(),
        "rose" => "#e01b24".to_string(),
        "amber" => "#e5a50a".to_string(),
        "monochrome" => "#7a808e".to_string(),
        "custom" => {
            crate::theme::sanitize_hex_color(custom_color).unwrap_or_else(|| "#3584e4".to_string())
        }
        _ => "#3584e4".to_string(),
    }
}

/// The active accent as `#rrggbb`, read from GSettings.
fn current_accent_hex() -> String {
    let settings = gio::Settings::new(crate::config::APP_ID);
    let preset = if utils::has_setting_key(&settings, "accent-preset") {
        settings.string("accent-preset").to_string()
    } else {
        "default".to_string()
    };
    let custom = if utils::has_setting_key(&settings, "accent-custom-color") {
        settings.string("accent-custom-color").to_string()
    } else {
        String::new()
    };
    accent_hex_for_preset(&preset, &custom)
}

fn hex_to_rgb24(hex: &str) -> i32 {
    let Some(clean) = crate::theme::sanitize_hex_color(hex) else {
        return 0;
    };
    i32::from_str_radix(&clean[1..7], 16).unwrap_or(0)
}

fn rgb24_to_hex(value: i32) -> String {
    format!("#{:06x}", value & 0x00ff_ffff)
}

/// Builds TDLib `ThemeParameters` (RGB24 `0xRRGGBB` fields) for a palette.
fn theme_parameters_for(is_dark: bool, accent_hex: &str) -> tdlib::types::ThemeParameters {
    let accent = hex_to_rgb24(accent_hex);
    let button_text_color = hex_to_rgb24(crate::theme::accessible_fg_for(accent_hex));
    // Destructive text uses libadwaita's destructive colour for each scheme.
    let (background, secondary, text, hint, destructive) = if is_dark {
        (0x0024_2424, 0x0030_3030, 0x00ff_ffff, 0x009a_9a9a, 0x00ff_7b63)
    } else {
        (0x00ff_ffff, 0x00f1_f1f1, 0x0014_1418, 0x0070_7579, 0x00c0_1c28)
    };
    // Every field is sent; one left at 0 would paint that part of the Mini App black.
    tdlib::types::ThemeParameters {
        background_color: background,
        secondary_background_color: secondary,
        header_background_color: background,
        bottom_bar_background_color: secondary,
        section_background_color: background,
        section_separator_color: secondary,
        text_color: text,
        accent_text_color: accent,
        section_header_text_color: accent,
        subtitle_text_color: hint,
        destructive_text_color: destructive,
        hint_color: hint,
        link_color: accent,
        button_color: accent,
        button_text_color,
    }
}

/// Current `ThemeParameters` from the Adwaita color scheme + Norvi accent.
pub(crate) fn current_theme_parameters() -> tdlib::types::ThemeParameters {
    let is_dark = adw::StyleManager::default().is_dark();
    theme_parameters_for(is_dark, &current_accent_hex())
}

/// How TDLib should open a Mini App: current theme, full size.
fn open_parameters() -> tdlib::types::WebAppOpenParameters {
    // shortcut: `WebAppUrl.require_same_origin` is not enforced; the bridge takes events from
    // any page the web view loads, as before TDLib 1.8.66. Enforce it with a bridge origin check.
    tdlib::types::WebAppOpenParameters {
        theme: Some(current_theme_parameters()),
        application_name: "tdesktop".to_string(),
        mode: None,
    }
}

/// Serializes a palette as the `theme_params` JSON object Mini Apps read.
fn theme_params_json_for(is_dark: bool, accent_hex: &str) -> String {
    let theme = theme_parameters_for(is_dark, accent_hex);
    serde_json::json!({
        "bg_color": rgb24_to_hex(theme.background_color),
        "secondary_bg_color": rgb24_to_hex(theme.secondary_background_color),
        "text_color": rgb24_to_hex(theme.text_color),
        "hint_color": rgb24_to_hex(theme.hint_color),
        "link_color": rgb24_to_hex(theme.link_color),
        "button_color": rgb24_to_hex(theme.button_color),
        "button_text_color": rgb24_to_hex(theme.button_text_color),
    })
    .to_string()
}

/// Current `theme_params` JSON for `theme_changed` bridge events.
pub(crate) fn theme_params_json() -> String {
    let is_dark = adw::StyleManager::default().is_dark();
    theme_params_json_for(is_dark, &current_accent_hex())
}

/// Only `https://` URLs (plus loopback `http://` for local QA) may load in
/// the embedded Mini App web view. The URL is read by GLib's URI parser after
/// rejecting backslashes, control characters, whitespace and userinfo, so the
/// host judged here is the host the web view will contact.
pub(crate) fn is_allowed_webapp_url(url: &str) -> bool {
    let Some(parsed) = crate::proxy_bridge::strict_http_url(url.trim()) else {
        return false;
    };
    match parsed.scheme.as_str() {
        "https" => true,
        "http" => crate::proxy_bridge::is_loopback_host(&parsed.host),
        _ => false,
    }
}

/// Host part of a URL for display; never includes path/query credentials.
fn url_host_for_subtitle(url: &str) -> String {
    let Some(parsed) = crate::proxy_bridge::strict_http_url(url.trim()) else {
        return String::new();
    };
    match parsed.port {
        Some(port) => format!("{}:{port}", parsed.host),
        None => parsed.host,
    }
}

fn origin_of(url: &str) -> Option<String> {
    crate::proxy_bridge::strict_http_url(url).map(|parsed| parsed.origin())
}

/// `url` without its `#fragment`. Mini App launch data (`tgWebAppData`) travels in the
/// fragment, so it must not reach the clipboard or another browser.
pub(crate) fn url_without_fragment(url: &str) -> String {
    url.split('#').next().unwrap_or("").to_string()
}

/// What to do with a navigation the Mini App's web view asks permission for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NavVerdict {
    Allow,
    /// Cancel it here and open the link in the user's browser.
    OpenExternal,
    Block,
}

/// Decides a navigation to `uri`. Only `https` (or the Mini App's own loopback `http`
/// origin during local testing) is ever loaded. Same-origin navigation is allowed. A
/// link the user clicks, or a new window, that leads to another `https` site opens in the
/// browser instead; every other scheme is blocked. Other cross-origin loads (frames,
/// redirects) stay allowed here; the caller refuses the answer when it is the main frame
/// that goes to another origin.
pub(crate) fn navigation_verdict(
    uri: &str,
    app_origin: Option<&str>,
    new_window: bool,
    link_clicked: bool,
) -> NavVerdict {
    if uri == "about:blank" {
        return if new_window {
            NavVerdict::Block
        } else {
            NavVerdict::Allow
        };
    }
    let Some(parsed) = crate::proxy_bridge::strict_http_url(uri) else {
        return NavVerdict::Block;
    };
    let same_origin = app_origin.is_some_and(|o| o == parsed.origin());
    if parsed.scheme == "http" && !same_origin {
        return NavVerdict::Block;
    }
    if same_origin && !new_window {
        return NavVerdict::Allow;
    }
    if new_window || link_clicked {
        return NavVerdict::OpenExternal;
    }
    NavVerdict::Allow
}

/// Minimum gap between links a Mini App may open outside the window. WebKit does not say
/// whether a script message came from a user gesture, so opening is rate-limited instead.
const LINK_OPEN_MIN_GAP: std::time::Duration = std::time::Duration::from_millis(1500);

#[derive(Default)]
struct LinkLimiter {
    last: Cell<Option<std::time::Instant>>,
}

impl LinkLimiter {
    fn allow_at(&self, now: std::time::Instant) -> bool {
        if self
            .last
            .get()
            .is_some_and(|t| now.saturating_duration_since(t) < LINK_OPEN_MIN_GAP)
        {
            return false;
        }
        self.last.set(Some(now));
        true
    }
}

// TelegramWebviewProxy bridge events

/// One typed `TelegramWebviewProxy.postEvent(...)` message from a Mini App.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WebAppBridgeEvent {
    Ready,
    Close,
    Expand,
    DataSend(String),
    SetupMainButton {
        is_visible: bool,
        is_active: bool,
        text: String,
        color: Option<String>,
        text_color: Option<String>,
    },
    SetupBackButton {
        is_visible: bool,
    },
    OpenLink {
        url: String,
    },
    OpenTgLink {
        path_full: String,
    },
    RequestTheme,
    RequestViewport,
    InvokeCustomMethod {
        req_id: String,
        method: String,
        params: String,
    },
    OpenPopup {
        title: String,
        message: String,
        buttons: Vec<PopupButton>,
    },
    SetupClosingBehavior {
        need_confirmation: bool,
    },
    /// A request this client cannot or does not fulfil, answered with the event the
    /// Mini App waits for (a refusal, "cancelled", "unavailable").
    AutoReply {
        reply_event: &'static str,
        reply_data: String,
    },
    Unknown(String),
}

/// One button of `web_app_open_popup`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PopupButton {
    pub id: String,
    /// `default`, `ok`, `close`, `cancel` or `destructive`.
    pub kind: String,
    pub text: String,
}

/// The reply for the requests this client does not support, from the public Mini Apps event
/// names: the answer a Mini App is waiting for is a refusal, so none of them hangs.
fn auto_reply_for(event_type: &str, data: &serde_json::Value) -> Option<(&'static str, String)> {
    let req_id = data_scalar_field(data, "req_id");
    let failed = |event: &'static str| Some((event, "{\"error\":\"UNSUPPORTED\"}".to_string()));
    let status = |event: &'static str, value: &str| {
        Some((event, serde_json::json!({ "status": value }).to_string()))
    };
    let storage_failed = |event: &'static str| {
        Some((
            event,
            serde_json::json!({ "req_id": req_id, "error": "UNSUPPORTED" }).to_string(),
        ))
    };
    match event_type {
        "web_app_open_invoice" => Some((
            "invoice_closed",
            serde_json::json!({
                "slug": data_str_field(data, "slug").unwrap_or_default(),
                "status": "failed",
            })
            .to_string(),
        )),
        "web_app_request_phone" => status("phone_requested", "cancelled"),
        "web_app_request_write_access" => status("write_access_requested", "cancelled"),
        "web_app_read_text_from_clipboard" => Some((
            "clipboard_text_received",
            serde_json::json!({ "req_id": req_id, "data": null }).to_string(),
        )),
        "web_app_biometry_get_info" | "web_app_biometry_request_access" => Some((
            "biometry_info_received",
            "{\"available\":false}".to_string(),
        )),
        "web_app_biometry_request_auth" => status("biometry_auth_requested", "failed"),
        "web_app_biometry_update_token" => status("biometry_token_updated", "failed"),
        "web_app_scan_qr_popup" => Some(("scan_qr_popup_closed", "{}".to_string())),
        "web_app_request_fullscreen" => failed("fullscreen_failed"),
        "web_app_check_home_screen" => status("home_screen_checked", "unsupported"),
        "web_app_add_to_home_screen" => failed("home_screen_failed"),
        "web_app_request_file_download" => status("file_download_requested", "cancelled"),
        "web_app_set_emoji_status" => failed("emoji_status_failed"),
        "web_app_request_emoji_status_access" => {
            status("emoji_status_access_requested", "cancelled")
        }
        "web_app_send_prepared_message" => failed("prepared_message_failed"),
        "web_app_check_location" => Some(("location_checked", "{\"available\":false}".to_string())),
        "web_app_request_location" => Some(("location_requested", "{\"available\":false}".to_string())),
        "web_app_start_accelerometer" => failed("accelerometer_failed"),
        "web_app_start_gyroscope" => failed("gyroscope_failed"),
        "web_app_start_device_orientation" => failed("device_orientation_failed"),
        "web_app_request_safe_area" => Some((
            "safe_area_changed",
            "{\"left\":0,\"top\":0,\"right\":0,\"bottom\":0}".to_string(),
        )),
        "web_app_request_content_safe_area" => Some((
            "content_safe_area_changed",
            "{\"left\":0,\"top\":0,\"right\":0,\"bottom\":0}".to_string(),
        )),
        "web_app_device_storage_save_key"
        | "web_app_device_storage_get_key"
        | "web_app_device_storage_clear" => storage_failed("device_storage_failed"),
        "web_app_secure_storage_save_key"
        | "web_app_secure_storage_get_key"
        | "web_app_secure_storage_restore_key"
        | "web_app_secure_storage_clear" => storage_failed("secure_storage_failed"),
        _ => None,
    }
}

/// Parses one bridge message `{ "eventType": "...", "eventData": ... }`.
/// `eventData` may be a JSON string, a JSON object, or null.
pub(crate) fn parse_bridge_message(raw: &str) -> Option<WebAppBridgeEvent> {
    let root: serde_json::Value = serde_json::from_str(raw.trim()).ok()?;
    let object = root.as_object()?;
    let event_type = object.get("eventType")?.as_str()?.trim().to_string();
    if event_type.is_empty() {
        return None;
    }
    let data = normalized_event_data(object.get("eventData"));

    Some(match event_type.as_str() {
        "web_app_ready" | "ready" => WebAppBridgeEvent::Ready,
        "web_app_close" | "close" => WebAppBridgeEvent::Close,
        "web_app_expand" | "expand" => WebAppBridgeEvent::Expand,
        "web_app_data_send" | "web_app_send_data" | "data_send" => {
            WebAppBridgeEvent::DataSend(data_string_field(&data, "data"))
        }
        "web_app_setup_main_button" | "setup_main_button" => WebAppBridgeEvent::SetupMainButton {
            is_visible: data_bool_field(&data, "is_visible").unwrap_or(false),
            is_active: data_bool_field(&data, "is_active").unwrap_or(true),
            text: data_str_field(&data, "text").unwrap_or_default(),
            color: data_str_field(&data, "color").filter(|value| !value.is_empty()),
            text_color: data_str_field(&data, "text_color").filter(|value| !value.is_empty()),
        },
        "web_app_setup_back_button" | "setup_back_button" => WebAppBridgeEvent::SetupBackButton {
            is_visible: data_bool_field(&data, "is_visible").unwrap_or(false),
        },
        "web_app_open_link" | "open_link" => WebAppBridgeEvent::OpenLink {
            url: data_string_field(&data, "url"),
        },
        "web_app_open_tg_link" | "open_tg_link" => WebAppBridgeEvent::OpenTgLink {
            path_full: data_string_field(&data, "path_full"),
        },
        "web_app_request_theme" | "request_theme" => WebAppBridgeEvent::RequestTheme,
        "web_app_request_viewport" | "request_viewport" => WebAppBridgeEvent::RequestViewport,
        "web_app_invoke_custom_method" | "invoke_custom_method" => {
            WebAppBridgeEvent::InvokeCustomMethod {
                req_id: data_scalar_field(&data, "req_id"),
                method: data_str_field(&data, "method").unwrap_or_default(),
                params: data_json_field(&data, "params"),
            }
        }
        "web_app_open_popup" | "open_popup" => WebAppBridgeEvent::OpenPopup {
            title: data_str_field(&data, "title").unwrap_or_default(),
            message: data_str_field(&data, "message").unwrap_or_default(),
            buttons: data
                .get("buttons")
                .and_then(serde_json::Value::as_array)
                .map(|list| {
                    list.iter()
                        .take(8)
                        .map(|b| PopupButton {
                            id: data_scalar_field(b, "id"),
                            kind: data_str_field(b, "type").unwrap_or_else(|| "default".into()),
                            text: data_str_field(b, "text").unwrap_or_default(),
                        })
                        .collect()
                })
                .unwrap_or_default(),
        },
        "web_app_setup_closing_behavior" | "setup_closing_behavior" => {
            WebAppBridgeEvent::SetupClosingBehavior {
                need_confirmation: data_bool_field(&data, "need_confirmation").unwrap_or(false),
            }
        }
        other => match auto_reply_for(other, &data) {
            Some((reply_event, reply_data)) => WebAppBridgeEvent::AutoReply {
                reply_event,
                reply_data,
            },
            None => WebAppBridgeEvent::Unknown(event_type),
        },
    })
}

/// Unwraps a stringified-JSON `eventData` into a real JSON value.
fn normalized_event_data(raw: Option<&serde_json::Value>) -> serde_json::Value {
    match raw {
        Some(serde_json::Value::String(text)) => {
            if text.trim().is_empty() {
                serde_json::Value::Null
            } else if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(text) {
                if parsed.is_object() || parsed.is_array() {
                    parsed
                } else {
                    serde_json::Value::String(text.clone())
                }
            } else {
                serde_json::Value::String(text.clone())
            }
        }
        Some(value) => value.clone(),
        None => serde_json::Value::Null,
    }
}

fn data_str_field(data: &serde_json::Value, key: &str) -> Option<String> {
    data.get(key)?.as_str().map(str::to_string)
}

/// A field that Mini Apps may send either as `{"key": "v"}` or as the whole
/// `eventData` string itself.
fn data_string_field(data: &serde_json::Value, key: &str) -> String {
    if let Some(text) = data_str_field(data, key) {
        return text;
    }
    match data {
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn data_bool_field(data: &serde_json::Value, key: &str) -> Option<bool> {
    match data.get(key)? {
        serde_json::Value::Bool(flag) => Some(*flag),
        serde_json::Value::String(text) => match text.trim().to_ascii_lowercase().as_str() {
            "true" | "1" => Some(true),
            "false" | "0" => Some(false),
            _ => None,
        },
        serde_json::Value::Number(number) => number.as_i64().map(|value| value != 0),
        _ => None,
    }
}

/// A scalar (`req_id`) that may arrive as a JSON string or number.
fn data_scalar_field(data: &serde_json::Value, key: &str) -> String {
    match data.get(key) {
        Some(serde_json::Value::String(text)) => text.clone(),
        Some(serde_json::Value::Number(number)) => number.to_string(),
        _ => String::new(),
    }
}

/// A field serialized back to a JSON string (`params` for custom methods).
fn data_json_field(data: &serde_json::Value, key: &str) -> String {
    match data.get(key) {
        Some(serde_json::Value::String(text)) => text.clone(),
        Some(value) if !value.is_null() => value.to_string(),
        _ => String::new(),
    }
}

// Native embedded Mini App window

/// Name of the isolated script world that owns the native message handler. Page scripts
/// (main world, any frame) cannot see `webkit.messageHandlers` there.
const BRIDGE_WORLD: &str = "apsis-bridge";

/// Injected at document start in the top frame only (main world): gives
/// `telegram-web-app.js` its `TelegramWebviewProxy` and hands each event to the isolated
/// relay below as a DOM event on the top document, which other frames cannot reach
/// across origins.
const BRIDGE_JS: &str = r#"
if (window === window.top) {
window.TelegramWebviewProxy = { postEvent(eventType, eventData) { try { document.dispatchEvent(new CustomEvent("apsis-tg-post", { detail: JSON.stringify({ eventType: String(eventType || ""), eventData: eventData ?? "" }) })); } catch (e) {} } };
window.Telegram = window.Telegram || {}; window.Telegram.WebView = window.Telegram.WebView || { receiveEvent(type, data) { window.dispatchEvent(new CustomEvent("tg:receiveEvent", { detail: { type, data } })); } };
}
"#;

/// Runs in the isolated world (top frame only): forwards the DOM event to the native handler.
const BRIDGE_RELAY_JS: &str = r#"
if (window === window.top) {
document.addEventListener("apsis-tg-post", function (e) { try { window.webkit.messageHandlers.telegramProxy.postMessage(String(e.detail)); } catch (_) {} }, true);
}
"#;

fn eval_js(web_view: &webkit6::WebView, script: &str) {
    web_view.evaluate_javascript(script, None, None, None::<&gio::Cancellable>, |_| {});
}

/// The WebKit settings every Mini App view gets (`--sandbox-probe` uses them too).
pub(crate) fn apply_web_view_settings(web_view: &webkit6::WebView) {
    if let Some(settings) = webkit6::prelude::WebViewExt::settings(web_view) {
        settings.set_enable_javascript(true);
        settings.set_allow_file_access_from_file_urls(false);
        settings.set_allow_universal_access_from_file_urls(false);
        // Pinned rather than left to WebKit's defaults: WebRTC would let a page find the
        // user's address around the proxy, and nothing here may open windows, modal
        // dialogs or the inspector.
        settings.set_enable_webrtc(false);
        settings.set_enable_media_stream(false);
        settings.set_javascript_can_open_windows_automatically(false);
        settings.set_allow_modal_dialogs(false);
        settings.set_enable_developer_extras(false);
    }
}

/// Builds a `Telegram.WebView.receiveEvent(type, data)` call. `data_json`
/// must be JSON; anything else degrades to an empty object.
fn js_receive_event(event_type: &str, data_json: &str) -> String {
    let event_json = serde_json::to_string(event_type).unwrap_or_else(|_| "\"\"".to_string());
    let data_json = if serde_json::from_str::<serde_json::Value>(data_json).is_ok() {
        data_json
    } else {
        "{}"
    };
    format!(
        "window.Telegram && window.Telegram.WebView && \
         window.Telegram.WebView.receiveEvent({event_json}, {data_json});"
    )
}

fn push_theme_changed(web_view: &webkit6::WebView) {
    let data = format!("{{\"theme_params\":{}}}", theme_params_json());
    eval_js(web_view, &js_receive_event("theme_changed", &data));
}

fn push_viewport_changed(web_view: &webkit6::WebView, width: i32, height: i32, is_expanded: bool) {
    let data = serde_json::json!({
        "width": width,
        "height": height,
        "is_expanded": is_expanded,
        "is_state_stable": true,
    })
    .to_string();
    eval_js(web_view, &js_receive_event("viewport_changed", &data));
}

fn add_mini_app_toast(overlay: &adw::ToastOverlay, title: &str) -> adw::Toast {
    let toast = utils::toast(title);
    toast.set_timeout(3);
    overlay.add_toast(toast.clone());
    toast
}

/// Applies validated Mini App main-button colors; invalid CSS colors from
/// the page are dropped instead of reaching the stylesheet.
fn style_main_button(provider: &gtk::CssProvider, color: Option<&str>, text_color: Option<&str>) {
    let mut rules = String::new();
    if let Some(background) = color.and_then(crate::theme::sanitize_hex_color) {
        rules.push_str(&format!("background-color: {background}; "));
    }
    if let Some(foreground) = text_color.and_then(crate::theme::sanitize_hex_color) {
        rules.push_str(&format!("color: {foreground}; "));
    }
    let css = format!("button.mini-app-main-button {{ {rules}}}");
    provider.load_from_bytes(&glib::Bytes::from_owned(css.into_bytes()));
}

/// Presents the embedded Mini App window and returns it.
///
/// `launch_id` (0 when unknown) is closed via `closeWebApp` on window
/// close; `button_text` is the keyboard/inline button label used for
/// `sendWebAppData`; `on_event`, when set, observes every bridge event in
/// addition to the built-in handling (QA sandbox).
#[allow(clippy::too_many_arguments)]
#[allow(deprecated)] // per-widget StyleContext provider for main-button colors
pub(crate) fn present_mini_app_window(
    parent: Option<&gtk::Window>,
    title: &str,
    subtitle: &str,
    url: &str,
    launch_id: i64,
    bot_user_id: i64,
    button_text: &str,
    client_id: i32,
    on_event: Option<Rc<dyn Fn(WebAppBridgeEvent)>>,
) -> adw::Window {
    let display_title = if title.trim().is_empty() {
        gettext("Mini App")
    } else {
        title.trim().to_string()
    };
    let display_subtitle = if subtitle.trim().is_empty() {
        url_host_for_subtitle(url)
    } else {
        subtitle.trim().to_string()
    };
    let initial_url = url.to_string();
    let button_text_owned = button_text.to_string();

    let win = adw::Window::builder()
        .title(display_title.clone())
        .default_width(440)
        .default_height(680)
        .build();
    if let Some(parent) = parent {
        win.set_transient_for(Some(parent));
    }

    // Web view + bridge script.
    let ucm = webkit6::UserContentManager::new();
    ucm.add_script(&webkit6::UserScript::new(
        BRIDGE_JS,
        webkit6::UserContentInjectedFrames::TopFrame,
        webkit6::UserScriptInjectionTime::Start,
        &[],
        &[],
    ));
    ucm.add_script(&webkit6::UserScript::for_world(
        BRIDGE_RELAY_JS,
        webkit6::UserContentInjectedFrames::TopFrame,
        webkit6::UserScriptInjectionTime::Start,
        BRIDGE_WORLD,
        &[],
        &[],
    ));
    ucm.register_script_message_handler("telegramProxy", Some(BRIDGE_WORLD));

    let net_session = webkit6::NetworkSession::new_ephemeral();
    // Downloads are never started from a Mini App.
    net_session.connect_download_started(|_, download| download.cancel());
    let proxy_applied = crate::proxy_bridge::apply_webkit_proxy_to_session(&net_session, &initial_url);

    let web_view = webkit6::WebView::builder()
        .network_session(&net_session)
        .user_content_manager(&ucm)
        .hexpand(true)
        .vexpand(true)
        .build();
    apply_web_view_settings(&web_view);
    // Hidden by the lock, the page runs on; it must not be heard.
    web_view.connect_map(|page| page.set_is_muted(false));
    web_view.connect_unmap(|page| page.set_is_muted(true));

    // Header bar.
    let header = adw::HeaderBar::new();
    let back_button = gtk::Button::builder()
        .icon_name("go-previous-symbolic")
        .tooltip_text(gettext("Back"))
        .visible(false)
        .build();
    header.pack_start(&back_button);
    let window_title = adw::WindowTitle::new(&display_title, &display_subtitle);
    header.set_title_widget(Some(&window_title));
    let reload_button = gtk::Button::builder()
        .icon_name("view-refresh-symbolic")
        .tooltip_text(gettext("Reload"))
        .build();
    header.pack_end(&reload_button);
    let expand_button = gtk::Button::builder()
        .icon_name("view-fullscreen-symbolic")
        .tooltip_text(gettext("Expand"))
        .build();
    header.pack_end(&expand_button);

    let more_button = gtk::MenuButton::builder()
        .icon_name("open-menu-symbolic")
        .tooltip_text(gettext("More"))
        .build();
    let more_popover = gtk::Popover::new();
    let more_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(4)
        .margin_top(8)
        .margin_bottom(8)
        .margin_start(8)
        .margin_end(8)
        .build();
    let open_external_button = gtk::Button::builder()
        .child(
            &adw::ButtonContent::builder()
                .icon_name("adw-external-link-symbolic")
                .label(gettext("Open in External Browser"))
                .build(),
        )
        .build();
    open_external_button.add_css_class("flat");
    let copy_url_button = gtk::Button::builder()
        .child(
            &adw::ButtonContent::builder()
                .icon_name("edit-copy-symbolic")
                .label(gettext("Copy URL"))
                .build(),
        )
        .build();
    copy_url_button.add_css_class("flat");
    more_box.append(&open_external_button);
    more_box.append(&copy_url_button);
    more_popover.set_child(Some(&more_box));
    more_button.set_popover(Some(&more_popover));
    header.pack_end(&more_button);

    // Dynamic main-button bar (hidden until the Mini App shows it).
    let main_button_label = gtk::Label::builder()
        .label("")
        .halign(gtk::Align::Center)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .margin_top(2)
        .margin_bottom(2)
        .build();
    main_button_label.add_css_class("heading");
    let main_button = gtk::Button::builder()
        .child(&main_button_label)
        .hexpand(true)
        .build();
    main_button.add_css_class("suggested-action");
    main_button.add_css_class("mini-app-main-button");
    let main_button_provider = gtk::CssProvider::new();
    main_button.style_context().add_provider(
        &main_button_provider,
        gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
    );
    let main_button_bar = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .margin_top(8)
        .margin_bottom(8)
        .margin_start(12)
        .margin_end(12)
        .visible(false)
        .build();
    main_button_bar.append(&main_button);

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&web_view));
    toolbar.add_bottom_bar(&main_button_bar);
    let toast_overlay = adw::ToastOverlay::new();
    toast_overlay.set_child(Some(&toolbar));
    win.set_content(Some(&toast_overlay));

    let window_state = wire_mini_app_window(
        &win,
        &web_view,
        &ucm,
        &toast_overlay,
        MiniAppControls {
            window_title,
            back_button,
            reload_button,
            expand_button,
            more_popover,
            open_external_button,
            copy_url_button,
            main_button_bar,
            main_button,
            main_button_label,
            main_button_provider,
        },
        &initial_url,
        launch_id,
        bot_user_id,
        &button_text_owned,
        client_id,
        on_event,
    );

    // The route can change while the window is open (another proxy, Tor, Never connect
    // directly): a session keeps its old connections, so the window is re-pointed at the new
    // route and closed rather than left on the one it opened with.
    // Turning Never connect directly on counts as a route change even when the decision
    // value stays the same (a consented direct session sits behind an unchanged
    // Telegram-only decision).
    let route_of = |url: &str| {
        (
            crate::proxy_bridge::egress_decision_for_url(url, false),
            crate::proxy_bridge::is_kill_switch_enabled(),
        )
    };
    let baseline = route_of(&initial_url);
    let watcher = crate::connection::subscribe(clone!(#[weak] win, #[weak] web_view, #[strong] net_session, #[strong] initial_url, #[strong] window_state, move |_| {
            // Not known for a moment while another account comes on screen.
            if crate::proxy_bridge::web_route_known() && route_of(&initial_url) != baseline {
                let _ = crate::proxy_bridge::apply_webkit_proxy_to_session(&net_session, &initial_url);
                log::info!("Closing a Mini App: the connection route changed");
                shut_down_mini_app_now(&win, &web_view, &window_state);
            }
        }
    ));
    win.connect_destroy(move |_| crate::connection::unsubscribe(watcher));

    match proxy_applied {
        Ok(_) => load_mini_app(&web_view, &toast_overlay, &initial_url),
        Err(crate::proxy_bridge::WebkitRouteRefusal::TelegramOnlyProxy(reason))
            if !crate::proxy_bridge::is_kill_switch_enabled() =>
        {
            // MTProto and web proxies cannot carry web content. Going direct needs an
            // explicit yes for this window.
            utils::spawn(clone!(#[weak] win, #[weak] web_view, #[weak] toast_overlay, #[strong] net_session, #[strong] initial_url, async move {
                    let dialog = adw::MessageDialog::new(
                        Some(&win),
                        Some(&gettext("Open this Mini App without your proxy?")),
                        Some(&gettext_f(
                            "{reason}. This Mini App can only open with a direct connection, which shows your address to its server.",
                            &[("reason", &reason)],
                        )),
                    );
                    dialog.add_responses(&[
                        ("cancel", &gettext("_Cancel")),
                        ("direct", &gettext("Open _Directly")),
                    ]);
                    dialog.set_default_response(Some("cancel"));
                    dialog.set_close_response("cancel");
                    if dialog.choose_future().await == "direct"
                        && crate::proxy_bridge::apply_webkit_proxy_to_session_with(
                            &net_session,
                            &initial_url,
                            true,
                        )
                        .is_ok()
                    {
                        load_mini_app(&web_view, &toast_overlay, &initial_url);
                    } else {
                        win.close();
                    }
                }
            ));
        }
        Err(reason) => {
            log::warn!("Mini App not opened: {}", reason.message());
            add_mini_app_toast(&toast_overlay, reason.message());
        }
    }
    win.present();
    win
}

fn load_mini_app(web_view: &webkit6::WebView, toast_overlay: &adw::ToastOverlay, url: &str) {
    if is_allowed_webapp_url(url) {
        web_view.load_uri(url);
    } else {
        log::warn!("Refused to load a non-HTTPS Mini App URL");
        add_mini_app_toast(toast_overlay, &gettext("Blocked an insecure Mini App URL"));
    }
}

struct MiniAppControls {
    window_title: adw::WindowTitle,
    back_button: gtk::Button,
    reload_button: gtk::Button,
    expand_button: gtk::Button,
    more_popover: gtk::Popover,
    open_external_button: gtk::Button,
    copy_url_button: gtk::Button,
    main_button_bar: gtk::Box,
    main_button: gtk::Button,
    main_button_label: gtk::Label,
    main_button_provider: gtk::CssProvider,
}

#[allow(clippy::too_many_arguments)]
fn wire_mini_app_window(
    win: &adw::Window,
    web_view: &webkit6::WebView,
    ucm: &webkit6::UserContentManager,
    toast_overlay: &adw::ToastOverlay,
    controls: MiniAppControls,
    initial_url: &str,
    launch_id: i64,
    bot_user_id: i64,
    button_text: &str,
    client_id: i32,
    on_event: Option<Rc<dyn Fn(WebAppBridgeEvent)>>,
) -> Rc<MiniAppState> {
    let MiniAppControls {
        window_title,
        back_button,
        reload_button,
        expand_button,
        more_popover,
        open_external_button,
        copy_url_button,
        main_button_bar,
        main_button,
        main_button_label,
        main_button_provider,
    } = controls;
    let expanded: Rc<Cell<bool>> = Rc::new(Cell::new(false));
    let initial_url = initial_url.to_string();
    let button_text_owned = button_text.to_string();
    // The page's own origin: navigation is held to it and only its messages are accepted.
    let state = Rc::new(MiniAppState {
        origin: RefCell::new(origin_of(&initial_url)),
        ..Default::default()
    });
    // Clicks, taps and key presses in the page, so links it opens right after one count as
    // the user's (observed in the capture phase; nothing is consumed).
    let input = gtk::EventControllerLegacy::new();
    input.set_propagation_phase(gtk::PropagationPhase::Capture);
    input.connect_event(clone!(#[weak] state, #[upgrade_or] glib::Propagation::Proceed, move |_, event| {
        if matches!(
            event.event_type(),
            gdk::EventType::ButtonPress | gdk::EventType::KeyPress | gdk::EventType::TouchBegin
        ) {
            state.last_input.set(Some(std::time::Instant::now()));
        }
        glib::Propagation::Proceed
    }));
    web_view.add_controller(input);

    // Navigation policy: https only, the app's own origin in the window, other https links
    // in the user's browser, nothing else.
    web_view.connect_decide_policy(clone!(#[weak] win, #[weak] toast_overlay, #[weak] window_title, #[strong] state, #[upgrade_or] false, move |_, decision, kind| {
            use webkit6::PolicyDecisionType as Kind;
            match kind {
                Kind::NavigationAction | Kind::NewWindowAction => {
                    let new_window = kind == Kind::NewWindowAction;
                    let nav = decision.downcast_ref::<webkit6::NavigationPolicyDecision>();
                    let Some(mut action) = nav.and_then(|n| n.navigation_action()) else {
                        decision.ignore();
                        return true;
                    };
                    let uri = action
                        .request()
                        .and_then(|r| r.uri())
                        .map(|u| u.to_string())
                        .unwrap_or_default();
                    let link_clicked =
                        action.navigation_type() == webkit6::NavigationType::LinkClicked;
                    match navigation_verdict(&uri, state.origin.borrow().as_deref(), new_window, link_clicked) {
                        NavVerdict::Allow => decision.use_(),
                        NavVerdict::OpenExternal => {
                            decision.ignore();
                            // Same rule as links the page asks to open: the browser bypasses
                            // the app's proxy or Tor, so it is confirmed when that matters.
                            if !state.link_prompt_open.get()
                                && state.limiter.allow_at(std::time::Instant::now())
                            {
                                open_page_requested_link(&win, &state, &uri);
                            }
                        }
                        NavVerdict::Block => {
                            decision.ignore();
                            state.notice(&toast_overlay, &gettext("Blocked a link in the Mini App"));
                        }
                    }
                    true
                }
                Kind::Response => {
                    let Some(response) = decision.downcast_ref::<webkit6::ResponsePolicyDecision>()
                    else {
                        return false;
                    };
                    // Anything the view cannot display would be a download.
                    if !response.is_mime_type_supported() {
                        decision.ignore();
                        return true;
                    }
                    // The main frame stays on the app's origin even when a script or redirect
                    // tries to leave: the page on screen keeps running. The first page decides
                    // that origin, because the start address may forward to the app's real one.
                    if response.is_main_frame_main_resource() {
                        let uri = response.response().and_then(|r| r.uri()).unwrap_or_default();
                        let origin = origin_of(&uri);
                        if !state.started.replace(true) {
                            if origin != *state.origin.borrow() {
                                window_title.set_subtitle(&url_host_for_subtitle(&uri));
                            }
                            state.origin.replace(origin);
                        } else if origin != *state.origin.borrow() {
                            decision.ignore();
                            state.notice(
                                &toast_overlay,
                                &gettext("The Mini App tried to open another site"),
                            );
                            return true;
                        }
                    }
                    false
                }
                _ => {
                    decision.ignore();
                    true
                }
            }
        }
    ));
    // No camera, microphone, location, notifications or any other permission.
    web_view.connect_permission_request(|_, request| {
        request.deny();
        true
    });

    back_button.connect_clicked(clone!(#[weak] web_view, move |_| {
            eval_js(&web_view, &js_receive_event("back_button_pressed", "{}"));
        }
    ));
    reload_button.connect_clicked(clone!(#[weak] web_view, move |_| {
            web_view.reload();
        }
    ));
    expand_button.connect_clicked(clone!(#[weak] win, #[weak] web_view, #[strong] expanded, move |button| {
            let next_expanded = !expanded.get();
            expanded.set(next_expanded);
            let (width, height) = if next_expanded { (760, 760) } else { (440, 680) };
            win.set_default_size(width, height);
            button.set_tooltip_text(Some(&if next_expanded {
                gettext("Compact")
            } else {
                gettext("Expand")
            }));
            push_viewport_changed(&web_view, width, height, next_expanded);
        }
    ));
    open_external_button.connect_clicked(clone!(#[weak] win, #[weak] web_view, #[weak(rename_to = popover)] more_popover, #[strong] initial_url, move |_| {
            popover.popdown();
            let current = web_view
                .uri()
                .map(|uri| uri.to_string())
                .filter(|uri| !uri.is_empty())
                .unwrap_or_else(|| initial_url.clone());
            // The fragment carries the Mini App's signed launch data: never hand it on.
            open_external_link(&win, &url_without_fragment(&current));
        }
    ));
    copy_url_button.connect_clicked(clone!(#[weak] win, #[weak] web_view, #[weak] toast_overlay, #[weak(rename_to = popover)] more_popover, #[strong] initial_url, move |_| {
            popover.popdown();
            let current = web_view
                .uri()
                .map(|uri| uri.to_string())
                .filter(|uri| !uri.is_empty())
                .unwrap_or_else(|| initial_url.clone());
            win.clipboard().set_text(&url_without_fragment(&current));
            add_mini_app_toast(&toast_overlay, &gettext("URL copied"));
        }
    ));
    main_button.connect_clicked(clone!(#[weak] web_view, move |_| {
            eval_js(&web_view, &js_receive_event("main_button_pressed", "{}"));
        }
    ));

    // Close the TDLib launch session when the window goes away; ask first when the
    // Mini App asked for a confirmation (`web_app_setup_closing_behavior`).
    win.connect_close_request(clone!(#[strong] state, move |window| {
        if state.confirm_close.get() && !state.force_close.get() {
            if !state.close_prompt_open.replace(true) {
                let window = window.clone();
                let state = state.clone();
                utils::spawn(async move {
                    let dialog = adw::MessageDialog::new(
                        Some(&window),
                        Some(&gettext("Close this Mini App?")),
                        Some(&gettext("Changes you made may not be saved.")),
                    );
                    dialog.add_responses(&[
                        ("stay", &gettext("_Stay")),
                        ("close", &gettext("_Close")),
                    ]);
                    dialog.set_response_appearance("close", adw::ResponseAppearance::Destructive);
                    dialog.set_default_response(Some("stay"));
                    dialog.set_close_response("stay");
                    let answer = dialog.choose_future().await;
                    state.close_prompt_open.set(false);
                    if answer == "close" {
                        state.force_close.set(true);
                        window.close();
                    }
                });
            }
            return glib::Propagation::Stop;
        }
        if launch_id != 0 {
            utils::spawn(async move {
                if let Err(e) = tdlib::functions::close_web_app(launch_id, client_id).await {
                    log::debug!("closeWebApp failed: {}", e.message);
                }
            });
        }
        glib::Propagation::Proceed
    }));

    ucm.connect_script_message_received(
        Some("telegramProxy"),
        clone!(#[weak] win, #[weak] web_view, #[weak] toast_overlay, #[weak] back_button, #[weak] main_button_bar, #[weak] main_button, #[weak] main_button_label, #[strong] main_button_provider, #[strong] expanded, #[strong] button_text_owned, #[strong] on_event, #[strong] state, move |_, value| {
                // Only the app's own page may talk to the bridge: the handler lives in an
                // isolated world of the top frame, and the page it came from must still be on
                // the app's origin.
                let on_origin = web_view.uri().and_then(|uri| origin_of(&uri));
                if on_origin.is_none() || on_origin != *state.origin.borrow() {
                    log::debug!("Dropped a Mini App bridge message from another origin");
                    return;
                }
                let raw = if value.is_string() {
                    value.to_str().to_string()
                } else {
                    value
                        .to_json(0)
                        .map(|text| text.to_string())
                        .unwrap_or_default()
                };
                let Some(event) = parse_bridge_message(&raw) else {
                    return;
                };
                if let Some(callback) = &on_event {
                    callback(event.clone());
                }
                handle_bridge_event(
                    &win,
                    &web_view,
                    &toast_overlay,
                    &back_button,
                    &main_button_bar,
                    &main_button,
                    &main_button_label,
                    &main_button_provider,
                    &expanded,
                    &state,
                    bot_user_id,
                    &button_text_owned,
                    client_id,
                    event,
                );
            }
        ),
    );
    state
}

/// Opens an `http(s)` link in the user's browser through the launcher that cleans
/// the environment. Anything that is not a plain web URL is refused.
/// Opens a link the page asked for (`web_app_open_link`) in the user's browser, after a
/// confirmation when [`page_link_needs_confirmation`] says so.
fn open_page_requested_link(win: &adw::Window, state: &Rc<MiniAppState>, url: &str) {
    let url = url.trim().to_string();
    let Some(parsed) = crate::proxy_bridge::strict_http_url(&url) else {
        log::warn!("Refused to open a non-HTTP external link from a Mini App");
        return;
    };
    let route_is_direct = matches!(
        crate::proxy_bridge::egress_decision_for_url(&url, false),
        crate::proxy_bridge::EgressDecision::AllowDirect
    );
    if !page_link_needs_confirmation(state.last_input.get(), std::time::Instant::now(), route_is_direct) {
        open_external_link(win, &url);
        return;
    }
    let mut body = gettext_f(
        "This Mini App wants to open {host} in your browser:\n{url}",
        &[("host", &parsed.host), ("url", &url)],
    );
    if !route_is_direct {
        body.push_str("\n\n");
        body.push_str(&gettext(
            "Your browser connects on its own, not through the proxy or Tor that Apsis Messenger uses, so the site will see your real address.",
        ));
    }
    let dialog = adw::AlertDialog::new(Some(&gettext("Open Link?")), Some(&body));
    dialog.add_responses(&[("cancel", &gettext("_Cancel")), ("open", &gettext("_Open"))]);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    state.link_prompt_open.set(true);
    utils::spawn(clone!(#[weak] win, #[strong] state, async move {
        let answer = dialog.choose_future(&win).await;
        state.link_prompt_open.set(false);
        if answer == "open" && !crate::ui::app_is_locked() {
            open_external_link(&win, &url);
        }
    }));
}

fn open_external_link(win: &adw::Window, url: &str) {
    let url = url.trim();
    let allowed = crate::proxy_bridge::strict_http_url(url).is_some();
    if !allowed {
        log::warn!("Refused to open a non-HTTP external link from a Mini App");
        return;
    }
    utils::open_external_uri(win, url);
}

/// Ends a Mini App window at once after a route change: no closing confirmation, and the
/// page and its network activity (established WebSockets survive `stop_loading` and a
/// proxy-settings change) are terminated before the window goes.
fn shut_down_mini_app_now(
    win: &adw::Window,
    web_view: &webkit6::WebView,
    state: &MiniAppState,
) {
    state.force_close.set(true);
    state.confirm_close.set(false);
    web_view.stop_loading();
    web_view.load_uri("about:blank");
    web_view.terminate_web_process();
    win.close();
    win.destroy();
}

/// State shared by the handlers of one Mini App window.
#[derive(Default)]
struct MiniAppState {
    /// Where the app lives. Until its first page answers: the origin of the start address.
    origin: RefCell<Option<String>>,
    /// The first page has answered.
    started: Cell<bool>,
    /// The last word about something the page was not allowed to do.
    last_notice: glib::WeakRef<adw::Toast>,
    /// `web_app_setup_closing_behavior` asked for a confirmation on close.
    confirm_close: Cell<bool>,
    /// The next close goes through without asking (the app, or the user, decided).
    force_close: Cell<bool>,
    close_prompt_open: Cell<bool>,
    popup_open: Cell<bool>,
    limiter: LinkLimiter,
    /// When the user last clicked, tapped or typed in the page.
    last_input: Cell<Option<std::time::Instant>>,
    /// A link the page asked to open is waiting for the user's answer.
    link_prompt_open: Cell<bool>,
}

impl MiniAppState {
    /// Tells the user what the page was not allowed to do. One at a time: a page can try
    /// without end.
    fn notice(&self, overlay: &adw::ToastOverlay, title: &str) {
        if self.last_notice.upgrade().is_none() {
            log::warn!("Mini App: {title}");
            self.last_notice.set(Some(&add_mini_app_toast(overlay, title)));
        }
    }
}

/// How long after a click or key press in the page a link it opens still counts as the
/// user's own: a click that starts a request and then opens its result fits in it.
const LINK_GESTURE_WINDOW: std::time::Duration = std::time::Duration::from_secs(5);

/// Whether a link a Mini App asks to open needs the user's confirmation first: when no
/// click or key press in the page came just before it (WebKit does not tell whether a
/// script message came from a user gesture), and whenever the app's network route is not
/// direct, because the browser connects on its own and would show the user's real address
/// to whatever the page chose.
fn page_link_needs_confirmation(
    last_input: Option<std::time::Instant>,
    now: std::time::Instant,
    route_is_direct: bool,
) -> bool {
    let recent = last_input.is_some_and(|t| now.saturating_duration_since(t) <= LINK_GESTURE_WINDOW);
    !recent || !route_is_direct
}

#[allow(clippy::too_many_arguments)]
fn handle_bridge_event(
    win: &adw::Window,
    web_view: &webkit6::WebView,
    toast_overlay: &adw::ToastOverlay,
    back_button: &gtk::Button,
    main_button_bar: &gtk::Box,
    main_button: &gtk::Button,
    main_button_label: &gtk::Label,
    main_button_provider: &gtk::CssProvider,
    expanded: &Rc<Cell<bool>>,
    state: &Rc<MiniAppState>,
    bot_user_id: i64,
    button_text: &str,
    client_id: i32,
    event: WebAppBridgeEvent,
) {
    match event {
        WebAppBridgeEvent::Ready | WebAppBridgeEvent::RequestTheme => {
            push_theme_changed(web_view);
        }
        WebAppBridgeEvent::RequestViewport => {
            let width = web_view.width().max(1);
            let height = web_view.height().max(1);
            push_viewport_changed(web_view, width, height, expanded.get());
        }
        WebAppBridgeEvent::Expand => {
            expanded.set(true);
            win.set_default_size(720, 740);
            push_viewport_changed(web_view, 720, 740, true);
        }
        WebAppBridgeEvent::Close => {
            // The app closing itself is not asked about.
            state.force_close.set(true);
            win.close();
        }
        WebAppBridgeEvent::DataSend(data) => {
            // sendWebAppData exists only for keyboard-button launches (which have a button
            // text); for any other launch the call would be refused.
            if bot_user_id != 0 && !button_text.is_empty() {
                let button_text = button_text.to_string();
                let state = state.clone();
                utils::spawn(clone!(#[weak] win, #[weak] toast_overlay, async move {
                    match tdlib::functions::send_web_app_data(
                        bot_user_id,
                        button_text,
                        data,
                        client_id,
                    )
                    .await
                    {
                        Ok(_) => {
                            state.force_close.set(true);
                            win.close();
                        }
                        Err(e) => {
                            log::warn!("sendWebAppData failed: {}", e.message);
                            add_mini_app_toast(
                                &toast_overlay,
                                &gettext("The data could not be sent to the bot"),
                            );
                        }
                    }
                }));
            } else {
                log::debug!("Ignoring web_app_data_send: this launch has no keyboard button");
            }
        }
        WebAppBridgeEvent::SetupClosingBehavior { need_confirmation } => {
            state.confirm_close.set(need_confirmation);
        }
        WebAppBridgeEvent::AutoReply {
            reply_event,
            reply_data,
        } => {
            eval_js(web_view, &js_receive_event(reply_event, &reply_data));
        }
        WebAppBridgeEvent::OpenPopup {
            title,
            message,
            buttons,
        } => {
            show_popup(win, web_view, state, title, message, buttons);
        }
        WebAppBridgeEvent::SetupMainButton {
            is_visible,
            is_active,
            text,
            color,
            text_color,
        } => {
            main_button_label.set_label(&text);
            main_button.set_sensitive(is_active);
            style_main_button(
                main_button_provider,
                color.as_deref(),
                text_color.as_deref(),
            );
            main_button_bar.set_visible(is_visible && !text.is_empty());
        }
        WebAppBridgeEvent::SetupBackButton { is_visible } => {
            back_button.set_visible(is_visible);
        }
        WebAppBridgeEvent::OpenLink { url } => {
            if state.link_prompt_open.get() {
                log::debug!("A Mini App link is already waiting for an answer");
            } else if state.limiter.allow_at(std::time::Instant::now()) {
                open_page_requested_link(win, state, &url);
            } else {
                log::debug!("Rate-limited a Mini App link");
            }
        }
        WebAppBridgeEvent::OpenTgLink { path_full } => {
            if !state.limiter.allow_at(std::time::Instant::now()) {
                log::debug!("Rate-limited a Mini App Telegram link");
                return;
            }
            let candidate = if let Some(path) = path_full.strip_prefix('/') {
                format!("https://t.me/{path}")
            } else if path_full.starts_with("https://") || path_full.starts_with("http://") {
                path_full.clone()
            } else {
                format!("https://t.me/{path_full}")
            };
            if let Some(link) = parse_mini_app_uri(&candidate) {
                let parent: gtk::Window = win.clone().upcast();
                open_mini_app_deep_link(Some(&parent), link, client_id, true);
            } else {
                add_mini_app_toast(toast_overlay, &gettext("Unsupported Telegram link"));
            }
        }
        WebAppBridgeEvent::InvokeCustomMethod {
            req_id,
            method,
            params,
        } => {
            if bot_user_id == 0 {
                push_custom_method_error(web_view, &req_id, "No bot is bound to this window");
                return;
            }
            utils::spawn(clone!(#[weak] web_view, async move {
                match tdlib::functions::send_web_app_custom_request(
                    bot_user_id,
                    method,
                    params,
                    client_id,
                )
                .await
                {
                    Ok(tdlib::enums::CustomRequestResult::CustomRequestResult(result)) => {
                        let result_value =
                            serde_json::from_str::<serde_json::Value>(&result.result)
                                .unwrap_or_else(|_| {
                                    serde_json::Value::String(result.result.clone())
                                });
                        let data = serde_json::json!({
                            "req_id": req_id,
                            "result": result_value,
                        })
                        .to_string();
                        eval_js(
                            &web_view,
                            &js_receive_event("custom_method_invoked", &data),
                        );
                    }
                    Err(e) => {
                        log::warn!("sendWebAppCustomRequest failed: {}", e.message);
                        push_custom_method_error(&web_view, &req_id, &e.message);
                    }
                }
            }));
        }
        WebAppBridgeEvent::Unknown(event_type) => {
            // Haptics, header/background/bottom-bar colors, keyboard hiding and the like need no
            // answer; anything else is not part of what this client supports.
            log::debug!("Ignoring Mini App bridge event: {event_type}");
        }
    }
}

/// `web_app_open_popup`: up to three buttons, answered with `popup_closed` and the id of the
/// button pressed (no id when the dialog was dismissed).
fn show_popup(
    win: &adw::Window,
    web_view: &webkit6::WebView,
    state: &Rc<MiniAppState>,
    title: String,
    message: String,
    buttons: Vec<PopupButton>,
) {
    if state.popup_open.get() {
        log::debug!("A Mini App popup is already open");
        return;
    }
    if message.is_empty()
        || message.chars().count() > 256
        || title.chars().count() > 64
        || buttons.is_empty()
        || buttons.len() > 3
    {
        log::debug!("Ignoring an invalid Mini App popup");
        return;
    }
    state.popup_open.set(true);
    let dialog = adw::MessageDialog::new(
        Some(win),
        Some(&title).filter(|t| !t.is_empty()).map(String::as_str),
        Some(&message),
    );
    let mut ids: Vec<(String, String)> = Vec::new();
    for (index, button) in buttons.iter().enumerate() {
        let response = format!("b{index}");
        let label = match button.kind.as_str() {
            "ok" => gettext("OK"),
            "close" => gettext("Close"),
            "cancel" => gettext("Cancel"),
            _ if !button.text.is_empty() => button.text.chars().take(64).collect(),
            _ => gettext("OK"),
        };
        dialog.add_response(&response, &label);
        match button.kind.as_str() {
            "destructive" => {
                dialog.set_response_appearance(&response, adw::ResponseAppearance::Destructive)
            }
            "default" | "ok" => {
                dialog.set_response_appearance(&response, adw::ResponseAppearance::Suggested)
            }
            _ => {}
        }
        ids.push((response, button.id.clone()));
    }
    utils::spawn(clone!(#[weak] web_view, #[strong] state, async move {
        let answer = dialog.choose_future().await;
        state.popup_open.set(false);
        let data = match ids.iter().find(|(response, _)| *response == answer.as_str()) {
            Some((_, id)) => serde_json::json!({ "button_id": id }).to_string(),
            None => "{}".to_string(),
        };
        eval_js(&web_view, &js_receive_event("popup_closed", &data));
    }));
}

fn push_custom_method_error(web_view: &webkit6::WebView, req_id: &str, error: &str) {
    let data = serde_json::json!({
        "req_id": req_id,
        "error": error,
    })
    .to_string();
    eval_js(web_view, &js_receive_event("custom_method_invoked", &data));
}

// High-level TDLib launch helpers

fn show_mini_app_error(parent: Option<&gtk::Window>, message: &str) {
    let Some(parent) = parent else {
        return;
    };
    let dialog = adw::MessageDialog::new(
        Some(parent),
        Some(&gettext("Could not open Mini App")),
        Some(message),
    );
    dialog.add_response("ok", &gettext("_OK"));
    dialog.set_default_response(Some("ok"));
    dialog.set_close_response("ok");
    dialog.present();
}

/// Opens an inline-keyboard Mini App: registers the launch with TDLib via
/// `openWebApp`, then embeds the returned authenticated URL.
#[allow(clippy::too_many_arguments)]
pub(crate) fn open_inline_web_app(
    parent: Option<&gtk::Window>,
    chat_id: i64,
    bot_user_id: i64,
    title: &str,
    url: &str,
    thread_id: i64,
    reply_to_msg_id: i64,
    client_id: i32,
) {
    let parent = parent.cloned();
    let title = title.to_string();
    let url = url.to_string();
    utils::spawn(async move {
        match tdlib::functions::open_web_app(
            chat_id,
            bot_user_id,
            url,
            utils::forum_topic(thread_id),
            utils::reply_to_message(reply_to_msg_id),
            open_parameters(),
            client_id,
        )
        .await
        {
            Ok(tdlib::enums::WebAppInfo::WebAppInfo(info)) => {
                present_mini_app_window(
                    parent.as_ref(),
                    &title,
                    &url_host_for_subtitle(&info.url.url),
                    &info.url.url,
                    info.launch_id,
                    bot_user_id,
                    // Inline and menu launches cannot sendWebAppData; only keyboard buttons can.
                    "",
                    client_id,
                    None,
                );
            }
            Err(e) => {
                log::warn!("openWebApp failed: {}", e.message);
                show_mini_app_error(parent.as_ref(), &e.message);
            }
        }
    });
}

/// Opens a reply-keyboard Mini App via `getWebAppUrl`; data the app sends
/// goes back to the bot with `sendWebAppData(bot, button_text, data)`.
pub(crate) fn open_keyboard_web_app(
    parent: Option<&gtk::Window>,
    bot_user_id: i64,
    button_text: &str,
    url: &str,
    client_id: i32,
) {
    let parent = parent.cloned();
    let button_text = button_text.to_string();
    let url = url.to_string();
    utils::spawn(async move {
        match tdlib::functions::get_web_app_url(bot_user_id, url, open_parameters(), client_id)
        .await
        {
            Ok(tdlib::enums::WebAppUrl::WebAppUrl(http_url)) => {
                present_mini_app_window(
                    parent.as_ref(),
                    &button_text,
                    &url_host_for_subtitle(&http_url.url),
                    &http_url.url,
                    0,
                    bot_user_id,
                    &button_text,
                    client_id,
                    None,
                );
            }
            Err(e) => {
                log::warn!("getWebAppUrl failed: {}", e.message);
                show_mini_app_error(parent.as_ref(), &e.message);
            }
        }
    });
}

/// Opens a bot menu-button Mini App (an inline launch with no thread/reply).
pub(crate) fn open_menu_button_web_app(
    parent: Option<&gtk::Window>,
    chat_id: i64,
    bot_user_id: i64,
    title: &str,
    url: &str,
    client_id: i32,
) {
    open_inline_web_app(parent, chat_id, bot_user_id, title, url, 0, 0, client_id);
}

/// The confirmation TDLib asks for before a Mini App link opens: the signed launch data
/// tells the bot who the user is. No default response, so a stray Enter does not open it.
pub(crate) fn mini_app_open_confirmation(
    parent: &gtk::Window,
    title: &str,
    bot_username: &str,
) -> adw::MessageDialog {
    let dialog = adw::MessageDialog::new(
        Some(parent),
        Some(&gettext_f("Open “{title}”?", &[("title", title)])),
        Some(&gettext_f(
            "This Mini App is run by @{bot}, not by Telegram. Opening it tells the bot your Telegram ID, name, username and language.",
            &[("bot", bot_username)],
        )),
    );
    dialog.add_responses(&[("cancel", &gettext("_Cancel")), ("open", &gettext("_Open"))]);
    dialog.set_close_response("cancel");
    dialog
}

/// Resolves and launches a Mini App deep link: finds the bot, verifies a named app with
/// `searchWebApp`, asks the user unless TDLib says to skip that, then opens the URL from
/// `getWebAppLinkUrl` (a named app) or `getMainWebApp` (the bot's main app).
/// `always_confirm`: the link came from a message or a Mini App, where its text may hide it.
pub(crate) fn open_mini_app_deep_link(
    parent: Option<&gtk::Window>,
    link: ParsedMiniAppLink,
    client_id: i32,
    always_confirm: bool,
) {
    let parent = parent.cloned();
    utils::spawn(async move {
        let chat = match tdlib::functions::search_public_chat(link.bot_username.clone(), client_id)
            .await
        {
            Ok(tdlib::enums::Chat::Chat(chat)) => chat,
            Err(e) => {
                log::warn!("Mini App bot lookup failed: {}", e.message);
                show_mini_app_error(parent.as_ref(), &e.message);
                return;
            }
        };
        let bot_user_id = match &chat.r#type {
            tdlib::enums::ChatType::Private(private) => private.user_id,
            _ if chat.id > 0 => chat.id,
            _ => {
                show_mini_app_error(
                    parent.as_ref(),
                    &gettext("This link does not point to a bot"),
                );
                return;
            }
        };
        let mut title = if chat.title.trim().is_empty() {
            format!("@{}", link.bot_username)
        } else {
            chat.title.clone()
        };

        let mut skip_confirmation = false;
        if let Some(app_short_name) = &link.app_short_name {
            match tdlib::functions::search_web_app(bot_user_id, app_short_name.clone(), client_id)
                .await
            {
                Ok(tdlib::enums::FoundWebApp::FoundWebApp(found)) => {
                    if !found.web_app.title.trim().is_empty() {
                        title = found.web_app.title.clone();
                    }
                    skip_confirmation = found.skip_confirmation && !always_confirm;
                }
                Err(e) => {
                    log::warn!("searchWebApp failed: {}", e.message);
                    show_mini_app_error(parent.as_ref(), &e.message);
                    return;
                }
            }
        } else {
            let has_main_web_app = match tdlib::functions::get_user(bot_user_id, client_id).await {
                Ok(tdlib::enums::User::User(user)) => matches!(
                    user.r#type,
                    tdlib::enums::UserType::Bot(bot) if bot.has_main_web_app
                ),
                Err(_) => false,
            };
            if !has_main_web_app {
                show_mini_app_error(parent.as_ref(), &gettext("This bot has no Mini App"));
                return;
            }
        }

        if !skip_confirmation {
            let Some(parent) = parent.as_ref() else {
                return;
            };
            let dialog = mini_app_open_confirmation(parent, &title, &link.bot_username);
            if dialog.choose_future().await != "open" {
                return;
            }
        }

        let url = match &link.app_short_name {
            Some(app_short_name) => tdlib::functions::get_web_app_link_url(
                0,
                bot_user_id,
                app_short_name.clone(),
                link.start_param.clone(),
                false,
                open_parameters(),
                client_id,
            )
            .await
            .map(|tdlib::enums::WebAppUrl::WebAppUrl(url)| url.url),
            None => tdlib::functions::get_main_web_app(
                0,
                bot_user_id,
                link.start_param.clone(),
                open_parameters(),
                client_id,
            )
            .await
            .map(|tdlib::enums::MainWebApp::MainWebApp(app)| app.url.url),
        };
        match url {
            Ok(url) => {
                present_mini_app_window(
                    parent.as_ref(),
                    &title,
                    &format!("@{}", link.bot_username),
                    &url,
                    0,
                    bot_user_id,
                    "",
                    client_id,
                    None,
                );
            }
            Err(e) => {
                log::warn!("Mini App link URL failed: {}", e.message);
                show_mini_app_error(parent.as_ref(), &e.message);
            }
        }
    });
}

/// Opens an isolated Mini App window with no TDLib bot binding, forwarding
/// every bridge event to `on_event` for QA sandbox verification.
#[cfg(feature = "qa")]
pub(crate) fn open_sandbox_mini_app(
    parent: Option<&gtk::Window>,
    title: &str,
    url: &str,
    on_event: impl Fn(WebAppBridgeEvent) + 'static,
) -> adw::Window {
    present_mini_app_window(
        parent,
        title,
        &url_host_for_subtitle(url),
        url,
        0,
        0,
        "",
        0,
        Some(Rc::new(on_event)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(uri: &str) -> ParsedMiniAppLink {
        parse_mini_app_uri(uri).expect("expected a Mini App link")
    }

    #[test]
    fn parses_tg_resolve_with_appname_and_startapp() {
        let link = parsed("tg://resolve?domain=gamebot&appname=race&startapp=level1");
        assert_eq!(link.bot_username, "gamebot");
        assert_eq!(link.app_short_name.as_deref(), Some("race"));
        assert_eq!(link.start_param, "level1");
    }

    #[test]
    fn parses_tg_resolve_main_app_without_appname() {
        let link = parsed("tg://resolve?domain=gamebot&startapp=invite_42");
        assert_eq!(link.bot_username, "gamebot");
        assert_eq!(link.app_short_name, None);
        assert_eq!(link.start_param, "invite_42");
    }

    #[test]
    fn parses_tg_resolve_with_appname_only() {
        let link = parsed("tg://resolve?domain=@gamebot&appname=race");
        assert_eq!(link.bot_username, "gamebot");
        assert_eq!(link.app_short_name.as_deref(), Some("race"));
        assert_eq!(link.start_param, "");
    }

    #[test]
    fn rejects_tg_resolve_without_app_or_startapp() {
        assert_eq!(parse_mini_app_uri("tg://resolve?domain=gamebot"), None);
        assert_eq!(
            parse_mini_app_uri("tg://resolve?domain=gamebot&post=7"),
            None
        );
        assert_eq!(parse_mini_app_uri("tg://join?invite=abc"), None);
    }

    #[test]
    fn parses_tme_bot_app_link() {
        let link = parsed("https://t.me/gamebot/race?startapp=level1");
        assert_eq!(link.bot_username, "gamebot");
        assert_eq!(link.app_short_name.as_deref(), Some("race"));
        assert_eq!(link.start_param, "level1");
    }

    #[test]
    fn parses_tme_main_app_link() {
        let link = parsed("https://t.me/gamebot?startapp=invite_42");
        assert_eq!(link.bot_username, "gamebot");
        assert_eq!(link.app_short_name, None);
        assert_eq!(link.start_param, "invite_42");
    }

    #[test]
    fn parses_http_telegram_me_and_www_hosts() {
        assert_eq!(
            parsed("http://telegram.me/gamebot/race").bot_username,
            "gamebot"
        );
        assert_eq!(
            parsed("https://www.t.me/gamebot/race")
                .app_short_name
                .as_deref(),
            Some("race")
        );
    }

    #[test]
    fn percent_decodes_startapp() {
        let link = parsed("https://t.me/gamebot/race?startapp=hello%20world%21");
        assert_eq!(link.start_param, "hello world!");
        let tg = parsed("tg://resolve?domain=gamebot&startapp=a%2Bb");
        assert_eq!(tg.start_param, "a+b");
        // `+` is not a space in a link, as in Telegram Desktop (QUrl::fromPercentEncoding).
        let plus = parsed("tg://resolve?domain=gamebot&startapp=a+b");
        assert_eq!(plus.start_param, "a+b");
    }

    #[test]
    fn rejects_reserved_tme_paths() {
        for reserved in [
            "addstickers",
            "addemoji",
            "addlist",
            "proxy",
            "socks",
            "joinchat",
            "c",
            "s",
            "share",
            "iv",
            "boost",
        ] {
            assert_eq!(
                parse_mini_app_uri(&format!("https://t.me/{reserved}/thing")),
                None,
                "reserved path {reserved} must not parse as a Mini App"
            );
            assert_eq!(
                parse_mini_app_uri(&format!("https://t.me/{reserved}?startapp=x")),
                None,
                "reserved path {reserved} must not parse as a main Mini App"
            );
        }
    }

    #[test]
    fn rejects_non_mini_app_links() {
        for uri in [
            "",
            "   ",
            "https://t.me/gamebot",
            "https://t.me/gamebot/123",
            "https://t.me/gamebot/123?startapp=x",
            "https://t.me/c/123456/7",
            "https://t.me/+invitehash",
            "https://t.me/gamebot/app/extra",
            "https://example.com/gamebot/race?startapp=x",
            "https://t.me/ab/race",
            "tg://resolve?domain=ab&startapp=x",
            "tg://resolve?domain=bad-name&startapp=x",
            "tg://resolve?appname=race&startapp=x",
            "not a uri at all",
        ] {
            assert_eq!(parse_mini_app_uri(uri), None, "{uri} must not parse");
        }
    }

    #[test]
    fn validates_bot_username_rules() {
        assert!(is_valid_bot_username("abc"));
        assert!(is_valid_bot_username("a_b_c_1"));
        assert!(!is_valid_bot_username("ab"));
        assert!(!is_valid_bot_username(""));
        assert!(!is_valid_bot_username("bad-name"));
        assert!(!is_valid_bot_username("bad name"));
        assert!(!is_valid_bot_username("böt"));
    }

    #[test]
    fn parses_simple_bridge_events() {
        assert_eq!(
            parse_bridge_message(r#"{"eventType":"web_app_ready"}"#),
            Some(WebAppBridgeEvent::Ready)
        );
        assert_eq!(
            parse_bridge_message(r#"{"eventType":"web_app_close","eventData":null}"#),
            Some(WebAppBridgeEvent::Close)
        );
        assert_eq!(
            parse_bridge_message(r#"{"eventType":"web_app_expand","eventData":""}"#),
            Some(WebAppBridgeEvent::Expand)
        );
        assert_eq!(
            parse_bridge_message(r#"{"eventType":"web_app_request_theme"}"#),
            Some(WebAppBridgeEvent::RequestTheme)
        );
        assert_eq!(
            parse_bridge_message(r#"{"eventType":"web_app_request_viewport"}"#),
            Some(WebAppBridgeEvent::RequestViewport)
        );
        assert_eq!(
            parse_bridge_message(r#"{"eventType":"web_app_set_header_color"}"#),
            Some(WebAppBridgeEvent::Unknown(
                "web_app_set_header_color".to_string()
            ))
        );
    }

    #[test]
    fn parses_data_send_object_and_string() {
        assert_eq!(
            parse_bridge_message(
                r#"{"eventType":"web_app_data_send","eventData":{"data":"score=10"}}"#
            ),
            Some(WebAppBridgeEvent::DataSend("score=10".to_string()))
        );
        assert_eq!(
            parse_bridge_message(
                r#"{"eventType":"web_app_data_send","eventData":"{\"data\":\"x\"}"}"#
            ),
            Some(WebAppBridgeEvent::DataSend("x".to_string()))
        );
        assert_eq!(
            parse_bridge_message(r#"{"eventType":"web_app_data_send","eventData":"plain"}"#),
            Some(WebAppBridgeEvent::DataSend("plain".to_string()))
        );
    }

    #[test]
    fn parses_setup_main_button() {
        let event = parse_bridge_message(
            r##"{"eventType":"web_app_setup_main_button","eventData":{"is_visible":true,"is_active":false,"text":"Pay","color":"#fd8024","text_color":"#ffffff"}}"##,
        );
        assert_eq!(
            event,
            Some(WebAppBridgeEvent::SetupMainButton {
                is_visible: true,
                is_active: false,
                text: "Pay".to_string(),
                color: Some("#fd8024".to_string()),
                text_color: Some("#ffffff".to_string()),
            })
        );
        // Stringified eventData, as WebKit may deliver after JSON.parse drift.
        let event = parse_bridge_message(
            r#"{"eventType":"web_app_setup_main_button","eventData":"{\"is_visible\":false,\"text\":\"Go\"}"}"#,
        );
        assert_eq!(
            event,
            Some(WebAppBridgeEvent::SetupMainButton {
                is_visible: false,
                is_active: true,
                text: "Go".to_string(),
                color: None,
                text_color: None,
            })
        );
    }

    #[test]
    fn parses_setup_back_button_and_links() {
        assert_eq!(
            parse_bridge_message(
                r#"{"eventType":"web_app_setup_back_button","eventData":{"is_visible":true}}"#
            ),
            Some(WebAppBridgeEvent::SetupBackButton { is_visible: true })
        );
        assert_eq!(
            parse_bridge_message(
                r#"{"eventType":"web_app_open_link","eventData":{"url":"https://example.com/x"}}"#
            ),
            Some(WebAppBridgeEvent::OpenLink {
                url: "https://example.com/x".to_string()
            })
        );
        assert_eq!(
            parse_bridge_message(
                r#"{"eventType":"web_app_open_tg_link","eventData":{"path_full":"/gamebot/race"}}"#
            ),
            Some(WebAppBridgeEvent::OpenTgLink {
                path_full: "/gamebot/race".to_string()
            })
        );
    }

    #[test]
    fn parses_invoke_custom_method() {
        assert_eq!(
            parse_bridge_message(
                r#"{"eventType":"web_app_invoke_custom_method","eventData":{"req_id":"r1","method":"getInfo","params":{"a":1}}}"#
            ),
            Some(WebAppBridgeEvent::InvokeCustomMethod {
                req_id: "r1".to_string(),
                method: "getInfo".to_string(),
                params: "{\"a\":1}".to_string(),
            })
        );
        assert_eq!(
            parse_bridge_message(
                r#"{"eventType":"web_app_invoke_custom_method","eventData":{"req_id":7,"method":"m","params":"raw"}}"#
            ),
            Some(WebAppBridgeEvent::InvokeCustomMethod {
                req_id: "7".to_string(),
                method: "m".to_string(),
                params: "raw".to_string(),
            })
        );
    }

    #[test]
    fn rejects_malformed_bridge_messages() {
        assert_eq!(parse_bridge_message(""), None);
        assert_eq!(parse_bridge_message("not json"), None);
        assert_eq!(parse_bridge_message(r#"{"eventData":{}}"#), None);
        assert_eq!(parse_bridge_message(r#"{"eventType":""}"#), None);
        assert_eq!(parse_bridge_message(r#"{"eventType":5}"#), None);
        assert_eq!(parse_bridge_message(r#"[1,2,3]"#), None);
    }

    #[test]
    fn page_links_need_a_recent_gesture_and_a_direct_route() {
        let now = std::time::Instant::now();
        let just_clicked = Some(now - std::time::Duration::from_millis(300));
        let long_ago = Some(now - std::time::Duration::from_secs(60));
        assert!(!page_link_needs_confirmation(just_clicked, now, true));
        assert!(page_link_needs_confirmation(None, now, true));
        assert!(page_link_needs_confirmation(long_ago, now, true));
        // Behind a proxy or Tor the browser would bypass it: always asked.
        assert!(page_link_needs_confirmation(just_clicked, now, false));
    }

    #[test]
    fn allowed_webapp_urls_are_https_or_loopback() {
        assert!(is_allowed_webapp_url("https://example.com/app"));
        assert!(is_allowed_webapp_url("https://example.com"));
        assert!(is_allowed_webapp_url("http://127.0.0.1:8080/app"));
        assert!(is_allowed_webapp_url("http://localhost/app"));
        assert!(is_allowed_webapp_url("http://localhost:5173/"));
        assert!(!is_allowed_webapp_url("http://example.com/app"));
        assert!(!is_allowed_webapp_url("http://127.0.0.1.evil.example/app"));
        assert!(!is_allowed_webapp_url("http://localhost.evil.example/app"));
        assert!(!is_allowed_webapp_url("javascript:alert(1)"));
        assert!(!is_allowed_webapp_url("file:///etc/passwd"));
        assert!(!is_allowed_webapp_url("data:text/html,hi"));
        assert!(!is_allowed_webapp_url(""));
        assert!(!is_allowed_webapp_url("https://"));
    }

    #[test]
    fn accent_presets_map_to_exact_hexes() {
        assert_eq!(accent_hex_for_preset("norvi", ""), "#fd8024");
        assert_eq!(accent_hex_for_preset("sky", ""), "#2aabee");
        assert_eq!(accent_hex_for_preset("cobalt", ""), "#3584e4");
        assert_eq!(accent_hex_for_preset("emerald", ""), "#2ec27e");
        assert_eq!(accent_hex_for_preset("violet", ""), "#9141ac");
        assert_eq!(accent_hex_for_preset("rose", ""), "#e01b24");
        assert_eq!(accent_hex_for_preset("amber", ""), "#e5a50a");
        assert_eq!(accent_hex_for_preset("monochrome", ""), "#7a808e");
        assert_eq!(accent_hex_for_preset("custom", "#A1B2C3"), "#a1b2c3");
        assert_eq!(accent_hex_for_preset("custom", "red"), "#3584e4");
        assert_eq!(accent_hex_for_preset("unknown", ""), "#3584e4");
    }

    #[test]
    fn theme_parameters_use_rgb24_fields() {
        let dark = theme_parameters_for(true, "#fd8024");
        assert_eq!(dark.background_color, 0x242424);
        assert_eq!(dark.secondary_background_color, 0x303030);
        assert_eq!(dark.text_color, 0xffffff);
        assert_eq!(dark.link_color, 0xfd8024);
        assert_eq!(dark.button_color, 0xfd8024);
        let light = theme_parameters_for(false, "#2aabee");
        assert_eq!(light.background_color, 0xffffff);
        assert_eq!(light.text_color, 0x141418);
        assert_eq!(light.button_color, 0x2aabee);
    }

    #[test]
    fn theme_params_json_is_exact_webapp_shape() {
        let json = theme_params_json_for(true, "#fd8024");
        let value: serde_json::Value =
            serde_json::from_str(&json).expect("theme params must be valid JSON");
        assert_eq!(value["bg_color"], "#242424");
        assert_eq!(value["secondary_bg_color"], "#303030");
        assert_eq!(value["text_color"], "#ffffff");
        assert_eq!(value["hint_color"], "#9a9a9a");
        assert_eq!(value["link_color"], "#fd8024");
        assert_eq!(value["button_color"], "#fd8024");
        assert!(value["button_text_color"]
            .as_str()
            .is_some_and(|text| text.starts_with('#') && text.len() == 7));
        let light: serde_json::Value =
            serde_json::from_str(&theme_params_json_for(false, "#2aabee"))
                .expect("light theme params must be valid JSON");
        assert_eq!(light["bg_color"], "#ffffff");
        assert_eq!(light["button_color"], "#2aabee");
    }

    #[test]
    fn receive_event_script_quotes_safely() {
        let script = js_receive_event("theme_changed", "{\"a\":1}");
        assert!(script.contains("receiveEvent(\"theme_changed\", {\"a\":1})"));
        let bad_data = js_receive_event("x\";evil()", "not json");
        assert!(bad_data.contains("receiveEvent(\"x\\\";evil()\", {})"));
        assert!(!bad_data.contains("not json"));
    }

    #[test]
    fn is_allowed_webapp_url_allows_https_and_loopback_http_blocks_javascript() {
        assert!(is_allowed_webapp_url("https://webapp.example.com/app"));
        assert!(is_allowed_webapp_url("http://127.0.0.1:8080/miniapp"));
        assert!(!is_allowed_webapp_url("javascript:alert(1)"));
        assert!(!is_allowed_webapp_url("file:///etc/passwd"));
        assert!(!is_allowed_webapp_url("http://insecure.example.com/app"));
    }

    #[test]
    fn parse_bridge_message_handles_ready_and_data_send() {
        assert!(matches!(
            parse_bridge_message(r#"{"eventType":"web_app_ready","eventData":{}}"#),
            Some(WebAppBridgeEvent::Ready)
        ));
        assert!(matches!(
            parse_bridge_message(r#"{"eventType":"web_app_data_send","eventData":{"data":"{\"order\":42}"}}"#),
            Some(WebAppBridgeEvent::DataSend(ref s)) if s.contains("42")
        ));
        assert!(parse_bridge_message("not-json").is_none());
    }

    #[test]
    fn webapp_urls_reject_parser_differentials() {
        assert!(!is_allowed_webapp_url("https://evil.example\\@localhost/"));
        assert!(!is_allowed_webapp_url("http://localhost\\@evil.example/"));
        assert!(!is_allowed_webapp_url(&format!("https://{}@example.com/app", "user:pw")));
        assert!(!is_allowed_webapp_url("https://exa\tmple.com/"));
        assert!(!is_allowed_webapp_url("https://example.com/\r\nHost: x"));
        assert!(is_allowed_webapp_url("http://[::1]:8080/app"));
        assert!(is_allowed_webapp_url("http://127.0.0.1:1234/"));
        assert!(!is_allowed_webapp_url("http://[::2]/app"));
    }

    #[test]
    fn fragment_is_stripped_from_shared_urls() {
        assert_eq!(
            url_without_fragment("https://app.example/x?a=1#tgWebAppData=secret&b=2"),
            "https://app.example/x?a=1"
        );
        assert_eq!(url_without_fragment("https://app.example/"), "https://app.example/");
    }

    #[test]
    fn navigation_is_held_to_https_and_the_app_origin() {
        let origin = Some("https://app.example");
        assert_eq!(navigation_verdict("https://app.example/next", origin, false, false), NavVerdict::Allow);
        assert_eq!(navigation_verdict("https://app.example/next", origin, false, true), NavVerdict::Allow);
        assert_eq!(navigation_verdict("https://other.example/", origin, false, true), NavVerdict::OpenExternal);
        assert_eq!(navigation_verdict("https://app.example/", origin, true, false), NavVerdict::OpenExternal);
        assert_eq!(navigation_verdict("http://other.example/", origin, false, true), NavVerdict::Block);
        assert_eq!(navigation_verdict("javascript:alert(1)", origin, false, false), NavVerdict::Block);
        assert_eq!(navigation_verdict("file:///etc/passwd", origin, false, false), NavVerdict::Block);
        assert_eq!(navigation_verdict("data:text/html,x", origin, false, false), NavVerdict::Block);
        assert_eq!(navigation_verdict("intent://x", origin, false, true), NavVerdict::Block);
        assert_eq!(navigation_verdict("about:blank", origin, false, false), NavVerdict::Allow);
        assert_eq!(navigation_verdict("about:blank", origin, true, false), NavVerdict::Block);
        let local = Some("http://127.0.0.1:8080");
        assert_eq!(navigation_verdict("http://127.0.0.1:8080/a", local, false, false), NavVerdict::Allow);
        assert_eq!(navigation_verdict("http://127.0.0.1:9999/a", local, false, false), NavVerdict::Block);
    }

    #[test]
    fn link_opens_are_rate_limited() {
        let limiter = LinkLimiter::default();
        let t0 = std::time::Instant::now();
        assert!(limiter.allow_at(t0));
        assert!(!limiter.allow_at(t0 + std::time::Duration::from_millis(500)));
        assert!(limiter.allow_at(t0 + std::time::Duration::from_millis(1600)));
    }

    #[test]
    fn popup_and_closing_events_parse() {
        let popup = parse_bridge_message(
            r#"{"eventType":"web_app_open_popup","eventData":{"title":"T","message":"M","buttons":[{"id":"a","type":"ok"},{"id":"b","type":"destructive","text":"Delete"}]}}"#,
        )
        .unwrap();
        match popup {
            WebAppBridgeEvent::OpenPopup { title, message, buttons } => {
                assert_eq!((title.as_str(), message.as_str()), ("T", "M"));
                assert_eq!(buttons.len(), 2);
                assert_eq!(buttons[1].kind, "destructive");
                assert_eq!(buttons[1].text, "Delete");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            parse_bridge_message(r#"{"eventType":"web_app_setup_closing_behavior","eventData":{"need_confirmation":true}}"#),
            Some(WebAppBridgeEvent::SetupClosingBehavior { need_confirmation: true })
        );
    }

    #[test]
    fn unsupported_requests_get_the_reply_the_app_waits_for() {
        let reply = |raw: &str| match parse_bridge_message(raw) {
            Some(WebAppBridgeEvent::AutoReply { reply_event, reply_data }) => {
                (reply_event, serde_json::from_str::<serde_json::Value>(&reply_data).unwrap())
            }
            other => panic!("{other:?}"),
        };
        let (event, data) = reply(r#"{"eventType":"web_app_open_invoice","eventData":{"slug":"abc"}}"#);
        assert_eq!((event, data["status"].as_str(), data["slug"].as_str()), ("invoice_closed", Some("failed"), Some("abc")));
        let (event, data) = reply(r#"{"eventType":"web_app_request_phone","eventData":null}"#);
        assert_eq!((event, data["status"].as_str()), ("phone_requested", Some("cancelled")));
        let (event, data) = reply(r#"{"eventType":"web_app_request_write_access"}"#);
        assert_eq!((event, data["status"].as_str()), ("write_access_requested", Some("cancelled")));
        let (event, data) = reply(r#"{"eventType":"web_app_read_text_from_clipboard","eventData":{"req_id":"r1"}}"#);
        assert_eq!(event, "clipboard_text_received");
        assert_eq!(data["req_id"], "r1");
        assert!(data["data"].is_null());
        let (event, data) = reply(r#"{"eventType":"web_app_biometry_get_info"}"#);
        assert_eq!((event, data["available"].as_bool()), ("biometry_info_received", Some(false)));
        // Fire-and-forget events and unknown ones are ignored, never answered.
        for raw in [
            r#"{"eventType":"web_app_trigger_haptic_feedback","eventData":{"type":"impact"}}"#,
            r##"{"eventType":"web_app_set_header_color","eventData":{"color":"#ffffff"}}"##,
            r#"{"eventType":"web_app_totally_new_event"}"#,
        ] {
            assert!(matches!(parse_bridge_message(raw), Some(WebAppBridgeEvent::Unknown(_))), "{raw}");
        }
    }
}
