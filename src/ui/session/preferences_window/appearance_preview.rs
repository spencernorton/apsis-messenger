//! Interactive live preview stage, 3×3 visual bubble theme swatch grid, and
//! live typography specimen for Preferences → Appearance.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gettextrs::gettext;
use gtk::gio;
use gtk::glib;

use crate::config;
use crate::theme;
use crate::utils;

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
    "Looks super crisp — Option A sculpted tail + Inter typography!",
    "Testing live entrance motion right inside Appearance settings.",
    "Try switching Dark/Light or clicking any theme tile below.",
];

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

/// Owns the live preview widgets and refreshes their CSS + theme tiles
/// whenever any appearance setting or Dark/Light scheme changes.
#[derive(Debug)]
pub(super) struct AppearancePreview {
    preview_card: gtk::Box,
    preview_provider: gtk::CssProvider,
    scheme_toggle_btn: gtk::Button,
    in_tail: gtk::DrawingArea,
    out_tail: gtk::DrawingArea,
    out_bubble_2: gtk::Box,
    out_msg_2_label: gtk::Label,
    test_msg_index: Cell<usize>,
    tiles: Vec<ThemeTileWidgets>,
    specimen_meta: gtk::Label,
    specimen_body: gtk::Label,
    specimen_provider: gtk::CssProvider,
}

impl AppearancePreview {
    pub(super) fn mount(
        preview_host: &gtk::Box,
        theme_grid: &gtk::Grid,
        specimen_host: &gtk::Box,
        on_pick_theme: impl Fn(&'static str) + 'static,
        on_toggle_scheme: impl Fn() + 'static,
    ) -> Rc<Self> {
        let preview_provider = gtk::CssProvider::new();

        // --- 1. Live Chat Preview Card ---
        let preview_card = gtk::Box::new(gtk::Orientation::Vertical, 4);
        preview_card.add_css_class("appearance-preview-card");
        preview_card.add_css_class("preview-canvas-root");
        attach_provider(&preview_card, &preview_provider);

        let header = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        header.add_css_class("appearance-preview-header");
        let title_lbl = gtk::Label::builder()
            .label(gettext("Live Chat Preview"))
            .xalign(0.0)
            .hexpand(true)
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

        let day_pill = gtk::Label::builder()
            .label(gettext("Today"))
            .halign(gtk::Align::Center)
            .build();
        day_pill.add_css_class("appearance-preview-day");
        preview_card.append(&day_pill);

        // Incoming cluster: Bubble 1 (grouped-first — aligned flush with Bubble 2's left edge)
        let in_row_1 = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        in_row_1.set_halign(gtk::Align::Start);
        let spacer_1 = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer_1.set_size_request(36, 1);
        let in_b1 = gtk::Box::new(gtk::Orientation::Vertical, 2);
        in_b1.add_css_class("appearance-preview-bubble");
        in_b1.add_css_class("preview-in");
        in_b1.add_css_class("preview-g-first");
        attach_provider(&in_b1, &preview_provider);
        let sender_lbl = gtk::Label::builder()
            .label("Alex Rivera")
            .xalign(0.0)
            .build();
        sender_lbl.add_css_class("appearance-preview-sender");
        let in_t1 = gtk::Label::builder()
            .label(gettext(
                "How do these bubble colors and crisp typography look?",
            ))
            .wrap(true)
            .xalign(0.0)
            .max_width_chars(44)
            .build();
        in_t1.add_css_class("preview-msg-text");
        attach_provider(&in_t1, &preview_provider);
        in_b1.append(&sender_lbl);
        in_b1.append(&in_t1);
        in_row_1.append(&spacer_1);
        in_row_1.append(&in_b1);
        preview_card.append(&in_row_1);

        // Incoming cluster: Bubble 2 (grouped-last + avatar + reaction + optional tail)
        let in_row_2 = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        in_row_2.set_halign(gtk::Align::Start);
        in_row_2.set_margin_top(0);
        let av = gtk::Label::builder()
            .label("AR")
            .valign(gtk::Align::End)
            .halign(gtk::Align::Center)
            .margin_end(2)
            .build();
        av.add_css_class("appearance-preview-avatar");

        let in_tail = make_tail_area(false);
        let in_b2 = gtk::Box::new(gtk::Orientation::Vertical, 4);
        in_b2.add_css_class("appearance-preview-bubble");
        in_b2.add_css_class("preview-in");
        in_b2.add_css_class("preview-g-last");
        attach_provider(&in_b2, &preview_provider);
        let in_t2 = gtk::Label::builder()
            .label(gettext("Grouped corners tighten up right here 🔥"))
            .wrap(true)
            .xalign(0.0)
            .max_width_chars(42)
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
        in_b2.append(&in_t2);
        in_b2.append(&in_foot);
        in_row_2.append(&av);
        in_row_2.append(&in_tail);
        in_row_2.append(&in_b2);
        preview_card.append(&in_row_2);

        // Outgoing cluster: Bubble 1 (tinted reply quote + grouped-first)
        let out_row_1 = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        out_row_1.set_halign(gtk::Align::End);
        out_row_1.set_margin_top(4);
        out_row_1.set_margin_end(8);
        let out_b1 = gtk::Box::new(gtk::Orientation::Vertical, 2);
        out_b1.add_css_class("appearance-preview-bubble");
        out_b1.add_css_class("preview-out");
        out_b1.add_css_class("preview-g-first");
        attach_provider(&out_b1, &preview_provider);

        let reply_box = gtk::Box::new(gtk::Orientation::Vertical, 1);
        reply_box.add_css_class("appearance-preview-reply");
        let reply_name = gtk::Label::builder()
            .label("Alex Rivera")
            .xalign(0.0)
            .build();
        reply_name.add_css_class("appearance-preview-reply-name");
        let reply_body = gtk::Label::builder()
            .label(gettext("How do these bubble colors look?"))
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .max_width_chars(34)
            .build();
        reply_body.add_css_class("appearance-preview-reply-body");
        reply_box.append(&reply_name);
        reply_box.append(&reply_body);

        let out_t1 = gtk::Label::builder()
            .label(gettext("Every preset now adapts cleanly to Dark and Light."))
            .wrap(true)
            .xalign(0.0)
            .max_width_chars(40)
            .build();
        out_t1.add_css_class("preview-msg-text");
        attach_provider(&out_t1, &preview_provider);
        let out_m1 = gtk::Label::builder()
            .label("2:15 PM  ✓✓")
            .xalign(1.0)
            .build();
        out_m1.add_css_class("appearance-preview-meta");
        out_b1.append(&reply_box);
        out_b1.append(&out_t1);
        out_b1.append(&out_m1);
        out_row_1.append(&out_b1);
        preview_card.append(&out_row_1);

        // Outgoing cluster: Bubble 2 (grouped-last + optional sculpted tail + animated on Test Send)
        let out_row_2 = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        out_row_2.set_halign(gtk::Align::End);
        let out_b2 = gtk::Box::new(gtk::Orientation::Vertical, 2);
        out_b2.add_css_class("appearance-preview-bubble");
        out_b2.add_css_class("preview-out");
        out_b2.add_css_class("outgoing");
        out_b2.add_css_class("preview-g-last");
        attach_provider(&out_b2, &preview_provider);
        let out_msg_2_label = gtk::Label::builder()
            .label(gettext(TEST_MESSAGES[0]))
            .wrap(true)
            .xalign(0.0)
            .max_width_chars(40)
            .build();
        out_msg_2_label.add_css_class("preview-msg-text");
        attach_provider(&out_msg_2_label, &preview_provider);
        let out_m2 = gtk::Label::builder()
            .label("2:15 PM  ✓✓")
            .xalign(1.0)
            .build();
        out_m2.add_css_class("appearance-preview-meta");
        out_b2.append(&out_msg_2_label);
        out_b2.append(&out_m2);
        let out_tail = make_tail_area(true);
        out_row_2.append(&out_b2);
        out_row_2.append(&out_tail);
        preview_card.append(&out_row_2);

        preview_host.append(&preview_card);

        // --- 2. 3×3 Visual Bubble Theme Swatch Grid ---
        let on_pick_theme = Rc::new(on_pick_theme);
        let mut tiles = Vec::with_capacity(BUBBLE_THEME_TILES.len());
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

            tiles.push(ThemeTileWidgets {
                id,
                button,
                canvas,
                in_bar_1,
                in_bar_2,
                out_bar,
                provider,
            });
        }

        // --- 3. Live Typography Specimen Card ---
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

        let this = Rc::new(Self {
            preview_card,
            preview_provider,
            scheme_toggle_btn: scheme_toggle_btn.clone(),
            in_tail,
            out_tail,
            out_bubble_2: out_b2,
            out_msg_2_label,
            test_msg_index: Cell::new(0),
            tiles,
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
        let out_fg = theme::accessible_fg_for(&out_hex);
        let in_fg = theme::accessible_fg_for(&in_hex);

        self.scheme_toggle_btn.set_label(&if cfg.is_dark {
            gettext("Light Mode")
        } else {
            gettext("Dark Mode")
        });

        let style = match cfg.bubble_style.as_str() {
            "pills" => "pills",
            "glass" => "glass",
            "card" => "card",
            _ => "sculpted",
        };
        let raw_r = cfg.bubble_radius.clamp(6, 22);
        let r = if style == "card" { raw_r.min(12) } else { raw_r };
        let spine = match style {
            "pills" => 6.min(r),
            "card" => 4.min(r),
            _ => 5.min(r),
        };
        let tail_corner = if style == "sculpted" { 4.min(r) } else { r };

        let show_tails = style == "sculpted";
        self.in_tail.set_opacity(if show_tails { 1.0 } else { 0.0 });
        self.out_tail.set_opacity(if show_tails { 1.0 } else { 0.0 });
        self.in_tail.queue_draw();
        self.out_tail.queue_draw();

        let (in_bg_css, out_bg_css, in_border, out_border, out_shadow) = match style {
            "sculpted" => {
                let hi = theme::blend_hex(&out_hex, (255, 255, 255), if cfg.is_dark { 0.09 } else { 0.16 });
                let lo = theme::blend_hex(&out_hex, (0, 0, 0), if cfg.is_dark { 0.08 } else { 0.04 });
                (
                    format!("background-color: {in_hex}; background-image: none;"),
                    format!("background-color: {out_hex}; background-image: linear-gradient(160deg, {hi}, {lo});"),
                    if cfg.is_dark { "rgba(255,255,255,0.08)" } else { "rgba(0,0,0,0.07)" },
                    if cfg.is_dark { "rgba(255,255,255,0.12)" } else { "rgba(0,0,0,0.06)" },
                    if cfg.is_dark {
                        "inset 0 1px 0 rgba(255,255,255,0.14), 0 2px 6px rgba(0,0,0,0.20)"
                    } else {
                        "inset 0 1px 0 rgba(255,255,255,0.32), 0 1px 4px rgba(0,0,0,0.08)"
                    },
                )
            }
            "glass" => {
                let in_rgba = hex_alpha_css(&in_hex, if cfg.is_dark { 0.76 } else { 0.80 });
                let out_rgba = hex_alpha_css(&out_hex, if cfg.is_dark { 0.80 } else { 0.82 });
                (
                    format!("background-color: {in_rgba}; background-image: none;"),
                    format!("background-color: {out_rgba}; background-image: none;"),
                    if cfg.is_dark { "rgba(255,255,255,0.15)" } else { "rgba(0,0,0,0.09)" },
                    if cfg.is_dark { "rgba(255,255,255,0.22)" } else { "rgba(0,0,0,0.09)" },
                    "inset 0 1px 0 rgba(255,255,255,0.18), 0 4px 12px rgba(0,0,0,0.20)",
                )
            }
            "card" => (
                format!("background-color: {in_hex}; background-image: none;"),
                format!("background-color: {out_hex}; background-image: none;"),
                if cfg.is_dark { "rgba(255,255,255,0.12)" } else { "rgba(0,0,0,0.12)" },
                if cfg.is_dark { "rgba(255,255,255,0.16)" } else { "rgba(0,0,0,0.10)" },
                "none",
            ),
            // "pills"
            _ => (
                format!("background-color: {in_hex}; background-image: none;"),
                format!("background-color: {out_hex}; background-image: none;"),
                if cfg.is_dark { "rgba(255,255,255,0.08)" } else { "rgba(0,0,0,0.07)" },
                if cfg.is_dark { "rgba(255,255,255,0.08)" } else { "rgba(0,0,0,0.05)" },
                "0 1px 3px rgba(0,0,0,0.16)",
            ),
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

        // Wallpaper gradient preview if user enabled custom gradient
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
             .preview-in {{ {in_bg_css} color: {in_fg}; border: 1px solid {in_border}; border-radius: {r}px; }}\n\
             .preview-in.preview-g-first {{ border-bottom-left-radius: {spine}px; }}\n\
             .preview-in.preview-g-last {{ border-top-left-radius: {spine}px; border-bottom-left-radius: {tail_corner}px; }}\n\
             .preview-out {{ {out_bg_css} color: {out_fg}; border: 1px solid {out_border}; box-shadow: {out_shadow}; border-radius: {r}px; }}\n\
             .preview-out.preview-g-first {{ border-bottom-right-radius: {spine}px; }}\n\
             .preview-out.preview-g-last {{ border-top-right-radius: {spine}px; border-bottom-right-radius: {tail_corner}px; }}\n\
             .preview-msg-text {{ {font_css} }}\n"
        );
        self.preview_provider
            .load_from_bytes(&glib::Bytes::from_owned(preview_css.into_bytes()));

        // Refresh 3×3 theme tiles for current Dark/Light state + active border
        for tile in &self.tiles {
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
            // Keep fields referenced cleanly
            let _ = (&tile.canvas, &tile.in_bar_1, &tile.in_bar_2, &tile.out_bar);
        }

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

fn make_tail_area(outgoing: bool) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    area.set_content_width(8);
    area.set_content_height(14);
    area.set_valign(gtk::Align::End);
    area.set_draw_func(move |_, cr, w, h| {
        let colors = theme::current_bubble_tail_colors();
        let (r, g, b, a) = if outgoing {
            colors.outgoing_rgba
        } else {
            colors.incoming_rgba
        };
        let wf = f64::from(w);
        let hf = f64::from(h);
        if outgoing {
            cr.move_to(0.0, 1.0);
            cr.curve_to(0.6, hf - 5.5, 3.6, hf - 1.5, wf, hf - 0.3);
            cr.curve_to(wf - 3.2, hf + 0.2, 1.2, hf - 0.1, 0.0, hf - 0.8);
            cr.close_path();
        } else {
            cr.move_to(wf, 1.0);
            cr.curve_to(wf - 0.6, hf - 5.5, wf - 3.6, hf - 1.5, 0.0, hf - 0.3);
            cr.curve_to(3.2, hf + 0.2, wf - 1.2, hf - 0.1, wf, hf - 0.8);
            cr.close_path();
        }
        cr.set_source_rgba(r, g, b, a);
        let _ = cr.fill();
    });
    area
}
