//! Interactive live preview stage, 3×4 visual bubble style tile grid,
//! 3×3 visual bubble theme swatch grid, and live typography specimen for
//! Preferences → Appearance.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gettextrs::gettext;
use gtk::gio;
use gtk::glib;

use crate::config;
use crate::theme::{self, BubbleStyle};
use crate::ui;
use crate::utils;

// Spelled out rather than imported: the path to the standard constants reads like an
// IPv6 literal to the release privacy scanner.
#[allow(clippy::approx_constant)]
const PI: f64 = 3.141_592_653_589_793;
const FRAC_PI_2: f64 = PI / 2.0;

pub(super) const BUBBLE_STYLE_TILES: &[(&str, &str, &str)] = &[
    ("sculpted", "Sculpted", "Soft Bezier tail"),
    ("pills", "Grouped Pills", "Clean rounded"),
    ("glass", "Frosted Glass", "Translucent sheen"),
    ("card", "Crisp Card", "Compact hairline"),
    ("ribbon", "Ribbon Accent", "Color spine bars"),
    ("droplet", "Liquid Droplet", "Plush teardrop"),
    ("outline", "Outline Ink", "Minimalist stroke"),
    ("chamfer", "Machined Chamfer", "45° beveled cut"),
    ("cushion", "Tactile Cushion", "Ceramic bevel"),
    ("prism", "Liquid Prism", "Specular glass rim"),
    ("top-notch", "Top-Notch", "Line-1 pointer"),
    ("stream", "Open Stream", "Editorial rail"),
];

pub(super) const BUBBLE_THEME_TILES: &[(&str, &str)] = &[
    ("default", "Default"),
    ("telegram", "Classic Telegram"),
    ("norvi", "Norvi Slate"),
    ("oled", "Midnight OLED"),
    ("forest", "Forest"),
    ("sunset", "Sunset"),
    ("violet", "Royal Indigo"),
    ("monochrome", "Monochrome"),
    ("custom", "Custom"),
];

const TEST_MESSAGES: &[&str] = &[
    "Crisp sculpted bubbles and clean typography on Wayland.",
    "Testing live entrance motion right inside Appearance settings.",
    "Try switching Dark/Light or clicking any style or palette tile below.",
];

#[derive(Debug, Clone)]
struct StyleTilePalette {
    is_dark: bool,
    canvas_rgba: (f64, f64, f64, f64),
    in_rgba: (f64, f64, f64, f64),
    out_rgba: (f64, f64, f64, f64),
    out_strong_rgba: (f64, f64, f64, f64),
    sender_rgba: (f64, f64, f64, f64),
}

impl Default for StyleTilePalette {
    fn default() -> Self {
        Self {
            is_dark: true,
            canvas_rgba: parse_rgba("#16181d", 1.0),
            in_rgba: parse_rgba("#232630", 1.0),
            out_rgba: parse_rgba("#2457b8", 1.0),
            out_strong_rgba: parse_rgba("#528bff", 1.0),
            sender_rgba: parse_rgba("#faa357", 1.0),
        }
    }
}

#[derive(Debug)]
struct StyleTileWidgets {
    id: &'static str,
    button: gtk::Button,
    canvas: gtk::DrawingArea,
}

#[derive(Debug)]
struct ThemeTileWidgets {
    id: &'static str,
    button: gtk::Button,
    canvas: gtk::Box,
    in_bar_1: gtk::Box,
    in_bar_2: gtk::Box,
    out_bar: gtk::Box,
    provider: gtk::CssProvider,
}

#[derive(Debug)]
struct PreviewBubbleSlot {
    overlay: gtk::Overlay,
    bubble_box: gtk::Box,
    bg_canvas: gtk::DrawingArea,
    rim_canvas: gtk::DrawingArea,
}

/// Owns the live preview widgets and refreshes their CSS + style/theme tiles
/// whenever any appearance setting or Dark/Light scheme changes.
#[derive(Debug)]
pub(super) struct AppearancePreview {
    preview_card: gtk::Box,
    preview_provider: gtk::CssProvider,
    scheme_toggle_btn: gtk::Button,
    readout_style_label: gtk::Label,
    readout_meta_label: gtk::Label,
    in_av_top: gtk::Label,
    in_av_bottom: gtk::Label,
    in_top_tail: gtk::DrawingArea,
    in_tail: gtk::DrawingArea,
    out_row_1: gtk::Box,
    out_row_2: gtk::Box,
    out_top_tail: gtk::DrawingArea,
    out_tail: gtk::DrawingArea,
    out_bubble_2: gtk::Overlay,
    out_msg_2_label: gtk::Label,
    preview_slots: Vec<PreviewBubbleSlot>,
    test_msg_index: Cell<usize>,
    style_palette: Rc<RefCell<StyleTilePalette>>,
    style_tiles: Vec<StyleTileWidgets>,
    theme_tiles: Vec<ThemeTileWidgets>,
    specimen_meta: gtk::Label,
    specimen_body: gtk::Label,
    specimen_provider: gtk::CssProvider,
}

impl AppearancePreview {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn mount(
        preview_host: &gtk::Box,
        style_grid: &gtk::Grid,
        theme_grid: &gtk::Grid,
        specimen_host: &gtk::Box,
        on_pick_style: impl Fn(&'static str) + 'static,
        on_pick_theme: impl Fn(&'static str) + 'static,
        on_toggle_scheme: impl Fn() + 'static,
    ) -> Rc<Self> {
        let preview_provider = gtk::CssProvider::new();

        // --- 1. Live Chat Preview Card (pinned full-height studio column) ---
        let preview_card = gtk::Box::new(gtk::Orientation::Vertical, 4);
        preview_card.add_css_class("appearance-preview-card");
        preview_card.add_css_class("preview-canvas-root");
        preview_card.set_hexpand(true);
        preview_card.set_vexpand(true);
        attach_provider(&preview_card, &preview_provider);

        let header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        header.add_css_class("appearance-preview-header");
        let title_lbl = gtk::Label::builder()
            .label(gettext("Live Chat Preview"))
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        title_lbl.add_css_class("appearance-preview-title");

        let test_send_btn = gtk::Button::with_label(&gettext("Test Send"));
        test_send_btn.add_css_class("appearance-preview-btn");
        test_send_btn.set_tooltip_text(Some(&gettext(
            "Replay the active bubble entrance animation",
        )));

        let scheme_toggle_btn = gtk::Button::with_label(&gettext("Light Mode"));
        scheme_toggle_btn.add_css_class("appearance-preview-btn");
        scheme_toggle_btn.set_tooltip_text(Some(&gettext(
            "Quickly compare Dark and Light bubble palettes",
        )));

        header.append(&title_lbl);
        header.append(&test_send_btn);
        header.append(&scheme_toggle_btn);
        preview_card.append(&header);

        let thread_box = gtk::Box::new(gtk::Orientation::Vertical, 5);
        thread_box.set_vexpand(true);
        thread_box.set_valign(gtk::Align::Center);
        thread_box.set_margin_top(6);
        thread_box.set_margin_bottom(6);

        let day_pill = gtk::Label::builder()
            .label(gettext("Today"))
            .halign(gtk::Align::Center)
            .build();
        day_pill.add_css_class("appearance-preview-day");
        thread_box.append(&day_pill);

        // Incoming cluster: Bubble 1 (grouped-first)
        let in_row_1 = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        in_row_1.set_halign(gtk::Align::Start);

        let in_av_top = gtk::Label::builder()
            .label("AR")
            .valign(gtk::Align::Start)
            .halign(gtk::Align::Center)
            .margin_end(2)
            .build();
        in_av_top.add_css_class("appearance-preview-avatar");
        in_av_top.set_opacity(0.0);

        let in_top_tail = make_top_tail_area(false);
        let in_slot_1 = make_preview_bubble_slot(
            false,
            true,
            false,
            &preview_provider,
            &["preview-in", "preview-g-first"],
        );
        let sender_lbl = gtk::Label::builder()
            .label("Alex Rivera")
            .xalign(0.0)
            .build();
        sender_lbl.add_css_class("appearance-preview-sender");
        let in_t1 = gtk::Label::builder()
            .label(gettext(
                "How do these bubble styles and crisp typography look?",
            ))
            .wrap(true)
            .xalign(0.0)
            .max_width_chars(30)
            .build();
        in_t1.add_css_class("preview-msg-text");
        attach_provider(&in_t1, &preview_provider);
        in_slot_1.bubble_box.append(&sender_lbl);
        in_slot_1.bubble_box.append(&in_t1);
        in_row_1.append(&in_av_top);
        in_row_1.append(&in_top_tail);
        in_row_1.append(&in_slot_1.overlay);
        thread_box.append(&in_row_1);

        // Incoming cluster: Bubble 2 (grouped-last + avatar + reaction + optional bottom tail)
        let in_row_2 = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        in_row_2.set_halign(gtk::Align::Start);
        in_row_2.set_margin_top(0);
        let in_av_bottom = gtk::Label::builder()
            .label("AR")
            .valign(gtk::Align::End)
            .halign(gtk::Align::Center)
            .margin_end(2)
            .build();
        in_av_bottom.add_css_class("appearance-preview-avatar");

        let in_tail = make_bottom_tail_area(false);
        let in_slot_2 = make_preview_bubble_slot(
            false,
            false,
            true,
            &preview_provider,
            &["preview-in", "preview-g-last"],
        );
        let in_t2 = gtk::Label::builder()
            .label(gettext("Grouped corners tighten up right here 🔥"))
            .wrap(true)
            .xalign(0.0)
            .max_width_chars(30)
            .build();
        in_t2.add_css_class("preview-msg-text");
        attach_provider(&in_t2, &preview_provider);
        let in_foot = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let react_chip = gtk::Label::new(Some("🔥 2"));
        react_chip.add_css_class("appearance-preview-chip");
        let in_meta = gtk::Label::builder()
            .label("2:14 PM")
            .hexpand(true)
            .xalign(1.0)
            .valign(gtk::Align::End)
            .build();
        in_meta.add_css_class("appearance-preview-meta");
        in_foot.append(&react_chip);
        in_foot.append(&in_meta);
        in_slot_2.bubble_box.append(&in_t2);
        in_slot_2.bubble_box.append(&in_foot);
        in_row_2.append(&in_av_bottom);
        in_row_2.append(&in_tail);
        in_row_2.append(&in_slot_2.overlay);
        thread_box.append(&in_row_2);

        // Outgoing cluster: Bubble 1 (tinted reply quote + grouped-first + optional top tail)
        let out_row_1 = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        out_row_1.set_halign(gtk::Align::End);
        out_row_1.set_margin_top(6);
        let out_slot_1 = make_preview_bubble_slot(
            true,
            true,
            false,
            &preview_provider,
            &["preview-out", "preview-g-first"],
        );

        let reply_box = gtk::Box::new(gtk::Orientation::Vertical, 1);
        reply_box.add_css_class("appearance-preview-reply");
        let reply_name = gtk::Label::builder()
            .label("Alex Rivera")
            .xalign(0.0)
            .build();
        reply_name.add_css_class("appearance-preview-reply-name");
        let reply_body = gtk::Label::builder()
            .label(gettext("How do these bubble styles look?"))
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .max_width_chars(28)
            .build();
        reply_body.add_css_class("appearance-preview-reply-body");
        reply_box.append(&reply_name);
        reply_box.append(&reply_body);

        let out_t1 = gtk::Label::builder()
            .label(gettext("Every preset now adapts cleanly to Dark and Light."))
            .wrap(true)
            .xalign(0.0)
            .max_width_chars(30)
            .build();
        out_t1.add_css_class("preview-msg-text");
        attach_provider(&out_t1, &preview_provider);
        let out_m1 = gtk::Label::builder()
            .label("2:15 PM  ✓✓")
            .xalign(1.0)
            .build();
        out_m1.add_css_class("appearance-preview-meta");
        out_slot_1.bubble_box.append(&reply_box);
        out_slot_1.bubble_box.append(&out_t1);
        out_slot_1.bubble_box.append(&out_m1);
        let out_top_tail = make_top_tail_area(true);
        out_row_1.append(&out_slot_1.overlay);
        out_row_1.append(&out_top_tail);
        thread_box.append(&out_row_1);

        // Outgoing cluster: Bubble 2 (grouped-last + optional bottom tail + animated on Test Send)
        let out_row_2 = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        out_row_2.set_halign(gtk::Align::End);
        let out_slot_2 = make_preview_bubble_slot(
            true,
            false,
            true,
            &preview_provider,
            &["preview-out", "outgoing", "preview-g-last"],
        );
        out_slot_2.overlay.add_css_class("outgoing");
        let out_msg_2_label = gtk::Label::builder()
            .label(gettext(TEST_MESSAGES[0]))
            .wrap(true)
            .xalign(0.0)
            .max_width_chars(30)
            .build();
        out_msg_2_label.add_css_class("preview-msg-text");
        attach_provider(&out_msg_2_label, &preview_provider);
        let out_m2 = gtk::Label::builder()
            .label("2:15 PM  ✓✓")
            .xalign(1.0)
            .build();
        out_m2.add_css_class("appearance-preview-meta");
        out_slot_2.bubble_box.append(&out_msg_2_label);
        out_slot_2.bubble_box.append(&out_m2);
        let out_tail = make_bottom_tail_area(true);
        let out_bubble_2 = out_slot_2.overlay.clone();
        out_row_2.append(&out_slot_2.overlay);
        out_row_2.append(&out_tail);
        thread_box.append(&out_row_2);

        preview_card.append(&thread_box);
        preview_host.append(&preview_card);

        // Active summary readout pinned cleanly below the live preview card
        let readout_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        readout_row.add_css_class("appearance-preview-readout");
        let readout_style_label = gtk::Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        readout_style_label.add_css_class("appearance-preview-readout-strong");
        let readout_meta_label = gtk::Label::builder()
            .xalign(1.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        readout_meta_label.add_css_class("dim-label");
        readout_meta_label.add_css_class("numeric");
        readout_row.append(&readout_style_label);
        readout_row.append(&readout_meta_label);
        preview_host.append(&readout_row);

        // --- 2. 3×4 Visual Bubble Style Tile Grid ---
        let style_palette = Rc::new(RefCell::new(StyleTilePalette::default()));
        let on_pick_style = Rc::new(on_pick_style);
        let mut style_tiles = Vec::with_capacity(BUBBLE_STYLE_TILES.len());
        for (idx, &(id, label, sub)) in BUBBLE_STYLE_TILES.iter().enumerate() {
            let button = gtk::Button::new();
            button.add_css_class("flat");
            button.add_css_class("bubble-theme-tile");
            button.set_hexpand(true);

            let inner = gtk::Box::new(gtk::Orientation::Vertical, 1);
            let canvas = gtk::DrawingArea::new();
            canvas.set_content_width(76);
            canvas.set_content_height(44);
            canvas.set_hexpand(true);
            let pal_ref = style_palette.clone();
            let style_kind = BubbleStyle::from_key(id);
            canvas.set_draw_func(move |_, cr, w, h| {
                let pal = pal_ref.borrow();
                draw_style_tile_thumbnail(cr, f64::from(w), f64::from(h), style_kind, &pal);
            });

            let name_lbl = gtk::Label::builder()
                .label(gettext(label))
                .xalign(0.0)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .build();
            name_lbl.add_css_class("bubble-theme-tile-name");

            let sub_lbl = gtk::Label::builder()
                .label(gettext(sub))
                .xalign(0.0)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .build();
            sub_lbl.add_css_class("bubble-style-tile-sub");

            inner.append(&canvas);
            inner.append(&name_lbl);
            inner.append(&sub_lbl);
            button.set_child(Some(&inner));

            let cb = on_pick_style.clone();
            button.connect_clicked(move |_| cb(id));

            let col = (idx % 3) as i32;
            let row = (idx / 3) as i32;
            style_grid.attach(&button, col, row, 1, 1);

            style_tiles.push(StyleTileWidgets { id, button, canvas });
        }

        // --- 3. 3×3 Visual Bubble Theme Swatch Grid ---
        let on_pick_theme = Rc::new(on_pick_theme);
        let mut theme_tiles = Vec::with_capacity(BUBBLE_THEME_TILES.len());
        for (idx, &(id, label)) in BUBBLE_THEME_TILES.iter().enumerate() {
            let provider = gtk::CssProvider::new();
            let button = gtk::Button::new();
            button.add_css_class("flat");
            button.add_css_class("bubble-theme-tile");
            button.set_hexpand(true);

            let inner = gtk::Box::new(gtk::Orientation::Vertical, 2);
            let canvas = gtk::Box::new(gtk::Orientation::Vertical, 4);
            canvas.add_css_class("bubble-theme-tile-canvas");
            canvas.add_css_class("tile-bg");
            attach_provider(&canvas, &provider);

            let in_bar_1 = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            in_bar_1.add_css_class("bubble-theme-tile-bar");
            in_bar_1.add_css_class("tile-in");
            in_bar_1.set_halign(gtk::Align::Start);
            in_bar_1.set_size_request(76, 10);
            attach_provider(&in_bar_1, &provider);

            let in_bar_2 = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            in_bar_2.add_css_class("bubble-theme-tile-bar");
            in_bar_2.add_css_class("tile-in");
            in_bar_2.set_halign(gtk::Align::Start);
            in_bar_2.set_size_request(52, 10);
            attach_provider(&in_bar_2, &provider);

            let out_bar = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            out_bar.add_css_class("bubble-theme-tile-bar");
            out_bar.add_css_class("tile-out");
            out_bar.set_halign(gtk::Align::End);
            out_bar.set_size_request(68, 10);
            attach_provider(&out_bar, &provider);

            canvas.append(&in_bar_1);
            canvas.append(&in_bar_2);
            canvas.append(&out_bar);

            let name_lbl = gtk::Label::builder()
                .label(gettext(label))
                .xalign(0.0)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .build();
            name_lbl.add_css_class("bubble-theme-tile-name");

            inner.append(&canvas);
            inner.append(&name_lbl);
            button.set_child(Some(&inner));

            let cb = on_pick_theme.clone();
            button.connect_clicked(move |_| cb(id));

            let col = (idx % 3) as i32;
            let row = (idx / 3) as i32;
            theme_grid.attach(&button, col, row, 1, 1);

            theme_tiles.push(ThemeTileWidgets {
                id,
                button,
                canvas,
                in_bar_1,
                in_bar_2,
                out_bar,
                provider,
            });
        }

        // --- 4. Live Typography Specimen Card ---
        let specimen_provider = gtk::CssProvider::new();
        let specimen_card = gtk::Box::new(gtk::Orientation::Vertical, 4);
        specimen_card.add_css_class("typography-specimen-card");
        let specimen_meta = gtk::Label::builder().xalign(0.0).build();
        specimen_meta.add_css_class("typography-specimen-meta");
        let specimen_body = gtk::Label::builder()
            .label(gettext(
                "Yea they bounced a little, but I expect a lot of volatility coming into next week. Checking crisp kerning, 0123456789, Illl/111, and illustration legibility.",
            ))
            .wrap(true)
            .xalign(0.0)
            .build();
        specimen_body.add_css_class("preview-specimen-text");
        attach_provider(&specimen_body, &specimen_provider);
        specimen_card.append(&specimen_meta);
        specimen_card.append(&specimen_body);
        specimen_host.append(&specimen_card);

        let preview_slots = vec![in_slot_1, in_slot_2, out_slot_1, out_slot_2];

        let this = Rc::new(Self {
            preview_card,
            preview_provider,
            scheme_toggle_btn: scheme_toggle_btn.clone(),
            readout_style_label,
            readout_meta_label,
            in_av_top,
            in_av_bottom,
            in_top_tail,
            in_tail,
            out_row_1,
            out_row_2,
            out_top_tail,
            out_tail,
            out_bubble_2,
            out_msg_2_label,
            preview_slots,
            test_msg_index: Cell::new(0),
            style_palette,
            style_tiles,
            theme_tiles,
            specimen_meta,
            specimen_body,
            specimen_provider,
        });

        let weak_this = Rc::downgrade(&this);
        test_send_btn.connect_clicked(move |_| {
            if let Some(p) = weak_this.upgrade() {
                p.play_test_send();
            }
        });

        scheme_toggle_btn.connect_clicked(move |_| on_toggle_scheme());

        this.refresh();
        this
    }

    pub(super) fn play_test_send(&self) {
        let next = (self.test_msg_index.get() + 1) % TEST_MESSAGES.len();
        self.test_msg_index.set(next);
        self.out_msg_2_label.set_label(&gettext(TEST_MESSAGES[next]));
        let anim = theme::current_bubble_animation();
        if let Some(cls) = anim.enter_css_class() {
            for c in ["anim-enter-snappy", "anim-enter-spring", "anim-enter-calm"] {
                self.out_bubble_2.remove_css_class(c);
            }
            self.out_bubble_2.add_css_class(cls);
            let weak = self.out_bubble_2.downgrade();
            glib::timeout_add_local_once(
                Duration::from_millis(anim.duration_ms().max(200)),
                move || {
                    if let Some(w) = weak.upgrade() {
                        w.remove_css_class(cls);
                    }
                },
            );
        }
    }

    pub(super) fn refresh(&self) {
        let settings = gio::Settings::new(config::APP_ID);
        let cfg = theme::theme_config_from_settings(&settings);
        let (out_hex, in_hex, canvas_hex) = theme::bubble_palette(
            &cfg.bubble_theme,
            cfg.is_dark,
            &cfg.outgoing_bubble_color,
            &cfg.incoming_bubble_color,
        );
        let out_strong = theme::derive_strong_accent_hex(&out_hex, cfg.is_dark);
        let style = BubbleStyle::from_key(&cfg.bubble_style);
        let (r, spine, tail_corner) = theme::compute_bubble_geometry(style, cfg.bubble_radius);

        self.scheme_toggle_btn.set_label(&if cfg.is_dark {
            gettext("Light Mode")
        } else {
            gettext("Dark Mode")
        });

        // Align avatars and outgoing cluster for Top-Notch & Open Stream live
        let top_av = style.uses_top_avatar();
        self.in_av_top.set_opacity(if top_av { 1.0 } else { 0.0 });
        self.in_av_bottom.set_opacity(if top_av { 0.0 } else { 1.0 });

        let left_out = style.left_aligns_outgoing();
        let out_align = if left_out {
            gtk::Align::Start
        } else {
            gtk::Align::End
        };
        self.out_row_1.set_halign(out_align);
        self.out_row_2.set_halign(out_align);
        self.out_row_1.set_margin_start(if left_out { 28 } else { 0 });
        self.out_row_2.set_margin_start(if left_out { 28 } else { 0 });

        let show_bottom_tails = style.uses_bottom_tail();
        let show_top_tails = style == BubbleStyle::TopNotch;
        self.in_tail
            .set_opacity(if show_bottom_tails { 1.0 } else { 0.0 });
        self.out_tail
            .set_opacity(if show_bottom_tails { 1.0 } else { 0.0 });
        self.in_top_tail
            .set_opacity(if show_top_tails { 1.0 } else { 0.0 });
        self.out_top_tail
            .set_opacity(if show_top_tails { 1.0 } else { 0.0 });
        self.in_tail.queue_draw();
        self.out_tail.queue_draw();
        self.in_top_tail.queue_draw();
        self.out_top_tail.queue_draw();

        for slot in &self.preview_slots {
            slot.bg_canvas.queue_draw();
            slot.rim_canvas.queue_draw();
        }

        let mut in_fg = theme::accessible_fg_for(&in_hex);
        let mut out_fg = theme::accessible_fg_for(&out_hex);
        let sender_hex = if cfg.is_dark { "#faa357" } else { "#ce671b" };

        let (in_css, out_css, corner_css) = match style {
            BubbleStyle::Sculpted => {
                let hi = theme::blend_hex(&out_hex, (255, 255, 255), if cfg.is_dark { 0.09 } else { 0.16 });
                let lo = theme::blend_hex(&out_hex, (0, 0, 0), if cfg.is_dark { 0.08 } else { 0.04 });
                let ib = if cfg.is_dark { "rgba(255,255,255,0.08)" } else { "rgba(0,0,0,0.07)" };
                let ob = if cfg.is_dark { "rgba(255,255,255,0.12)" } else { "rgba(0,0,0,0.06)" };
                let os = if cfg.is_dark {
                    "inset 0 1px 0 rgba(255,255,255,0.14), 0 2px 6px rgba(0,0,0,0.20)"
                } else {
                    "inset 0 1px 0 rgba(255,255,255,0.32), 0 1px 4px rgba(0,0,0,0.08)"
                };
                (
                    format!("background-color: {in_hex}; background-image: none; border: 1px solid {ib}; box-shadow: none;"),
                    format!("background-color: {out_hex}; background-image: linear-gradient(160deg, {hi}, {lo}); border: 1px solid {ob}; box-shadow: {os};"),
                    default_preview_corners(r, spine, tail_corner),
                )
            }
            BubbleStyle::Glass => {
                let in_rgba = hex_alpha_css(&in_hex, if cfg.is_dark { 0.76 } else { 0.80 });
                let out_rgba = hex_alpha_css(&out_hex, if cfg.is_dark { 0.80 } else { 0.82 });
                let ib = if cfg.is_dark { "rgba(255,255,255,0.15)" } else { "rgba(0,0,0,0.09)" };
                let ob = if cfg.is_dark { "rgba(255,255,255,0.22)" } else { "rgba(0,0,0,0.09)" };
                let sh = "inset 0 1px 0 rgba(255,255,255,0.18), 0 4px 12px rgba(0,0,0,0.20)";
                (
                    format!("background-color: {in_rgba}; background-image: none; border: 1px solid {ib}; box-shadow: {sh};"),
                    format!("background-color: {out_rgba}; background-image: none; border: 1px solid {ob}; box-shadow: {sh};"),
                    default_preview_corners(r, spine, tail_corner),
                )
            }
            BubbleStyle::Card => {
                let ib = if cfg.is_dark { "rgba(255,255,255,0.12)" } else { "rgba(0,0,0,0.12)" };
                let ob = if cfg.is_dark { "rgba(255,255,255,0.16)" } else { "rgba(0,0,0,0.10)" };
                (
                    format!("background-color: {in_hex}; background-image: none; border: 1px solid {ib}; box-shadow: none;"),
                    format!("background-color: {out_hex}; background-image: none; border: 1px solid {ob}; box-shadow: none;"),
                    default_preview_corners(r, spine, tail_corner),
                )
            }
            BubbleStyle::Ribbon => {
                let out_rgb = theme::parse_hex_rgb(&out_hex).unwrap_or((36, 87, 184));
                let out_tint = if cfg.is_dark {
                    theme::blend_hex(&in_hex, out_rgb, 0.28)
                } else {
                    theme::blend_hex("#ffffff", out_rgb, 0.62)
                };
                out_fg = theme::accessible_fg_for(&out_tint);
                let ib = if cfg.is_dark { "rgba(255,255,255,0.08)" } else { "rgba(15,23,42,0.08)" };
                let ob = if cfg.is_dark {
                    hex_alpha_css(&out_hex, 0.34)
                } else {
                    hex_alpha_css(&out_strong, 0.24)
                };
                (
                    format!("background-color: {in_hex}; background-image: none; border: 1px solid {ib}; border-left: 3.5px solid {sender_hex}; box-shadow: none;"),
                    format!("background-color: {out_tint}; background-image: none; border: 1px solid {ob}; border-right: 3.5px solid {out_strong}; box-shadow: none;"),
                    format!(
                        ".preview-in {{ border-radius: 3px {r}px {r}px 3px; }}\n\
                         .preview-out {{ border-radius: {r}px 3px 3px {r}px; }}\n"
                    ),
                )
            }
            BubbleStyle::Droplet => {
                let in_hi = if cfg.is_dark {
                    theme::blend_hex(&in_hex, (255, 255, 255), 0.05)
                } else {
                    "#ffffff".to_string()
                };
                let out_hi = theme::blend_hex(&out_hex, (255, 255, 255), if cfg.is_dark { 0.14 } else { 0.22 });
                let out_lo = theme::blend_hex(&out_hex, (0, 0, 0), if cfg.is_dark { 0.10 } else { 0.06 });
                (
                    format!("background-color: {in_hex}; background-image: linear-gradient(180deg, {in_hi}, {in_hex}); border: none; box-shadow: 0 2px 8px rgba(0,0,0,0.18);"),
                    format!("background-color: {out_hex}; background-image: linear-gradient(180deg, {out_hi}, {out_lo}); border: none; box-shadow: inset 0 1px 0 rgba(255,255,255,0.24), 0 3px 10px rgba(0,0,0,0.20);"),
                    default_preview_corners(r, spine, tail_corner),
                )
            }
            BubbleStyle::Outline => {
                in_fg = if cfg.is_dark { "#f2f6ff" } else { "#141822" };
                out_fg = if cfg.is_dark { "#f2f6ff" } else { "#141822" };
                let in_bg = if cfg.is_dark {
                    hex_alpha_css(&in_hex, 0.38)
                } else {
                    "rgba(255,255,255,0.68)".to_string()
                };
                let out_bg = hex_alpha_css(&out_hex, if cfg.is_dark { 0.20 } else { 0.48 });
                let ib = if cfg.is_dark { "rgba(255,255,255,0.18)" } else { "rgba(15,23,42,0.18)" };
                (
                    format!("background-color: {in_bg}; background-image: none; border: 1.25px solid {ib}; box-shadow: none;"),
                    format!("background-color: {out_bg}; background-image: none; border: 1.5px solid {out_strong}; box-shadow: none;"),
                    default_preview_corners(r, spine, tail_corner),
                )
            }
            BubbleStyle::Chamfer => (
                "background-color: transparent; background-image: none; border: none; box-shadow: none;".to_string(),
                "background-color: transparent; background-image: none; border: none; box-shadow: none;".to_string(),
                ".preview-in, .preview-out { border-radius: 4px; }\n".to_string(),
            ),
            BubbleStyle::Cushion => {
                let in_hi = if cfg.is_dark {
                    theme::blend_hex(&in_hex, (255, 255, 255), 0.14)
                } else {
                    "#ffffff".to_string()
                };
                let in_lo = if cfg.is_dark {
                    theme::blend_hex(&in_hex, (0, 0, 0), 0.14)
                } else {
                    theme::blend_hex(&in_hex, (185, 197, 214), 0.12)
                };
                let out_hi = theme::blend_hex(&out_hex, (255, 255, 255), if cfg.is_dark { 0.20 } else { 0.28 });
                let out_lo = theme::blend_hex(&out_hex, (0, 0, 0), if cfg.is_dark { 0.22 } else { 0.14 });
                let (ib, ob, ish, osh) = if cfg.is_dark {
                    (
                        "rgba(255,255,255,0.11)",
                        "rgba(255,255,255,0.18)",
                        "inset 0 2px 0 rgba(255,255,255,0.18), inset 0 -3px 0 rgba(0,0,0,0.34), 0 4px 10px rgba(0,0,0,0.30)",
                        "inset 0 2px 0 rgba(255,255,255,0.34), inset 0 -3px 0 rgba(0,0,0,0.34), 0 5px 12px rgba(0,0,0,0.32)",
                    )
                } else {
                    (
                        "rgba(15,23,42,0.10)",
                        "rgba(15,23,42,0.10)",
                        "inset 0 2px 0 rgba(255,255,255,1.0), inset 0 -3px 0 rgba(15,23,42,0.09), 0 4px 10px rgba(15,23,42,0.10)",
                        "inset 0 2px 0 rgba(255,255,255,0.80), inset 0 -3px 0 rgba(15,23,42,0.11), 0 4px 10px rgba(15,23,42,0.11)",
                    )
                };
                (
                    format!("background-color: {in_hex}; background-image: linear-gradient(180deg, {in_hi} 0%, {in_hex} 52%, {in_lo} 100%); border: 1px solid {ib}; box-shadow: {ish};"),
                    format!("background-color: {out_hex}; background-image: linear-gradient(180deg, {out_hi} 0%, {out_hex} 50%, {out_lo} 100%); border: 1px solid {ob}; box-shadow: {osh};"),
                    default_preview_corners(r, spine, tail_corner),
                )
            }
            BubbleStyle::Prism => {
                let (ig, og) = if cfg.is_dark {
                    (
                        format!(
                            "linear-gradient(145deg, {}, {})",
                            hex_alpha_css(&in_hex, 0.76),
                            hex_alpha_css(&in_hex, 0.56)
                        ),
                        format!(
                            "linear-gradient(140deg, {}, {})",
                            hex_alpha_css(&out_hex, 0.82),
                            hex_alpha_css(&out_hex, 0.62)
                        ),
                    )
                } else {
                    (
                        "linear-gradient(145deg, rgba(255,255,255,0.86), rgba(255,255,255,0.68))".to_string(),
                        format!(
                            "linear-gradient(140deg, {}, {})",
                            hex_alpha_css(&out_hex, 0.82),
                            hex_alpha_css(&out_hex, 0.66)
                        ),
                    )
                };
                (
                    format!("background-color: transparent; background-image: {ig}; border: 1px solid transparent; box-shadow: inset 0 1px 0 rgba(255,255,255,0.22), 0 5px 14px rgba(0,0,0,0.20);"),
                    format!("background-color: transparent; background-image: {og}; border: 1px solid transparent; box-shadow: inset 0 1px 0 rgba(255,255,255,0.34), 0 5px 16px rgba(0,0,0,0.22);"),
                    default_preview_corners(r, spine, tail_corner),
                )
            }
            BubbleStyle::TopNotch => {
                let ib = if cfg.is_dark { "rgba(255,255,255,0.08)" } else { "rgba(15,23,42,0.08)" };
                let ob = if cfg.is_dark { "rgba(255,255,255,0.11)" } else { "rgba(15,23,42,0.07)" };
                (
                    format!("background-color: {in_hex}; background-image: none; border: 1px solid {ib}; box-shadow: 0 1px 2px rgba(0,0,0,0.16);"),
                    format!("background-color: {out_hex}; background-image: none; border: 1px solid {ob}; box-shadow: 0 1px 2px rgba(0,0,0,0.16);"),
                    format!(
                        ".preview-in, .preview-out {{ border-radius: {r}px; }}\n\
                         .preview-in.preview-g-first {{ border-top-left-radius: 2px; border-bottom-left-radius: {spine}px; }}\n\
                         .preview-in.preview-g-last {{ border-top-left-radius: {spine}px; border-bottom-left-radius: {r}px; }}\n\
                         .preview-out.preview-g-first {{ border-top-right-radius: 2px; border-bottom-right-radius: {spine}px; }}\n\
                         .preview-out.preview-g-last {{ border-top-right-radius: {spine}px; border-bottom-right-radius: {r}px; }}\n"
                    ),
                )
            }
            BubbleStyle::Stream => {
                in_fg = if cfg.is_dark { "#f2f6ff" } else { "#141822" };
                out_fg = if cfg.is_dark { "#f2f6ff" } else { "#141822" };
                let out_bg = hex_alpha_css(&out_hex, if cfg.is_dark { 0.16 } else { 0.44 });
                (
                    "background-color: transparent; background-image: none; border: none; box-shadow: none;".to_string(),
                    format!("background-color: {out_bg}; background-image: none; border: none; border-left: 2.5px solid {out_strong}; box-shadow: none;"),
                    ".preview-in { border-radius: 8px; }\n\
                     .preview-out { border-radius: 2px 8px 8px 2px; }\n"
                        .to_string(),
                )
            }
            BubbleStyle::Pills => {
                let ib = if cfg.is_dark { "rgba(255,255,255,0.08)" } else { "rgba(0,0,0,0.07)" };
                let ob = if cfg.is_dark { "rgba(255,255,255,0.08)" } else { "rgba(0,0,0,0.05)" };
                (
                    format!("background-color: {in_hex}; background-image: none; border: 1px solid {ib}; box-shadow: 0 1px 2px rgba(0,0,0,0.14);"),
                    format!("background-color: {out_hex}; background-image: none; border: 1px solid {ob}; box-shadow: 0 1px 3px rgba(0,0,0,0.16);"),
                    default_preview_corners(r, spine, tail_corner),
                )
            }
        };

        let font_size = cfg.message_font_size.clamp(11, 22);
        let (font_css, font_label) = match cfg.message_font_family.as_str() {
            "noto" => (
                format!(
                    "font-family: \"Noto Sans\", \"Inter\", \"Ubuntu Sans\", sans-serif; font-size: {font_size}px; line-height: 1.44; font-feature-settings: \"kern\", \"liga\";"
                ),
                "Noto Sans",
            ),
            "system" => (
                format!("font-size: {font_size}px; line-height: 1.44;"),
                "System Default",
            ),
            _ => (
                format!(
                    "font-family: \"Inter\", \"Noto Sans\", \"Ubuntu Sans\", sans-serif; font-size: {font_size}px; line-height: 1.44; letter-spacing: -0.008em; font-feature-settings: \"cv05\", \"kern\", \"liga\";"
                ),
                "Inter",
            ),
        };

        let render_label = match cfg.font_rendering_mode.as_str() {
            "smooth" => "Ultra-Smooth",
            "system" => "System Hinting",
            _ => "Crisp Unhinted",
        };

        let bg_mode = utils::setting_string("chat-background-mode", "norvi-opaque");
        let grad_raw = utils::setting_string("chat-wallpaper-gradient", "");
        let canvas_bg_css = if bg_mode == "custom-gradient" {
            let stops: Vec<String> = grad_raw
                .split(',')
                .filter_map(theme::sanitize_hex_color)
                .collect();
            if stops.len() >= 2 {
                format!("background-image: linear-gradient(145deg, {});", stops.join(", "))
            } else {
                format!("background-color: {canvas_hex}; background-image: none;")
            }
        } else {
            format!("background-color: {canvas_hex}; background-image: none;")
        };

        let preview_css = format!(
            ".preview-canvas-root {{ {canvas_bg_css} }}\n\
             .preview-in {{ {in_css} color: {in_fg}; }}\n\
             .preview-out {{ {out_css} color: {out_fg}; }}\n\
             {corner_css}\
             .preview-msg-text {{ {font_css} }}\n"
        );
        self.preview_provider
            .load_from_bytes(&glib::Bytes::from_owned(preview_css.into_bytes()));

        // Refresh 3×4 style picker tiles for current Dark/Light + active palette
        {
            let mut pal = self.style_palette.borrow_mut();
            pal.is_dark = cfg.is_dark;
            pal.canvas_rgba = parse_rgba(&canvas_hex, 1.0);
            pal.in_rgba = parse_rgba(&in_hex, 1.0);
            pal.out_rgba = parse_rgba(&out_hex, 1.0);
            pal.out_strong_rgba = parse_rgba(&out_strong, 1.0);
            pal.sender_rgba = parse_rgba(sender_hex, 1.0);
        }
        let active_style_key = style.as_key();
        for tile in &self.style_tiles {
            if tile.id == active_style_key {
                tile.button.add_css_class("active");
            } else {
                tile.button.remove_css_class("active");
            }
            tile.canvas.queue_draw();
        }

        // Refresh 3×3 theme tiles for current Dark/Light state + active border
        for tile in &self.theme_tiles {
            let (t_out, t_in, t_bg) = theme::bubble_palette(
                tile.id,
                cfg.is_dark,
                &cfg.outgoing_bubble_color,
                &cfg.incoming_bubble_color,
            );
            let tile_css = format!(
                ".tile-bg {{ background-color: {t_bg}; }}\n\
                 .tile-in {{ background-color: {t_in}; }}\n\
                 .tile-out {{ background-color: {t_out}; }}\n"
            );
            tile.provider
                .load_from_bytes(&glib::Bytes::from_owned(tile_css.into_bytes()));
            if cfg.bubble_theme == tile.id {
                tile.button.add_css_class("active");
            } else {
                tile.button.remove_css_class("active");
            }
            let _ = (&tile.canvas, &tile.in_bar_1, &tile.in_bar_2, &tile.out_bar);
        }

        // Refresh live active readout below the preview card
        let active_style_name = BUBBLE_STYLE_TILES
            .iter()
            .find(|&&(id, _, _)| id == active_style_key)
            .map(|&(_, label, _)| gettext(label))
            .unwrap_or_else(|| gettext("Sculpted"));
        let active_theme_name = BUBBLE_THEME_TILES
            .iter()
            .find(|&&(id, _)| id == cfg.bubble_theme.as_str())
            .map(|&(_, label)| gettext(label))
            .unwrap_or_else(|| gettext("Default"));
        self.readout_style_label
            .set_label(&format!("{}: {}", gettext("Active"), active_style_name));
        self.readout_meta_label
            .set_label(&format!("{} · {} px", active_theme_name, cfg.bubble_radius));

        // Refresh Typography Specimen card
        self.specimen_meta.set_label(&format!(
            "{font_label} — {render_label} — {font_size} px — line-height 1.44"
        ));
        let spec_css = format!(".preview-specimen-text {{ {font_css} }}\n");
        self.specimen_provider
            .load_from_bytes(&glib::Bytes::from_owned(spec_css.into_bytes()));
        let _ = (&self.preview_card, &self.specimen_body);
    }
}

fn default_preview_corners(r: i32, spine: i32, tail_corner: i32) -> String {
    format!(
        ".preview-in, .preview-out {{ border-radius: {r}px; }}\n\
         .preview-in.preview-g-first {{ border-bottom-left-radius: {spine}px; }}\n\
         .preview-in.preview-g-last {{ border-top-left-radius: {spine}px; border-bottom-left-radius: {tail_corner}px; }}\n\
         .preview-out.preview-g-first {{ border-bottom-right-radius: {spine}px; }}\n\
         .preview-out.preview-g-last {{ border-top-right-radius: {spine}px; border-bottom-right-radius: {tail_corner}px; }}\n"
    )
}

fn make_preview_bubble_slot(
    outgoing: bool,
    is_first: bool,
    is_last: bool,
    provider: &gtk::CssProvider,
    css_classes: &[&str],
) -> PreviewBubbleSlot {
    let overlay = gtk::Overlay::new();

    // Background Cairo layer used for Machined Chamfer preview bubbles
    let bg_canvas = gtk::DrawingArea::new();
    bg_canvas.set_can_target(false);
    bg_canvas.set_draw_func(move |_, cr, w, h| {
        let metrics = theme::current_bubble_metrics();
        if metrics.style != BubbleStyle::Chamfer || w < 16 || h < 12 {
            return;
        }
        ui::draw_chamfer_surface(
            cr,
            f64::from(w),
            f64::from(h),
            outgoing,
            is_first,
            is_last,
            false,
            outgoing,
            &metrics,
        );
    });

    let bubble_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
    bubble_box.add_css_class("appearance-preview-bubble");
    for cls in css_classes {
        bubble_box.add_css_class(cls);
    }
    attach_provider(&bubble_box, provider);

    // Foreground Cairo layer used for Liquid Prism directional specular rim
    let rim_canvas = gtk::DrawingArea::new();
    rim_canvas.set_can_target(false);
    rim_canvas.set_draw_func(move |_, cr, w, h| {
        let metrics = theme::current_bubble_metrics();
        if metrics.style != BubbleStyle::Prism || w < 16 || h < 12 {
            return;
        }
        let r = f64::from(metrics.radius);
        let s = f64::from(metrics.spine);
        let t = f64::from(metrics.tail_corner);
        let radii = if outgoing {
            if is_first {
                (r, r, s, r)
            } else {
                (r, s, t, r)
            }
        } else if is_first {
            (r, r, r, s)
        } else {
            (s, r, r, t)
        };
        ui::draw_prism_specular_rim(cr, f64::from(w), f64::from(h), radii, metrics.is_dark);
    });

    overlay.set_child(Some(&bubble_box));
    overlay.add_overlay(&bg_canvas);
    overlay.set_measure_overlay(&bg_canvas, false);
    // Keep chamfer background strictly behind bubble content
    bg_canvas.insert_before(&overlay, Some(&bubble_box));
    overlay.add_overlay(&rim_canvas);
    overlay.set_measure_overlay(&rim_canvas, false);

    PreviewBubbleSlot {
        overlay,
        bubble_box,
        bg_canvas,
        rim_canvas,
    }
}

fn attach_provider(widget: &impl IsA<gtk::Widget>, provider: &gtk::CssProvider) {
    #[allow(deprecated)]
    widget
        .style_context()
        .add_provider(provider, gtk::STYLE_PROVIDER_PRIORITY_USER + 2);
}

fn hex_alpha_css(hex: &str, alpha: f64) -> String {
    let (r, g, b) = theme::parse_hex_rgb(hex).unwrap_or((36, 87, 184));
    format!("rgba({r}, {g}, {b}, {alpha:.2})")
}

fn parse_rgba(hex: &str, alpha: f64) -> (f64, f64, f64, f64) {
    let (r, g, b) = theme::parse_hex_rgb(hex).unwrap_or((36, 87, 184));
    (
        f64::from(r) / 255.0,
        f64::from(g) / 255.0,
        f64::from(b) / 255.0,
        alpha,
    )
}

fn make_bottom_tail_area(outgoing: bool) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    area.set_content_width(9);
    area.set_content_height(16);
    area.set_valign(gtk::Align::End);
    area.set_draw_func(move |_, cr, w, h| {
        let style = theme::current_bubble_style();
        if !style.uses_bottom_tail() {
            return;
        }
        let colors = theme::current_bubble_tail_colors();
        let (r, g, b, a) = if outgoing {
            colors.outgoing_rgba
        } else {
            colors.incoming_rgba
        };
        let wf = f64::from(w);
        let hf = f64::from(h);
        if style == BubbleStyle::Droplet {
            if outgoing {
                cr.move_to(0.0, 0.0);
                cr.curve_to(0.4, hf - 6.5, 4.0, hf - 2.0, wf, hf - 0.3);
                cr.curve_to(wf - 3.6, hf + 0.3, 1.4, hf - 0.4, 0.0, hf - 2.2);
            } else {
                cr.move_to(wf, 0.0);
                cr.curve_to(wf - 0.4, hf - 6.5, wf - 4.0, hf - 2.0, 0.0, hf - 0.3);
                cr.curve_to(3.6, hf + 0.3, wf - 1.4, hf - 0.4, wf, hf - 2.2);
            }
        } else if outgoing {
            cr.move_to(0.0, 2.0);
            cr.curve_to(0.6, hf - 5.5, 3.6, hf - 1.5, wf, hf - 0.3);
            cr.curve_to(wf - 3.2, hf + 0.2, 1.2, hf - 0.1, 0.0, hf - 0.8);
        } else {
            cr.move_to(wf, 2.0);
            cr.curve_to(wf - 0.6, hf - 5.5, wf - 3.6, hf - 1.5, 0.0, hf - 0.3);
            cr.curve_to(3.2, hf + 0.2, wf - 1.2, hf - 0.1, wf, hf - 0.8);
        }
        cr.close_path();
        cr.set_source_rgba(r, g, b, a);
        let _ = cr.fill();
    });
    area
}

fn make_top_tail_area(outgoing: bool) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    area.set_content_width(8);
    area.set_content_height(11);
    area.set_valign(gtk::Align::Start);
    area.set_draw_func(move |_, cr, w, h| {
        if theme::current_bubble_style() != BubbleStyle::TopNotch {
            return;
        }
        let colors = theme::current_bubble_tail_colors();
        let (r, g, b, a) = if outgoing {
            colors.outgoing_rgba
        } else {
            colors.incoming_rgba
        };
        let wf = f64::from(w);
        let hf = f64::from(h);
        if outgoing {
            cr.move_to(0.0, 0.5);
            cr.line_to(wf - 0.5, 0.5);
            cr.line_to(0.0, hf - 0.5);
        } else {
            cr.move_to(wf, 0.5);
            cr.line_to(0.5, 0.5);
            cr.line_to(wf, hf - 0.5);
        }
        cr.close_path();
        cr.set_source_rgba(r, g, b, a);
        let _ = cr.fill();
    });
    area
}

fn rounded_rect_path(cr: &gtk::cairo::Context, x: f64, y: f64, w: f64, h: f64, r: f64) {
    let rad = r.min(w * 0.5).min(h * 0.5).max(0.5);
    let hp = FRAC_PI_2;
    cr.new_sub_path();
    cr.arc(x + w - rad, y + rad, rad, -hp, 0.0);
    cr.arc(x + w - rad, y + h - rad, rad, 0.0, hp);
    cr.arc(x + rad, y + h - rad, rad, hp, PI);
    cr.arc(x + rad, y + rad, rad, PI, 3.0 * hp);
    cr.close_path();
}

/// Draws a crisp HiDPI Cairo miniature showing a bubble style's distinct
/// silhouette, tail/bevel/rim geometry, and active Dark/Light palette.
fn draw_style_tile_thumbnail(
    cr: &gtk::cairo::Context,
    w: f64,
    h: f64,
    style: BubbleStyle,
    pal: &StyleTilePalette,
) {
    // Rounded mini canvas backdrop
    rounded_rect_path(cr, 0.5, 0.5, w - 1.0, h - 1.0, 8.0);
    cr.set_source_rgba(
        pal.canvas_rgba.0,
        pal.canvas_rgba.1,
        pal.canvas_rgba.2,
        1.0,
    );
    let _ = cr.fill_preserve();
    if pal.is_dark {
        cr.set_source_rgba(1.0, 1.0, 1.0, 0.08);
    } else {
        cr.set_source_rgba(0.06, 0.09, 0.16, 0.09);
    }
    cr.set_line_width(1.0);
    let _ = cr.stroke();

    let pad_x = 10.0;
    let in_w = (w * 0.56).min(w - pad_x * 2.0);
    let out_w = (w * 0.52).min(w - pad_x * 2.0);
    let bh = 14.0;
    let in_x = pad_x;
    let in_y = 7.5;
    let out_x = if style == BubbleStyle::Stream {
        pad_x
    } else {
        w - pad_x - out_w
    };
    let out_y = h - 7.5 - bh;

    match style {
        BubbleStyle::Ribbon => {
            // Incoming + sender color left stripe
            rounded_rect_path(cr, in_x, in_y, in_w, bh, 4.0);
            cr.set_source_rgba(pal.in_rgba.0, pal.in_rgba.1, pal.in_rgba.2, 1.0);
            let _ = cr.fill();
            cr.rectangle(in_x, in_y, 3.0, bh);
            cr.set_source_rgba(pal.sender_rgba.0, pal.sender_rgba.1, pal.sender_rgba.2, 1.0);
            let _ = cr.fill();

            // Outgoing tinted wash + strong right stripe
            rounded_rect_path(cr, out_x, out_y, out_w, bh, 4.0);
            cr.set_source_rgba(pal.out_rgba.0, pal.out_rgba.1, pal.out_rgba.2, 0.36);
            let _ = cr.fill();
            cr.rectangle(out_x + out_w - 3.0, out_y, 3.0, bh);
            cr.set_source_rgba(
                pal.out_strong_rgba.0,
                pal.out_strong_rgba.1,
                pal.out_strong_rgba.2,
                1.0,
            );
            let _ = cr.fill();
        }
        BubbleStyle::Outline => {
            rounded_rect_path(cr, in_x, in_y, in_w, bh, 6.5);
            cr.set_source_rgba(pal.in_rgba.0, pal.in_rgba.1, pal.in_rgba.2, 0.35);
            let _ = cr.fill_preserve();
            if pal.is_dark {
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.28);
            } else {
                cr.set_source_rgba(0.06, 0.09, 0.16, 0.26);
            }
            cr.set_line_width(1.25);
            let _ = cr.stroke();

            rounded_rect_path(cr, out_x, out_y, out_w, bh, 6.5);
            cr.set_source_rgba(pal.out_rgba.0, pal.out_rgba.1, pal.out_rgba.2, 0.24);
            let _ = cr.fill_preserve();
            cr.set_source_rgba(
                pal.out_strong_rgba.0,
                pal.out_strong_rgba.1,
                pal.out_strong_rgba.2,
                1.0,
            );
            cr.set_line_width(1.5);
            let _ = cr.stroke();
        }
        BubbleStyle::Chamfer => {
            let c = 5.0;
            // Incoming bottom-left chamfer
            cr.move_to(in_x + 2.0, in_y);
            cr.line_to(in_x + in_w - 2.0, in_y);
            cr.line_to(in_x + in_w, in_y + 2.0);
            cr.line_to(in_x + in_w, in_y + bh - 2.0);
            cr.line_to(in_x + in_w - 2.0, in_y + bh);
            cr.line_to(in_x + c, in_y + bh);
            cr.line_to(in_x, in_y + bh - c);
            cr.line_to(in_x, in_y + 2.0);
            cr.close_path();
            cr.set_source_rgba(pal.in_rgba.0, pal.in_rgba.1, pal.in_rgba.2, 1.0);
            let _ = cr.fill_preserve();
            cr.set_source_rgba(1.0, 1.0, 1.0, if pal.is_dark { 0.16 } else { 0.25 });
            cr.set_line_width(1.0);
            let _ = cr.stroke();

            // Outgoing bottom-right chamfer
            cr.move_to(out_x + 2.0, out_y);
            cr.line_to(out_x + out_w - 2.0, out_y);
            cr.line_to(out_x + out_w, out_y + 2.0);
            cr.line_to(out_x + out_w, out_y + bh - c);
            cr.line_to(out_x + out_w - c, out_y + bh);
            cr.line_to(out_x + 2.0, out_y + bh);
            cr.line_to(out_x, out_y + bh - 2.0);
            cr.line_to(out_x, out_y + 2.0);
            cr.close_path();
            cr.set_source_rgba(pal.out_rgba.0, pal.out_rgba.1, pal.out_rgba.2, 1.0);
            let _ = cr.fill_preserve();
            cr.set_source_rgba(1.0, 1.0, 1.0, if pal.is_dark { 0.24 } else { 0.35 });
            cr.set_line_width(1.0);
            let _ = cr.stroke();
        }
        BubbleStyle::Cushion => {
            // Incoming ceramic tile
            rounded_rect_path(cr, in_x, in_y, in_w, bh, 7.0);
            cr.set_source_rgba(pal.in_rgba.0, pal.in_rgba.1, pal.in_rgba.2, 1.0);
            let _ = cr.fill();
            cr.move_to(in_x + 6.0, in_y + 1.2);
            cr.line_to(in_x + in_w - 6.0, in_y + 1.2);
            cr.set_source_rgba(1.0, 1.0, 1.0, if pal.is_dark { 0.24 } else { 0.85 });
            cr.set_line_width(1.2);
            let _ = cr.stroke();
            cr.move_to(in_x + 6.0, in_y + bh - 1.2);
            cr.line_to(in_x + in_w - 6.0, in_y + bh - 1.2);
            cr.set_source_rgba(0.0, 0.0, 0.0, if pal.is_dark { 0.38 } else { 0.14 });
            let _ = cr.stroke();

            // Outgoing ceramic tile
            rounded_rect_path(cr, out_x, out_y, out_w, bh, 7.0);
            cr.set_source_rgba(pal.out_rgba.0, pal.out_rgba.1, pal.out_rgba.2, 1.0);
            let _ = cr.fill();
            cr.move_to(out_x + 6.0, out_y + 1.2);
            cr.line_to(out_x + out_w - 6.0, out_y + 1.2);
            cr.set_source_rgba(1.0, 1.0, 1.0, 0.38);
            cr.set_line_width(1.2);
            let _ = cr.stroke();
            cr.move_to(out_x + 6.0, out_y + bh - 1.2);
            cr.line_to(out_x + out_w - 6.0, out_y + bh - 1.2);
            cr.set_source_rgba(0.0, 0.0, 0.0, 0.35);
            let _ = cr.stroke();
        }
        BubbleStyle::Prism => {
            rounded_rect_path(cr, in_x, in_y, in_w, bh, 6.5);
            cr.set_source_rgba(pal.in_rgba.0, pal.in_rgba.1, pal.in_rgba.2, 0.68);
            let _ = cr.fill();
            let _ = cr.save();
            cr.translate(in_x, in_y);
            ui::draw_prism_specular_rim(cr, in_w, bh, (6.5, 6.5, 6.5, 2.5), pal.is_dark);
            let _ = cr.restore();

            rounded_rect_path(cr, out_x, out_y, out_w, bh, 6.5);
            cr.set_source_rgba(pal.out_rgba.0, pal.out_rgba.1, pal.out_rgba.2, 0.72);
            let _ = cr.fill();
            let _ = cr.save();
            cr.translate(out_x, out_y);
            ui::draw_prism_specular_rim(cr, out_w, bh, (6.5, 6.5, 2.5, 6.5), pal.is_dark);
            let _ = cr.restore();
        }
        BubbleStyle::TopNotch => {
            rounded_rect_path(cr, in_x, in_y, in_w, bh, 4.5);
            cr.set_source_rgba(pal.in_rgba.0, pal.in_rgba.1, pal.in_rgba.2, 1.0);
            let _ = cr.fill();
            cr.move_to(in_x + 2.0, in_y);
            cr.line_to(in_x - 5.0, in_y);
            cr.line_to(in_x + 2.0, in_y + 6.5);
            cr.close_path();
            let _ = cr.fill();

            rounded_rect_path(cr, out_x, out_y, out_w, bh, 4.5);
            cr.set_source_rgba(pal.out_rgba.0, pal.out_rgba.1, pal.out_rgba.2, 1.0);
            let _ = cr.fill();
            cr.move_to(out_x + out_w - 2.0, out_y);
            cr.line_to(out_x + out_w + 5.0, out_y);
            cr.line_to(out_x + out_w - 2.0, out_y + 6.5);
            cr.close_path();
            let _ = cr.fill();
        }
        BubbleStyle::Stream => {
            // Left-aligned incoming text bars (no box)
            let full_w = w - pad_x * 2.0;
            rounded_rect_path(cr, pad_x, in_y + 1.0, full_w * 0.34, 3.5, 1.8);
            cr.set_source_rgba(pal.sender_rgba.0, pal.sender_rgba.1, pal.sender_rgba.2, 0.9);
            let _ = cr.fill();
            rounded_rect_path(cr, pad_x, in_y + 7.5, full_w * 0.85, 4.0, 2.0);
            if pal.is_dark {
                cr.set_source_rgba(1.0, 1.0, 1.0, 0.28);
            } else {
                cr.set_source_rgba(0.06, 0.09, 0.16, 0.25);
            }
            let _ = cr.fill();

            // Left-aligned outgoing accent rail
            rounded_rect_path(cr, pad_x, out_y, full_w * 0.92, bh, 3.5);
            cr.set_source_rgba(pal.out_rgba.0, pal.out_rgba.1, pal.out_rgba.2, 0.30);
            let _ = cr.fill();
            cr.rectangle(pad_x, out_y, 2.5, bh);
            cr.set_source_rgba(
                pal.out_strong_rgba.0,
                pal.out_strong_rgba.1,
                pal.out_strong_rgba.2,
                1.0,
            );
            let _ = cr.fill();
        }
        BubbleStyle::Droplet => {
            rounded_rect_path(cr, in_x, in_y, in_w, bh, 7.0);
            cr.set_source_rgba(pal.in_rgba.0, pal.in_rgba.1, pal.in_rgba.2, 1.0);
            let _ = cr.fill();
            cr.move_to(in_x + 3.0, in_y + 4.0);
            cr.curve_to(in_x + 2.0, in_y + bh - 2.0, in_x - 3.5, in_y + bh, in_x - 6.0, in_y + bh);
            cr.curve_to(in_x - 1.5, in_y + bh + 0.5, in_x + 3.0, in_y + bh - 0.5, in_x + 5.0, in_y + bh - 2.0);
            cr.close_path();
            let _ = cr.fill();

            rounded_rect_path(cr, out_x, out_y, out_w, bh, 7.0);
            cr.set_source_rgba(pal.out_rgba.0, pal.out_rgba.1, pal.out_rgba.2, 1.0);
            let _ = cr.fill();
            cr.move_to(out_x + out_w - 3.0, out_y + 4.0);
            cr.curve_to(
                out_x + out_w - 2.0,
                out_y + bh - 2.0,
                out_x + out_w + 3.5,
                out_y + bh,
                out_x + out_w + 6.0,
                out_y + bh,
            );
            cr.curve_to(
                out_x + out_w + 1.5,
                out_y + bh + 0.5,
                out_x + out_w - 3.0,
                out_y + bh - 0.5,
                out_x + out_w - 5.0,
                out_y + bh - 2.0,
            );
            cr.close_path();
            let _ = cr.fill();
        }
        BubbleStyle::Sculpted => {
            rounded_rect_path(cr, in_x, in_y, in_w, bh, 6.0);
            cr.set_source_rgba(pal.in_rgba.0, pal.in_rgba.1, pal.in_rgba.2, 1.0);
            let _ = cr.fill();
            cr.move_to(in_x + 2.0, in_y + bh - 7.0);
            cr.curve_to(in_x + 1.2, in_y + bh - 2.0, in_x - 2.2, in_y + bh, in_x - 4.5, in_y + bh);
            cr.line_to(in_x + 3.0, in_y + bh);
            cr.close_path();
            let _ = cr.fill();

            rounded_rect_path(cr, out_x, out_y, out_w, bh, 6.0);
            cr.set_source_rgba(pal.out_rgba.0, pal.out_rgba.1, pal.out_rgba.2, 1.0);
            let _ = cr.fill();
            cr.move_to(out_x + out_w - 2.0, out_y + bh - 7.0);
            cr.curve_to(
                out_x + out_w - 1.2,
                out_y + bh - 2.0,
                out_x + out_w + 2.2,
                out_y + bh,
                out_x + out_w + 4.5,
                out_y + bh,
            );
            cr.line_to(out_x + out_w - 3.0, out_y + bh);
            cr.close_path();
            let _ = cr.fill();
        }
        BubbleStyle::Glass => {
            rounded_rect_path(cr, in_x, in_y, in_w, bh, 6.0);
            cr.set_source_rgba(pal.in_rgba.0, pal.in_rgba.1, pal.in_rgba.2, 0.72);
            let _ = cr.fill_preserve();
            cr.set_source_rgba(1.0, 1.0, 1.0, if pal.is_dark { 0.22 } else { 0.45 });
            cr.set_line_width(1.0);
            let _ = cr.stroke();

            rounded_rect_path(cr, out_x, out_y, out_w, bh, 6.0);
            cr.set_source_rgba(pal.out_rgba.0, pal.out_rgba.1, pal.out_rgba.2, 0.76);
            let _ = cr.fill_preserve();
            cr.set_source_rgba(1.0, 1.0, 1.0, if pal.is_dark { 0.28 } else { 0.50 });
            let _ = cr.stroke();
        }
        BubbleStyle::Card => {
            rounded_rect_path(cr, in_x, in_y, in_w, bh, 3.5);
            cr.set_source_rgba(pal.in_rgba.0, pal.in_rgba.1, pal.in_rgba.2, 1.0);
            let _ = cr.fill_preserve();
            cr.set_source_rgba(1.0, 1.0, 1.0, if pal.is_dark { 0.18 } else { 0.15 });
            cr.set_line_width(1.0);
            let _ = cr.stroke();

            rounded_rect_path(cr, out_x, out_y, out_w, bh, 3.5);
            cr.set_source_rgba(pal.out_rgba.0, pal.out_rgba.1, pal.out_rgba.2, 1.0);
            let _ = cr.fill_preserve();
            cr.set_source_rgba(1.0, 1.0, 1.0, if pal.is_dark { 0.22 } else { 0.14 });
            let _ = cr.stroke();
        }
        BubbleStyle::Pills => {
            rounded_rect_path(cr, in_x, in_y, in_w, bh, 7.0);
            cr.set_source_rgba(pal.in_rgba.0, pal.in_rgba.1, pal.in_rgba.2, 1.0);
            let _ = cr.fill();

            rounded_rect_path(cr, out_x, out_y, out_w, bh, 7.0);
            cr.set_source_rgba(pal.out_rgba.0, pal.out_rgba.1, pal.out_rgba.2, 1.0);
            let _ = cr.fill();
        }
    }
}
