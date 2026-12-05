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

const GRADIENT_SHADER: &[u8] = r#"
// That shader was taken from Telegram for android source
// https://github.com/DrKLO/Telegram/commit/2112affb2e4941334f8fbc3944385806b3c4e3d6#diff-dfdd1e8c4691747fd30199b7a2f5041a126b23e1450b29afe441eb0ebed01c68

precision highp float;

uniform vec3 color1;
uniform vec3 color2;
uniform vec3 color3;
uniform vec3 color4;
uniform vec2 p1;
uniform vec2 p2;
uniform vec2 p3;
uniform vec2 p4;

void mainImage(out vec4 fragColor,
               in vec2 fragCoord,
               in vec2 resolution,
               in vec2 uv) {
    uv.y = 1.0 - uv.y;

    float dp1 = distance(uv, p1);
    float dp2 = distance(uv, p2);
    float dp3 = distance(uv, p3);
    float dp4 = distance(uv, p4);
    float minD = min(dp1, min(dp2, min(dp3, dp4)));
    float p = 5.0;
    dp1 = pow(1.0 - (dp1 - minD), p);
    dp2 = pow(1.0 - (dp2 - minD), p);
    dp3 = pow(1.0 - (dp3 - minD), p);
    dp4 = pow(1.0 - (dp4 - minD), p);
    float sumDp = dp1 + dp2 + dp3 + dp4;

    vec3 color = (color1 * dp1 + color2 * dp2 + color3 * dp3 + color4 * dp4) / sumDp;
    fragColor = vec4(color, 1.0);
}
"#
.as_bytes();

mod imp {
    use super::*;

    #[derive(Default)]
    pub(crate) struct Background {
        pub(super) gradient_texture: RefCell<Option<gdk::Texture>>,
        pub(super) last_size: Cell<(f32, f32)>,

        pub(super) shader: RefCell<Option<gsk::GLShader>>,
        pub(super) pattern: OnceCell<gdk::Texture>,

        pub(super) animation: OnceCell<adw::Animation>,
        pub(super) progress: Cell<f32>,
        pub(super) phase: Cell<u32>,

        pub(super) dark: Cell<bool>,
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

        pub(super) colors: RefCell<Vec<graphene::Vec3>>,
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

            let pattern = gdk::Texture::from_resource("/com/norvitech/apsis-messenger/images/pattern.svg");

            self.pattern.set(pattern).unwrap();

            let style_manager = adw::StyleManager::default();
            obj.set_theme(hard_coded_themes(style_manager.is_dark()));

            style_manager.connect_dark_notify(clone!(#[weak] obj, move |style_manager| {
                obj.set_theme(hard_coded_themes(style_manager.is_dark()))
            }));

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
                } else if obj.imp().shader.borrow().is_some() {
                    obj.remove_css_class("fallback");
                }
            }));

            let target = adw::CallbackAnimationTarget::new(clone!(#[weak] obj, move |progress| {
                let imp = obj.imp();
                imp.gradient_texture.take();
                let progress = progress as f32;
                if progress >= 1.0 {
                    imp.progress.set(0.0);
                    imp.phase.set((imp.phase.get() + 1) % 8);
                    obj.notify_art_changed();
                } else {
                    imp.progress.set(progress);
                    if let Some(art) = obj.chat_art() {
                        art.queue_draw();
                    }
                }
                obj.queue_draw();
            }));

            let animation = adw::TimedAnimation::builder()
                .widget(&*obj)
                .value_from(0.0)
                .value_to(1.0)
                .duration(200)
                .target(&target)
                .easing(adw::Easing::EaseInOutQuad)
                .build()
                .upcast();

            self.animation.set(animation).unwrap();
        }
    }

    impl WidgetImpl for Background {
        fn realize(&self) {
            self.parent_realize();
            if self.mode.borrow().as_str() == "telegram-gradient" {
                self.obj().ensure_shader();
            }
        }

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
                "telegram-gradient" => {
                    if self.shader.borrow().is_none() {
                        self.obj().ensure_shader();
                        if self.shader.borrow().is_none() {
                            return false;
                        }
                    }
                    let size = (bounds.width(), bounds.height());
                    let size_changed = self.last_size.replace(size) != size;
                    self.snapshot_gradient(snapshot, bounds, size_changed);
                    self.snapshot_pattern(snapshot, bounds);
                    true
                }
                "custom-image" => self.draw_custom_image(snapshot, bounds),
                "custom-gradient" => {
                    let raw = self.effective_gradient.borrow().clone();
                    let stops = gradient_color_stops(&raw);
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

        fn snapshot_gradient(
            &self,
            snapshot: &gtk::Snapshot,
            bounds: &graphene::Rect,
            size_changed: bool,
        ) {
            if self.progress.get() == 0.0 {
                let texture = match self.gradient_texture.take() {
                    Some(texture) if !size_changed => texture,
                    _ => {
                        let Some(renderer) = self.obj().native().and_then(|n| n.renderer()) else {
                            snapshot.append_node(self.gradient_shader_node(bounds));
                            return;
                        };
                        renderer.render_texture(self.gradient_shader_node(bounds), Some(bounds))
                    }
                };

                snapshot.append_texture(&texture, bounds);
                self.gradient_texture.replace(Some(texture));
            } else {
                snapshot.append_node(self.gradient_shader_node(bounds));
            }
        }

        fn snapshot_pattern(&self, snapshot: &gtk::Snapshot, bounds: &graphene::Rect) {
            let pattern = self.pattern.get().unwrap();

            let pattern_bounds = graphene::Rect::new(
                bounds.x(),
                bounds.y(),
                pattern.width() as f32 * 0.3,
                pattern.height() as f32 * 0.3,
            );

            let mut matrix = [0.0; 16];
            let mut offset = [0.0; 4];
            if self.dark.get() {
                matrix[15] = -0.3;
                offset = [0.08; 4];
                offset[3] = 1.0;
            } else {
                matrix[15] = 0.1;
            }
            let color_matrix = graphene::Matrix::from_float(matrix);
            let color_offset = graphene::Vec4::from_float(offset);

            snapshot.push_color_matrix(&color_matrix, &color_offset);
            snapshot.push_repeat(bounds, Some(&pattern_bounds));
            snapshot.append_texture(pattern, &pattern_bounds);
            snapshot.pop();
            snapshot.pop();
        }

        fn gradient_shader_node(&self, bounds: &graphene::Rect) -> gsk::GLShaderNode {
            let Some(gradient_shader) = &*self.shader.borrow() else {
                unreachable!()
            };

            let args_builder = gsk::ShaderArgsBuilder::new(gradient_shader, None);

            let progress = self.progress.get();
            let phase = self.phase.get() as usize;

            let colors = self.colors.borrow();

            let &[c1, c2, c3, c4] = &colors[..] else {
                unimplemented!("Unexpected color count");
            };

            args_builder.set_vec3(0, &c1);
            args_builder.set_vec3(1, &c2);
            args_builder.set_vec3(2, &c3);
            args_builder.set_vec3(3, &c4);

            let [p1, p2, p3, p4] = Self::calculate_positions(progress, phase);
            args_builder.set_vec2(4, &p1);
            args_builder.set_vec2(5, &p2);
            args_builder.set_vec2(6, &p3);
            args_builder.set_vec2(7, &p4);

            gsk::GLShaderNode::new(gradient_shader, bounds, &args_builder.to_args(), &[])
        }

        fn calculate_positions(progress: f32, phase: usize) -> [graphene::Vec2; 4] {
            static POSITIONS: [(f32, f32); 8] = [
                (0.80, 0.10),
                (0.60, 0.20),
                (0.35, 0.25),
                (0.25, 0.60),
                (0.20, 0.90),
                (0.40, 0.80),
                (0.65, 0.75),
                (0.75, 0.40),
            ];

            let mut points = [graphene::Vec2::new(0.0, 0.0); 4];

            for i in 0..4 {
                let start = POSITIONS[(i * 2 + phase) % 8];
                let end = POSITIONS[(i * 2 + phase + 1) % 8];

                fn interpolate(start: f32, end: f32, value: f32) -> f32 {
                    start + ((end - start) * value)
                }

                let x = interpolate(start.0, end.0, progress);
                let y = interpolate(start.1, end.1, progress);

                points[i] = graphene::Vec2::new(x, y);
            }

            points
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
    /// colour or Telegram's animated gradient) rather than Norvi's glass or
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

    pub(crate) fn set_theme(&self, theme: tdlib::types::ThemeSettings) {
        let Some(background) = theme.background else {
            return;
        };
        let imp = self.imp();

        imp.dark.set(background.is_dark);

        let rgb_to_vec3 = |int_color: i32| {
            let r = (int_color >> 16) & 0xFF;
            let g = (int_color >> 8) & 0xFF;
            let b = int_color & 0xFF;
            graphene::Vec3::new(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0)
        };

        let fill = match background.r#type {
            tdlib::enums::BackgroundType::Pattern(pattern) => Some(pattern.fill),
            tdlib::enums::BackgroundType::Fill(fill) => Some(fill.fill),
            tdlib::enums::BackgroundType::Wallpaper(_)
            | tdlib::enums::BackgroundType::ChatTheme(_) => None,
        };

        let colors: Vec<graphene::Vec3> = match fill {
            Some(tdlib::enums::BackgroundFill::FreeformGradient(gradient))
                if !gradient.colors.is_empty() =>
            {
                (0..4)
                    .map(|idx| rgb_to_vec3(gradient.colors[idx % gradient.colors.len()]))
                    .collect()
            }
            Some(tdlib::enums::BackgroundFill::Solid(solid)) => {
                vec![rgb_to_vec3(solid.color); 4]
            }
            Some(tdlib::enums::BackgroundFill::Gradient(grad)) => {
                let top = rgb_to_vec3(grad.top_color);
                let bottom = rgb_to_vec3(grad.bottom_color);
                vec![top, bottom, top, bottom]
            }
            _ => {
                let fallback = if background.is_dark {
                    [0xd6932e, 0xbc40db, 0x4280d7, 0x614ed5]
                } else {
                    [0x94dae9, 0x9aeddb, 0x94c3f6, 0xac96f7]
                };
                fallback.into_iter().map(rgb_to_vec3).collect()
            }
        };
        imp.colors.replace(colors);

        imp.gradient_texture.take();
        self.queue_draw();
        self.notify_art_changed();
    }

    pub(crate) fn animate(&self) {
        if self.imp().mode.borrow().as_str() != "telegram-gradient"
            || self.has_css_class("fallback")
        {
            return;
        }
        let animation = self.imp().animation.get().unwrap();

        let val = animation.value();
        if val == 0.0 || val == 1.0 {
            animation.play()
        }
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
            "telegram-gradient" => {
                self.remove_css_class("norvi-opaque-canvas");
                self.ensure_shader();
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
                        obj.queue_draw();
                        obj.notify_art_changed();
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

        self.queue_draw();
        self.notify_art_changed();
    }

    fn ensure_shader(&self) {
        let imp = self.imp();
        if imp.shader.borrow().is_none() {
            // May be called before realize (from settings application);
            // realize() retries once a renderer exists.
            let Some(renderer) = self.native().and_then(|native| native.renderer()) else {
                return;
            };

            let shader = gsk::GLShader::from_bytes(&GRADIENT_SHADER.into());
            match shader.compile(&renderer) {
                Err(e) => {
                    if !e.matches(gio::IOErrorEnum::NotSupported) {
                        log::error!("can't compile shader for gradient background {e}");
                    }
                    self.add_css_class("fallback");
                }
                Ok(_) => {
                    imp.shader.replace(Some(shader));
                }
            }
        };
    }
}

impl Default for Background {
    fn default() -> Self {
        Self::new()
    }
}

fn hard_coded_themes(dark: bool) -> tdlib::types::ThemeSettings {
    fn theme(dark: bool, colors: Vec<i32>) -> tdlib::types::ThemeSettings {
        use tdlib::enums::BackgroundFill::*;
        use tdlib::enums::BackgroundType::Fill;
        use tdlib::types::*;

        ThemeSettings {
            base_theme: if dark {
                tdlib::enums::BuiltInTheme::Night
            } else {
                tdlib::enums::BuiltInTheme::Day
            },
            background: Some(Background {
                is_default: true,
                is_dark: dark,
                r#type: Fill(BackgroundTypeFill {
                    fill: FreeformGradient(BackgroundFillFreeformGradient { colors }),
                }),
                id: 0,
                name: String::new(),
                document: None,
            }),
            accent_color: 0,
            animate_outgoing_message_fill: false,
            has_outgoing_message_accent_color: false,
            outgoing_message_accent_color: 0,
            outgoing_message_fill: Some(Solid(BackgroundFillSolid { color: 0 })),
        }
    }

    if dark {
        theme(dark, vec![0xd6932e, 0xbc40db, 0x4280d7, 0x614ed5])
    } else {
        theme(dark, vec![0x94dae9, 0x9aeddb, 0x94c3f6, 0xac96f7])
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
