mod account_storage;
pub(crate) use self::account_storage::show_folder_editor_dialog;
mod appearance_preview;
mod connection_page;
mod privacy_proxies;

use std::cell::Cell;
use std::cell::OnceCell;
use std::rc::Rc;
use std::sync::OnceLock;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::gettext;
use glib::clone;
use gtk::gdk;
use gtk::gio;
use gtk::glib;
use gtk::CompositeTemplate;

use crate::config;
use crate::i18n::gettext_f;
use crate::model;
use crate::security;
use crate::ui;
use crate::utils;

const ACCENT_PRESET_OPTIONS: &[(&str, &str)] = &[
    ("default", "System Default"),
    ("sky", "Telegram Sky"),
    ("cobalt", "Cobalt"),
    ("norvi", "Norvi Orange"),
    ("emerald", "Emerald"),
    ("violet", "Violet"),
    ("rose", "Rose"),
    ("amber", "Amber"),
    ("monochrome", "Monochrome"),
    ("custom", "Custom"),
];

const ACCENT_SWATCHES: &[(&str, &str, &str)] = &[
    ("sky", "#2aabee", "Telegram Sky"),
    ("cobalt", "#3584e4", "Cobalt"),
    ("norvi", "#fd8024", "Norvi Orange"),
    ("emerald", "#2ec27e", "Emerald"),
    ("violet", "#9141ac", "Violet"),
    ("rose", "#e01b24", "Rose"),
    ("amber", "#e5a50a", "Amber"),
    ("monochrome", "#7a808e", "Monochrome"),
];

const BUBBLE_ANIMATION_OPTIONS: &[(&str, &str)] = &[
    ("snappy", "Crisp & Snappy"),
    ("spring", "Tactile Spring"),
    ("calm", "Calm Glide"),
    ("off", "Off"),
];

const FONT_FAMILY_OPTIONS: &[(&str, &str)] = &[
    ("inter", "Inter (Recommended)"),
    ("noto", "Noto Sans"),
    ("system", "System Default"),
];

const FONT_RENDERING_OPTIONS: &[(&str, &str)] = &[
    ("crisp", "Crisp Unhinted (Recommended)"),
    ("smooth", "Ultra-Smooth"),
    ("system", "System Default"),
];

const DENSITY_OPTIONS: &[(&str, &str)] = &[
    ("compact", "Compact"),
    ("comfortable", "Comfortable"),
    ("spacious", "Spacious"),
];

const FORUM_TOPICS_LAYOUT_OPTIONS: &[(&str, &str)] =
    &[("side", "Side List"), ("top", "Top Bar"), ("off", "Off")];

const WALLPAPER_MODE_OPTIONS: &[(&str, &str)] = &[
    ("norvi-opaque", "Norvi Opaque"),
    ("telegram-gradient", "Telegram Animated"),
    ("custom-image", "Custom Image"),
    ("custom-gradient", "Custom Gradient"),
    ("solid-color", "Solid Color"),
];

const GRADIENT_PRESETS: &[(&str, &str)] = &[
    ("Midnight Ocean", "#0b1026,#1d3557,#2a6f97"),
    ("Norvi Dusk", "#1a1210,#7a3b1e,#fd8024"),
    ("Emerald Forest", "#0d2818,#14532d,#2ec27e"),
    ("Warm Sunset", "#3b1035,#b23a48,#fd8024,#ffd166"),
    ("Deep OLED", "#000000,#101014,#16213b"),
];

const FOLDER_ICONS: &[&str] = &[
    "All", "Unread", "Unmuted", "Bots", "Channels", "Groups", "Private",
    "Custom", "Setup", "Cat", "Crown", "Favorite", "Flower", "Game",
    "Home", "Love", "Mask", "Party", "Sport", "Study", "Trade",
    "Travel", "Work", "Airplane", "Book", "Light", "Like", "Money", "Note", "Palette",
];

mod imp {
    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/norvitech/apsis-messenger/ui/session/preferences_window.ui")]
    pub(crate) struct PreferencesWindow {
        pub(super) session: OnceCell<ui::Session>,
        pub(super) theme_settings: OnceCell<gio::Settings>,
        pub(super) syncing_theme_controls: Cell<bool>,
        #[template_child]
        pub(super) follow_system_colors_switch: TemplateChild<gtk::Switch>,
        #[template_child]
        pub(super) dark_theme_switch: TemplateChild<gtk::Switch>,
        #[template_child]
        pub(super) norvi_glass_switch: TemplateChild<gtk::Switch>,
        #[template_child]
        pub(super) opaque_canvas_switch: TemplateChild<gtk::Switch>,
        #[template_child]
        pub(super) wide_layout_switch: TemplateChild<gtk::Switch>,
        #[template_child]
        pub(super) sidebar_width_spin: TemplateChild<gtk::SpinButton>,
        #[template_child]
        pub(super) run_in_background_switch: TemplateChild<gtk::Switch>,
        #[template_child]
        pub(super) autostart_switch: TemplateChild<gtk::Switch>,
        #[template_child]
        pub(super) translate_lang_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub(super) auto_download_switch: TemplateChild<gtk::Switch>,
        #[template_child]
        pub(super) max_photo_mb_spin: TemplateChild<gtk::SpinButton>,
        #[template_child]
        pub(super) max_video_mb_spin: TemplateChild<gtk::SpinButton>,
        #[template_child]
        pub(super) max_file_mb_spin: TemplateChild<gtk::SpinButton>,
        #[template_child]
        pub(super) storage_chats_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub(super) asr_url_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub(super) asr_lang_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub(super) block_ads_switch: TemplateChild<gtk::Switch>,
        #[template_child]
        pub(super) ghost_mode_switch: TemplateChild<gtk::Switch>,
        #[template_child]
        pub(super) auto_offline_switch: TemplateChild<gtk::Switch>,
        #[template_child]
        pub(super) passcode_status_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub(super) auto_lock_spin: TemplateChild<gtk::SpinButton>,
        #[template_child]
        pub(super) remove_passcode_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) privacy_rules_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub(super) active_sessions_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub(super) terminate_other_sessions_button: TemplateChild<gtk::Button>,
        pub(super) privacy_refresh_gen: Cell<u32>,
        pub(super) sessions_refresh_gen: Cell<u32>,
        #[template_child]
        pub(super) cache_size_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub(super) profile_first_name_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub(super) profile_last_name_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub(super) profile_username_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub(super) profile_bio_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub(super) folders_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub(super) send_ctrl_enter_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub(super) notification_sound_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub(super) call_audio_input_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub(super) call_audio_output_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub(super) call_video_device_row: TemplateChild<adw::EntryRow>,
        #[template_child]
        pub(super) call_record_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub(super) call_aec_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub(super) call_ns_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub(super) call_agc_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub(super) autoplay_videos_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub(super) hw_video_decode_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub(super) proxy_kill_switch_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub(super) connection_summary_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub(super) connection_summary_icon: TemplateChild<gtk::Image>,
        pub(super) connection_page:
            std::cell::RefCell<Option<Rc<connection_page::ConnectionPage>>>,
        pub(super) connection_listener: Cell<Option<u64>>,
        pub(super) appearance_preview:
            std::cell::RefCell<Option<Rc<appearance_preview::AppearancePreview>>>,
        pub(super) style_dark_handler: std::cell::RefCell<Option<glib::SignalHandlerId>>,
        #[template_child]
        pub(super) toast_overlay: TemplateChild<adw::ToastOverlay>,
        #[template_child]
        pub(super) navigation_view: TemplateChild<adw::NavigationView>,
        #[template_child]
        pub(super) pages_stack: TemplateChild<adw::ViewStack>,
        #[template_child]
        pub(super) appearance_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub(super) subtab_bubbles_btn: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub(super) subtab_colors_btn: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub(super) subtab_typography_btn: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub(super) subtab_wallpaper_btn: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub(super) subtab_profiles_btn: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub(super) appearance_preview_host: TemplateChild<gtk::Box>,
        #[template_child]
        pub(super) bubble_style_grid: TemplateChild<gtk::Grid>,
        #[template_child]
        pub(super) bubble_theme_grid: TemplateChild<gtk::Grid>,
        #[template_child]
        pub(super) custom_colors_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub(super) typography_specimen_host: TemplateChild<gtk::Box>,
        #[template_child]
        pub(super) accent_preset_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub(super) accent_swatches_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub(super) accent_color_button: TemplateChild<gtk::ColorDialogButton>,
        #[template_child]
        pub(super) outgoing_color_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub(super) outgoing_color_button: TemplateChild<gtk::ColorDialogButton>,
        #[template_child]
        pub(super) incoming_color_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub(super) incoming_color_button: TemplateChild<gtk::ColorDialogButton>,
        #[template_child]
        pub(super) bubble_animation_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub(super) bubble_radius_row: TemplateChild<adw::SpinRow>,
        #[template_child]
        pub(super) message_font_family_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub(super) font_rendering_mode_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub(super) message_font_size_row: TemplateChild<adw::SpinRow>,
        #[template_child]
        pub(super) chat_list_density_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub(super) forum_topics_layout_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub(super) wallpaper_mode_row: TemplateChild<adw::ComboRow>,
        #[template_child]
        pub(super) wallpaper_path_row: TemplateChild<adw::ActionRow>,
        #[template_child]
        pub(super) wallpaper_dim_row: TemplateChild<adw::SpinRow>,
        #[template_child]
        pub(super) wallpaper_blur_row: TemplateChild<adw::SwitchRow>,
        #[template_child]
        pub(super) gradient_presets_box: TemplateChild<gtk::FlowBox>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for PreferencesWindow {
        const NAME: &'static str = "ApsisPreferencesWindow";
        type Type = super::PreferencesWindow;
        type ParentType = adw::Window;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();

            klass.install_action_async(
                "preferences.clear-cache",
                None,
                |widget, _, _| async move {
                    widget.clear_cache().await;
                },
            );
            klass.install_action("preferences.manage-gif-repos", None, move |widget, _, _| {
                let _ = crate::gif_repos::show_manage_gif_repos_dialog(
                    Some(widget.upcast_ref()),
                    || {},
                );
            });
            klass.install_action_async(
                "preferences.preset-low",
                None,
                |widget, _, _| async move {
                    widget.apply_auto_download_preset("low").await;
                },
            );
            klass.install_action_async(
                "preferences.preset-medium",
                None,
                |widget, _, _| async move {
                    widget.apply_auto_download_preset("medium").await;
                },
            );
            klass.install_action_async(
                "preferences.preset-high",
                None,
                |widget, _, _| async move {
                    widget.apply_auto_download_preset("high").await;
                },
            );
            klass.install_action("preferences.set-passcode", None, move |widget, _, _| {
                widget.show_set_passcode_dialog();
            });
            klass.install_action("preferences.remove-passcode", None, move |widget, _, _| {
                widget.remove_passcode();
            });
            klass.install_action(
                "preferences.terminate-other-sessions",
                None,
                move |widget, _, _| {
                    widget.confirm_terminate_other_sessions();
                },
            );
            klass.install_action_async(
                "preferences.remove-profile-photo",
                None,
                |widget, _, _| async move {
                    widget.remove_profile_photo().await;
                },
            );
            klass.install_action_async(
                "preferences.save-profile-name",
                None,
                |widget, _, _| async move {
                    widget.save_profile_name().await;
                },
            );
            klass.install_action_async(
                "preferences.change-profile-photo",
                None,
                |widget, _, _| async move {
                    widget.change_profile_photo().await;
                },
            );
            klass.install_action("preferences.create-folder", None, move |widget, _, _| {
                widget.open_folder_editor(None);
            });
            klass.install_action_async(
                "preferences.choose-wallpaper-image",
                None,
                |widget, _, _| async move {
                    widget.choose_wallpaper_image().await;
                },
            );
            klass.install_action(
                "preferences.browse-cloud-wallpapers",
                None,
                move |widget, _, _| {
                    widget.show_cloud_wallpaper_picker();
                },
            );
            klass.install_action_async(
                "preferences.export-theme",
                None,
                |widget, _, _| async move {
                    widget.export_theme().await;
                },
            );
            klass.install_action_async(
                "preferences.import-theme",
                None,
                |widget, _, _| async move {
                    widget.import_theme().await;
                },
            );
            klass.install_action("preferences.reset-theme", None, move |widget, _, _| {
                widget.reset_theme();
            });
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for PreferencesWindow {
        fn properties() -> &'static [glib::ParamSpec] {
            static PROPERTIES: OnceLock<Vec<glib::ParamSpec>> = OnceLock::new();
            PROPERTIES.get_or_init(|| {
                vec![glib::ParamSpecObject::builder::<ui::Session>("session")
                    .construct_only()
                    .build()]
            })
        }

        fn set_property(&self, _id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
            match pspec.name() {
                "session" => {
                    if let Some(session) = value.get::<Option<ui::Session>>().unwrap() {
                        let _ = self.session.set(session);
                    }
                }
                _ => unimplemented!(),
            }
        }

        fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            let obj = self.obj();

            match pspec.name() {
                "session" => obj.imp().session.get().to_value(),
                _ => unimplemented!(),
            }
        }

        fn constructed(&self) {
            self.parent_constructed();

            let obj = self.obj();
            crate::theme::mark_reading_surface(&*obj);

            let style_manager = adw::StyleManager::default();
            if style_manager.system_supports_color_schemes() {
                let settings = gio::Settings::new(config::APP_ID);
                let follow_system_colors = settings.string("color-scheme") == "default";
                self.follow_system_colors_switch
                    .set_active(follow_system_colors);
            } else {
                self.follow_system_colors_switch.set_sensitive(false);
            }

            obj.setup_bindings();
            obj.setup_appearance_subtabs();
            obj.setup_escape_shortcut();
            obj.setup_theme_bindings();
            obj.refresh_passcode_status();
            obj.setup_connection();

            if obj.imp().session.get().and_then(|s| s.model()).is_some() {
                obj.refresh_folders_list();
                utils::spawn(clone!(#[weak] obj, async move {
                    obj.calculate_cache_size().await;
                    obj.load_profile_fields().await;
                    obj.refresh_privacy_rules().await;
                    obj.refresh_active_sessions().await;
                    obj.refresh_notification_sounds().await;
                }));
            }
        }

        fn dispose(&self) {
            if let Some(hid) = self.style_dark_handler.borrow_mut().take() {
                adw::StyleManager::default().disconnect(hid);
            }
        }
    }

    impl WidgetImpl for PreferencesWindow {}
    impl WindowImpl for PreferencesWindow {}
    impl AdwWindowImpl for PreferencesWindow {}
}

glib::wrapper! {
    pub(crate) struct PreferencesWindow(ObjectSubclass<imp::PreferencesWindow>)
        @extends gtk::Widget, gtk::Window, adw::Window;
}

impl PreferencesWindow {
    pub(crate) fn new(parent_window: Option<&gtk::Window>, session: &ui::Session) -> Self {
        glib::Object::builder()
            .property("transient-for", parent_window)
            .property("session", session)
            .build()
    }

    pub(crate) fn add_toast(&self, toast: adw::Toast) {
        self.imp().toast_overlay.add_toast(toast);
    }

    pub(crate) fn set_visible_page_name(&self, name: &str) {
        self.imp().pages_stack.set_visible_child_name(name);
    }

    pub(crate) fn push_subpage(&self, page: &adw::NavigationPage) {
        self.imp().navigation_view.push(page);
    }

    pub(crate) fn pop_subpage(&self) -> bool {
        self.imp().navigation_view.pop()
    }

    pub(crate) fn set_appearance_subtab(&self, name: &str) {
        let imp = self.imp();
        let target_btn = match name {
            "colors" => &imp.subtab_colors_btn,
            "typography" => &imp.subtab_typography_btn,
            "wallpaper" => &imp.subtab_wallpaper_btn,
            "profiles" => &imp.subtab_profiles_btn,
            _ => &imp.subtab_bubbles_btn,
        };
        target_btn.set_active(true);
        imp.appearance_stack.set_visible_child_name(name);
    }

    fn setup_appearance_subtabs(&self) {
        let imp = self.imp();
        for (name, btn) in [
            ("bubbles", &*imp.subtab_bubbles_btn),
            ("colors", &*imp.subtab_colors_btn),
            ("typography", &*imp.subtab_typography_btn),
            ("wallpaper", &*imp.subtab_wallpaper_btn),
            ("profiles", &*imp.subtab_profiles_btn),
        ] {
            btn.connect_toggled(clone!(#[weak(rename_to = obj)] self, move |toggle| {
                if toggle.is_active() {
                    obj.imp().appearance_stack.set_visible_child_name(name);
                }
            }));
        }
    }

    fn setup_escape_shortcut(&self) {
        let controller = gtk::ShortcutController::new();
        controller.set_scope(gtk::ShortcutScope::Local);
        let action = gtk::CallbackAction::new(|widget, _| {
            if let Some(win) = widget.downcast_ref::<PreferencesWindow>() {
                if !win.pop_subpage() {
                    win.close();
                }
                glib::Propagation::Stop
            } else {
                glib::Propagation::Proceed
            }
        });
        controller.add_shortcut(gtk::Shortcut::new(
            gtk::ShortcutTrigger::parse_string("Escape"),
            Some(action),
        ));
        self.add_controller(controller);
    }

    pub(super) fn session_model(&self) -> Option<model::ClientStateSession> {
        self.imp().session.get().and_then(|s| s.model())
    }

    pub(super) fn client_id(&self) -> Option<i32> {
        self.session_model().map(|m| m.client_().id())
    }

    pub(super) fn setup_bindings(&self) {
        let imp = self.imp();

        imp.follow_system_colors_switch
            .connect_active_notify(|switch| {
                let style_manager = adw::StyleManager::default();
                let settings = gio::Settings::new(config::APP_ID);
                if switch.is_active() {
                    style_manager.set_color_scheme(adw::ColorScheme::PreferLight);
                    settings.set_string("color-scheme", "default").unwrap();
                } else {
                    style_manager.set_color_scheme(adw::ColorScheme::ForceLight);
                    settings.set_string("color-scheme", "light").unwrap();
                }
            });

        let follow_system_colors_switch = &*imp.follow_system_colors_switch;
        imp.dark_theme_switch.connect_active_notify(
            clone!(#[weak] follow_system_colors_switch, move |switch| {
                if !follow_system_colors_switch.is_active() {
                    let style_manager = adw::StyleManager::default();
                    let settings = gio::Settings::new(config::APP_ID);
                    if switch.is_active() {
                        style_manager.set_color_scheme(adw::ColorScheme::ForceDark);
                        settings.set_string("color-scheme", "dark").unwrap();
                    } else {
                        style_manager.set_color_scheme(adw::ColorScheme::ForceLight);
                        settings.set_string("color-scheme", "light").unwrap();
                    }
                }
            }),
        );

        imp.follow_system_colors_switch
            .bind_property("active", &*imp.dark_theme_switch, "sensitive")
            .flags(glib::BindingFlags::SYNC_CREATE | glib::BindingFlags::INVERT_BOOLEAN)
            .build();

        let style_manager = adw::StyleManager::default();
        style_manager
            .bind_property("dark", &*imp.dark_theme_switch, "active")
            .flags(glib::BindingFlags::SYNC_CREATE)
            .build();

        let settings = gio::Settings::new(config::APP_ID);

        for (key, switch, fallback) in [
            ("run-in-background", &*imp.run_in_background_switch, true),
            ("norvi-glass", &*imp.norvi_glass_switch, true),
            ("wide-chat-layout", &*imp.wide_layout_switch, true),
            ("block-sponsored-messages", &*imp.block_ads_switch, true),
            ("ghost-mode", &*imp.ghost_mode_switch, false),
            ("auto-offline-idle", &*imp.auto_offline_switch, true),
            ("auto-download-enabled", &*imp.auto_download_switch, true),
        ] {
            if utils::has_setting_key(&settings, key) {
                settings.bind(key, switch, "active").build();
            } else {
                switch.set_active(fallback);
                switch.set_sensitive(false);
            }
        }

        if utils::has_setting_key(&settings, "chat-background-mode") {
            let is_opaque = settings.string("chat-background-mode") == "norvi-opaque";
            imp.opaque_canvas_switch.set_active(is_opaque);
            imp.opaque_canvas_switch.connect_active_notify(
                clone!(#[weak(rename_to = obj)] self, move |sw| {
                    let s = gio::Settings::new(config::APP_ID);
                    let current = s.string("chat-background-mode").to_string();
                    if sw.is_active() {
                        let _ = s.set_string("chat-background-mode", "norvi-opaque");
                    } else if current == "norvi-opaque" {
                        // Only fall back to the animated gradient when
                        // leaving opaque mode; never clobber a custom
                        // wallpaper mode chosen on the Appearance page.
                        let _ = s.set_string("chat-background-mode", "telegram-gradient");
                    }
                    obj.sync_wallpaper_mode_combo();
                }),
            );
        } else {
            imp.opaque_canvas_switch.set_active(true);
            imp.opaque_canvas_switch.set_sensitive(false);
        }

        for (key, spin) in [
            ("sidebar-width", &*imp.sidebar_width_spin),
            ("auto-lock-minutes", &*imp.auto_lock_spin),
            ("auto-download-max-photo-mb", &*imp.max_photo_mb_spin),
            ("auto-download-max-video-mb", &*imp.max_video_mb_spin),
            ("auto-download-max-file-mb", &*imp.max_file_mb_spin),
        ] {
            if utils::has_setting_key(&settings, key) {
                spin.set_value(settings.int(key) as f64);
                let key_owned = key.to_string();
                spin.connect_value_changed(clone!(#[weak(rename_to = obj)] self, move |sp| {
                    let s = gio::Settings::new(config::APP_ID);
                    let _ = s.set_int(&key_owned, sp.value_as_int());
                    if key_owned.starts_with("auto-download-") {
                        obj.sync_tdlib_auto_download();
                    }
                }));
            } else {
                spin.set_sensitive(false);
            }
        }

        imp.auto_download_switch
            .connect_active_notify(clone!(#[weak(rename_to = obj)] self, move |_| {
                obj.sync_tdlib_auto_download();
            }));

        if utils::has_setting_key(&settings, "translate-language") {
            imp.translate_lang_row
                .set_text(&settings.string("translate-language"));
            imp.translate_lang_row
                .connect_apply(clone!(#[weak(rename_to = obj)] self, move |row| {
                    let code = row.text().trim().to_ascii_lowercase();
                    let code = if code.is_empty() { "en".to_string() } else { code };
                    let s = gio::Settings::new(config::APP_ID);
                    let _ = s.set_string("translate-language", &code);
                    obj.add_toast(adw::Toast::new(&gettext_f(
                        "Translation language set to {lang}",
                        &[("lang", &code)],
                    )));
                }));
        } else {
            imp.translate_lang_row.set_text("en");
            imp.translate_lang_row.set_sensitive(false);
        }

        if utils::has_setting_key(&settings, "local-asr-url") {
            imp.asr_url_row.set_text(&settings.string("local-asr-url"));
            imp.asr_url_row
                .connect_apply(clone!(#[weak(rename_to = obj)] self, move |row| {
                    let url = row.text().trim().to_string();
                    let url = if url.is_empty() {
                        "http://127.0.0.1:9000/v1/audio/transcriptions".to_string()
                    } else {
                        url
                    };
                    let s = gio::Settings::new(config::APP_ID);
                    let _ = s.set_string("local-asr-url", &url);
                    obj.add_toast(adw::Toast::new(&gettext("Saved Local ASR endpoint")));
                }));
        } else {
            imp.asr_url_row
                .set_text("http://127.0.0.1:9000/v1/audio/transcriptions");
            imp.asr_url_row.set_sensitive(false);
        }

        if utils::has_setting_key(&settings, "local-asr-language") {
            imp.asr_lang_row
                .set_text(&settings.string("local-asr-language"));
            imp.asr_lang_row
                .connect_apply(clone!(#[weak(rename_to = obj)] self, move |row| {
                    let lang = row.text().trim().to_ascii_lowercase();
                    let s = gio::Settings::new(config::APP_ID);
                    let _ = s.set_string("local-asr-language", &lang);
                    obj.add_toast(adw::Toast::new(&gettext("Saved Speech language preference")));
                }));
        } else {
            imp.asr_lang_row.set_sensitive(false);
        }

        imp.profile_username_row
            .connect_apply(clone!(#[weak(rename_to = obj)] self, move |_| {
                utils::spawn(clone!(#[weak] obj, async move {
                    obj.apply_username().await;
                }));
            }));

        imp.profile_bio_row
            .connect_apply(clone!(#[weak(rename_to = obj)] self, move |row| {
                let bio = row.text().trim().to_string();
                let Some(cid) = obj.client_id() else { return; };
                utils::spawn(clone!(#[weak] obj, async move {
                    match tdlib::functions::set_bio(bio, cid).await {
                        Ok(_) => obj.add_toast(adw::Toast::new(&gettext("Updated bio"))),
                        Err(e) => obj.add_toast(adw::Toast::new(&e.message)),
                    }
                }));
            }));

        let autostart_loading = std::rc::Rc::new(std::cell::Cell::new(true));
        let loading_init = autostart_loading.clone();
        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            let enabled = gio::spawn_blocking(is_autostart_enabled)
                .await
                .unwrap_or(false);
            obj.imp().autostart_switch.set_active(enabled);
            loading_init.set(false);
        }));
        imp.autostart_switch
            .connect_active_notify(clone!(#[weak(rename_to = obj)] self, move |switch| {
                if autostart_loading.get() {
                    return;
                }
                let active = switch.is_active();
                utils::spawn(clone!(#[weak] obj, async move {
                    let res = gio::spawn_blocking(move || set_autostart_enabled(active)).await;
                    if !matches!(res, Ok(Ok(()))) {
                        log::warn!("Failed to update autostart desktop entry: {res:?}");
                        obj.add_toast(adw::Toast::new(&gettext("Failed to update login autostart")));
                    }
                }));
            }));
    }

    // --- Appearance: accent, bubbles, typography, wallpaper, calls ---
    pub(super) fn setup_choice_combo(
        &self,
        row: &adw::ComboRow,
        key: &'static str,
        options: &'static [(&'static str, &'static str)],
        fallback: &'static str,
    ) {
        let settings = gio::Settings::new(config::APP_ID);
        let labels: Vec<String> = options.iter().map(|&(_, label)| gettext(label)).collect();
        let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        row.set_model(Some(&gtk::StringList::new(&label_refs)));

        if utils::has_setting_key(&settings, key) {
            let current = settings.string(key).to_string();
            row.set_selected(option_index(options, &current));
            row.connect_selected_notify(clone!(#[weak(rename_to = obj)] self, move |row| {
                if obj.imp().syncing_theme_controls.get() {
                    return;
                }
                if let Some((value, _)) = options.get(row.selected() as usize) {
                    let s = gio::Settings::new(config::APP_ID);
                    let _ = s.set_string(key, value);
                }
                if key == "chat-background-mode" {
                    obj.sync_opaque_canvas_switch();
                }
            }));
        } else {
            row.set_selected(option_index(options, fallback));
            row.set_sensitive(false);
        }
    }

    pub(super) fn setup_spin_row(&self, row: &adw::SpinRow, key: &'static str, fallback: i32) {
        let settings = gio::Settings::new(config::APP_ID);
        let adjustment = row.adjustment();
        if utils::has_setting_key(&settings, key) {
            adjustment.set_value(f64::from(settings.int(key)));
            adjustment.connect_value_changed(clone!(#[weak(rename_to = obj)] self, move |adjustment| {
                if obj.imp().syncing_theme_controls.get() {
                    return;
                }
                let s = gio::Settings::new(config::APP_ID);
                let _ = s.set_int(key, adjustment.value().round() as i32);
            }));
        } else {
            adjustment.set_value(f64::from(fallback));
            row.set_sensitive(false);
        }
    }

    pub(super) fn setup_switch_row(&self, row: &adw::SwitchRow, key: &'static str, fallback: bool) {
        let settings = gio::Settings::new(config::APP_ID);
        if utils::has_setting_key(&settings, key) {
            row.set_active(settings.boolean(key));
            row.connect_active_notify(clone!(#[weak(rename_to = obj)] self, move |row| {
                if obj.imp().syncing_theme_controls.get() {
                    return;
                }
                let s = gio::Settings::new(config::APP_ID);
                let _ = s.set_boolean(key, row.is_active());
            }));
        } else {
            row.set_active(fallback);
            row.set_sensitive(false);
        }
    }

    pub(super) fn setup_color_button(
        &self,
        button: &gtk::ColorDialogButton,
        key: &'static str,
        fallback_hex: &'static str,
        preset_key: &'static str,
        preset_row: Option<&adw::ComboRow>,
        preset_options: &'static [(&'static str, &'static str)],
    ) {
        let settings = gio::Settings::new(config::APP_ID);
        let stored = if utils::has_setting_key(&settings, key) {
            settings.string(key).to_string()
        } else {
            String::new()
        };
        let effective: &str = if stored.is_empty() {
            fallback_hex
        } else {
            stored.as_str()
        };
        button.set_rgba(&hex_to_rgba(effective, fallback_hex));

        if !utils::has_setting_key(&settings, key) {
            button.set_sensitive(false);
            return;
        }

        let preset_row_weak = preset_row.map(|r| r.downgrade());
        button.connect_rgba_notify(move |btn| {
            let hex = rgba_to_hex(&btn.rgba());
            let s = gio::Settings::new(config::APP_ID);
            let current = s.string(key).to_string();
            let current_effective = if current.is_empty() {
                fallback_hex.to_string()
            } else {
                current
            };
            // Ignore no-op updates (e.g. refresh after import/reset):
            // picking a genuinely new color flips the preset to Custom.
            if hex.eq_ignore_ascii_case(&current_effective) {
                return;
            }
            let _ = s.set_string(key, &hex);
            if utils::has_setting_key(&s, preset_key) && s.string(preset_key) != "custom" {
                let _ = s.set_string(preset_key, "custom");
                if let Some(row) = preset_row_weak.as_ref().and_then(|w| w.upgrade()) {
                    row.set_selected(option_index(preset_options, "custom"));
                }
            }
        });
    }

    pub(super) fn setup_device_entry(
        &self,
        row: &adw::EntryRow,
        key: &'static str,
        toast_text: &'static str,
    ) {
        let settings = gio::Settings::new(config::APP_ID);
        if utils::has_setting_key(&settings, key) {
            row.set_text(&settings.string(key));
            row.connect_apply(clone!(#[weak(rename_to = obj)] self, move |row| {
                let value = row.text().trim().to_string();
                let s = gio::Settings::new(config::APP_ID);
                let _ = s.set_string(key, &value);
                obj.add_toast(adw::Toast::new(&gettext(toast_text)));
            }));
        } else {
            row.set_sensitive(false);
        }
    }

    pub(super) fn setup_theme_bindings(&self) {
        let imp = self.imp();

        self.setup_choice_combo(
            &imp.accent_preset_row,
            "accent-preset",
            ACCENT_PRESET_OPTIONS,
            "default",
        );
        self.setup_choice_combo(
            &imp.bubble_animation_row,
            "bubble-animation",
            BUBBLE_ANIMATION_OPTIONS,
            "snappy",
        );
        self.setup_choice_combo(
            &imp.message_font_family_row,
            "message-font-family",
            FONT_FAMILY_OPTIONS,
            "inter",
        );
        self.setup_choice_combo(
            &imp.font_rendering_mode_row,
            "font-rendering-mode",
            FONT_RENDERING_OPTIONS,
            "crisp",
        );
        self.setup_choice_combo(
            &imp.chat_list_density_row,
            "chat-list-density",
            DENSITY_OPTIONS,
            "comfortable",
        );
        self.setup_choice_combo(
            &imp.forum_topics_layout_row,
            "forum-topics-layout",
            FORUM_TOPICS_LAYOUT_OPTIONS,
            "side",
        );
        self.setup_choice_combo(
            &imp.wallpaper_mode_row,
            "chat-background-mode",
            WALLPAPER_MODE_OPTIONS,
            "norvi-opaque",
        );

        self.setup_spin_row(&imp.bubble_radius_row, "bubble-radius", 16);
        self.setup_spin_row(&imp.message_font_size_row, "message-font-size", 15);
        self.setup_spin_row(&imp.wallpaper_dim_row, "chat-wallpaper-dim", 25);

        self.setup_switch_row(&imp.wallpaper_blur_row, "chat-wallpaper-blur", false);
        self.setup_switch_row(&imp.send_ctrl_enter_row, "send-with-ctrl-enter", false);
        self.setup_switch_row(&imp.call_record_row, "call-record-by-default", false);
        self.setup_switch_row(&imp.call_aec_row, "call-echo-cancel", true);
        self.setup_switch_row(&imp.call_ns_row, "call-noise-suppression", true);
        self.setup_switch_row(&imp.call_agc_row, "call-auto-gain", true);
        self.setup_switch_row(&imp.autoplay_videos_row, "autoplay-videos", true);
        self.setup_switch_row(&imp.hw_video_decode_row, crate::hw_accel::SETTING_KEY, true);
        imp.hw_video_decode_row.connect_active_notify(|row| {
            crate::hw_accel::apply(row.is_active());
        });

        self.setup_color_button(
            &imp.accent_color_button,
            "accent-custom-color",
            "#3584e4",
            "accent-preset",
            Some(&imp.accent_preset_row),
            ACCENT_PRESET_OPTIONS,
        );
        self.setup_color_button(
            &imp.outgoing_color_button,
            "outgoing-bubble-color",
            "#ddecff",
            "bubble-theme",
            None,
            &[],
        );
        self.setup_color_button(
            &imp.incoming_color_button,
            "incoming-bubble-color",
            "#ffffff",
            "bubble-theme",
            None,
            &[],
        );

        self.setup_device_entry(
            &imp.call_audio_input_row,
            "call-audio-input-device",
            "Saved microphone device",
        );
        self.setup_device_entry(
            &imp.call_audio_output_row,
            "call-audio-output-device",
            "Saved speaker device",
        );
        self.setup_device_entry(
            &imp.call_video_device_row,
            "call-video-device",
            "Saved camera device",
        );

        // Placeholder model until saved sounds load asynchronously.
        imp.notification_sound_row
            .set_model(Some(&gtk::StringList::new(&[gettext("Default").as_str()])));
        imp.notification_sound_row.set_selected(0);

        // One-click accent swatch pills.
        for &(value, hex, label) in ACCENT_SWATCHES {
            let button = gtk::Button::builder()
                .tooltip_text(gettext(label))
                .build();
            button.add_css_class("circular");
            button.set_size_request(28, 28);
            let provider = gtk::CssProvider::new();
            provider.load_from_bytes(&glib::Bytes::from_owned(
                format!("button {{ background-color: {hex}; background-image: none; }}")
                    .into_bytes(),
            ));
            #[allow(deprecated)]
            button
                .style_context()
                .add_provider(&provider, gtk::STYLE_PROVIDER_PRIORITY_USER);
            button.connect_clicked(clone!(#[weak(rename_to = obj)] self, move |_| {
                let s = gio::Settings::new(config::APP_ID);
                if utils::has_setting_key(&s, "accent-preset") {
                    let _ = s.set_string("accent-preset", value);
                }
                obj.imp()
                    .accent_preset_row
                    .set_selected(option_index(ACCENT_PRESET_OPTIONS, value));
            }));
            imp.accent_swatches_box.append(&button);
        }

        // One-click gradient wallpaper presets.
        for &(label, stops) in GRADIENT_PRESETS {
            let button = gtk::Button::builder().label(gettext(label)).build();
            button.add_css_class("pill");
            button.connect_clicked(clone!(#[weak(rename_to = obj)] self, move |_| {
                let s = gio::Settings::new(config::APP_ID);
                if utils::has_setting_key(&s, "chat-wallpaper-gradient") {
                    let _ = s.set_string("chat-wallpaper-gradient", stops);
                }
                if utils::has_setting_key(&s, "chat-background-mode") {
                    let _ = s.set_string("chat-background-mode", "custom-gradient");
                }
                obj.sync_wallpaper_mode_combo();
                obj.sync_opaque_canvas_switch();
                obj.add_toast(adw::Toast::new(&gettext_f(
                    "Applied {name} gradient wallpaper",
                    &[("name", &gettext(label))],
                )));
            }));
            imp.gradient_presets_box.insert(&button, -1);
        }

        self.sync_wallpaper_path_row();

        // Mount interactive Live Chat Preview, visual Bubble Style picker grid,
        // 3×3 visual Bubble Theme tiles, and Live Typography Specimen on the Appearance page.
        let preview = appearance_preview::AppearancePreview::mount(
            &imp.appearance_preview_host,
            &imp.bubble_style_grid,
            &imp.bubble_theme_grid,
            &imp.typography_specimen_host,
            clone!(#[weak(rename_to = obj)] self, move |style_id| {
                let s = gio::Settings::new(config::APP_ID);
                if utils::has_setting_key(&s, "bubble-style") {
                    let _ = s.set_string("bubble-style", style_id);
                }
                obj.refresh_theme_controls();
            }),
            clone!(#[weak(rename_to = obj)] self, move |theme_id| {
                let s = gio::Settings::new(config::APP_ID);
                if utils::has_setting_key(&s, "bubble-theme") {
                    let _ = s.set_string("bubble-theme", theme_id);
                }
                obj.refresh_theme_controls();
            }),
            clone!(#[weak(rename_to = obj)] self, move || {
                let currently_dark = adw::StyleManager::default().is_dark();
                let next = if currently_dark { "light" } else { "dark" };
                let s = gio::Settings::new(config::APP_ID);
                if utils::has_setting_key(&s, "color-scheme") {
                    let _ = s.set_string("color-scheme", next);
                }
                obj.imp().follow_system_colors_switch.set_active(false);
                obj.imp().dark_theme_switch.set_active(next == "dark");
                obj.apply_color_scheme_from_settings();
                obj.refresh_theme_controls();
            }),
        );
        imp.appearance_preview.replace(Some(preview));
        self.sync_custom_bubble_rows();

        // Replay preview animation whenever user switches Bubble Animations.
        imp.bubble_animation_row
            .connect_selected_notify(clone!(#[weak(rename_to = obj)] self, move |_| {
                if obj.imp().syncing_theme_controls.get() {
                    return;
                }
                let preview = obj.imp().appearance_preview.borrow().clone();
                if let Some(p) = preview {
                    p.refresh();
                    p.play_test_send();
                }
            }));

        let dark_hid = adw::StyleManager::default().connect_dark_notify(
            clone!(#[weak(rename_to = obj)] self, move |_| {
                let preview = obj.imp().appearance_preview.borrow().clone();
                if let Some(p) = preview {
                    p.refresh();
                }
            }),
        );
        imp.style_dark_handler.replace(Some(dark_hid));

        // Keep open Appearance/Behavior rows live-synced when GSettings changes
        // from theme imports, swatch clicks, or external desktop tooling.
        let theme_settings = gio::Settings::new(config::APP_ID);
        theme_settings.connect_changed(
            None,
            clone!(#[weak(rename_to = obj)] self, move |_, key| {
                if matches!(
                    key,
                    "color-scheme"
                        | "accent-preset"
                        | "accent-custom-color"
                        | "bubble-theme"
                        | "bubble-style"
                        | "bubble-animation"
                        | "outgoing-bubble-color"
                        | "incoming-bubble-color"
                        | "bubble-radius"
                        | "message-font-family"
                        | "font-rendering-mode"
                        | "message-font-size"
                        | "chat-list-density"
                        | "chat-background-mode"
                        | "chat-wallpaper-path"
                        | "chat-wallpaper-dim"
                        | "chat-wallpaper-blur"
                        | "chat-wallpaper-gradient"
                        | "send-with-ctrl-enter"
                        | "call-record-by-default"
                ) {
                    obj.refresh_theme_controls();
                }
            }),
        );
        let _ = imp.theme_settings.set(theme_settings);
    }

    pub(super) fn sync_opaque_canvas_switch(&self) {
        let settings = gio::Settings::new(config::APP_ID);
        if utils::has_setting_key(&settings, "chat-background-mode") {
            self.imp()
                .opaque_canvas_switch
                .set_active(settings.string("chat-background-mode") == "norvi-opaque");
        }
    }

    pub(super) fn sync_wallpaper_mode_combo(&self) {
        let settings = gio::Settings::new(config::APP_ID);
        if utils::has_setting_key(&settings, "chat-background-mode") {
            let mode = settings.string("chat-background-mode").to_string();
            self.imp()
                .wallpaper_mode_row
                .set_selected(option_index(WALLPAPER_MODE_OPTIONS, &mode));
        }
    }

    pub(super) fn sync_wallpaper_path_row(&self) {
        let path = utils::setting_string("chat-wallpaper-path", "");
        let subtitle = if path.is_empty() {
            gettext("None selected")
        } else {
            utils::escape(&path)
        };
        self.imp().wallpaper_path_row.set_subtitle(&subtitle);
    }

    pub(super) fn apply_color_scheme_from_settings(&self) {
        let scheme = utils::setting_string("color-scheme", "default");
        let style_manager = adw::StyleManager::default();
        match scheme.as_str() {
            "dark" => style_manager.set_color_scheme(adw::ColorScheme::ForceDark),
            "light" => style_manager.set_color_scheme(adw::ColorScheme::ForceLight),
            _ => style_manager.set_color_scheme(adw::ColorScheme::PreferLight),
        }
    }

    /// Re-reads every Appearance/Behavior control from GSettings after a
    /// theme import or reset so the open window reflects the new values.
    pub(crate) fn refresh_theme_controls(&self) {
        let imp = self.imp();
        if imp.syncing_theme_controls.replace(true) {
            return;
        }
        let settings = gio::Settings::new(config::APP_ID);

        let string_or = |key: &str, fallback: &str| -> String {
            if utils::has_setting_key(&settings, key) {
                settings.string(key).to_string()
            } else {
                fallback.to_string()
            }
        };
        let int_or = |key: &str, fallback: i32| -> i32 {
            if utils::has_setting_key(&settings, key) {
                settings.int(key)
            } else {
                fallback
            }
        };
        let bool_or = |key: &str, fallback: bool| -> bool {
            if utils::has_setting_key(&settings, key) {
                settings.boolean(key)
            } else {
                fallback
            }
        };

        imp.accent_preset_row.set_selected(option_index(
            ACCENT_PRESET_OPTIONS,
            &string_or("accent-preset", "default"),
        ));
        imp.bubble_animation_row.set_selected(option_index(
            BUBBLE_ANIMATION_OPTIONS,
            &string_or("bubble-animation", "snappy"),
        ));
        imp.message_font_family_row.set_selected(option_index(
            FONT_FAMILY_OPTIONS,
            &string_or("message-font-family", "inter"),
        ));
        imp.font_rendering_mode_row.set_selected(option_index(
            FONT_RENDERING_OPTIONS,
            &string_or("font-rendering-mode", "crisp"),
        ));
        imp.chat_list_density_row.set_selected(option_index(
            DENSITY_OPTIONS,
            &string_or("chat-list-density", "comfortable"),
        ));
        imp.wallpaper_mode_row.set_selected(option_index(
            WALLPAPER_MODE_OPTIONS,
            &string_or("chat-background-mode", "norvi-opaque"),
        ));

        imp.bubble_radius_row
            .adjustment()
            .set_value(f64::from(int_or("bubble-radius", 16)));
        imp.message_font_size_row
            .adjustment()
            .set_value(f64::from(int_or("message-font-size", 15)));
        imp.wallpaper_dim_row
            .adjustment()
            .set_value(f64::from(int_or("chat-wallpaper-dim", 25)));

        imp.wallpaper_blur_row
            .set_active(bool_or("chat-wallpaper-blur", false));
        imp.send_ctrl_enter_row
            .set_active(bool_or("send-with-ctrl-enter", false));
        imp.call_record_row
            .set_active(bool_or("call-record-by-default", false));

        let accent_hex = string_or("accent-custom-color", "#3584e4");
        imp.accent_color_button
            .set_rgba(&hex_to_rgba(&accent_hex, "#3584e4"));
        let outgoing_hex = string_or("outgoing-bubble-color", "");
        imp.outgoing_color_button.set_rgba(&hex_to_rgba(
            if outgoing_hex.is_empty() {
                "#ddecff"
            } else {
                outgoing_hex.as_str()
            },
            "#ddecff",
        ));
        let incoming_hex = string_or("incoming-bubble-color", "");
        imp.incoming_color_button.set_rgba(&hex_to_rgba(
            if incoming_hex.is_empty() {
                "#ffffff"
            } else {
                incoming_hex.as_str()
            },
            "#ffffff",
        ));

        self.sync_opaque_canvas_switch();
        self.sync_wallpaper_path_row();
        self.sync_custom_bubble_rows();
        if let Some(p) = imp.appearance_preview.borrow().as_ref() {
            p.refresh();
        }
        imp.syncing_theme_controls.set(false);
    }

    fn sync_custom_bubble_rows(&self) {
        let imp = self.imp();
        let is_custom = utils::setting_string("bubble-theme", "default") == "custom";
        imp.custom_colors_group.set_visible(is_custom);
        imp.outgoing_color_row.set_visible(is_custom);
        imp.incoming_color_row.set_visible(is_custom);
    }

    pub(crate) fn qa_click_accent_swatch(&self, index: usize) -> bool {
        let mut child = self.imp().accent_swatches_box.first_child();
        let mut i = 0usize;
        while let Some(w) = child {
            if i == index {
                if let Some(btn) = w.downcast_ref::<gtk::Button>() {
                    btn.emit_clicked();
                    return true;
                }
            }
            child = w.next_sibling();
            i += 1;
        }
        false
    }

    pub(crate) fn qa_selected_accent_index(&self) -> u32 {
        self.imp().accent_preset_row.selected()
    }

    // --- Wallpaper file picking, theme profiles, cloud wallpapers ---
    pub(super) async fn choose_wallpaper_image(&self) {
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        let img_filter = gtk::FileFilter::new();
        img_filter.set_name(Some(&gettext("Images (JPEG / PNG / WebP)")));
        img_filter.add_mime_type("image/jpeg");
        img_filter.add_mime_type("image/png");
        img_filter.add_mime_type("image/webp");
        filters.append(&img_filter);

        let dialog = gtk::FileDialog::builder()
            .title(gettext("Choose Chat Wallpaper Image"))
            .modal(true)
            .filters(&filters)
            .build();

        let Ok(file) = dialog.open_future(Some(self)).await else {
            return;
        };
        if crate::ui::app_is_locked() {
            return;
        }
        let Some(path) = file.path().and_then(|p| p.to_str().map(str::to_owned)) else {
            return;
        };

        let settings = gio::Settings::new(config::APP_ID);
        if utils::has_setting_key(&settings, "chat-wallpaper-path") {
            let _ = settings.set_string("chat-wallpaper-path", &path);
        }
        if utils::has_setting_key(&settings, "chat-background-mode") {
            let _ = settings.set_string("chat-background-mode", "custom-image");
        }
        self.sync_wallpaper_mode_combo();
        self.sync_opaque_canvas_switch();
        self.sync_wallpaper_path_row();
        self.add_toast(adw::Toast::new(&gettext("Applied custom wallpaper image")));
    }

    pub(super) async fn export_theme(&self) {
        let dialog = gtk::FileDialog::builder()
            .title(gettext("Export Theme JSON"))
            .modal(true)
            .initial_name("apsis-messenger-theme.json")
            .build();

        let Ok(file) = dialog.save_future(Some(self)).await else {
            return;
        };
        if crate::ui::app_is_locked() {
            return;
        }
        let Some(path) = file.path() else {
            return;
        };

        let payload = crate::theme::export_theme_json().into_bytes();
        let res = gio::spawn_blocking(move || utils::write_private_file(&path, &payload))
            .await
            .unwrap_or_else(|_| Err("Background write task failed".to_string()));
        match res {
            Ok(()) => self.add_toast(adw::Toast::new(&gettext("Exported theme JSON (0600)"))),
            Err(e) => self.add_toast(adw::Toast::new(&gettext_f(
                "Failed to export theme: {error}",
                &[("error", &e)],
            ))),
        }
    }

    pub(super) async fn import_theme(&self) {
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        let json_filter = gtk::FileFilter::new();
        json_filter.set_name(Some(&gettext("Theme JSON (*.json)")));
        json_filter.add_mime_type("application/json");
        json_filter.add_pattern("*.json");
        filters.append(&json_filter);

        let dialog = gtk::FileDialog::builder()
            .title(gettext("Import Theme JSON"))
            .modal(true)
            .filters(&filters)
            .build();

        let Ok(file) = dialog.open_future(Some(self)).await else {
            return;
        };
        if crate::ui::app_is_locked() {
            return;
        }
        let Some(path) = file.path() else {
            return;
        };

        let text = match gio::spawn_blocking(move || std::fs::read_to_string(&path))
            .await
            .unwrap_or_else(|_| Err(std::io::Error::new(std::io::ErrorKind::Other, "worker failed")))
        {
            Ok(text) => text,
            Err(e) => {
                self.add_toast(adw::Toast::new(&gettext_f(
                    "Failed to read theme file: {error}",
                    &[("error", &e.to_string())],
                )));
                return;
            }
        };

        match crate::theme::import_theme_json(&text) {
            Ok(summary) => {
                self.apply_color_scheme_from_settings();
                self.refresh_theme_controls();
                self.add_toast(adw::Toast::new(&summary));
            }
            Err(e) => self.add_toast(adw::Toast::new(&gettext_f(
                "Theme import failed: {error}",
                &[("error", &e)],
            ))),
        }
    }

    pub(super) fn reset_theme(&self) {
        crate::theme::reset_theme_to_defaults();
        self.apply_color_scheme_from_settings();
        self.refresh_theme_controls();
        self.add_toast(adw::Toast::new(&gettext("Theme reset to defaults")));
    }

    // --- Saved Telegram notification sounds ---
    pub(super) async fn refresh_notification_sounds(&self) {
        let mut labels: Vec<String> = vec![gettext("Default")];
        let mut ids: Vec<String> = vec!["0".to_string()];

        if let Some(cid) = self.client_id() {
            if let Ok(tdlib::enums::NotificationSounds::NotificationSounds(data)) =
                tdlib::functions::get_saved_notification_sounds(cid).await
            {
                for sound in data.notification_sounds {
                    let label = if sound.title.trim().is_empty() {
                        format!("Sound {}", sound.id)
                    } else {
                        sound.title.clone()
                    };
                    labels.push(label);
                    ids.push(sound.id.to_string());
                }
            }
        }

        let row = &*self.imp().notification_sound_row;
        let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        row.set_model(Some(&gtk::StringList::new(&label_refs)));

        let current = utils::setting_string("notification-sound-id", "0");
        let selected = ids.iter().position(|id| id == &current).unwrap_or(0) as u32;
        row.set_selected(selected);

        let ids = Rc::new(ids);
        row.connect_selected_notify(clone!(#[strong] ids, move |row| {
            if let Some(id) = ids.get(row.selected() as usize) {
                let s = gio::Settings::new(config::APP_ID);
                if utils::has_setting_key(&s, "notification-sound-id") {
                    let _ = s.set_string("notification-sound-id", id);
                }
            }
        }));
    }

    // --- Telegram cloud wallpaper browser (TDLib getBackgrounds) ---
    pub(super) fn show_cloud_wallpaper_picker(&self) {
        let Some(cid) = self.client_id() else {
            self.add_toast(adw::Toast::new(&gettext(
                "Sign in to browse Telegram cloud wallpapers",
            )));
            return;
        };

        let dialog = adw::Window::builder()
            .title(gettext("Telegram Cloud Wallpapers"))
            .modal(true)
            .transient_for(self)
            .default_width(440)
            .default_height(560)
            .build();

        let toolbar_view = adw::ToolbarView::new();
        toolbar_view.add_top_bar(&adw::HeaderBar::new());

        let scrolled = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .build();

        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .margin_top(12)
            .margin_bottom(16)
            .margin_start(16)
            .margin_end(16)
            .build();
        list.add_css_class("boxed-list");

        let loading_row = adw::ActionRow::builder()
            .title(gettext("Loading wallpapers…"))
            .sensitive(false)
            .build();
        list.append(&loading_row);

        scrolled.set_child(Some(&list));
        toolbar_view.set_content(Some(&scrolled));
        dialog.set_content(Some(&toolbar_view));

        let key_ctrl = gtk::EventControllerKey::new();
        key_ctrl.connect_key_pressed(clone!(#[weak] dialog, #[upgrade_or] glib::Propagation::Proceed, move |_, key, _, _| {
            if key == gdk::Key::Escape {
                dialog.close();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        }));
        dialog.add_controller(key_ctrl);
        dialog.present();

        utils::spawn(clone!(#[weak(rename_to = obj)] self, #[weak] dialog, #[weak] list, async move {
            let for_dark = adw::StyleManager::default().is_dark();
            let backgrounds = match tdlib::functions::get_installed_backgrounds(for_dark, cid).await {
                Ok(tdlib::enums::Backgrounds::Backgrounds(data)) => data.backgrounds,
                Err(e) => {
                    while let Some(child) = list.first_child() {
                        list.remove(&child);
                    }
                    let row = adw::ActionRow::builder()
                        .title(gettext("Failed to load wallpapers"))
                        .subtitle(utils::escape(&e.message))
                        .sensitive(false)
                        .build();
                    list.append(&row);
                    return;
                }
            };

            while let Some(child) = list.first_child() {
                list.remove(&child);
            }

            if backgrounds.is_empty() {
                let row = adw::ActionRow::builder()
                    .title(gettext("No cloud wallpapers available"))
                    .sensitive(false)
                    .build();
                list.append(&row);
                return;
            }

            for background in backgrounds {
                let name = if background.name.trim().is_empty() {
                    format!("Wallpaper {}", background.id)
                } else {
                    background.name.clone()
                };

                let fill = match &background.r#type {
                    tdlib::enums::BackgroundType::Pattern(pattern) => Some(&pattern.fill),
                    tdlib::enums::BackgroundType::Fill(fill) => Some(&fill.fill),
                    tdlib::enums::BackgroundType::Wallpaper(_)
                    | tdlib::enums::BackgroundType::ChatTheme(_) => None,
                };

                let (subtitle, stops, file_id): (String, Option<String>, Option<i32>) =
                    if let Some(fill) = fill {
                        match fill {
                            tdlib::enums::BackgroundFill::Solid(solid) => {
                                let hex = td_int_color_to_hex(solid.color);
                                (format!("Solid {hex}"), Some(hex), None)
                            }
                            tdlib::enums::BackgroundFill::Gradient(gradient) => {
                                let top = td_int_color_to_hex(gradient.top_color);
                                let bottom = td_int_color_to_hex(gradient.bottom_color);
                                (
                                    format!("Gradient {top} → {bottom}"),
                                    Some(format!("{top},{bottom}")),
                                    None,
                                )
                            }
                            tdlib::enums::BackgroundFill::FreeformGradient(gradient) => {
                                let stops = gradient
                                    .colors
                                    .iter()
                                    .map(|color| td_int_color_to_hex(*color))
                                    .collect::<Vec<_>>()
                                    .join(",");
                                (
                                    format!(
                                        "Freeform gradient ({} colors)",
                                        gradient.colors.len()
                                    ),
                                    Some(stops),
                                    None,
                                )
                            }
                        }
                    } else {
                        (
                            gettext("Image wallpaper (downloads on apply)"),
                            None,
                            background
                                .document
                                .as_ref()
                                .map(|document| document.document.id),
                        )
                    };

                let row = adw::ActionRow::builder()
                    .title(utils::escape(&name))
                    .subtitle(utils::escape(&subtitle))
                    .build();

                let apply_btn = gtk::Button::builder()
                    .label(gettext("Apply"))
                    .valign(gtk::Align::Center)
                    .build();
                apply_btn.add_css_class("flat");
                apply_btn.add_css_class("suggested-action");
                apply_btn.connect_clicked(clone!(#[weak] obj, #[weak] dialog, move |_| {
                    if let Some(stops) = stops.clone() {
                        let s = gio::Settings::new(config::APP_ID);
                        if utils::has_setting_key(&s, "chat-wallpaper-gradient") {
                            let _ = s.set_string("chat-wallpaper-gradient", &stops);
                        }
                        if utils::has_setting_key(&s, "chat-background-mode") {
                            let mode = if stops.contains(',') {
                                "custom-gradient"
                            } else {
                                "solid-color"
                            };
                            let _ = s.set_string("chat-background-mode", mode);
                        }
                        dialog.close();
                        obj.refresh_theme_controls();
                        obj.add_toast(adw::Toast::new(&gettext("Applied Telegram wallpaper")));
                    } else if let Some(fid) = file_id {
                        utils::spawn(clone!(#[weak] obj, #[weak] dialog, async move {
                            let Some(session) = obj.session_model() else {
                                return;
                            };
                            match session.download_file(fid).await {
                                Ok(file) if !file.local.path.is_empty() => {
                                    let s = gio::Settings::new(config::APP_ID);
                                    if utils::has_setting_key(&s, "chat-wallpaper-path") {
                                        let _ = s.set_string(
                                            "chat-wallpaper-path",
                                            &file.local.path,
                                        );
                                    }
                                    if utils::has_setting_key(&s, "chat-background-mode") {
                                        let _ = s.set_string(
                                            "chat-background-mode",
                                            "custom-image",
                                        );
                                    }
                                    dialog.close();
                                    obj.refresh_theme_controls();
                                    obj.add_toast(adw::Toast::new(&gettext(
                                        "Applied Telegram wallpaper",
                                    )));
                                }
                                Ok(_) => {
                                    obj.add_toast(adw::Toast::new(&gettext(
                                        "Wallpaper download did not produce a local file",
                                    )));
                                }
                                Err(e) => {
                                    obj.add_toast(adw::Toast::new(&e.message));
                                }
                            }
                        }));
                    }
                }));
                row.add_suffix(&apply_btn);
                list.append(&row);
            }
        }));
    }

    // --- Proxy share link + QR dialog ---
    pub(crate) fn show_proxy_share_dialog(&self, url: &str) -> Option<adw::Window> {
        let parent: gtk::Window = self.clone().upcast();
        let res = ui::helpers::show_qr_modal(
            Some(&parent),
            &gettext("Share Proxy Link & QR"),
            url,
            "telegram-proxy-qr.png",
        );
        match &res {
            Some(window) => crate::theme::mark_reading_surface(window),
            None => self.add_toast(adw::Toast::new(&gettext("Failed to generate QR code"))),
        }
        res
    }
}

/// Reusable Chat Folder Create / Edit modal dialog (used by PreferencesWindow and SidebarChatFolderRow).
pub(super) fn option_index(options: &[(&str, &str)], value: &str) -> u32 {
    options
        .iter()
        .position(|(candidate, _)| *candidate == value)
        .unwrap_or(0) as u32
}

/// Strict `#RRGGBB` parser (never panics on user/settings input).
pub(super) fn parse_hex_rgb(raw: &str) -> Option<(u8, u8, u8)> {
    let hex = raw.trim().strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
    let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
    let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
    Some((r, g, b))
}

pub(super) fn hex_to_rgba(raw: &str, fallback_hex: &str) -> gdk::RGBA {
    let (r, g, b) = parse_hex_rgb(raw)
        .or_else(|| parse_hex_rgb(fallback_hex))
        .unwrap_or((0, 0, 0));
    gdk::RGBA::new(
        f32::from(r) / 255.0,
        f32::from(g) / 255.0,
        f32::from(b) / 255.0,
        1.0,
    )
}

pub(super) fn rgba_to_hex(rgba: &gdk::RGBA) -> String {
    let to_byte = |channel: f32| (channel * 255.0).round().clamp(0.0, 255.0) as u8;
    format!(
        "#{:02x}{:02x}{:02x}",
        to_byte(rgba.red()),
        to_byte(rgba.green()),
        to_byte(rgba.blue())
    )
}

/// TDLib packs colors as `0xRRGGBB` integers.
pub(super) fn td_int_color_to_hex(color: i32) -> String {
    format!("#{:06x}", color & 0x00FF_FFFF)
}

pub(super) fn autostart_desktop_path() -> std::path::PathBuf {
    glib::user_config_dir()
        .join("autostart")
        .join(format!("{}.desktop", config::APP_ID))
}

pub(super) fn is_autostart_enabled() -> bool {
    let Ok(contents) = std::fs::read_to_string(autostart_desktop_path()) else {
        return false;
    };
    !contents.lines().any(|line| {
        let trimmed = line.trim();
        trimmed.eq_ignore_ascii_case("Hidden=true")
            || trimmed.eq_ignore_ascii_case("X-GNOME-Autostart-enabled=false")
    })
}

pub(super) fn set_autostart_enabled(enabled: bool) -> std::io::Result<()> {
    let path = autostart_desktop_path();
    if enabled {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, crate::utils::autostart_desktop_entry())
    } else if path.exists() {
        std::fs::remove_file(path)
    } else {
        Ok(())
    }
}
