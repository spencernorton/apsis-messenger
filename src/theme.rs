//! Live dynamic CSS theme engine, paired dark/light bubble palettes,
//! Option A sculpted-tail color cache, and crisp GTK4 font rendering.
//!
//! Installs a global [`gtk::CssProvider`] at user priority and rebuilds its
//! CSS whenever a theme-related GSettings key or the active dark/light scheme
//! changes, so accent presets, bubble themes, bubble shapes, corner radius,
//! font family/rendering, message font size, and sidebar density all apply
//! instantly without restarting the app. Also provides versioned theme JSON
//! export/import with strict validation.

use std::cell::Cell;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::RwLock;

use glib::clone;
use gtk::gdk;
use gtk::gio;
use gtk::glib;
use gtk::prelude::*;

use crate::utils;

/// GSettings keys whose changes rebuild the dynamic CSS live.
const LIVE_CSS_KEYS: &[&str] = &[
    "accent-preset",
    "accent-custom-color",
    "bubble-theme",
    "bubble-style",
    "bubble-animation",
    "outgoing-bubble-color",
    "incoming-bubble-color",
    "bubble-radius",
    "message-font-family",
    "font-rendering-mode",
    "message-font-size",
    "chat-list-density",
    "chat-background-mode",
    "color-scheme",
];

/// All visual customization keys, in stable export order.
const THEME_EXPORT_KEYS: &[&str] = &[
    "color-scheme",
    "norvi-glass",
    "chat-background-mode",
    "accent-preset",
    "accent-custom-color",
    "bubble-theme",
    "bubble-style",
    "bubble-animation",
    "outgoing-bubble-color",
    "incoming-bubble-color",
    "bubble-radius",
    "message-font-family",
    "font-rendering-mode",
    "message-font-size",
    "chat-list-density",
    "chat-wallpaper-dim",
    "chat-wallpaper-blur",
    "chat-wallpaper-gradient",
];

const THEME_JSON_VERSION: i64 = 1;
const MAX_GRADIENT_STOPS: usize = 8;
const FALLBACK_ACCENT_HEX: &str = "#3584e4";
const FALLBACK_OUTGOING_DARK_HEX: &str = "#2457b8";
const FALLBACK_INCOMING_DARK_HEX: &str = "#232630";
const FALLBACK_OUTGOING_LIGHT_HEX: &str = "#ddecff";
const FALLBACK_INCOMING_LIGHT_HEX: &str = "#ffffff";

/// Fast lock-free runtime style flags read during paint / message insertion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum BubbleAnimation {
    Snappy = 0,
    Spring = 1,
    Calm = 2,
    Off = 3,
}

impl BubbleAnimation {
    pub(crate) fn from_key(key: &str) -> Self {
        match key {
            "spring" => Self::Spring,
            "calm" => Self::Calm,
            "off" => Self::Off,
            _ => Self::Snappy,
        }
    }

    pub(crate) fn enter_css_class(self) -> Option<&'static str> {
        match self {
            Self::Snappy => Some("anim-enter-snappy"),
            Self::Spring => Some("anim-enter-spring"),
            Self::Calm => Some("anim-enter-calm"),
            Self::Off => None,
        }
    }

    pub(crate) fn reaction_css_class(self) -> Option<&'static str> {
        match self {
            Self::Snappy => Some("anim-react-snappy"),
            Self::Spring => Some("anim-react-spring"),
            Self::Calm => Some("anim-react-calm"),
            Self::Off => None,
        }
    }

    pub(crate) fn duration_ms(self) -> u64 {
        match self {
            Self::Snappy => 240,
            Self::Spring => 340,
            Self::Calm => 190,
            Self::Off => 0,
        }
    }
}

/// Fast lock-free runtime bubble visual style read during paint and row layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum BubbleStyle {
    Sculpted = 0,
    Pills = 1,
    Glass = 2,
    Card = 3,
    Ribbon = 4,
    Droplet = 5,
    Outline = 6,
    Chamfer = 7,
    Cushion = 8,
    Prism = 9,
    TopNotch = 10,
    Stream = 11,
}

impl BubbleStyle {
    pub(crate) fn from_key(key: &str) -> Self {
        match key {
            "pills" => Self::Pills,
            "glass" => Self::Glass,
            "card" => Self::Card,
            "ribbon" => Self::Ribbon,
            "droplet" => Self::Droplet,
            "outline" => Self::Outline,
            "chamfer" => Self::Chamfer,
            "cushion" => Self::Cushion,
            "prism" => Self::Prism,
            "top-notch" => Self::TopNotch,
            "stream" => Self::Stream,
            _ => Self::Sculpted,
        }
    }

    pub(crate) fn from_u8(raw: u8) -> Self {
        match raw {
            1 => Self::Pills,
            2 => Self::Glass,
            3 => Self::Card,
            4 => Self::Ribbon,
            5 => Self::Droplet,
            6 => Self::Outline,
            7 => Self::Chamfer,
            8 => Self::Cushion,
            9 => Self::Prism,
            10 => Self::TopNotch,
            11 => Self::Stream,
            _ => Self::Sculpted,
        }
    }

    pub(crate) fn as_key(self) -> &'static str {
        match self {
            Self::Sculpted => "sculpted",
            Self::Pills => "pills",
            Self::Glass => "glass",
            Self::Card => "card",
            Self::Ribbon => "ribbon",
            Self::Droplet => "droplet",
            Self::Outline => "outline",
            Self::Chamfer => "chamfer",
            Self::Cushion => "cushion",
            Self::Prism => "prism",
            Self::TopNotch => "top-notch",
            Self::Stream => "stream",
        }
    }

    /// Styles whose group avatar anchors to the top of the first message in a cluster.
    pub(crate) fn uses_top_avatar(self) -> bool {
        matches!(self, Self::TopNotch | Self::Stream)
    }

    /// Styles that align outgoing messages on the left reading rail with incoming messages.
    pub(crate) fn left_aligns_outgoing(self) -> bool {
        matches!(self, Self::Stream)
    }

    /// Styles that draw bottom-corner tails (`Sculpted` or `Droplet`).
    pub(crate) fn uses_bottom_tail(self) -> bool {
        matches!(self, Self::Sculpted | Self::Droplet)
    }

    /// Styles that perform custom Cairo geometry in `MessageBubble::snapshot`.
    pub(crate) fn uses_custom_snapshot(self) -> bool {
        matches!(
            self,
            Self::Sculpted | Self::Droplet | Self::Chamfer | Self::Prism | Self::TopNotch
        )
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct BubbleTailColors {
    pub(crate) outgoing_rgba: (f64, f64, f64, f64),
    pub(crate) incoming_rgba: (f64, f64, f64, f64),
    /// Opacity of the tail's contact shadow, matching the bubble's (0 = none).
    pub(crate) shadow_alpha: f64,
}

impl Default for BubbleTailColors {
    fn default() -> Self {
        Self {
            outgoing_rgba: hex_to_f64_rgba("#1f4da3", 1.0),
            incoming_rgba: hex_to_f64_rgba("#232630", 1.0),
            shadow_alpha: 0.0,
        }
    }
}

/// Precomputed Cairo geometry & color cache synced whenever theme settings change.
#[derive(Debug, Clone, Copy)]
pub(crate) struct BubbleRenderMetrics {
    pub(crate) style: BubbleStyle,
    pub(crate) is_dark: bool,
    pub(crate) radius: i32,
    pub(crate) spine: i32,
    pub(crate) tail_corner: i32,
    pub(crate) outgoing_hi_rgba: (f64, f64, f64, f64),
    pub(crate) outgoing_lo_rgba: (f64, f64, f64, f64),
    pub(crate) incoming_rgba: (f64, f64, f64, f64),
    pub(crate) incoming_hi_rgba: (f64, f64, f64, f64),
}

impl Default for BubbleRenderMetrics {
    fn default() -> Self {
        Self {
            style: BubbleStyle::Sculpted,
            is_dark: true,
            radius: 16,
            spine: 5,
            tail_corner: 4,
            outgoing_hi_rgba: hex_to_f64_rgba("#3866bf", 1.0),
            outgoing_lo_rgba: hex_to_f64_rgba("#2150a9", 1.0),
            incoming_rgba: hex_to_f64_rgba("#232630", 1.0),
            incoming_hi_rgba: hex_to_f64_rgba("#2c303c", 1.0),
        }
    }
}

static ACTIVE_STYLE: AtomicU8 = AtomicU8::new(BubbleStyle::Sculpted as u8);
static ACTIVE_ANIMATION: AtomicU8 = AtomicU8::new(BubbleAnimation::Snappy as u8);
static TAIL_COLORS: RwLock<BubbleTailColors> = RwLock::new(BubbleTailColors {
    outgoing_rgba: (0.122, 0.302, 0.639, 1.0),
    incoming_rgba: (0.137, 0.149, 0.188, 1.0),
    shadow_alpha: 0.0,
});
static RENDER_METRICS: RwLock<BubbleRenderMetrics> = RwLock::new(BubbleRenderMetrics {
    style: BubbleStyle::Sculpted,
    is_dark: true,
    radius: 16,
    spine: 5,
    tail_corner: 4,
    outgoing_hi_rgba: (0.220, 0.400, 0.749, 1.0),
    outgoing_lo_rgba: (0.129, 0.314, 0.663, 1.0),
    incoming_rgba: (0.137, 0.149, 0.188, 1.0),
    incoming_hi_rgba: (0.173, 0.188, 0.235, 1.0),
});
static NEXT_THEME_LISTENER_ID: AtomicU64 = AtomicU64::new(1);

thread_local! {
    static THEME_LISTENERS: RefCell<Vec<(u64, Rc<dyn Fn()>)>> = RefCell::new(Vec::new());
    /// The live theme provider, so a batch of setting changes can apply the CSS once.
    static LIVE_PROVIDER: RefCell<Option<gtk::CssProvider>> = const { RefCell::new(None) };
    /// Set while a batch (theme import, reset) writes many keys: the per-key live handlers
    /// skip rebuilding the CSS, and the batch applies it once at the end.
    static SUPPRESS_LIVE_CSS: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn subscribe_theme_changes(cb: Box<dyn Fn()>) -> u64 {
    let id = NEXT_THEME_LISTENER_ID.fetch_add(1, Ordering::Relaxed);
    THEME_LISTENERS.with(|list| {
        list.borrow_mut().push((id, Rc::from(cb)));
    });
    id
}

pub(crate) fn unsubscribe_theme_changes(id: u64) {
    THEME_LISTENERS.with(|list| {
        list.borrow_mut().retain(|(entry_id, _)| *entry_id != id);
    });
}

fn notify_theme_listeners() {
    // Re-entrant: each callback runs with the list unborrowed, so it may subscribe or
    // unsubscribe (itself or others); one removed meanwhile is skipped.
    let ids: Vec<u64> =
        THEME_LISTENERS.with(|list| list.borrow().iter().map(|(id, _)| *id).collect());
    for id in ids {
        let cb = THEME_LISTENERS.with(|list| {
            list.borrow()
                .iter()
                .find(|(entry_id, _)| *entry_id == id)
                .map(|(_, cb)| Rc::clone(cb))
        });
        if let Some(cb) = cb {
            cb();
        }
    }
}

/// Writes a batch of theme settings with the live CSS rebuilt once afterwards instead of once
/// per changed key.
fn with_live_css_batched<R>(write: impl FnOnce(&gio::Settings) -> R) -> R {
    let settings = gio::Settings::new(crate::config::APP_ID);
    let was_suppressed = SUPPRESS_LIVE_CSS.with(|flag| flag.replace(true));
    let result = write(&settings);
    SUPPRESS_LIVE_CSS.with(|flag| flag.set(was_suppressed));
    if !was_suppressed {
        if let Some(provider) = LIVE_PROVIDER.with(|p| p.borrow().clone()) {
            apply_theme_css(&provider, &settings);
        }
    }
    result
}

pub(crate) fn current_bubble_style() -> BubbleStyle {
    BubbleStyle::from_u8(ACTIVE_STYLE.load(Ordering::Relaxed))
}

pub(crate) fn current_bubble_animation() -> BubbleAnimation {
    match ACTIVE_ANIMATION.load(Ordering::Relaxed) {
        1 => BubbleAnimation::Spring,
        2 => BubbleAnimation::Calm,
        3 => BubbleAnimation::Off,
        _ => BubbleAnimation::Snappy,
    }
}

pub(crate) fn current_bubble_tail_colors() -> BubbleTailColors {
    TAIL_COLORS
        .read()
        .map(|g| *g)
        .unwrap_or_default()
}

pub(crate) fn current_bubble_metrics() -> BubbleRenderMetrics {
    RENDER_METRICS
        .read()
        .map(|g| *g)
        .unwrap_or_default()
}

/// Snapshot of every setting that influences the dynamic CSS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ThemeConfig {
    pub(crate) is_dark: bool,
    pub(crate) accent_preset: String,
    pub(crate) accent_custom_color: String,
    pub(crate) bubble_theme: String,
    pub(crate) bubble_style: String,
    pub(crate) bubble_animation: String,
    pub(crate) outgoing_bubble_color: String,
    pub(crate) incoming_bubble_color: String,
    pub(crate) bubble_radius: i32,
    pub(crate) message_font_family: String,
    pub(crate) font_rendering_mode: String,
    pub(crate) message_font_size: i32,
    pub(crate) chat_list_density: String,
    pub(crate) chat_background_mode: String,
}

impl Default for ThemeConfig {
    fn default() -> Self {
        Self {
            is_dark: true,
            accent_preset: "default".to_string(),
            accent_custom_color: FALLBACK_ACCENT_HEX.to_string(),
            bubble_theme: "default".to_string(),
            bubble_style: "sculpted".to_string(),
            bubble_animation: "snappy".to_string(),
            outgoing_bubble_color: String::new(),
            incoming_bubble_color: String::new(),
            bubble_radius: 16,
            message_font_family: "inter".to_string(),
            font_rendering_mode: "crisp".to_string(),
            message_font_size: 15,
            chat_list_density: "comfortable".to_string(),
            chat_background_mode: "norvi-opaque".to_string(),
        }
    }
}

/// Accepts only `#RRGGBB` (case-insensitive) and returns it lowercased.
/// Anything else (short forms, alpha forms, names, CSS injection attempts)
/// is rejected, so sanitized values are always safe to embed in CSS.
pub(crate) fn sanitize_hex_color(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let hex = trimmed.strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(format!("#{}", hex.to_ascii_lowercase()))
}

pub(crate) fn parse_hex_rgb(hex: &str) -> Option<(u8, u8, u8)> {
    let clean = sanitize_hex_color(hex)?;
    let r = u8::from_str_radix(&clean[1..3], 16).ok()?;
    let g = u8::from_str_radix(&clean[3..5], 16).ok()?;
    let b = u8::from_str_radix(&clean[5..7], 16).ok()?;
    Some((r, g, b))
}

fn hex_to_f64_rgba(hex: &str, alpha: f64) -> (f64, f64, f64, f64) {
    let (r, g, b) = parse_hex_rgb(hex).unwrap_or((0x24, 0x57, 0xb8));
    (
        f64::from(r) / 255.0,
        f64::from(g) / 255.0,
        f64::from(b) / 255.0,
        alpha,
    )
}

/// Blends `hex` toward `target` by `amount` (`0.0..=1.0`).
pub(crate) fn blend_hex(hex: &str, target: (u8, u8, u8), amount: f64) -> String {
    let Some((r, g, b)) = parse_hex_rgb(hex) else {
        return hex.to_string();
    };
    let a = amount.clamp(0.0, 1.0);
    let mix = |c: u8, t: u8| -> u8 {
        ((f64::from(c) * (1.0 - a) + f64::from(t) * a).round()).clamp(0.0, 255.0) as u8
    };
    format!(
        "#{:02x}{:02x}{:02x}",
        mix(r, target.0),
        mix(g, target.1),
        mix(b, target.2)
    )
}

fn rgba_css(hex: &str, alpha: f64) -> String {
    let (r, g, b) = parse_hex_rgb(hex).unwrap_or((36, 87, 184));
    format!("rgba({r}, {g}, {b}, {alpha:.2})")
}

/// Derives a crisp, hue-faithful accent stroke color from any bubble hex.
/// Keeps pastel light palettes (like Classic Telegram sage `#e4f8d2`) vivid and
/// dark palettes luminous for Ribbon Accent stripes, Outline Ink strokes, and
/// Open Stream rails.
pub(crate) fn derive_strong_accent_hex(hex: &str, is_dark: bool) -> String {
    let Some((r8, g8, b8)) = parse_hex_rgb(hex) else {
        return if is_dark {
            "#5b94ff".to_string()
        } else {
            "#286dc7".to_string()
        };
    };
    let r = f64::from(r8) / 255.0;
    let g = f64::from(g8) / 255.0;
    let b = f64::from(b8) / 255.0;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let mut h = 0.0_f64;
    let l = (max + min) * 0.5;
    let s = if (max - min).abs() < f64::EPSILON {
        0.0
    } else {
        let d = max - min;
        let sat = if l > 0.5 {
            d / (2.0 - max - min)
        } else {
            d / (max + min)
        };
        if (max - r).abs() < f64::EPSILON {
            h = (g - b) / d + if g < b { 6.0 } else { 0.0 };
        } else if (max - g).abs() < f64::EPSILON {
            h = (b - r) / d + 2.0;
        } else {
            h = (r - g) / d + 4.0;
        }
        h /= 6.0;
        sat
    };

    let target_s = if s < 0.08 {
        s
    } else {
        (s * 1.15).max(if is_dark { 0.64 } else { 0.58 }).min(0.86)
    };
    let target_l = if is_dark {
        l.max(0.56).min(0.68)
    } else {
        l.min(0.42).max(0.32)
    };

    fn hue_to_rgb(p: f64, q: f64, mut t: f64) -> f64 {
        if t < 0.0 {
            t += 1.0;
        }
        if t > 1.0 {
            t -= 1.0;
        }
        if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        }
    }

    let q = if target_l < 0.5 {
        target_l * (1.0 + target_s)
    } else {
        target_l + target_s - target_l * target_s
    };
    let p = 2.0 * target_l - q;
    let to_u8 = |v: f64| (v * 255.0).round().clamp(0.0, 255.0) as u8;
    format!(
        "#{:02x}{:02x}{:02x}",
        to_u8(hue_to_rgb(p, q, h + 1.0 / 3.0)),
        to_u8(hue_to_rgb(p, q, h)),
        to_u8(hue_to_rgb(p, q, h - 1.0 / 3.0))
    )
}

/// WCAG 2.x relative luminance of an sRGB color.
fn relative_luminance(r: u8, g: u8, b: u8) -> f64 {
    fn linearize(channel: u8) -> f64 {
        let cs = f64::from(channel) / 255.0;
        if cs <= 0.04045 {
            cs / 12.92
        } else {
            ((cs + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * linearize(r) + 0.7152 * linearize(g) + 0.0722 * linearize(b)
}

/// Picks the foreground (`#ffffff` or `#141418`) with the higher WCAG
/// contrast ratio against `bg_hex`. Falls back to white for bad input.
pub(crate) fn accessible_fg_for(bg_hex: &str) -> &'static str {
    let Some((r, g, b)) = parse_hex_rgb(bg_hex) else {
        return "#ffffff";
    };
    let lum = relative_luminance(r, g, b);
    let contrast_white = 1.05 / (lum + 0.05);
    let dark_lum = relative_luminance(0x14, 0x14, 0x18);
    let contrast_dark = (lum + 0.05) / (dark_lum + 0.05);
    if contrast_dark >= contrast_white {
        "#141418"
    } else {
        "#ffffff"
    }
}

pub(crate) fn resolve_accent_hex_by_name(preset: &str, custom: &str) -> Option<String> {
    match preset {
        "sky" => Some("#2aabee".to_string()),
        "cobalt" => Some("#3584e4".to_string()),
        "norvi" => Some("#fd8024".to_string()),
        "emerald" => Some("#2ec27e".to_string()),
        "violet" => Some("#9141ac".to_string()),
        "rose" => Some("#e01b24".to_string()),
        "amber" => Some("#e5a50a".to_string()),
        "monochrome" => Some("#7a808e".to_string()),
        "custom" => Some(
            sanitize_hex_color(custom).unwrap_or_else(|| FALLBACK_ACCENT_HEX.to_string()),
        ),
        // "default" (and anything unknown) keeps the system accent.
        _ => None,
    }
}

fn resolve_accent_hex(cfg: &ThemeConfig) -> Option<String> {
    resolve_accent_hex_by_name(&cfg.accent_preset, &cfg.accent_custom_color)
}

/// Paired dark + light bubble palettes: `(outgoing, incoming, canvas_preview)`.
/// Every preset adapts cleanly to both Dark and Light modes instead of painting
/// light-mode pastels over a dark glass canvas.
pub(crate) fn bubble_palette(
    theme: &str,
    is_dark: bool,
    custom_out: &str,
    custom_in: &str,
) -> (String, String, String) {
    match (theme, is_dark) {
        ("telegram", true) => ("#2b5278".into(), "#1e2733".into(), "#111922".into()),
        ("telegram", false) => ("#e4f8d2".into(), "#ffffff".into(), "#dfe9d8".into()),
        ("norvi", true) => ("#b85016".into(), "#26252b".into(), "#171519".into()),
        ("norvi", false) => ("#ffe2c6".into(), "#f7f8fb".into(), "#ece8e4".into()),
        ("oled", true) => ("#16213b".into(), "#1f2229".into(), "#090a0d".into()),
        ("oled", false) => ("#dce7fa".into(), "#ffffff".into(), "#eaedf2".into()),
        ("forest", true) => ("#1c5a41".into(), "#1d2622".into(), "#101714".into()),
        ("forest", false) => ("#d0efd9".into(), "#f8fbf8".into(), "#e3ece6".into()),
        ("sunset", true) => ("#9e3b4a".into(), "#282128".into(), "#181318".into()),
        ("sunset", false) => ("#ffd9c9".into(), "#fffaf7".into(), "#f3e8e4".into()),
        ("violet", true) => ("#5536a8".into(), "#23212e".into(), "#14131c".into()),
        ("violet", false) => ("#e6ddff".into(), "#ffffff".into(), "#eceaf4".into()),
        ("monochrome", true) => ("#393d49".into(), "#22252d".into(), "#141519".into()),
        ("monochrome", false) => ("#dde1e9".into(), "#ffffff".into(), "#eceef2".into()),
        ("custom", dark) => {
            let out_fb = if dark {
                FALLBACK_OUTGOING_DARK_HEX
            } else {
                FALLBACK_OUTGOING_LIGHT_HEX
            };
            let in_fb = if dark {
                FALLBACK_INCOMING_DARK_HEX
            } else {
                FALLBACK_INCOMING_LIGHT_HEX
            };
            let bg = if dark { "#16181d" } else { "#e9edf3" };
            (
                sanitize_hex_color(custom_out).unwrap_or_else(|| out_fb.to_string()),
                sanitize_hex_color(custom_in).unwrap_or_else(|| in_fb.to_string()),
                bg.into(),
            )
        }
        (_, true) => ("#2457b8".into(), "#232630".into(), "#16181d".into()),
        (_, false) => ("#d6e9ff".into(), "#ffffff".into(), "#e9edf3".into()),
    }
}

/// Computes `(outgoing_hex, incoming_hex)` used for the bubble surfaces.
fn resolve_bubble_hexes(cfg: &ThemeConfig) -> (String, String) {
    let (out, inc, _) = bubble_palette(
        &cfg.bubble_theme,
        cfg.is_dark,
        &cfg.outgoing_bubble_color,
        &cfg.incoming_bubble_color,
    );
    (out, inc)
}

/// The sculpted style's top-lit relief: `(highlight, lowlight)` blend amounts toward
/// white and black for the top and bottom of a bubble's vertical gradient.
fn sculpted_relief(is_dark: bool, outgoing: bool) -> (f64, f64) {
    match (is_dark, outgoing) {
        (true, true) => (0.17, 0.14),
        (false, true) => (0.20, 0.07),
        (true, false) => (0.09, 0.15),
        (false, false) => (0.0, 0.045),
    }
}

/// Contact shadow strength of sculpted bubbles (the tail draws the same one).
fn sculpted_contact_alpha(is_dark: bool) -> f64 {
    if is_dark { 0.30 } else { 0.11 }
}

/// Computes effective `(radius, spine, tail_corner)` geometry for any style.
pub(crate) fn compute_bubble_geometry(style: BubbleStyle, raw_radius: i32) -> (i32, i32, i32) {
    let clamped = raw_radius.clamp(6, 22);
    match style {
        BubbleStyle::Sculpted => (clamped, 5.min(clamped), 4.min(clamped)),
        BubbleStyle::Pills => (clamped, 6.min(clamped), clamped),
        BubbleStyle::Glass => (clamped, 5.min(clamped), clamped),
        BubbleStyle::Card => {
            let r = clamped.min(12);
            (r, 4.min(r), r)
        }
        BubbleStyle::Ribbon => {
            let r = clamped.min(11);
            (r, 3, 3)
        }
        BubbleStyle::Droplet => {
            let r = (clamped + 4).clamp(16, 24);
            (r, 7.min(r), 10.min(r))
        }
        BubbleStyle::Outline => (clamped, 5.min(clamped), clamped),
        BubbleStyle::Chamfer => (4, 2, 0),
        BubbleStyle::Cushion => {
            let r = (clamped + 2).clamp(12, 22);
            (r, 6.min(r), r)
        }
        BubbleStyle::Prism => (clamped, 6.min(clamped), 5.min(clamped)),
        BubbleStyle::TopNotch => {
            let r = clamped.min(13);
            (r, 4.min(r), r)
        }
        BubbleStyle::Stream => (8, 3, 8),
    }
}

/// Computes the tail fill colors matching the bottom/top corner of outgoing and
/// incoming bubbles (including Sculpted and Droplet depth gradients).
fn compute_tail_colors(cfg: &ThemeConfig) -> BubbleTailColors {
    let style = BubbleStyle::from_key(&cfg.bubble_style);
    let (outgoing, incoming) = resolve_bubble_hexes(cfg);
    let (out_tail_hex, in_tail_hex, shadow_alpha) = match style {
        BubbleStyle::Sculpted => {
            let (_, out_lo) = sculpted_relief(cfg.is_dark, true);
            let (_, in_lo) = sculpted_relief(cfg.is_dark, false);
            (
                blend_hex(&outgoing, (0, 0, 0), out_lo),
                blend_hex(&incoming, (0, 0, 0), in_lo),
                sculpted_contact_alpha(cfg.is_dark),
            )
        }
        BubbleStyle::Droplet => {
            let out_dark = if cfg.is_dark { 0.10 } else { 0.06 };
            let in_hex = if cfg.is_dark {
                incoming
            } else {
                blend_hex(&incoming, (203, 213, 225), 0.06)
            };
            (blend_hex(&outgoing, (0, 0, 0), out_dark), in_hex, 0.0)
        }
        _ => (outgoing, incoming, 0.0),
    };
    BubbleTailColors {
        outgoing_rgba: hex_to_f64_rgba(&out_tail_hex, 1.0),
        incoming_rgba: hex_to_f64_rgba(&in_tail_hex, 1.0),
        shadow_alpha,
    }
}

fn compute_render_metrics(cfg: &ThemeConfig) -> BubbleRenderMetrics {
    let style = BubbleStyle::from_key(&cfg.bubble_style);
    let (radius, spine, tail_corner) = compute_bubble_geometry(style, cfg.bubble_radius);
    let (outgoing, incoming) = resolve_bubble_hexes(cfg);
    let out_hi = blend_hex(
        &outgoing,
        (255, 255, 255),
        if cfg.is_dark { 0.09 } else { 0.16 },
    );
    let out_lo = blend_hex(
        &outgoing,
        (0, 0, 0),
        if style == BubbleStyle::Droplet {
            if cfg.is_dark { 0.10 } else { 0.06 }
        } else if cfg.is_dark {
            0.08
        } else {
            0.04
        },
    );
    let in_hi = if cfg.is_dark {
        blend_hex(&incoming, (255, 255, 255), 0.05)
    } else {
        "#ffffff".to_string()
    };
    let in_lo = if cfg.is_dark {
        incoming.clone()
    } else {
        blend_hex(&incoming, (215, 223, 234), 0.08)
    };
    BubbleRenderMetrics {
        style,
        is_dark: cfg.is_dark,
        radius,
        spine,
        tail_corner,
        outgoing_hi_rgba: hex_to_f64_rgba(&out_hi, 1.0),
        outgoing_lo_rgba: hex_to_f64_rgba(&out_lo, 1.0),
        incoming_rgba: hex_to_f64_rgba(&in_lo, 1.0),
        incoming_hi_rgba: hex_to_f64_rgba(&in_hi, 1.0),
    }
}

/// Builds the complete dynamic stylesheet for `cfg`. Pure and total: every
/// value is clamped/sanitized, so malformed settings can never inject CSS.
///
/// Selectors mirror `data/resources/style.css` (`messagebubble`,
/// `messagebubble.outgoing`, `messagelabel`, `chatlist row > widget`).
pub(crate) fn build_dynamic_css(cfg: &ThemeConfig) -> String {
    let mut css = String::new();

    if let Some(accent) = resolve_accent_hex(cfg) {
        let fg = accessible_fg_for(&accent);
        css.push_str(&format!("@define-color accent_bg_color {accent};\n"));
        css.push_str(&format!("@define-color accent_color {accent};\n"));
        css.push_str(&format!("@define-color accent_fg_color {fg};\n"));
    }

    let style = BubbleStyle::from_key(&cfg.bubble_style);
    let (radius, spine, tail_corner) = compute_bubble_geometry(style, cfg.bubble_radius);

    let (outgoing, incoming) = resolve_bubble_hexes(cfg);
    let out_strong = derive_strong_accent_hex(&outgoing, cfg.is_dark);
    let is_wallpaper = cfg.chat_background_mode != "norvi-opaque";

    let mut effective_in_fg: &str = accessible_fg_for(&incoming);
    let mut effective_out_fg: &str = accessible_fg_for(&outgoing);

    // Base surface colors & visual treatments per bubble style.
    match style {
        BubbleStyle::Sculpted => {
            // Lit from above like Telegram's bubbles: a vertical gradient from a lighter
            // top to a darker bottom, a bright top rim and a shaded bottom rim, then a
            // tight contact shadow and a soft ambient one that lift the bubble off the
            // background. The ambient shadow is spread inward so it never reaches the
            // next bubble of a cluster.
            let (out_hi_amt, out_lo_amt) = sculpted_relief(cfg.is_dark, true);
            let (in_hi_amt, in_lo_amt) = sculpted_relief(cfg.is_dark, false);
            let out_hi = blend_hex(&outgoing, (255, 255, 255), out_hi_amt);
            let out_lo = blend_hex(&outgoing, (0, 0, 0), out_lo_amt);
            let in_hi = blend_hex(&incoming, (255, 255, 255), in_hi_amt);
            let in_lo = blend_hex(&incoming, (0, 0, 0), in_lo_amt);
            let contact = sculpted_contact_alpha(cfg.is_dark);
            let (in_border, out_border) = if cfg.is_dark {
                ("rgba(255, 255, 255, 0.07)", "rgba(255, 255, 255, 0.10)")
            } else {
                ("rgba(0, 0, 0, 0.06)", "rgba(0, 0, 0, 0.05)")
            };
            let (in_rim, out_rim, low_rim, ambient) = if cfg.is_dark {
                (0.11, 0.24, 0.26, 0.42)
            } else {
                (0.95, 0.45, 0.05, 0.13)
            };
            let in_shadow = format!(
                "inset 0 1px 0 rgba(255, 255, 255, {in_rim}), inset 0 -1px 0 rgba(0, 0, 0, {low_rim}), 0 1px 1.5px rgba(0, 0, 0, {contact}), 0 4px 10px -4px rgba(0, 0, 0, {ambient})"
            );
            let out_shadow = format!(
                "inset 0 1px 0 rgba(255, 255, 255, {out_rim}), inset 0 -1px 0 rgba(0, 0, 0, {low_rim}), 0 1px 1.5px rgba(0, 0, 0, {contact}), 0 4px 10px -4px rgba(0, 0, 0, {ambient})"
            );
            css.push_str(&format!(
                "messagebubble {{ background-color: {incoming}; background-image: linear-gradient(180deg, {in_hi}, {incoming} 55%, {in_lo}); color: {effective_in_fg}; border-radius: {radius}px; border: 1px solid {in_border}; box-shadow: {in_shadow}; }}\n"
            ));
            css.push_str(&format!(
                "messagebubble.outgoing {{ background-color: {outgoing}; background-image: linear-gradient(180deg, {out_hi}, {outgoing} 50%, {out_lo}); color: {effective_out_fg}; border-radius: {radius}px; border: 1px solid {out_border}; box-shadow: {out_shadow}; }}\n"
            ));
            // Media and stickers keep their own surface; only the lift remains.
            css.push_str(
                "messagebubble.media, messagebubble.outgoing.media { background-image: none; }\n",
            );
        }
        BubbleStyle::Pills => {
            let in_border = if cfg.is_dark {
                "rgba(255, 255, 255, 0.075)"
            } else {
                "rgba(0, 0, 0, 0.07)"
            };
            let out_border = if cfg.is_dark {
                "rgba(255, 255, 255, 0.08)"
            } else {
                "rgba(0, 0, 0, 0.05)"
            };
            css.push_str(&format!(
                "messagebubble {{ background-color: {incoming}; background-image: none; color: {effective_in_fg}; border-radius: {radius}px; border: 1px solid {in_border}; box-shadow: 0 1px 2px rgba(0, 0, 0, 0.14); }}\n"
            ));
            css.push_str(&format!(
                "messagebubble.outgoing {{ background-color: {outgoing}; background-image: none; color: {effective_out_fg}; border-radius: {radius}px; border: 1px solid {out_border}; box-shadow: 0 1px 3px rgba(0, 0, 0, 0.16); }}\n"
            ));
        }
        BubbleStyle::Glass => {
            let in_bg = rgba_css(&incoming, if cfg.is_dark { 0.76 } else { 0.80 });
            let out_bg = rgba_css(&outgoing, if cfg.is_dark { 0.80 } else { 0.82 });
            let in_border = if cfg.is_dark {
                "rgba(255, 255, 255, 0.14)"
            } else {
                "rgba(0, 0, 0, 0.09)"
            };
            let out_border = if cfg.is_dark {
                "rgba(255, 255, 255, 0.22)"
            } else {
                "rgba(0, 0, 0, 0.09)"
            };
            let sheen = if cfg.is_dark {
                "inset 0 1px 0 rgba(255, 255, 255, 0.18), 0 4px 12px rgba(0, 0, 0, 0.20)"
            } else {
                "inset 0 1px 0 rgba(255, 255, 255, 0.72), 0 3px 10px rgba(0, 0, 0, 0.08)"
            };
            css.push_str(&format!(
                "messagebubble {{ background-color: {in_bg}; background-image: none; color: {effective_in_fg}; border-radius: {radius}px; border: 1px solid {in_border}; box-shadow: {sheen}; }}\n"
            ));
            css.push_str(&format!(
                "messagebubble.outgoing {{ background-color: {out_bg}; background-image: none; color: {effective_out_fg}; border-radius: {radius}px; border: 1px solid {out_border}; box-shadow: {sheen}; }}\n"
            ));
        }
        BubbleStyle::Card => {
            let in_border = if cfg.is_dark {
                "rgba(255, 255, 255, 0.12)"
            } else {
                "rgba(0, 0, 0, 0.12)"
            };
            let out_border = if cfg.is_dark {
                "rgba(255, 255, 255, 0.16)"
            } else {
                "rgba(0, 0, 0, 0.10)"
            };
            css.push_str(&format!(
                "messagebubble {{ background-color: {incoming}; background-image: none; color: {effective_in_fg}; border-radius: {radius}px; border: 1px solid {in_border}; box-shadow: none; }}\n"
            ));
            css.push_str(&format!(
                "messagebubble.outgoing {{ background-color: {outgoing}; background-image: none; color: {effective_out_fg}; border-radius: {radius}px; border: 1px solid {out_border}; box-shadow: none; }}\n"
            ));
            css.push_str("messagebubble:not(.media) > box { padding: 7px 11px 6px; }\n");
        }
        BubbleStyle::Ribbon => {
            let out_rgb = parse_hex_rgb(&outgoing).unwrap_or((36, 87, 184));
            let out_tint = if cfg.is_dark {
                blend_hex(&incoming, out_rgb, 0.28)
            } else {
                blend_hex("#ffffff", out_rgb, 0.62)
            };
            effective_out_fg = accessible_fg_for(&out_tint);
            let in_border = if cfg.is_dark {
                "rgba(255, 255, 255, 0.08)"
            } else {
                "rgba(15, 23, 42, 0.08)"
            };
            let out_border = if cfg.is_dark {
                rgba_css(&outgoing, 0.34)
            } else {
                rgba_css(&out_strong, 0.24)
            };
            let shadow = if cfg.is_dark {
                "0 1px 2px rgba(0, 0, 0, 0.16)"
            } else {
                "0 1px 3px rgba(15, 23, 42, 0.05)"
            };
            css.push_str(&format!(
                "messagebubble {{ background-color: {incoming}; background-image: none; color: {effective_in_fg}; border-radius: 3px {radius}px {radius}px 3px; border: 1px solid {in_border}; border-left: 3.5px solid @accent_color; box-shadow: {shadow}; }}\n"
            ));
            css.push_str(&format!(
                "messagebubble:not(.outgoing):dir(rtl) {{ border-radius: {radius}px 3px 3px {radius}px; border-left: 1px solid {in_border}; border-right: 3.5px solid @accent_color; }}\n"
            ));
            css.push_str(&format!(
                "messagebubble.outgoing {{ background-color: {out_tint}; background-image: none; color: {effective_out_fg}; border-radius: {radius}px 3px 3px {radius}px; border: 1px solid {out_border}; border-right: 3.5px solid {out_strong}; box-shadow: {shadow}; }}\n"
            ));
            css.push_str(&format!(
                "messagebubble.outgoing:dir(rtl) {{ border-radius: 3px {radius}px {radius}px 3px; border-right: 1px solid {out_border}; border-left: 3.5px solid {out_strong}; }}\n"
            ));
            // Per-sender color stripes down incoming group clusters
            let sender_palette: &[(&str, &str)] = if cfg.is_dark {
                &[
                    ("red", "#fb6169"),
                    ("orange", "#faa357"),
                    ("violet", "#b48bf2"),
                    ("green", "#85de85"),
                    ("cyan", "#62d4e3"),
                    ("blue", "#65bdf3"),
                    ("pink", "#ff5694"),
                ]
            } else {
                &[
                    ("red", "#c03d33"),
                    ("orange", "#ce671b"),
                    ("violet", "#8544d6"),
                    ("green", "#4fad2d"),
                    ("cyan", "#2996ad"),
                    ("blue", "#168acd"),
                    ("pink", "#cd4073"),
                ]
            };
            for &(name, hex) in sender_palette {
                css.push_str(&format!(
                    "messagebubble.bubble-sender-{name}:not(.outgoing):dir(ltr) {{ border-left-color: {hex}; }}\n\
                     messagebubble.bubble-sender-{name}:not(.outgoing):dir(rtl) {{ border-right-color: {hex}; }}\n"
                ));
            }
            css.push_str("messagebubble:not(.media) > box { padding: 9px 14px 8px; }\n");
        }
        BubbleStyle::Droplet => {
            let in_hi = if cfg.is_dark {
                blend_hex(&incoming, (255, 255, 255), 0.05)
            } else {
                "#ffffff".to_string()
            };
            let in_lo = if cfg.is_dark {
                incoming.clone()
            } else {
                blend_hex(&incoming, (203, 213, 225), 0.06)
            };
            let out_hi = blend_hex(&outgoing, (255, 255, 255), if cfg.is_dark { 0.14 } else { 0.22 });
            let out_lo = blend_hex(&outgoing, (0, 0, 0), if cfg.is_dark { 0.10 } else { 0.06 });
            let in_shadow = if cfg.is_dark {
                "0 2px 8px rgba(0, 0, 0, 0.24)"
            } else {
                "0 2px 10px rgba(15, 23, 42, 0.08), 0 0 0 1px rgba(15, 23, 42, 0.04)"
            };
            let out_shadow = if cfg.is_dark {
                format!(
                    "inset 0 1px 0 rgba(255, 255, 255, 0.22), 0 3px 12px {}",
                    rgba_css(&outgoing, 0.34)
                )
            } else {
                "inset 0 1px 0 rgba(255, 255, 255, 0.55), 0 2px 8px rgba(15, 23, 42, 0.09)".to_string()
            };
            css.push_str(&format!(
                "messagebubble {{ background-color: {incoming}; background-image: linear-gradient(180deg, {in_hi}, {in_lo}); color: {effective_in_fg}; border-radius: {radius}px; border: none; box-shadow: {in_shadow}; }}\n"
            ));
            css.push_str(&format!(
                "messagebubble.outgoing {{ background-color: {outgoing}; background-image: linear-gradient(180deg, {out_hi}, {out_lo}); color: {effective_out_fg}; border-radius: {radius}px; border: none; box-shadow: {out_shadow}; }}\n"
            ));
            css.push_str("messagebubble:not(.media) > box { padding: 10px 15px 9px; }\n");
        }
        BubbleStyle::Outline => {
            effective_in_fg = if cfg.is_dark { "#f2f6ff" } else { "#141822" };
            effective_out_fg = if cfg.is_dark { "#f2f6ff" } else { "#141822" };
            let (in_bg, out_bg, in_border) = match (cfg.is_dark, is_wallpaper) {
                (true, false) => (
                    rgba_css(&incoming, 0.36),
                    rgba_css(&outgoing, 0.18),
                    "rgba(255, 255, 255, 0.17)",
                ),
                (true, true) => (
                    "rgba(18, 22, 32, 0.62)".to_string(),
                    rgba_css(&outgoing, 0.36),
                    "rgba(255, 255, 255, 0.24)",
                ),
                (false, false) => (
                    "rgba(255, 255, 255, 0.66)".to_string(),
                    rgba_css(&outgoing, 0.48),
                    "rgba(15, 23, 42, 0.17)",
                ),
                (false, true) => (
                    "rgba(255, 255, 255, 0.82)".to_string(),
                    rgba_css(&outgoing, 0.64),
                    "rgba(15, 23, 42, 0.22)",
                ),
            };
            css.push_str(&format!(
                "messagebubble {{ background-color: {in_bg}; background-image: none; color: {effective_in_fg}; border-radius: {radius}px; border: 1.25px solid {in_border}; box-shadow: none; }}\n"
            ));
            css.push_str(&format!(
                "messagebubble.outgoing {{ background-color: {out_bg}; background-image: none; color: {effective_out_fg}; border-radius: {radius}px; border: 1.5px solid {out_strong}; box-shadow: none; }}\n"
            ));
        }
        BubbleStyle::Chamfer => {
            // Cairo paints the 45° beveled architectural polygon + bevel catch-light behind child widgets.
            css.push_str(&format!(
                "messagebubble {{ background-color: transparent; background-image: none; color: {effective_in_fg}; border-radius: 4px; border: none; box-shadow: none; }}\n"
            ));
            css.push_str(&format!(
                "messagebubble.outgoing {{ background-color: transparent; background-image: none; color: {effective_out_fg}; border-radius: 4px; border: none; box-shadow: none; }}\n"
            ));
            css.push_str("messagebubble:not(.media) > box { padding: 9px 14px 8px; }\n");
            css.push_str("messagebubble messagereply { border-radius: 3px; }\n");
        }
        BubbleStyle::Cushion => {
            let in_hi = if cfg.is_dark {
                blend_hex(&incoming, (255, 255, 255), 0.14)
            } else {
                "#ffffff".to_string()
            };
            let in_lo = if cfg.is_dark {
                blend_hex(&incoming, (0, 0, 0), 0.14)
            } else {
                blend_hex(&incoming, (185, 197, 214), 0.12)
            };
            let out_hi = blend_hex(&outgoing, (255, 255, 255), if cfg.is_dark { 0.20 } else { 0.28 });
            let out_lo = blend_hex(&outgoing, (0, 0, 0), if cfg.is_dark { 0.22 } else { 0.14 });
            let (in_border, out_border, in_shadow, out_shadow) = if cfg.is_dark {
                (
                    "rgba(255, 255, 255, 0.11)",
                    "rgba(255, 255, 255, 0.18)",
                    "inset 0 2px 0 rgba(255, 255, 255, 0.18), inset 0 -3px 0 rgba(0, 0, 0, 0.34), 0 5px 12px rgba(0, 0, 0, 0.32), 0 1px 2px rgba(0, 0, 0, 0.40)",
                    "inset 0 2px 0 rgba(255, 255, 255, 0.34), inset 0 -3px 0 rgba(0, 0, 0, 0.34), 0 6px 14px rgba(0, 0, 0, 0.34), 0 1px 2px rgba(0, 0, 0, 0.38)",
                )
            } else {
                (
                    "rgba(15, 23, 42, 0.10)",
                    "rgba(15, 23, 42, 0.10)",
                    "inset 0 2px 0 rgba(255, 255, 255, 1.0), inset 0 -3px 0 rgba(15, 23, 42, 0.09), 0 5px 12px rgba(15, 23, 42, 0.10), 0 1px 2px rgba(15, 23, 42, 0.08)",
                    "inset 0 2px 0 rgba(255, 255, 255, 0.80), inset 0 -3px 0 rgba(15, 23, 42, 0.11), 0 5px 12px rgba(15, 23, 42, 0.11), 0 1px 2px rgba(15, 23, 42, 0.07)",
                )
            };
            css.push_str(&format!(
                "messagebubble {{ background-color: {incoming}; background-image: linear-gradient(180deg, {in_hi} 0%, {incoming} 52%, {in_lo} 100%); color: {effective_in_fg}; border-radius: {radius}px; border: 1px solid {in_border}; box-shadow: {in_shadow}; }}\n"
            ));
            css.push_str(&format!(
                "messagebubble.outgoing {{ background-color: {outgoing}; background-image: linear-gradient(180deg, {out_hi} 0%, {outgoing} 50%, {out_lo} 100%); color: {effective_out_fg}; border-radius: {radius}px; border: 1px solid {out_border}; box-shadow: {out_shadow}; }}\n"
            ));
            css.push_str("messagebubble:not(.media) > box { padding: 10px 14px 9px; }\n");
        }
        BubbleStyle::Prism => {
            let (in_grad, out_grad, in_shadow, out_shadow) = if cfg.is_dark {
                (
                    format!(
                        "linear-gradient(145deg, {}, {})",
                        rgba_css(&incoming, 0.76),
                        rgba_css(&incoming, 0.56)
                    ),
                    format!(
                        "linear-gradient(140deg, {}, {})",
                        rgba_css(&outgoing, 0.82),
                        rgba_css(&outgoing, 0.62)
                    ),
                    "inset 0 1px 0 rgba(255, 255, 255, 0.22), 0 6px 18px rgba(0, 0, 0, 0.24)".to_string(),
                    format!(
                        "inset 0 1px 0 rgba(255, 255, 255, 0.34), 0 7px 22px {}",
                        rgba_css(&outgoing, 0.28)
                    ),
                )
            } else {
                (
                    "linear-gradient(145deg, rgba(255, 255, 255, 0.86), rgba(255, 255, 255, 0.68))".to_string(),
                    format!(
                        "linear-gradient(140deg, {}, {})",
                        rgba_css(&outgoing, 0.82),
                        rgba_css(&outgoing, 0.66)
                    ),
                    "inset 0 1px 0 rgba(255, 255, 255, 0.92), 0 6px 18px rgba(15, 23, 42, 0.09)".to_string(),
                    "inset 0 1px 0 rgba(255, 255, 255, 0.82), 0 6px 18px rgba(15, 23, 42, 0.09)".to_string(),
                )
            };
            // Cairo paints the directional 135° specular gradient rim around the rounded perimeter.
            css.push_str(&format!(
                "messagebubble {{ background-color: transparent; background-image: {in_grad}; color: {effective_in_fg}; border-radius: {radius}px; border: 1px solid transparent; box-shadow: {in_shadow}; }}\n"
            ));
            css.push_str(&format!(
                "messagebubble.outgoing {{ background-color: transparent; background-image: {out_grad}; color: {effective_out_fg}; border-radius: {radius}px; border: 1px solid transparent; box-shadow: {out_shadow}; }}\n"
            ));
        }
        BubbleStyle::TopNotch => {
            let in_border = if cfg.is_dark {
                "rgba(255, 255, 255, 0.08)"
            } else {
                "rgba(15, 23, 42, 0.08)"
            };
            let out_border = if cfg.is_dark {
                "rgba(255, 255, 255, 0.11)"
            } else {
                "rgba(15, 23, 42, 0.07)"
            };
            let shadow = if cfg.is_dark {
                "0 1px 2px rgba(0, 0, 0, 0.18)"
            } else {
                "0 1px 3px rgba(15, 23, 42, 0.06)"
            };
            css.push_str(&format!(
                "messagebubble {{ background-color: {incoming}; background-image: none; color: {effective_in_fg}; border-radius: {radius}px; border: 1px solid {in_border}; box-shadow: {shadow}; }}\n"
            ));
            css.push_str(&format!(
                "messagebubble.outgoing {{ background-color: {outgoing}; background-image: none; color: {effective_out_fg}; border-radius: {radius}px; border: 1px solid {out_border}; box-shadow: {shadow}; }}\n"
            ));
        }
        BubbleStyle::Stream => {
            effective_in_fg = if cfg.is_dark { "#f2f6ff" } else { "#141822" };
            effective_out_fg = if cfg.is_dark { "#f2f6ff" } else { "#141822" };
            let (in_bg, in_hover, out_bg) = match (cfg.is_dark, is_wallpaper) {
                (true, false) => (
                    "transparent".to_string(),
                    "rgba(255, 255, 255, 0.045)",
                    rgba_css(&outgoing, 0.14),
                ),
                (true, true) => (
                    "rgba(14, 18, 28, 0.46)".to_string(),
                    "rgba(14, 18, 28, 0.62)",
                    rgba_css(&outgoing, 0.34),
                ),
                (false, false) => (
                    "transparent".to_string(),
                    "rgba(15, 23, 42, 0.045)",
                    rgba_css(&outgoing, 0.42),
                ),
                (false, true) => (
                    "rgba(255, 255, 255, 0.72)".to_string(),
                    "rgba(255, 255, 255, 0.86)",
                    rgba_css(&outgoing, 0.62),
                ),
            };
            css.push_str(&format!(
                "messagebubble {{ background-color: {in_bg}; background-image: none; color: {effective_in_fg}; border-radius: 8px; border: none; box-shadow: none; }}\n"
            ));
            css.push_str(&format!(
                "messagebubble:not(.outgoing):hover {{ background-color: {in_hover}; }}\n"
            ));
            css.push_str(&format!(
                "messagebubble.outgoing {{ background-color: {out_bg}; background-image: none; color: {effective_out_fg}; border-radius: 2px 8px 8px 2px; border: none; border-left: 2.5px solid {out_strong}; box-shadow: none; }}\n"
            ));
            css.push_str(&format!(
                "messagebubble.outgoing:dir(rtl) {{ border-radius: 8px 2px 2px 8px; border-left: none; border-right: 2.5px solid {out_strong}; }}\n"
            ));
            css.push_str(
                "messagebubble.outgoing:dir(ltr), messagebubble:not(.outgoing):dir(ltr) { margin-left: 6px; margin-right: 24px; }\n\
                 messagebubble.outgoing:dir(rtl), messagebubble:not(.outgoing):dir(rtl) { margin-left: 24px; margin-right: 6px; }\n\
                 messagebubble:not(.media) > box { padding: 5px 11px 5px; }\n",
            );
        }
    }

    // Consecutive message cluster corner radii (LTR & RTL).
    match style {
        BubbleStyle::Ribbon => {
            // Outer anchor edge stays crisp 3px vertical spine down the entire cluster.
            css.push_str(&format!(
                "messagebubble:not(.outgoing).group-first:dir(ltr), messagebubble:not(.outgoing).group-mid:dir(ltr), messagebubble:not(.outgoing).group-last:dir(ltr), messagebubble:not(.outgoing).group-solo:dir(ltr) {{ border-top-left-radius: 3px; border-bottom-left-radius: 3px; }}\n\
                 messagebubble.outgoing.group-first:dir(ltr), messagebubble.outgoing.group-mid:dir(ltr), messagebubble.outgoing.group-last:dir(ltr), messagebubble.outgoing.group-solo:dir(ltr) {{ border-top-right-radius: 3px; border-bottom-right-radius: 3px; }}\n\
                 messagebubble:not(.outgoing).group-first:dir(rtl), messagebubble:not(.outgoing).group-mid:dir(rtl), messagebubble:not(.outgoing).group-last:dir(rtl), messagebubble:not(.outgoing).group-solo:dir(rtl) {{ border-top-right-radius: 3px; border-bottom-right-radius: 3px; }}\n\
                 messagebubble.outgoing.group-first:dir(rtl), messagebubble.outgoing.group-mid:dir(rtl), messagebubble.outgoing.group-last:dir(rtl), messagebubble.outgoing.group-solo:dir(rtl) {{ border-top-left-radius: 3px; border-bottom-left-radius: 3px; }}\n"
            ));
        }
        BubbleStyle::TopNotch => {
            // Top-anchored pointer flattens top anchor corner on group-first/group-solo.
            css.push_str(&format!(
                "messagebubble:not(.outgoing).group-first:dir(ltr), messagebubble.outgoing.group-first:dir(rtl) {{ border-top-left-radius: 2px; border-bottom-left-radius: {spine}px; }}\n\
                 messagebubble:not(.outgoing).group-solo:dir(ltr), messagebubble.outgoing.group-solo:dir(rtl) {{ border-top-left-radius: 2px; }}\n\
                 messagebubble:not(.outgoing).group-mid:dir(ltr), messagebubble.outgoing.group-mid:dir(rtl) {{ border-top-left-radius: {spine}px; border-bottom-left-radius: {spine}px; }}\n\
                 messagebubble:not(.outgoing).group-last:dir(ltr), messagebubble.outgoing.group-last:dir(rtl) {{ border-top-left-radius: {spine}px; border-bottom-left-radius: {radius}px; }}\n\
                 messagebubble.outgoing.group-first:dir(ltr), messagebubble:not(.outgoing).group-first:dir(rtl) {{ border-top-right-radius: 2px; border-bottom-right-radius: {spine}px; }}\n\
                 messagebubble.outgoing.group-solo:dir(ltr), messagebubble:not(.outgoing).group-solo:dir(rtl) {{ border-top-right-radius: 2px; }}\n\
                 messagebubble.outgoing.group-mid:dir(ltr), messagebubble:not(.outgoing).group-mid:dir(rtl) {{ border-top-right-radius: {spine}px; border-bottom-right-radius: {spine}px; }}\n\
                 messagebubble.outgoing.group-last:dir(ltr), messagebubble:not(.outgoing).group-last:dir(rtl) {{ border-top-right-radius: {spine}px; border-bottom-right-radius: {radius}px; }}\n"
            ));
        }
        BubbleStyle::Stream => {
            css.push_str(
                "messagebubble.outgoing.group-first:dir(ltr) { border-bottom-right-radius: 3px; }\n\
                 messagebubble.outgoing.group-mid:dir(ltr) { border-top-right-radius: 3px; border-bottom-right-radius: 3px; }\n\
                 messagebubble.outgoing.group-last:dir(ltr) { border-top-right-radius: 3px; }\n\
                 messagebubble.outgoing.group-first:dir(rtl) { border-bottom-left-radius: 3px; }\n\
                 messagebubble.outgoing.group-mid:dir(rtl) { border-top-left-radius: 3px; border-bottom-left-radius: 3px; }\n\
                 messagebubble.outgoing.group-last:dir(rtl) { border-top-left-radius: 3px; }\n",
            );
        }
        BubbleStyle::Chamfer => {}
        _ => {
            css.push_str(&format!(
                "messagebubble:not(.outgoing).group-first:dir(ltr), messagebubble.outgoing.group-first:dir(rtl) {{ border-bottom-left-radius: {spine}px; }}\n\
                 messagebubble:not(.outgoing).group-mid:dir(ltr), messagebubble.outgoing.group-mid:dir(rtl) {{ border-top-left-radius: {spine}px; border-bottom-left-radius: {spine}px; }}\n\
                 messagebubble:not(.outgoing).group-last:dir(ltr), messagebubble.outgoing.group-last:dir(rtl) {{ border-top-left-radius: {spine}px; border-bottom-left-radius: {tail_corner}px; }}\n\
                 messagebubble:not(.outgoing).group-solo:dir(ltr), messagebubble.outgoing.group-solo:dir(rtl) {{ border-bottom-left-radius: {tail_corner}px; }}\n\
                 messagebubble.outgoing.group-first:dir(ltr), messagebubble:not(.outgoing).group-first:dir(rtl) {{ border-bottom-right-radius: {spine}px; }}\n\
                 messagebubble.outgoing.group-mid:dir(ltr), messagebubble:not(.outgoing).group-mid:dir(rtl) {{ border-top-right-radius: {spine}px; border-bottom-right-radius: {spine}px; }}\n\
                 messagebubble.outgoing.group-last:dir(ltr), messagebubble:not(.outgoing).group-last:dir(rtl) {{ border-top-right-radius: {spine}px; border-bottom-right-radius: {tail_corner}px; }}\n\
                 messagebubble.outgoing.group-solo:dir(ltr), messagebubble:not(.outgoing).group-solo:dir(rtl) {{ border-bottom-right-radius: {tail_corner}px; }}\n"
            ));
        }
    }

    css.push_str(&format!(
        "messagebubble messagereply label.message {{ color: {effective_in_fg}; }}\n"
    ));
    css.push_str(&format!(
        "messagebubble.outgoing messagereply label.message {{ color: {effective_out_fg}; }}\n"
    ));
    css.push_str(&format!(
        "messagebubble.outgoing link {{ color: {effective_out_fg}; }}\n"
    ));
    // This provider outranks style.css, so the bubble-less look of a
    // message of only emoji (`emoji-only`, text.rs) is repeated here.
    css.push_str(
        "messagebubble.emoji-only, messagebubble.outgoing.emoji-only { background-color: transparent; }\n",
    );
    css.push_str(
        "messagebubble.emoji-only, messagebubble.outgoing.emoji-only { background-image: none; border-color: transparent; box-shadow: none; }\n",
    );

    let media_radius = (radius - 2).clamp(4, 20);
    css.push_str(&format!(
        "messagebubble.media.media-frameless, messagebubble.outgoing.media.media-frameless {{ border-radius: {radius}px; }}\n\
         messagebubble.media mediapicture {{ border-radius: {media_radius}px; }}\n"
    ));

    // Typography: crisp typeface stack + balanced line-height & optical tracking.
    let font_size = cfg.message_font_size.clamp(11, 22);
    match cfg.message_font_family.as_str() {
        "noto" => {
            css.push_str(
                "window, popover { font-family: \"Noto Sans\", \"Inter\", \"Ubuntu Sans\", sans-serif; }\n",
            );
            css.push_str(&format!(
                "messagelabel, messagelabel label {{ font-family: \"Noto Sans\", \"Inter\", \"Ubuntu Sans\", sans-serif; font-size: {font_size}px; line-height: 1.44; font-feature-settings: \"kern\", \"liga\"; }}\n"
            ));
        }
        "system" => {
            css.push_str(&format!(
                "messagelabel, messagelabel label {{ font-size: {font_size}px; line-height: 1.44; }}\n"
            ));
        }
        // "inter" (default)
        _ => {
            css.push_str(
                "window, popover { font-family: \"Inter\", \"Noto Sans\", \"Ubuntu Sans\", sans-serif; }\n",
            );
            css.push_str(&format!(
                "messagelabel, messagelabel label {{ font-family: \"Inter\", \"Noto Sans\", \"Ubuntu Sans\", sans-serif; font-size: {font_size}px; line-height: 1.44; letter-spacing: -0.008em; font-feature-settings: \"cv05\", \"kern\", \"liga\"; }}\n"
            ));
        }
    }
    css.push_str(
        ".monospace, textview.monospace { font-family: \"Ubuntu Sans Mono\", monospace; }\n",
    );

    let row_padding = match cfg.chat_list_density.as_str() {
        "compact" => 2,
        "spacious" => 10,
        // "comfortable" (and anything unknown) matches the bundled default.
        _ => 6,
    };
    css.push_str(&format!(
        "chatlist row > widget {{ padding: {row_padding}px 0; }}\n"
    ));

    css
}

/// Applies crisp unhinted-metrics font rendering on GTK 4.16–4.22 so text on
/// 1× scale displays avoids integer-snapped "Windows 98" horizontal kerning.
pub(crate) fn apply_font_rendering(mode: &str) {
    let Some(gtk_settings) = gtk::Settings::default() else {
        return;
    };

    let set_gtk_font_rendering_nick = |nick: &str| {
        if let Some(pspec) = gtk_settings.find_property("gtk-font-rendering") {
            if let Some(enum_cls) = glib::EnumClass::with_type(pspec.value_type()) {
                if let Some(val) = enum_cls.value_by_nick(nick) {
                    gtk_settings
                        .set_property_from_value("gtk-font-rendering", &val.to_value(&enum_cls));
                }
            }
        }
    };

    match mode {
        "smooth" => {
            set_gtk_font_rendering_nick("manual");
            gtk_settings.set_gtk_hint_font_metrics(false);
            gtk_settings.set_gtk_xft_antialias(1);
            gtk_settings.set_gtk_xft_hinting(0);
            gtk_settings.set_gtk_xft_hintstyle(Some("hintnone"));
        }
        "system" => {
            set_gtk_font_rendering_nick("automatic");
            gtk_settings.reset_property("gtk-hint-font-metrics");
            gtk_settings.reset_property("gtk-xft-antialias");
            gtk_settings.reset_property("gtk-xft-hinting");
            gtk_settings.reset_property("gtk-xft-hintstyle");
        }
        // "crisp" (default: unhinted horizontal metrics + slight vertical hinting)
        _ => {
            set_gtk_font_rendering_nick("manual");
            gtk_settings.set_gtk_hint_font_metrics(false);
            gtk_settings.set_gtk_xft_antialias(1);
            gtk_settings.set_gtk_xft_hinting(1);
            gtk_settings.set_gtk_xft_hintstyle(Some("hintslight"));
        }
    }
}

/// Validates a comma-separated gradient stops string and returns it
/// normalized as `#rrggbb,#rrggbb,...` (empty stays empty).
pub(crate) fn sanitize_gradient_stops(raw: &str) -> Result<String, String> {
    let mut stops: Vec<String> = Vec::new();
    for token in raw.split(',') {
        let token = token.trim();
        if token.is_empty() {
            continue;
        }
        let clean = sanitize_hex_color(token).ok_or_else(|| {
            format!("Invalid gradient color '{token}': expected #RRGGBB")
        })?;
        stops.push(clean);
        if stops.len() > MAX_GRADIENT_STOPS {
            return Err(format!(
                "Gradient has too many colors (max {MAX_GRADIENT_STOPS})"
            ));
        }
    }
    Ok(stops.join(","))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ThemeKeyKind {
    Choice(&'static [&'static str]),
    Hex,
    OptionalHex,
    Gradient,
    Bool,
    Int(i64, i64),
}

fn theme_key_kind(key: &str) -> Option<ThemeKeyKind> {
    use ThemeKeyKind::*;
    let kind = match key {
        "color-scheme" => Choice(&["default", "light", "dark"]),
        "norvi-glass" | "chat-wallpaper-blur" => Bool,
        "chat-background-mode" => Choice(&[
            "norvi-opaque",
            "telegram-gradient",
            "custom-image",
            "custom-gradient",
            "solid-color",
        ]),
        "accent-preset" => Choice(&[
            "default",
            "sky",
            "cobalt",
            "norvi",
            "emerald",
            "violet",
            "rose",
            "amber",
            "monochrome",
            "custom",
        ]),
        "accent-custom-color" => Hex,
        "bubble-theme" => Choice(&[
            "default",
            "telegram",
            "norvi",
            "oled",
            "forest",
            "sunset",
            "violet",
            "monochrome",
            "custom",
        ]),
        "bubble-style" => Choice(&[
            "sculpted",
            "pills",
            "glass",
            "card",
            "ribbon",
            "droplet",
            "outline",
            "chamfer",
            "cushion",
            "prism",
            "top-notch",
            "stream",
        ]),
        "bubble-animation" => Choice(&["snappy", "spring", "calm", "off"]),
        "outgoing-bubble-color" | "incoming-bubble-color" => OptionalHex,
        "bubble-radius" => Int(6, 22),
        "message-font-family" => Choice(&["inter", "noto", "system"]),
        "font-rendering-mode" => Choice(&["crisp", "smooth", "system"]),
        "message-font-size" => Int(11, 22),
        "chat-list-density" => Choice(&["compact", "comfortable", "spacious"]),
        "chat-wallpaper-dim" => Int(0, 85),
        "chat-wallpaper-gradient" => Gradient,
        _ => return None,
    };
    Some(kind)
}

/// Serializes validated `(key, value)` entries as a versioned theme file.
pub(crate) fn build_theme_export_json(entries: &[(String, serde_json::Value)]) -> String {
    let mut settings = serde_json::Map::new();
    for (key, value) in entries {
        settings.insert(key.clone(), value.clone());
    }
    let root = serde_json::json!({
        "app": crate::config::APP_ID,
        "kind": "apsis-messenger-theme",
        "version": THEME_JSON_VERSION,
        "settings": settings,
    });
    serde_json::to_string_pretty(&root).unwrap_or_else(|_| "{}".to_string())
}

/// Parses and strictly validates a theme file. Accepts both the exported
/// `{ "version": 1, "settings": { ... } }` shape and a flat settings
/// object. Unknown keys are ignored for forward compatibility; every
/// recognized key must have a correctly typed, in-range value or the
/// whole import is rejected (nothing is applied partially).
/// A theme file is a few hundred bytes; anything far larger is not one.
const MAX_THEME_IMPORT_BYTES: usize = 64 * 1024;

pub(crate) fn parse_theme_import(
    json: &str,
) -> Result<Vec<(String, serde_json::Value)>, String> {
    if json.len() > MAX_THEME_IMPORT_BYTES {
        return Err("Theme file is too large".to_string());
    }
    let root: serde_json::Value =
        serde_json::from_str(json).map_err(|e| format!("Invalid theme JSON: {e}"))?;
    let obj = root
        .as_object()
        .ok_or_else(|| "Theme JSON must be an object".to_string())?;

    if let Some(version) = obj.get("version") {
        if version.as_i64() != Some(THEME_JSON_VERSION) {
            return Err("Unsupported theme JSON version".to_string());
        }
    }

    let settings_obj = match obj.get("settings") {
        Some(value) => value
            .as_object()
            .ok_or_else(|| "Theme JSON 'settings' must be an object".to_string())?,
        None => obj,
    };

    let mut entries: Vec<(String, serde_json::Value)> = Vec::new();
    for (key, value) in settings_obj {
        let Some(kind) = theme_key_kind(key) else {
            continue;
        };
        let validated = match kind {
            ThemeKeyKind::Choice(choices) => {
                let text = value
                    .as_str()
                    .ok_or_else(|| format!("Setting '{key}' must be a string"))?;
                if !choices.contains(&text) {
                    return Err(format!("Invalid value '{text}' for setting '{key}'"));
                }
                serde_json::Value::String(text.to_string())
            }
            ThemeKeyKind::Hex => {
                let text = value
                    .as_str()
                    .ok_or_else(|| format!("Setting '{key}' must be a string"))?;
                let clean = sanitize_hex_color(text).ok_or_else(|| {
                    format!("Invalid hex color for setting '{key}': expected #RRGGBB")
                })?;
                serde_json::Value::String(clean)
            }
            ThemeKeyKind::OptionalHex => {
                let text = value
                    .as_str()
                    .ok_or_else(|| format!("Setting '{key}' must be a string"))?;
                if text.trim().is_empty() {
                    serde_json::Value::String(String::new())
                } else {
                    let clean = sanitize_hex_color(text).ok_or_else(|| {
                        format!("Invalid hex color for setting '{key}': expected #RRGGBB")
                    })?;
                    serde_json::Value::String(clean)
                }
            }
            ThemeKeyKind::Gradient => {
                let text = value
                    .as_str()
                    .ok_or_else(|| format!("Setting '{key}' must be a string"))?;
                serde_json::Value::String(sanitize_gradient_stops(text)?)
            }
            ThemeKeyKind::Bool => {
                let flag = value
                    .as_bool()
                    .ok_or_else(|| format!("Setting '{key}' must be a boolean"))?;
                serde_json::Value::Bool(flag)
            }
            ThemeKeyKind::Int(min, max) => {
                let number = value
                    .as_i64()
                    .ok_or_else(|| format!("Setting '{key}' must be an integer"))?;
                if !(min..=max).contains(&number) {
                    return Err(format!(
                        "Value {number} for setting '{key}' is out of range {min}..={max}"
                    ));
                }
                serde_json::Value::Number(number.into())
            }
        };
        entries.push((key.clone(), validated));
    }

    if entries.is_empty() {
        return Err("Theme JSON contains no recognized settings".to_string());
    }
    Ok(entries)
}

/// Exports the current theme settings as a versioned JSON document.
pub(crate) fn export_theme_json() -> String {
    let settings = gio::Settings::new(crate::config::APP_ID);
    let mut entries: Vec<(String, serde_json::Value)> = Vec::new();
    for key in THEME_EXPORT_KEYS {
        if !utils::has_setting_key(&settings, key) {
            continue;
        }
        let value = match theme_key_kind(key) {
            Some(ThemeKeyKind::Bool) => serde_json::Value::Bool(settings.boolean(key)),
            Some(ThemeKeyKind::Int(_, _)) => {
                serde_json::Value::Number(i64::from(settings.int(key)).into())
            }
            Some(_) => serde_json::Value::String(settings.string(key).to_string()),
            None => continue,
        };
        entries.push((key.to_string(), value));
    }
    build_theme_export_json(&entries)
}

/// Validates `json` and, only if fully valid, applies it to GSettings.
/// Returns a short human-readable summary on success.
pub(crate) fn import_theme_json(json: &str) -> Result<String, String> {
    let entries = parse_theme_import(json)?;
    let applied = with_live_css_batched(|settings| apply_theme_entries(settings, &entries));
    Ok(format!("Applied {applied} theme settings"))
}

fn apply_theme_entries(settings: &gio::Settings, entries: &[(String, serde_json::Value)]) -> usize {
    let mut applied = 0usize;
    for (key, value) in entries {
        if !utils::has_setting_key(&settings, key) {
            continue;
        }
        let result = match value {
            serde_json::Value::String(text) => settings.set_string(key, text),
            serde_json::Value::Bool(flag) => settings.set_boolean(key, *flag),
            serde_json::Value::Number(number) => {
                let value = number
                    .as_i64()
                    .unwrap_or(0)
                    .clamp(i64::from(i32::MIN), i64::from(i32::MAX));
                settings.set_int(key, value as i32)
            }
            _ => continue,
        };
        if result.is_ok() {
            applied += 1;
        }
    }
    applied
}

/// Resets every visual customization key to its schema default.
pub(crate) fn reset_theme_to_defaults() {
    with_live_css_batched(|settings| {
        for key in THEME_EXPORT_KEYS
            .iter()
            .copied()
            .chain(std::iter::once("chat-wallpaper-path"))
        {
            if utils::has_setting_key(settings, key) {
                settings.reset(key);
            }
        }
    });
}

pub(crate) fn theme_config_from_settings(settings: &gio::Settings) -> ThemeConfig {
    let default = ThemeConfig::default();
    let string_or = |key: &str, fallback: &str| -> String {
        if utils::has_setting_key(settings, key) {
            settings.string(key).to_string()
        } else {
            fallback.to_string()
        }
    };
    let int_or = |key: &str, fallback: i32| -> i32 {
        if utils::has_setting_key(settings, key) {
            settings.int(key)
        } else {
            fallback
        }
    };
    let is_dark = adw::StyleManager::default().is_dark();
    ThemeConfig {
        is_dark,
        accent_preset: string_or("accent-preset", &default.accent_preset),
        accent_custom_color: string_or("accent-custom-color", &default.accent_custom_color),
        bubble_theme: string_or("bubble-theme", &default.bubble_theme),
        bubble_style: string_or("bubble-style", &default.bubble_style),
        bubble_animation: string_or("bubble-animation", &default.bubble_animation),
        outgoing_bubble_color: string_or(
            "outgoing-bubble-color",
            &default.outgoing_bubble_color,
        ),
        incoming_bubble_color: string_or(
            "incoming-bubble-color",
            &default.incoming_bubble_color,
        ),
        bubble_radius: int_or("bubble-radius", default.bubble_radius),
        message_font_family: string_or("message-font-family", &default.message_font_family),
        font_rendering_mode: string_or("font-rendering-mode", &default.font_rendering_mode),
        message_font_size: int_or("message-font-size", default.message_font_size),
        chat_list_density: string_or("chat-list-density", &default.chat_list_density),
        chat_background_mode: string_or("chat-background-mode", &default.chat_background_mode),
    }
}

fn apply_theme_css(provider: &gtk::CssProvider, settings: &gio::Settings) {
    let cfg = theme_config_from_settings(settings);
    let style = BubbleStyle::from_key(&cfg.bubble_style);
    ACTIVE_STYLE.store(style as u8, Ordering::Relaxed);
    ACTIVE_ANIMATION.store(
        BubbleAnimation::from_key(&cfg.bubble_animation) as u8,
        Ordering::Relaxed,
    );
    if let Ok(mut guard) = TAIL_COLORS.write() {
        *guard = compute_tail_colors(&cfg);
    }
    if let Ok(mut guard) = RENDER_METRICS.write() {
        *guard = compute_render_metrics(&cfg);
    }
    apply_font_rendering(&cfg.font_rendering_mode);
    let css = build_dynamic_css(&cfg);
    provider.load_from_bytes(&glib::Bytes::from_owned(css.into_bytes()));
    notify_theme_listeners();
}

/// Opaque reading surfaces for Messenger's settings and dialog windows, and
/// for the menus and dropdowns opened in them.
pub(crate) const READING_SURFACES_CSS: &str = "\
window.background.messenger-reading { background-color: @window_bg_color; }
window.background.media-viewer.messenger-reading { background-color: #0f1115; }
window.messenger-reading popover.background > contents,
window.messenger-reading popover.menu > contents,
window.messenger-reading popover > arrow { background-color: @popover_bg_color; }
popover.emoji-effect,
popover.emoji-effect > contents,
popover.emoji-effect > arrow,
window.messenger-reading popover.emoji-effect > contents,
window.messenger-reading popover.emoji-effect > arrow {
  background-color: transparent;
  background-image: none;
  border: none;
  border-radius: 0;
  box-shadow: none;
  padding: 0;
  margin: 0;
}
";

/// Marks a window as a reading surface (see [`READING_SURFACES_CSS`]).
pub(crate) fn mark_reading_surface(window: &impl IsA<gtk::Widget>) {
    window.add_css_class("messenger-reading");
}

/// Installs the global dynamic-CSS provider and keeps it in sync with
/// GSettings and AdwStyleManager dark/light transitions for the lifetime
/// of the process. Safe to call more than once; only the first call installs.
pub(crate) fn install_global_theme_manager() {
    static INSTALLED: AtomicBool = AtomicBool::new(false);
    if INSTALLED.swap(true, Ordering::SeqCst) {
        return;
    }

    let Some(display) = gdk::Display::default() else {
        log::warn!("No default GDK display; dynamic theme manager not installed");
        return;
    };

    let provider = gtk::CssProvider::new();
    gtk::style_context_add_provider_for_display(
        &display,
        &provider,
        gtk::STYLE_PROVIDER_PRIORITY_USER,
    );

    // Settings and dialog windows are reading surfaces. The desktop glass
    // (the user's gtk.css, also at user priority) makes every window 0.72
    // translucent, so these rules sit one step above it. The main window keeps
    // its own glass; only windows marked `messenger-reading` are opaque.
    let reading = gtk::CssProvider::new();
    reading.load_from_string(READING_SURFACES_CSS);
    gtk::style_context_add_provider_for_display(
        &display,
        &reading,
        gtk::STYLE_PROVIDER_PRIORITY_USER + 1,
    );
    let _reading: &'static mut gtk::CssProvider = Box::leak(Box::new(reading));

    let settings = gio::Settings::new(crate::config::APP_ID);
    apply_theme_css(&provider, &settings);
    LIVE_PROVIDER.with(|p| p.replace(Some(provider.clone())));

    for &key in LIVE_CSS_KEYS {
        if utils::has_setting_key(&settings, key) {
            settings.connect_changed(
                Some(key),
                clone!(#[strong] provider, move |settings, _key| {
                    // A batch applies the CSS once when it is done.
                    if !SUPPRESS_LIVE_CSS.with(Cell::get) {
                        apply_theme_css(&provider, settings);
                    }
                }),
            );
        }
    }

    // Re-evaluate dark/light paired bubble palettes whenever the effective
    // AdwStyleManager dark state changes (including Follow System transitions).
    let style_manager = adw::StyleManager::default();
    style_manager.connect_dark_notify(clone!(#[strong] provider, #[strong] settings, move |_| {
        apply_theme_css(&provider, &settings);
    }));

    // The settings object owns the `changed` handlers (which own provider
    // clones), so leak both for the process lifetime.
    let _settings: &'static mut gio::Settings = Box::leak(Box::new(settings));
    let _provider: &'static mut gtk::CssProvider = Box::leak(Box::new(provider));
}

// Tests exercise only the pure helpers: no GSettings schema, GTK display or
// main loop is required, so they run headlessly anywhere.
#[cfg(test)]
mod tests {
    use super::*;

    fn sorted(
        mut entries: Vec<(String, serde_json::Value)>,
    ) -> Vec<(String, serde_json::Value)> {
        entries.sort_by_key(|entry| entry.0.clone());
        entries
    }

    #[test]
    fn sanitize_hex_accepts_only_rrggbb() {
        assert_eq!(
            sanitize_hex_color("#2AABEE"),
            Some("#2aabee".to_string())
        );
        assert_eq!(
            sanitize_hex_color("  #3584e4  "),
            Some("#3584e4".to_string())
        );
        for bad in [
            "2AABEE",
            "#ABC",
            "#AABBCCDD",
            "#GGGGGG",
            "red",
            "",
            "#12345g",
            "#123456; } * { color: red",
            "url(javascript:alert(1))",
        ] {
            assert_eq!(sanitize_hex_color(bad), None, "should reject {bad:?}");
        }
    }

    #[test]
    fn accessible_fg_picks_higher_contrast() {
        assert_eq!(accessible_fg_for("#000000"), "#ffffff");
        assert_eq!(accessible_fg_for("#ffffff"), "#141418");
        assert_eq!(accessible_fg_for("#e5a50a"), "#141418");
        assert_eq!(accessible_fg_for("#101014"), "#ffffff");
        assert_eq!(accessible_fg_for("not-a-color"), "#ffffff");
    }

    #[test]
    fn css_default_applies_sculpted_geometry_and_inter_typography() {
        let css = build_dynamic_css(&ThemeConfig::default());
        assert!(!css.contains("@define-color accent_bg_color"));
        assert!(css.contains("border-radius: 16px;"));
        // Top-lit 3D bubbles: a vertical gradient on both sides, rims and two shadows.
        let incoming = css.lines().find(|l| l.starts_with("messagebubble {")).unwrap();
        let outgoing = css.lines().find(|l| l.starts_with("messagebubble.outgoing {")).unwrap();
        for rule in [incoming, outgoing] {
            assert!(rule.contains("linear-gradient(180deg,"), "{rule}");
            assert!(rule.contains("inset 0 1px 0 rgba(255, 255, 255,"), "{rule}");
            assert!(rule.contains("inset 0 -1px 0 rgba(0, 0, 0,"), "{rule}");
            assert!(rule.contains("0 4px 10px -4px rgba(0, 0, 0,"), "{rule}");
        }
        assert!(css.contains("font-family: \"Inter\""));
        assert!(css.contains("line-height: 1.44;"));
        assert!(css.contains("font-size: 15px;"));
        assert!(css.contains("chatlist row > widget { padding: 6px 0; }"));
    }

    #[test]
    fn sculpted_tail_matches_the_bubble_bottom_and_casts_a_shadow() {
        let mut cfg = ThemeConfig::default();
        for dark in [true, false] {
            cfg.is_dark = dark;
            let tail = compute_tail_colors(&cfg);
            let (outgoing, incoming) = resolve_bubble_hexes(&cfg);
            let (_, out_lo) = sculpted_relief(dark, true);
            let (_, in_lo) = sculpted_relief(dark, false);
            assert_eq!(tail.outgoing_rgba, hex_to_f64_rgba(&blend_hex(&outgoing, (0, 0, 0), out_lo), 1.0));
            assert_eq!(tail.incoming_rgba, hex_to_f64_rgba(&blend_hex(&incoming, (0, 0, 0), in_lo), 1.0));
            assert!(tail.shadow_alpha > 0.0);
        }
        cfg.bubble_style = "pills".into();
        assert_eq!(compute_tail_colors(&cfg).shadow_alpha, 0.0);
    }

    #[test]
    fn css_accent_presets_define_accent_colors() {
        let mut cfg = ThemeConfig::default();
        cfg.accent_preset = "sky".to_string();
        let css = build_dynamic_css(&cfg);
        assert!(css.contains("@define-color accent_bg_color #2aabee;"));
        assert!(css.contains("@define-color accent_color #2aabee;"));
        assert!(css.contains("@define-color accent_fg_color #141418;"));

        cfg.accent_preset = "norvi".to_string();
        let css = build_dynamic_css(&cfg);
        assert!(css.contains("@define-color accent_bg_color #fd8024;"));
    }

    #[test]
    fn css_custom_accent_is_sanitized_and_lowercased() {
        let mut cfg = ThemeConfig::default();
        cfg.accent_preset = "custom".to_string();
        cfg.accent_custom_color = "#FF0000".to_string();
        let css = build_dynamic_css(&cfg);
        assert!(css.contains("@define-color accent_bg_color #ff0000;"));

        cfg.accent_custom_color = "#ff0000; } * { display: none".to_string();
        let css = build_dynamic_css(&cfg);
        assert!(css.contains("@define-color accent_bg_color #3584e4;"));
        assert!(!css.contains("display: none"));
    }

    #[test]
    fn css_bubble_themes_pair_dark_and_light_and_clamp_radius() {
        let mut cfg = ThemeConfig::default();
        cfg.is_dark = true;
        cfg.bubble_theme = "oled".to_string();
        cfg.bubble_radius = 99;
        let css = build_dynamic_css(&cfg);
        assert!(css.contains("messagebubble { background-color: #1f2229;"));
        assert!(css.contains("messagebubble.outgoing { background-color: #16213b;"));
        let bubble_at = css
            .find("messagebubble.outgoing { background-color")
            .unwrap();
        let cleared_at = css
            .find("messagebubble.emoji-only, messagebubble.outgoing.emoji-only { background-color: transparent; }")
            .unwrap();
        assert!(cleared_at > bubble_at);
        assert!(css.contains("border-radius: 22px;"));
        assert!(css.contains("messagebubble.media mediapicture { border-radius: 20px; }"));

        // Telegram preset adapts cleanly between dark and light schemes
        cfg.bubble_theme = "telegram".to_string();
        cfg.is_dark = true;
        let dark_tg = build_dynamic_css(&cfg);
        assert!(dark_tg.contains("messagebubble.outgoing { background-color: #2b5278;"));
        cfg.is_dark = false;
        let light_tg = build_dynamic_css(&cfg);
        assert!(light_tg.contains("messagebubble.outgoing { background-color: #e4f8d2;"));

        cfg.bubble_radius = 1;
        let css = build_dynamic_css(&cfg);
        assert!(css.contains("border-radius: 6px;"));
    }

    #[test]
    fn css_bubble_styles_emit_distinct_treatments() {
        let mut cfg = ThemeConfig::default();
        cfg.bubble_style = "pills".into();
        let pills = build_dynamic_css(&cfg);
        assert!(pills.contains("background-image: none;"));
        assert!(pills.contains("border-bottom-left-radius: 6px;"));

        cfg.bubble_style = "glass".into();
        let glass = build_dynamic_css(&cfg);
        assert!(glass.contains("rgba("));

        cfg.bubble_style = "card".into();
        cfg.bubble_radius = 20;
        let card = build_dynamic_css(&cfg);
        assert!(card.contains("border-radius: 12px;"));
        assert!(card.contains("padding: 7px 11px 6px;"));
    }

    #[test]
    fn css_custom_bubbles_use_sanitized_colors_with_fallbacks() {
        let mut cfg = ThemeConfig::default();
        cfg.is_dark = false;
        cfg.bubble_theme = "custom".to_string();
        cfg.outgoing_bubble_color = "#112233".to_string();
        cfg.incoming_bubble_color = "inject); }".to_string();
        let css = build_dynamic_css(&cfg);
        assert!(css.contains("messagebubble.outgoing { background-color: #112233;"));
        assert!(css.contains("messagebubble { background-color: #ffffff;"));
        assert!(!css.contains("inject"));

        cfg.is_dark = true;
        let dark_css = build_dynamic_css(&cfg);
        assert!(dark_css.contains("messagebubble { background-color: #232630;"));
    }

    #[test]
    fn css_font_families_size_and_density_clamping() {
        let mut cfg = ThemeConfig::default();
        cfg.message_font_size = 99;
        cfg.chat_list_density = "compact".to_string();
        cfg.message_font_family = "noto".to_string();
        let css = build_dynamic_css(&cfg);
        assert!(css.contains("font-size: 22px;"));
        assert!(css.contains("font-family: \"Noto Sans\""));
        assert!(css.contains("padding: 2px 0;"));

        cfg.message_font_size = 5;
        cfg.chat_list_density = "spacious".to_string();
        cfg.message_font_family = "system".to_string();
        let css = build_dynamic_css(&cfg);
        assert!(css.contains("font-size: 11px;"));
        assert!(!css.contains("font-family: \"Inter\""));
        assert!(css.contains("padding: 10px 0;"));

        cfg.chat_list_density = "gigantic".to_string();
        let css = build_dynamic_css(&cfg);
        assert!(css.contains("padding: 6px 0;"));
    }

    #[test]
    fn gradient_stops_normalize_and_validate() {
        assert_eq!(sanitize_gradient_stops(""), Ok(String::new()));
        assert_eq!(
            sanitize_gradient_stops("#112233, #AABBCC"),
            Ok("#112233,#aabbcc".to_string())
        );
        assert!(sanitize_gradient_stops("#112233,banana").is_err());
    }

    fn sample_entries() -> Vec<(String, serde_json::Value)> {
        vec![
            ("color-scheme".into(), serde_json::json!("dark")),
            ("norvi-glass".into(), serde_json::json!(false)),
            ("accent-preset".into(), serde_json::json!("norvi")),
            ("accent-custom-color".into(), serde_json::json!("#123abc")),
            ("bubble-theme".into(), serde_json::json!("sunset")),
            ("bubble-style".into(), serde_json::json!("sculpted")),
            ("bubble-animation".into(), serde_json::json!("snappy")),
            ("bubble-radius".into(), serde_json::json!(18)),
            ("message-font-family".into(), serde_json::json!("inter")),
            ("font-rendering-mode".into(), serde_json::json!("crisp")),
            ("message-font-size".into(), serde_json::json!(16)),
            ("chat-list-density".into(), serde_json::json!("compact")),
            ("chat-wallpaper-dim".into(), serde_json::json!(40)),
            ("chat-wallpaper-blur".into(), serde_json::json!(true)),
            (
                "chat-wallpaper-gradient".into(),
                serde_json::json!("#0b1026,#1d3557"),
            ),
        ]
    }

    #[test]
    fn theme_json_roundtrip_preserves_entries() {
        let entries = sample_entries();
        let json = build_theme_export_json(&entries);
        assert!(json.contains("\"version\": 1"));
        let parsed = parse_theme_import(&json).expect("exported theme must re-import");
        assert_eq!(sorted(parsed), sorted(entries));
    }

    #[test]
    fn theme_json_accepts_flat_object_and_ignores_unknown_keys() {
        let parsed = parse_theme_import(
            r##"{"bubble-radius": 10, "future-key": "x", "accent-custom-color": "#AABBCC"}"##,
        )
        .expect("flat object with one unknown key must import");
        assert_eq!(
            sorted(parsed),
            sorted(vec![
                ("accent-custom-color".into(), serde_json::json!("#aabbcc")),
                ("bubble-radius".into(), serde_json::json!(10)),
            ])
        );
    }

    #[test]
    fn theme_json_rejects_invalid_input() {
        for bad in [
            "{not json",
            "[]",
            r#"{"version": 2, "settings": {"bubble-radius": 10}}"#,
            r#"{"settings": "nope"}"#,
            r#"{"settings": {}}"#,
            r#"{"settings": {"accent-preset": "neon"}}"#,
            r#"{"settings": {"color-scheme": "purple"}}"#,
            r#"{"settings": {"bubble-style": "spiky"}}"#,
            r#"{"settings": {"bubble-animation": "wobbly"}}"#,
            r#"{"settings": {"message-font-family": "comic-sans"}}"#,
            r#"{"settings": {"font-rendering-mode": "pixelated"}}"#,
            r#"{"settings": {"bubble-radius": 100}}"#,
            r#"{"settings": {"bubble-radius": "big"}}"#,
            r#"{"settings": {"message-font-size": 10}}"#,
            r#"{"settings": {"chat-wallpaper-dim": 86}}"#,
            r#"{"settings": {"accent-custom-color": "blue"}}"#,
            r##"{"settings": {"outgoing-bubble-color": "#xyzxyz"}}"##,
            r##"{"settings": {"chat-wallpaper-gradient": "#112233,oops"}}"##,
            r#"{"settings": {"norvi-glass": "yes"}}"#,
        ] {
            assert!(parse_theme_import(bad).is_err(), "should reject: {bad}");
        }
    }

    #[test]
    fn theme_key_table_covers_every_export_key() {
        for key in THEME_EXPORT_KEYS {
            assert!(theme_key_kind(key).is_some(), "missing kind for {key}");
        }
        assert!(theme_key_kind("window-width").is_none());
    }

    #[test]
    fn parse_theme_import_accepts_valid_norvi_bundle() {
        let bundle = r##"{"version":1,"settings":{"accent-preset":"norvi","color-scheme":"dark","bubble-radius":14,"message-font-size":15,"chat-wallpaper-dim":30,"norvi-glass":true}}"##;
        let parsed = parse_theme_import(bundle).expect("valid bundle");
        assert_eq!(parsed.len(), 6);
    }

    #[test]
    fn parse_theme_import_rejects_oversized_files() {
        let padding = " ".repeat(MAX_THEME_IMPORT_BYTES);
        let json = format!(r#"{{"settings": {{"bubble-radius": 14}}}}{padding}"#);
        assert!(parse_theme_import(&json).is_err());
        assert!(parse_theme_import(r#"{"settings": {"bubble-radius": 14}}"#).is_ok());
    }

    #[test]
    fn theme_listeners_may_unsubscribe_while_notified() {
        use std::cell::Cell;
        let calls = Rc::new(Cell::new(0));
        let own_id = Rc::new(Cell::new(0u64));
        let id = subscribe_theme_changes(Box::new({
            let calls = Rc::clone(&calls);
            let own_id = Rc::clone(&own_id);
            move || {
                calls.set(calls.get() + 1);
                // Unsubscribing from inside the callback used to hit a RefCell borrow panic.
                unsubscribe_theme_changes(own_id.get());
            }
        }));
        own_id.set(id);
        notify_theme_listeners();
        notify_theme_listeners();
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn parse_theme_import_rejects_unknown_keys_and_non_json() {
        assert!(parse_theme_import("not json").is_err());
        assert!(parse_theme_import(r#"{"settings":{"unknown-key":"x"}}"#).is_err());
    }

    #[test]
    fn new_bubble_styles_emit_distinct_gtk4_css_and_validate_in_theme_json() {
        let new_styles = [
            "ribbon",
            "droplet",
            "outline",
            "chamfer",
            "cushion",
            "prism",
            "top-notch",
            "stream",
        ];
        for style in new_styles {
            let parsed = parse_theme_import(&format!(r#"{{"bubble-style":"{style}"}}"#))
                .expect("every new bubble style must validate in theme JSON");
            assert_eq!(parsed[0].1, serde_json::json!(style));

            for is_dark in [true, false] {
                let mut cfg = ThemeConfig::default();
                cfg.is_dark = is_dark;
                cfg.bubble_style = style.to_string();
                let css = build_dynamic_css(&cfg);
                assert!(
                    css.contains("messagebubble.emoji-only"),
                    "emoji-only reset missing for {style}"
                );
                // Ensure no web-only unsupported CSS slipped in
                assert!(!css.contains("backdrop-filter"), "unsupported GTK4 CSS in {style}");
                assert!(!css.contains("clip-path"), "unsupported GTK4 CSS in {style}");
                assert!(!css.contains("color-mix"), "unsupported GTK4 CSS in {style}");
            }
        }

        // Spot-check signature traits
        let mut cfg = ThemeConfig::default();
        cfg.bubble_style = "ribbon".into();
        let ribbon = build_dynamic_css(&cfg);
        assert!(ribbon.contains("border-left: 3.5px solid"));
        assert!(ribbon.contains("border-right: 3.5px solid"));
        assert!(ribbon.contains("bubble-sender-orange"));

        cfg.bubble_style = "droplet".into();
        let droplet = build_dynamic_css(&cfg);
        assert!(droplet.contains("border-radius: 20px;"));
        assert!(droplet.contains("padding: 10px 15px 9px;"));

        cfg.bubble_style = "outline".into();
        cfg.chat_background_mode = "custom-gradient".into();
        let outline_wp = build_dynamic_css(&cfg);
        assert!(outline_wp.contains("rgba(18, 22, 32, 0.62)"));

        cfg.bubble_style = "cushion".into();
        let cushion = build_dynamic_css(&cfg);
        assert!(cushion.contains("inset 0 -3px 0"));

        cfg.bubble_style = "top-notch".into();
        let top_notch = build_dynamic_css(&cfg);
        assert!(top_notch.contains("border-top-left-radius: 2px;"));

        cfg.bubble_style = "stream".into();
        let stream = build_dynamic_css(&cfg);
        assert!(stream.contains("border-left: 2.5px solid"));
        assert!(BubbleStyle::Stream.left_aligns_outgoing());
        assert!(BubbleStyle::TopNotch.uses_top_avatar());
        assert!(BubbleStyle::Stream.uses_top_avatar());
    }

    #[test]
    fn strong_accent_preserves_green_hue_for_light_telegram_palette() {
        let accent = derive_strong_accent_hex("#e4f8d2", false);
        let (r, g, b) = parse_hex_rgb(&accent).expect("valid hex");
        assert!(
            g > r && g > b,
            "expected green-dominant strong accent for light Telegram green, got {accent}"
        );
    }
}
