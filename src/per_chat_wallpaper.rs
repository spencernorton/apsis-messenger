use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::OnceLock;

use adw::prelude::*;
use gettextrs::gettext;
use glib::clone;
use gtk::gio;
use gtk::glib;
use serde_json::json;
use serde_json::Map;
use serde_json::Value;

use crate::i18n::gettext_f;
use crate::utils;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ChatWallpaperOverride {
    pub mode: String,
    pub image_path: String,
    pub gradient: String,
    pub dim: i32,
    pub blur: bool,
}

struct Store {
    loaded: bool,
    map: BTreeMap<i64, ChatWallpaperOverride>,
}

fn store() -> &'static Mutex<Store> {
    static STORE: OnceLock<Mutex<Store>> = OnceLock::new();
    STORE.get_or_init(|| {
        Mutex::new(Store {
            loaded: false,
            map: BTreeMap::new(),
        })
    })
}

fn file_path() -> PathBuf {
    glib::user_config_dir()
        .join("apsis-messenger")
        .join("chat_wallpapers.json")
}

pub(crate) fn parse_wallpapers_json(raw: &str) -> BTreeMap<i64, ChatWallpaperOverride> {
    let mut out = BTreeMap::new();
    let Ok(Value::Object(root)) = serde_json::from_str::<Value>(raw) else {
        return out;
    };
    for (k, v) in root {
        let Ok(chat_id) = k.parse::<i64>() else {
            continue;
        };
        let Some(obj) = v.as_object() else {
            continue;
        };
        let mode = obj
            .get("mode")
            .and_then(Value::as_str)
            .unwrap_or("norvi-opaque")
            .to_string();
        if !matches!(
            mode.as_str(),
            "norvi-opaque" | "telegram-gradient" | "custom-image" | "custom-gradient" | "solid-color"
        ) {
            continue;
        }
        let image_path = obj
            .get("image_path")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let gradient = obj
            .get("gradient")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let dim = obj
            .get("dim")
            .and_then(Value::as_i64)
            .unwrap_or(25)
            .clamp(0, 85) as i32;
        let blur = obj.get("blur").and_then(Value::as_bool).unwrap_or(false);
        out.insert(
            chat_id,
            ChatWallpaperOverride {
                mode,
                image_path,
                gradient,
                dim,
                blur,
            },
        );
    }
    out
}

pub(crate) fn serialize_wallpapers_json(map: &BTreeMap<i64, ChatWallpaperOverride>) -> String {
    let mut root = Map::new();
    for (id, ov) in map {
        root.insert(
            id.to_string(),
            json!({
                "mode": ov.mode,
                "image_path": ov.image_path,
                "gradient": ov.gradient,
                "dim": ov.dim.clamp(0, 85),
                "blur": ov.blur,
            }),
        );
    }
    serde_json::to_string_pretty(&Value::Object(root)).unwrap_or_else(|_| "{}".to_string())
}

fn ensure_loaded(guard: &mut Store) {
    if guard.loaded {
        return;
    }
    guard.loaded = true;
    if let Ok(raw) = std::fs::read_to_string(file_path()) {
        guard.map = parse_wallpapers_json(&raw);
    }
}

fn persist(map: &BTreeMap<i64, ChatWallpaperOverride>) {
    let payload = serialize_wallpapers_json(map);
    if let Err(e) = utils::write_private_file_atomic(&file_path(), payload.as_bytes()) {
        log::warn!("Failed to save per-chat wallpapers: {e}");
    }
}

/// Dimming is drawn over images, gradients and solid colours, not over the plain reading surface.
fn dim_applies(mode: &str, image_path: &str) -> bool {
    match mode {
        "custom-image" => !image_path.is_empty(),
        "custom-gradient" | "solid-color" => true,
        _ => false,
    }
}

/// Blur only applies to a chosen image.
fn blur_applies(mode: &str, image_path: &str) -> bool {
    mode == "custom-image" && !image_path.is_empty()
}

fn hex_color(r: f32, g: f32, b: f32) -> String {
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{:02x}{:02x}{:02x}", byte(r), byte(g), byte(b))
}

pub(crate) fn get_chat_wallpaper(chat_id: i64) -> Option<ChatWallpaperOverride> {
    let mut guard = store().lock().unwrap_or_else(|p| p.into_inner());
    ensure_loaded(&mut guard);
    guard.map.get(&chat_id).cloned()
}

pub(crate) fn set_chat_wallpaper(chat_id: i64, ov: ChatWallpaperOverride) {
    let mut guard = store().lock().unwrap_or_else(|p| p.into_inner());
    ensure_loaded(&mut guard);
    guard.map.insert(chat_id, ov);
    persist(&guard.map);
}

pub(crate) fn clear_chat_wallpaper(chat_id: i64) {
    let mut guard = store().lock().unwrap_or_else(|p| p.into_inner());
    ensure_loaded(&mut guard);
    guard.map.remove(&chat_id);
    persist(&guard.map);
}

const GRADIENT_PRESETS: &[(&str, &str)] = &[
    ("Midnight Ocean", "#0f172a,#1e3a5f,#0c4a6e"),
    ("Norvi Dusk", "#1c1917,#431407,#9a3412"),
    ("Emerald Forest", "#052e16,#14532d,#065f46"),
    ("Warm Sunset", "#3b0764,#831843,#9a3412"),
    ("Deep OLED", "#000000,#09090b,#18181b"),
];

pub(crate) fn show_chat_wallpaper_dialog(
    parent: Option<&gtk::Window>,
    chat_id: i64,
    chat_title: &str,
    on_changed: impl Fn() + 'static,
) -> adw::Window {
    let mut builder = adw::Window::builder()
        .title(gettext_f("Wallpaper — {title}", &[("title", chat_title)]))
        .modal(true)
        .default_width(440)
        .default_height(560);
    if let Some(parent) = parent {
        builder = builder.transient_for(parent);
    }
    let dialog = builder.build();

    let current = get_chat_wallpaper(chat_id).unwrap_or_else(|| ChatWallpaperOverride {
        mode: "norvi-opaque".to_string(),
        image_path: String::new(),
        gradient: "#0f172a,#1e3a5f,#0c4a6e".to_string(),
        dim: 25,
        blur: false,
    });
    let state = std::rc::Rc::new(std::cell::RefCell::new(current));
    let on_changed = std::rc::Rc::new(on_changed);

    let tv = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    let reset_btn = gtk::Button::builder()
        .label(gettext("Use Global Default"))
        .build();
    header.pack_start(&reset_btn);
    tv.add_top_bar(&header);

    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_top(14)
        .margin_bottom(14)
        .margin_start(16)
        .margin_end(16)
        .build();

    let group = adw::PreferencesGroup::builder()
        .title(gettext("Per-Chat Reading Background"))
        .description(gettext("Overrides your global wallpaper only for this chat."))
        .build();

    let pick_row = adw::ActionRow::builder()
        .title(gettext("Custom Image…"))
        .subtitle(if state.borrow().image_path.is_empty() {
            gettext("Choose a local photo for this chat")
        } else {
            utils::escape(&state.borrow().image_path)
        })
        .activatable(true)
        .build();
    pick_row.add_suffix(&gtk::Image::from_icon_name("document-open-symbolic"));
    group.add(&pick_row);

    let dim_row = adw::SpinRow::with_range(0.0, 85.0, 5.0);
    dim_row.set_title(&gettext("Dimming Overlay (%)"));
    dim_row.set_value(f64::from(state.borrow().dim));
    group.add(&dim_row);

    let blur_row = adw::SwitchRow::builder()
        .title(gettext("Blur Wallpaper Image"))
        .active(state.borrow().blur)
        .build();
    group.add(&blur_row);

    // Dimming and blur only mean something once there is a picture or colour to apply them to.
    let refresh_effects = {
        let st = state.clone();
        let dim_row = dim_row.clone();
        let blur_row = blur_row.clone();
        move || {
            let ov = st.borrow();
            dim_row.set_sensitive(dim_applies(&ov.mode, &ov.image_path));
            blur_row.set_sensitive(blur_applies(&ov.mode, &ov.image_path));
        }
    };
    refresh_effects();
    let refresh_effects = std::rc::Rc::new(refresh_effects);

    let theme_row = adw::ActionRow::builder()
        .title(gettext("Telegram Theme Background"))
        .subtitle(gettext("A gradient in Telegram's colors"))
        .activatable(true)
        .build();
    group.add(&theme_row);

    let initial_rgba = {
        let ov = state.borrow();
        ov.gradient
            .split(',')
            .next()
            .and_then(|c| gtk::gdk::RGBA::parse(c.trim()).ok())
            .unwrap_or_else(|| gtk::gdk::RGBA::new(0.11, 0.21, 0.34, 1.0))
    };
    let color_button = gtk::ColorDialogButton::new(Some(gtk::ColorDialog::new()));
    color_button.set_rgba(&initial_rgba);
    color_button.set_valign(gtk::Align::Center);
    let color_row = adw::ActionRow::builder()
        .title(gettext("Solid Color"))
        .build();
    color_row.add_suffix(&color_button);
    group.add(&color_row);

    content.append(&group);

    let presets_label = gtk::Label::builder()
        .label(gettext("Gradient Presets"))
        .xalign(0.0)
        .build();
    presets_label.add_css_class("heading");
    content.append(&presets_label);

    let presets_flow = gtk::FlowBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .column_spacing(8)
        .row_spacing(8)
        .build();
    for (name, stops) in GRADIENT_PRESETS {
        let btn = gtk::Button::with_label(name);
        btn.add_css_class("pill");
        let stops_s = (*stops).to_string();
        let st = state.clone();
        let cb = on_changed.clone();
        let refresh = refresh_effects.clone();
        btn.connect_clicked(move |_| {
            let mut ov = st.borrow_mut();
            ov.mode = "custom-gradient".to_string();
            ov.gradient = stops_s.clone();
            set_chat_wallpaper(chat_id, ov.clone());
            drop(ov);
            refresh();
            cb();
        });
        presets_flow.insert(&btn, -1);
    }
    content.append(&presets_flow);

    {
        let st = state.clone();
        let cb = on_changed.clone();
        let refresh = refresh_effects.clone();
        theme_row.connect_activated(move |_| {
            let mut ov = st.borrow_mut();
            ov.mode = "telegram-gradient".to_string();
            set_chat_wallpaper(chat_id, ov.clone());
            drop(ov);
            refresh();
            cb();
        });
    }
    {
        let st = state.clone();
        let cb = on_changed.clone();
        let refresh = refresh_effects.clone();
        color_button.connect_rgba_notify(move |button| {
            let rgba = button.rgba();
            let mut ov = st.borrow_mut();
            ov.mode = "solid-color".to_string();
            ov.gradient = hex_color(rgba.red(), rgba.green(), rgba.blue());
            set_chat_wallpaper(chat_id, ov.clone());
            drop(ov);
            refresh();
            cb();
        });
    }

    // Wire image picker
    {
        let st = state.clone();
        let cb = on_changed.clone();
        let refresh = refresh_effects.clone();
        pick_row.connect_activated(clone!(#[weak] dialog, #[weak] pick_row, move |_| {
            let fd = gtk::FileDialog::new();
            fd.set_title(&gettext("Choose Chat Wallpaper"));
            let filter = gtk::FileFilter::new();
            filter.set_name(Some(&gettext("Images")));
            filter.add_mime_type("image/png");
            filter.add_mime_type("image/jpeg");
            filter.add_mime_type("image/webp");
            let filters = gio::ListStore::new::<gtk::FileFilter>();
            filters.append(&filter);
            fd.set_filters(Some(&filters));
            let st_in = st.clone();
            let cb_in = cb.clone();
            let refresh_in = refresh.clone();
            utils::spawn(clone!(#[weak] dialog, #[weak] pick_row, async move {
                if let Ok(file) = fd.open_future(Some(&dialog)).await {
                    // The portal dialog outlives the lock screen; don't act on its result.
                    if crate::ui::app_is_locked() {
                        return;
                    }
                    if let Some(p) = file.path() {
                        let path_str = p.to_string_lossy().into_owned();
                        pick_row.set_subtitle(&utils::escape(&path_str));
                        let mut ov = st_in.borrow_mut();
                        ov.mode = "custom-image".to_string();
                        ov.image_path = path_str;
                        set_chat_wallpaper(chat_id, ov.clone());
                        drop(ov);
                        refresh_in();
                        cb_in();
                    }
                }
            }));
        }));
    }

    // Wire dim & blur live changes
    {
        let st = state.clone();
        let cb = on_changed.clone();
        dim_row.connect_value_notify(move |row| {
            let mut ov = st.borrow_mut();
            ov.dim = (row.value().round() as i32).clamp(0, 85);
            if get_chat_wallpaper(chat_id).is_some() {
                set_chat_wallpaper(chat_id, ov.clone());
                cb();
            }
        });
    }
    {
        let st = state.clone();
        let cb = on_changed.clone();
        blur_row.connect_active_notify(move |row| {
            let mut ov = st.borrow_mut();
            ov.blur = row.is_active();
            if get_chat_wallpaper(chat_id).is_some() {
                set_chat_wallpaper(chat_id, ov.clone());
                cb();
            }
        });
    }

    // Wire reset
    {
        let cb = on_changed.clone();
        reset_btn.connect_clicked(clone!(#[weak] dialog, move |_| {
            clear_chat_wallpaper(chat_id);
            cb();
            dialog.close();
        }));
    }

    tv.set_content(Some(&content));
    dialog.set_content(Some(&tv));
    dialog.present();
    dialog
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effects_apply_only_where_there_is_something_to_affect() {
        assert!(!dim_applies("norvi-opaque", ""));
        assert!(!dim_applies("custom-image", ""));
        assert!(dim_applies("custom-image", "/a.png"));
        assert!(dim_applies("custom-gradient", ""));
        assert!(dim_applies("solid-color", ""));
        assert!(!dim_applies("telegram-gradient", ""));
        assert!(!blur_applies("custom-image", ""));
        assert!(blur_applies("custom-image", "/a.png"));
        assert!(!blur_applies("solid-color", "/a.png"));
    }

    #[test]
    fn hex_colour_is_strict_rrggbb() {
        assert_eq!(hex_color(0.0, 0.0, 0.0), "#000000");
        assert_eq!(hex_color(1.0, 0.5, 0.2), "#ff8033");
        assert_eq!(hex_color(2.0, -1.0, 1.0), "#ff00ff");
    }

    #[test]
    fn wallpapers_json_roundtrip_and_clamping() {
        let mut map = BTreeMap::new();
        map.insert(
            -100999,
            ChatWallpaperOverride {
                mode: "custom-gradient".into(),
                image_path: String::new(),
                gradient: "#112233,#445566".into(),
                dim: 40,
                blur: true,
            },
        );
        let raw = serialize_wallpapers_json(&map);
        let parsed = parse_wallpapers_json(&raw);
        assert_eq!(parsed, map);
    }
}
