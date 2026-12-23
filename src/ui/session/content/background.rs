use std::cell::Cell;
use std::cell::OnceCell;
use std::cell::RefCell;

use adw::prelude::*;
use adw::subclass::prelude::*;
use glib::clone;
use gtk::gdk;
use gtk::gio;
use gtk::glib;
use gtk::graphene;
use gtk::gsk;

/// Telegram's own colors, for the "telegram-gradient" background. The dark ones are mixed with
/// Telegram's dark grey, as its app draws them.
const TELEGRAM_LIGHT: &str = "#94dae9,#9aeddb,#94c3f6,#ac96f7";
const TELEGRAM_DARK: &str = "#4e3a1c,#462150,#22344f,#2b254e";

mod imp {
    use super::*;

    #[derive(Default)]
    pub(crate) struct Background {
        pub(super) chat_id: Cell<Option<i64>>,
        pub(super) effective_dim: Cell<i32>,
        pub(super) effective_blur: Cell<bool>,
        pub(super) effective_gradient: RefCell<String>,
        pub(super) mode: RefCell<String>,
        pub(super) wallpaper_texture: RefCell<Option<gdk::Texture>>,
        pub(super) wallpaper_path: RefCell<String>,
        /// The wallpaper being decoded off the main thread (empty: none) and the sequence number
        /// that tells a stale decode apart.
        pub(super) wallpaper_loading: RefCell<String>,
        pub(super) wallpaper_seq: Cell<u64>,
        pub(super) settings: OnceCell<crate::utils::ApsisSettings>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Background {
        const NAME: &'static str = "ApsisContentBackground";
        type Type = super::Background;
        type ParentType = adw::Bin;
    }

    impl ObjectImpl for Background {
        fn constructed(&self) {
            self.parent_constructed();

            let obj = self.obj();

            let style_manager = adw::StyleManager::default();
            style_manager.connect_dark_notify(clone!(#[weak] obj, move |_| obj.redraw()));

            let settings = crate::utils::ApsisSettings::default();
            obj.apply_wallpaper_settings();
            // Repaint live whenever any wallpaper setting changes in
            // Preferences while a chat is open.
            for key in [
                "chat-background-mode",
                "chat-wallpaper-path",
                "chat-wallpaper-dim",
                "chat-wallpaper-blur",
                "chat-wallpaper-gradient",
            ] {
                if crate::utils::has_setting_key(&settings, key) {
                    settings.connect_changed(
                        Some(key),
                        clone!(#[weak] obj, move |_s, _| {
                            obj.apply_wallpaper_settings();
                        }),
                    );
                }
            }
            // Hold settings alive so changed signal keeps firing
            let _ = self.settings.set(settings);

            if style_manager.is_high_contrast() {
                obj.add_css_class("fallback");
            }

            style_manager.connect_high_contrast_notify(clone!(#[weak] obj, move |style_manager| {
                if style_manager.is_high_contrast() {
                    obj.add_css_class("fallback");
                } else {
                    obj.remove_css_class("fallback");
                }
                obj.redraw();
            }));
        }
    }

    impl WidgetImpl for Background {
        fn map(&self) {
            self.parent_map();
            let obj = self.obj();
            if let Some(art) = obj.chat_art() {
                art.set_source(Some(&obj));
            }
        }

        fn unmap(&self) {
            let obj = self.obj();
            if let Some(art) = obj.chat_art() {
                art.set_source(None);
            }
            self.parent_unmap();
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let widget = self.obj();
            let width = widget.width() as f32;
            let height = widget.height() as f32;
            if widget.has_css_class("fallback") || width == 0.0 || height == 0.0 {
                self.snapshot_child_only(snapshot);
                return;
            }
            let bounds = graphene::Rect::new(0.0, 0.0, width, height);
            // When the chat's background takes over the window, the window-wide
            // layer (ChatArt) draws it and its dim, over the composer row too.
            if !widget.takeover_active() {
                self.draw_art(snapshot, &bounds);
                if self.dims() {
                    self.snapshot_dim_overlay(snapshot, &bounds);
                }
            }
            self.snapshot_child_only(snapshot);
        }
    }

    impl BinImpl for Background {}

    impl Background {
        fn snapshot_child_only(&self, snapshot: &gtk::Snapshot) {
            let widget = self.obj();
            if let Some(child) = widget.child() {
                widget.snapshot_child(&child, snapshot);
            }
        }

        fn snapshot_dim_overlay(&self, snapshot: &gtk::Snapshot, bounds: &graphene::Rect) {
            let dim = self.effective_dim.get().clamp(0, 85);
            if dim > 0 {
                snapshot.append_color(
                    &gdk::RGBA::new(0.0, 0.0, 0.0, dim as f32 / 100.0),
                    bounds,
                );
            }
        }

        /// Whether the chat's dim applies (an image or a custom gradient).
        pub(super) fn dims(&self) -> bool {
            match self.mode.borrow().as_str() {
                "custom-image" => self.wallpaper_texture.borrow().is_some(),
                "custom-gradient" | "solid-color" => true,
                _ => false,
            }
        }

        /// Draws the chat's own background (no dim, no child) into `bounds`;
        /// `false` when the chat has none (Norvi glass or opaque surface).
        pub(super) fn draw_art(&self, snapshot: &gtk::Snapshot, bounds: &graphene::Rect) -> bool {
            let mode = self.mode.borrow().clone();
            match mode.as_str() {
                "custom-image" => self.draw_custom_image(snapshot, bounds),
                "custom-gradient" | "telegram-gradient" => {
                    let dark = adw::StyleManager::default().is_dark();
                    let stops = match mode.as_str() {
                        "telegram-gradient" if dark => gradient_color_stops(TELEGRAM_DARK),
                        "telegram-gradient" => gradient_color_stops(TELEGRAM_LIGHT),
                        _ => gradient_color_stops(&self.effective_gradient.borrow()),
                    };
                    snapshot.append_linear_gradient(
                        bounds,
                        &graphene::Point::new(bounds.x(), bounds.y()),
                        &graphene::Point::new(
                            bounds.x() + bounds.width(),
                            bounds.y() + bounds.height(),
                        ),
                        &stops,
                    );
                    true
                }
                "solid-color" => {
                    let raw = self.effective_gradient.borrow().clone();
                    let color = raw
                        .split(',')
                        .find_map(|token| parse_hex_rgba(token.trim()))
                        .unwrap_or_else(|| gdk::RGBA::new(0.11, 0.21, 0.34, 1.0));
                    snapshot.append_color(&color, bounds);
                    true
                }
                _ => false,
            }
        }

        fn draw_custom_image(&self, snapshot: &gtk::Snapshot, bounds: &graphene::Rect) -> bool {
            let texture = self.wallpaper_texture.borrow().clone();
            let Some(texture) = texture else {
                return false;
            };
            let tex_width = texture.width() as f32;
            let tex_height = texture.height() as f32;
            if tex_width <= 0.0 || tex_height <= 0.0 {
                return false;
            }
            let (width, height) = (bounds.width(), bounds.height());
            // Aspect-fill (cover) crop, centred on `bounds`.
            let scale = (width / tex_width).max(height / tex_height);
            let draw_width = tex_width * scale;
            let draw_height = tex_height * scale;
            let draw_rect = graphene::Rect::new(
                bounds.x() + (width - draw_width) / 2.0,
                bounds.y() + (height - draw_height) / 2.0,
                draw_width,
                draw_height,
            );
            let blur = self.effective_blur.get();
            snapshot.push_clip(bounds);
            if blur {
                snapshot.push_blur(12.0);
            }
            snapshot.append_texture(&texture, &draw_rect);
            if blur {
                snapshot.pop();
            }
            snapshot.pop();
            true
        }
    }
}

glib::wrapper! {
    pub(crate) struct Background(ObjectSubclass<imp::Background>)
        @extends gtk::Widget, adw::Bin;
}

impl Background {
    pub(crate) fn new() -> Self {
        glib::Object::new()
    }

    fn chat_art(&self) -> Option<crate::ui::ChatArt> {
        self.ancestor(crate::ui::ChatArt::static_type())
            .and_downcast::<crate::ui::ChatArt>()
    }

    /// Whether the chat has a background of its own (image, gradient,
    /// colour or Telegram's gradient) rather than Norvi's glass or
    /// opaque surface.
    pub(crate) fn has_art(&self) -> bool {
        if self.has_css_class("fallback") {
            return false;
        }
        let imp = self.imp();
        match imp.mode.borrow().as_str() {
            "custom-image" => imp.wallpaper_texture.borrow().is_some(),
            "custom-gradient" | "solid-color" | "telegram-gradient" => true,
            _ => false,
        }
    }

    /// Draws the chat's own background into `bounds` (for the window-wide
    /// layer and its blurred copy).
    pub(crate) fn snapshot_art(&self, snapshot: &gtk::Snapshot, bounds: &graphene::Rect) {
        self.imp().draw_art(snapshot, bounds);
    }

    /// The chat's dim as an alpha (0 when it has none).
    pub(crate) fn art_dim(&self) -> f32 {
        let imp = self.imp();
        if imp.dims() {
            imp.effective_dim.get().clamp(0, 85) as f32 / 100.0
        } else {
            0.0
        }
    }

    /// The window-wide layer draws this chat's background.
    fn takeover_active(&self) -> bool {
        self.is_mapped() && self.has_art() && self.chat_art().is_some()
    }

    fn notify_art_changed(&self) {
        if let Some(art) = self.chat_art() {
            art.art_changed();
        }
    }

    fn redraw(&self) {
        self.queue_draw();
        self.notify_art_changed();
    }

    /// Re-reads every wallpaper-related GSettings key, (re)loads the
    /// custom image texture when needed and repaints. Called at startup
    /// and on every relevant `changed` signal.
    pub(crate) fn set_chat_id(&self, chat_id: Option<i64>) {
        if self.imp().chat_id.replace(chat_id) != chat_id {
            self.apply_wallpaper_settings();
        }
    }

    pub(crate) fn apply_wallpaper_settings(&self) {
        let settings = crate::utils::ApsisSettings::default();
        let chat_override = self
            .imp()
            .chat_id
            .get()
            .and_then(crate::per_chat_wallpaper::get_chat_wallpaper);

        let (mode, custom_path, gradient, dim, blur) = if let Some(ov) = chat_override {
            (ov.mode, ov.image_path, ov.gradient, ov.dim, ov.blur)
        } else {
            let mode = if crate::utils::has_setting_key(&settings, "chat-background-mode") {
                settings.string("chat-background-mode").to_string()
            } else {
                "norvi-opaque".to_string()
            };
            let path = if crate::utils::has_setting_key(&settings, "chat-wallpaper-path") {
                settings.string("chat-wallpaper-path").to_string()
            } else {
                String::new()
            };
            let grad = crate::utils::setting_string("chat-wallpaper-gradient", "");
            let dim = crate::utils::setting_int("chat-wallpaper-dim", 25);
            let blur = crate::utils::setting_bool("chat-wallpaper-blur", false);
            (mode, path, grad, dim, blur)
        };

        let imp = self.imp();
        imp.mode.replace(mode.clone());
        imp.effective_dim.set(dim.clamp(0, 85));
        imp.effective_blur.set(blur);
        imp.effective_gradient.replace(gradient);

        match mode.as_str() {
            "norvi-opaque" => {
                self.add_css_class("norvi-opaque-canvas");
            }
            "custom-image" => {
                let path = custom_path;
                let path_changed = imp.wallpaper_path.borrow().as_str() != path;
                let texture_missing = imp.wallpaper_texture.borrow().is_none();
                if path.is_empty() {
                    imp.wallpaper_seq.set(imp.wallpaper_seq.get().wrapping_add(1));
                    imp.wallpaper_loading.replace(String::new());
                    imp.wallpaper_texture.replace(None);
                    imp.wallpaper_path.replace(path);
                } else if (path_changed || texture_missing)
                    && imp.wallpaper_loading.borrow().as_str() != path
                {
                    // Decoded off the main thread: a large wallpaper must not stall the UI.
                    let seq = imp.wallpaper_seq.get().wrapping_add(1);
                    imp.wallpaper_seq.set(seq);
                    imp.wallpaper_loading.replace(path.clone());
                    imp.wallpaper_path.replace(path.clone());
                    glib::MainContext::default().spawn_local(clone!(#[weak(rename_to = obj)] self, async move {
                        let decode_path = path.clone();
                        let loaded = gio::spawn_blocking(move || {
                            gdk::Texture::from_filename(&decode_path).map_err(|e| e.to_string())
                        })
                        .await;
                        let imp = obj.imp();
                        if imp.wallpaper_seq.get() != seq {
                            return;
                        }
                        imp.wallpaper_loading.replace(String::new());
                        let texture = match loaded {
                            Ok(Ok(texture)) => Some(texture),
                            Ok(Err(e)) => {
                                log::warn!("Failed to load chat wallpaper {path}: {e}");
                                None
                            }
                            Err(_) => None,
                        };
                        imp.wallpaper_texture.replace(texture);
                        // Another mode may have been chosen while decoding.
                        if imp.mode.borrow().as_str() == "custom-image" {
                            if imp.wallpaper_texture.borrow().is_some() {
                                obj.remove_css_class("norvi-opaque-canvas");
                            } else {
                                obj.add_css_class("norvi-opaque-canvas");
                            }
                        }
                        obj.redraw();
                    }));
                }
                // Graceful fallback: without a readable image keep the
                // crisp opaque Norvi reading surface.
                if imp.wallpaper_texture.borrow().is_some() {
                    self.remove_css_class("norvi-opaque-canvas");
                } else {
                    self.add_css_class("norvi-opaque-canvas");
                }
            }
            _ => {
                self.remove_css_class("norvi-opaque-canvas");
            }
        }

        self.redraw();
    }
}

impl Default for Background {
    fn default() -> Self {
        Self::new()
    }
}

/// Strict `#RRGGBB` parser for wallpaper gradient/solid settings.
/// Returns `None` for anything malformed (never panics on user input).
fn parse_hex_rgba(raw: &str) -> Option<gdk::RGBA> {
    let hex = raw.trim().strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some(gdk::RGBA::new(
        f32::from(r) / 255.0,
        f32::from(g) / 255.0,
        f32::from(b) / 255.0,
        1.0,
    ))
}

/// Builds evenly spaced gradient stops from a comma-separated hex list,
/// falling back to a rich multi-stop palette when empty/invalid.
fn gradient_color_stops(raw: &str) -> Vec<gsk::ColorStop> {
    let mut colors: Vec<gdk::RGBA> = raw
        .split(',')
        .filter_map(|token| parse_hex_rgba(token.trim()))
        .collect();
    if colors.is_empty() {
        colors = ["#0b1026", "#1d3557", "#2a6f97", "#7a3b69"]
            .into_iter()
            .filter_map(parse_hex_rgba)
            .collect();
    }
    if colors.len() == 1 {
        let only = colors[0];
        return vec![
            gsk::ColorStop::new(0.0, only),
            gsk::ColorStop::new(1.0, only),
        ];
    }
    let last = (colors.len() - 1) as f32;
    colors
        .into_iter()
        .enumerate()
        .map(|(idx, color)| gsk::ColorStop::new(idx as f32 / last, color))
        .collect()
}
