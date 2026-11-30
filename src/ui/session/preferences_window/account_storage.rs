use super::*;

impl PreferencesWindow {
    pub(super) fn sync_tdlib_auto_download(&self) {
        let Some(cid) = self.client_id() else {
            return;
        };
        let imp = self.imp();
        let enabled = imp.auto_download_switch.is_active();
        let max_photo = imp.max_photo_mb_spin.value_as_int().clamp(1, 50) * 1024 * 1024;
        let max_video = i64::from(imp.max_video_mb_spin.value_as_int().clamp(1, 200)) * 1024 * 1024;
        let max_file = i64::from(imp.max_file_mb_spin.value_as_int().clamp(1, 200)) * 1024 * 1024;

        let cfg = tdlib::types::AutoDownloadSettings {
            is_auto_download_enabled: enabled,
            max_photo_file_size: max_photo,
            max_video_file_size: max_video,
            max_other_file_size: max_file,
            video_upload_bitrate: 0,
            preload_large_videos: false,
            preload_next_audio: true,
            preload_stories: false,
            use_less_data_for_calls: false,
        };

        utils::spawn(async move {
            for net in [
                tdlib::enums::NetworkType::WiFi,
                tdlib::enums::NetworkType::Other,
                tdlib::enums::NetworkType::Mobile,
            ] {
                let _ = tdlib::functions::set_auto_download_settings(cfg.clone(), net, cid).await;
            }
        });
    }

    pub(super) async fn apply_auto_download_preset(&self, preset: &str) {
        let imp = self.imp();
        let (p_mb, v_mb, f_mb) = if let Some(cid) = self.client_id() {
            if let Ok(tdlib::enums::AutoDownloadSettingsPresets::AutoDownloadSettingsPresets(p)) =
                tdlib::functions::get_auto_download_settings_presets(cid).await
            {
                let chosen = match preset {
                    "low" => p.low,
                    "high" => p.high,
                    _ => p.medium,
                };
                (
                    (chosen.max_photo_file_size / (1024 * 1024)).clamp(1, 50),
                    ((chosen.max_video_file_size / (1024 * 1024)) as i32).clamp(1, 200),
                    ((chosen.max_other_file_size / (1024 * 1024)) as i32).clamp(1, 200),
                )
            } else {
                match preset {
                    "low" => (2, 5, 1),
                    "high" => (20, 100, 25),
                    _ => (10, 50, 5),
                }
            }
        } else {
            match preset {
                "low" => (2, 5, 1),
                "high" => (20, 100, 25),
                _ => (10, 50, 5),
            }
        };

        imp.auto_download_switch.set_active(true);
        imp.max_photo_mb_spin.set_value(p_mb as f64);
        imp.max_video_mb_spin.set_value(v_mb as f64);
        imp.max_file_mb_spin.set_value(f_mb as f64);
        self.sync_tdlib_auto_download();
        self.add_toast(adw::Toast::new(&format!(
            "Applied {preset} auto-download preset ({p_mb} / {v_mb} / {f_mb} MB)"
        )));
    }

    // --- #62 Passcode Lock Management ---

}

impl PreferencesWindow {
    pub(super) async fn load_profile_fields(&self) {
        let Some(sess) = self.session_model() else {
            return;
        };
        let me = sess.me_();
        let imp = self.imp();
        imp.profile_first_name_row.set_text(&me.first_name());
        imp.profile_last_name_row.set_text(&me.last_name());
        imp.profile_username_row.set_text(&me.username());

        let cid = sess.client_().id();
        if let Ok(tdlib::enums::UserFullInfo::UserFullInfo(full)) =
            tdlib::functions::get_user_full_info(me.id(), cid).await
        {
            if let Some(bio) = full.bio {
                imp.profile_bio_row.set_text(&bio.text);
            }
        }
    }

    pub(super) async fn save_profile_name(&self) {
        let Some(cid) = self.client_id() else {
            return;
        };
        let first = self.imp().profile_first_name_row.text().trim().to_string();
        let last = self.imp().profile_last_name_row.text().trim().to_string();
        if first.is_empty() {
            self.add_toast(adw::Toast::new(&gettext("First name cannot be empty")));
            return;
        }
        match tdlib::functions::set_name(first, last, cid).await {
            Ok(_) => self.add_toast(adw::Toast::new(&gettext("Saved profile name"))),
            Err(e) => self.add_toast(adw::Toast::new(&e.message)),
        }
    }

    pub(super) async fn change_profile_photo(&self) {
        let Some(cid) = self.client_id() else {
            return;
        };
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        let img_filter = gtk::FileFilter::new();
        img_filter.set_name(Some(&gettext("Images (JPEG / PNG / WebP)")));
        img_filter.add_mime_type("image/jpeg");
        img_filter.add_mime_type("image/png");
        img_filter.add_mime_type("image/webp");
        filters.append(&img_filter);

        let dialog = gtk::FileDialog::builder()
            .title(gettext("Select Profile Photo"))
            .modal(true)
            .filters(&filters)
            .build();

        let Ok(file) = dialog.open_future(Some(self)).await else {
            return;
        };
        let Some(path) = file.path().and_then(|p| p.to_str().map(str::to_owned)) else {
            return;
        };

        let photo = tdlib::enums::InputChatPhoto::Static(tdlib::types::InputChatPhotoStatic {
            photo: tdlib::enums::InputFile::Local(tdlib::types::InputFileLocal { path }),
        });
        match tdlib::functions::set_profile_photo(photo, true, cid).await {
            Ok(_) => self.add_toast(adw::Toast::new(&gettext("Updated profile photo"))),
            Err(e) => self.add_toast(adw::Toast::new(&e.message)),
        }
    }

    // --- Chat Folders CRUD Manager (docs/scope.md item 6) ---
    pub(super) fn refresh_folders_list(&self) {
        let list = &*self.imp().folders_list;
        while let Some(c) = list.first_child() {
            list.remove(&c);
        }

        let Some(sess) = self.session_model() else {
            return;
        };
        let folder_list = sess.chat_folder_list();
        let mut count = 0usize;

        for pos in 0..folder_list.n_items() {
            let Some(chat_list) = folder_list.item(pos).and_downcast::<model::ChatList>() else {
                continue;
            };
            let Some(fid) = chat_list.list_type().chat_folder_id() else {
                continue;
            };
            count += 1;

            let row = adw::ActionRow::builder()
                .title(utils::escape(&chat_list.title()))
                .subtitle(format!("Folder #{fid} · Icon: {}", chat_list.icon()))
                .build();

            let edit_btn = gtk::Button::builder()
                .label(gettext("Edit…"))
                .valign(gtk::Align::Center)
                .build();
            edit_btn.add_css_class("flat");
            edit_btn.connect_clicked(clone!(@weak self as obj => move |_| {
                obj.open_folder_editor(Some(fid));
            }));
            row.add_suffix(&edit_btn);

            let del_btn = gtk::Button::builder()
                .icon_name("user-trash-symbolic")
                .tooltip_text(gettext("Delete Folder"))
                .valign(gtk::Align::Center)
                .build();
            del_btn.add_css_class("flat");
            del_btn.add_css_class("error");
            del_btn.connect_clicked(clone!(@weak self as obj => move |_| {
                let Some(cid) = obj.client_id() else { return; };
                utils::spawn(clone!(@weak obj => async move {
                    match tdlib::functions::delete_chat_folder(fid, vec![], cid).await {
                        Ok(_) => {
                            glib::timeout_future(std::time::Duration::from_millis(250)).await;
                            obj.refresh_folders_list();
                            obj.add_toast(adw::Toast::new(&gettext("Deleted chat folder")));
                        }
                        Err(e) => obj.add_toast(adw::Toast::new(&e.message)),
                    }
                }));
            }));
            row.add_suffix(&del_btn);
            list.append(&row);
        }

        if count == 0 {
            let empty = adw::ActionRow::builder()
                .title(gettext("No custom chat folders yet"))
                .subtitle(gettext("Create folders like Work, Channels, or Unread to filter your sidebar"))
                .sensitive(false)
                .build();
            list.append(&empty);
        }
    }

    pub(super) fn open_folder_editor(&self, existing_folder_id: Option<i32>) {
        let Some(cid) = self.client_id() else {
            return;
        };
        let obj_weak = self.downgrade();
        show_folder_editor_dialog(
            Some(self.upcast_ref::<gtk::Window>()),
            cid,
            existing_folder_id,
            Some(Rc::new(move || {
                if let Some(obj) = obj_weak.upgrade() {
                    glib::timeout_add_local_once(
                        std::time::Duration::from_millis(250),
                        clone!(@weak obj => move || {
                            obj.refresh_folders_list();
                        }),
                    );
                }
            })),
        );
    }

    // --- Proxies ---

    pub(super) async fn calculate_cache_size(&self) {
        let Some(client_id) = self.client_id() else {
            return;
        };
        let sess_opt = self.session_model();
        let list = &*self.imp().storage_chats_list;
        while let Some(c) = list.first_child() {
            list.remove(&c);
        }

        match tdlib::functions::get_storage_statistics(10, client_id).await {
            Ok(tdlib::enums::StorageStatistics::StorageStatistics(mut data)) => {
                let size = glib::format_size(data.size.max(0) as u64);
                self.imp().cache_size_label.set_label(&size);

                data.by_chat.sort_by(|a, b| b.size.cmp(&a.size));
                for ch in data.by_chat.into_iter().filter(|c| c.size > 64 * 1024).take(8) {
                    let chat_id = ch.chat_id;
                    let title = sess_opt
                        .as_ref()
                        .and_then(|s| s.try_chat(chat_id))
                        .map(|c| c.title())
                        .unwrap_or_else(|| {
                            if chat_id == 0 {
                                gettext("Shared Stickers & Thumbnails")
                            } else {
                                format!("Chat {chat_id}")
                            }
                        });
                    let row = adw::ActionRow::builder()
                        .title(utils::escape(&title))
                        .subtitle(format!("{} ({} files)", glib::format_size(ch.size as u64), ch.count))
                        .build();
                    if chat_id != 0 {
                        let purge_btn = gtk::Button::builder()
                            .label(gettext("Purge"))
                            .valign(gtk::Align::Center)
                            .build();
                        purge_btn.add_css_class("flat");
                        purge_btn.connect_clicked(clone!(@weak self as obj => move |_| {
                            let Some(cid) = obj.client_id() else { return; };
                            utils::spawn(clone!(@weak obj => async move {
                                let _ = tdlib::functions::optimize_storage(
                                    0, 0, 0, 0,
                                    Vec::new(),
                                    vec![chat_id],
                                    Vec::new(),
                                    false,
                                    10,
                                    cid,
                                ).await;
                                obj.calculate_cache_size().await;
                                obj.add_toast(adw::Toast::new(&gettext("Cleared chat media cache")));
                            }));
                        }));
                        row.add_suffix(&purge_btn);
                    }
                    list.append(&row);
                }
            }
            Err(e) => {
                log::warn!("Error getting the storage statistics: {e:?}");
            }
        }
    }

    pub(super) async fn clear_cache(&self) {
        let Some(client_id) = self.client_id() else {
            return;
        };
        match tdlib::functions::optimize_storage(
            0,
            0,
            0,
            0,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            false,
            10,
            client_id,
        )
        .await
        {
            Ok(tdlib::enums::StorageStatistics::StorageStatistics(data)) => {
                let size = glib::format_size(data.size.max(0) as u64);
                self.imp().cache_size_label.set_label(&size);
                self.calculate_cache_size().await;

                self.add_toast(adw::Toast::new(&gettext("Cache cleared")));
            }
            Err(e) => {
                log::warn!("Error optimizing the storage: {e:?}");
            }
        }
    }

}
pub(crate) fn show_folder_editor_dialog(
    parent: Option<&gtk::Window>,
    client_id: i32,
    existing_folder_id: Option<i32>,
    on_saved: Option<Rc<dyn Fn()>>,
) {
    let dialog = adw::Window::builder()
        .title(if existing_folder_id.is_some() {
            gettext("Edit Chat Folder")
        } else {
            gettext("Create Chat Folder")
        })
        .modal(true)
        .default_width(420)
        .default_height(540)
        .build();
    if let Some(w) = parent {
        dialog.set_transient_for(Some(w));
    }

    let toast_overlay = adw::ToastOverlay::new();
    let tv = adw::ToolbarView::new();
    let hb = adw::HeaderBar::new();
    let save_btn = gtk::Button::builder()
        .label(gettext("_Save"))
        .use_underline(true)
        .build();
    save_btn.add_css_class("suggested-action");
    hb.pack_end(&save_btn);
    tv.add_top_bar(&hb);

    let sc = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .build();
    let vbox = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_top(12)
        .margin_bottom(16)
        .margin_start(16)
        .margin_end(16)
        .build();

    let group_meta = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .build();
    group_meta.add_css_class("boxed-list");

    let title_row = adw::EntryRow::builder()
        .title(gettext("Folder Name (max 12 chars)"))
        .build();
    let icon_list = gtk::StringList::new(FOLDER_ICONS);
    let icon_row = adw::ComboRow::builder()
        .title(gettext("Folder Icon"))
        .model(&icon_list)
        .selected(7) // "Custom"
        .build();
    group_meta.append(&title_row);
    group_meta.append(&icon_row);
    vbox.append(&group_meta);

    let make_switch_row = |label: &str, active: bool| -> (adw::ActionRow, gtk::Switch) {
        let sw = gtk::Switch::builder()
            .valign(gtk::Align::Center)
            .active(active)
            .build();
        let r = adw::ActionRow::builder()
            .title(label)
            .activatable_widget(&sw)
            .build();
        r.add_suffix(&sw);
        (r, sw)
    };

    let group_inc = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .build();
    group_inc.add_css_class("boxed-list");
    let (r_contacts, sw_contacts) = make_switch_row(&gettext("Include Contacts"), false);
    let (r_non_contacts, sw_non_contacts) = make_switch_row(&gettext("Include Non-Contacts"), false);
    let (r_groups, sw_groups) = make_switch_row(&gettext("Include Groups"), true);
    let (r_channels, sw_channels) = make_switch_row(&gettext("Include Channels"), false);
    let (r_bots, sw_bots) = make_switch_row(&gettext("Include Bots"), false);
    for r in [&r_contacts, &r_non_contacts, &r_groups, &r_channels, &r_bots] {
        group_inc.append(r);
    }
    vbox.append(&group_inc);

    let group_exc = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .build();
    group_exc.add_css_class("boxed-list");
    let (r_muted, sw_muted) = make_switch_row(&gettext("Exclude Muted Chats"), false);
    let (r_read, sw_read) = make_switch_row(&gettext("Exclude Read Chats"), false);
    let (r_archived, sw_archived) = make_switch_row(&gettext("Exclude Archived Chats"), true);
    for r in [&r_muted, &r_read, &r_archived] {
        group_exc.append(r);
    }
    vbox.append(&group_exc);

    sc.set_child(Some(&vbox));
    tv.set_content(Some(&sc));
    toast_overlay.set_child(Some(&tv));
    dialog.set_content(Some(&toast_overlay));

    // Fields the dialog does not edit, kept as loaded (color -1 = none, as for a new folder).
    let preserved_ids = Rc::new(std::cell::RefCell::new((
        Vec::<i64>::new(),
        Vec::<i64>::new(),
        Vec::<i64>::new(),
        false,
        -1,
        tdlib::types::ChatFolderName::default(),
    )));

    if let Some(fid) = existing_folder_id {
        let title_row_c = title_row.clone();
        let icon_row_c = icon_row.clone();
        let sw_contacts_c = sw_contacts.clone();
        let sw_non_contacts_c = sw_non_contacts.clone();
        let sw_groups_c = sw_groups.clone();
        let sw_channels_c = sw_channels.clone();
        let sw_bots_c = sw_bots.clone();
        let sw_muted_c = sw_muted.clone();
        let sw_read_c = sw_read.clone();
        let sw_archived_c = sw_archived.clone();
        let preserved_c = preserved_ids.clone();
        utils::spawn(async move {
            if let Ok(tdlib::enums::ChatFolder::ChatFolder(f)) =
                tdlib::functions::get_chat_folder(fid, client_id).await
            {
                title_row_c.set_text(&f.name.text.text);
                if let Some(icon) = f.icon {
                    if let Some(pos) = FOLDER_ICONS.iter().position(|&n| n == icon.name) {
                        icon_row_c.set_selected(pos as u32);
                    }
                }
                sw_contacts_c.set_active(f.include_contacts);
                sw_non_contacts_c.set_active(f.include_non_contacts);
                sw_groups_c.set_active(f.include_groups);
                sw_channels_c.set_active(f.include_channels);
                sw_bots_c.set_active(f.include_bots);
                sw_muted_c.set_active(f.exclude_muted);
                sw_read_c.set_active(f.exclude_read);
                sw_archived_c.set_active(f.exclude_archived);
                preserved_c.replace((
                    f.pinned_chat_ids,
                    f.included_chat_ids,
                    f.excluded_chat_ids,
                    f.is_shareable,
                    f.color_id,
                    f.name,
                ));
            }
        });
    }

    save_btn.connect_clicked(clone!(
        @weak dialog,
        @weak toast_overlay,
        @weak title_row,
        @weak icon_row,
        @weak sw_contacts,
        @weak sw_non_contacts,
        @weak sw_groups,
        @weak sw_channels,
        @weak sw_bots,
        @weak sw_muted,
        @weak sw_read,
        @weak sw_archived => move |_| {
            let title: String = title_row.text().trim().chars().take(12).collect();
            if title.is_empty() {
                toast_overlay.add_toast(adw::Toast::new(&gettext("Enter a folder name")));
                return;
            }
            let icon_name = FOLDER_ICONS
                .get(icon_row.selected() as usize)
                .copied()
                .unwrap_or("Custom")
                .to_string();
            let (pinned_chat_ids, included_chat_ids, excluded_chat_ids, is_shareable, color_id, name) =
                preserved_ids.borrow().clone();
            // An unchanged title keeps its custom emoji; a new one is plain text.
            let name = if name.text.text == title {
                name
            } else {
                tdlib::types::ChatFolderName {
                    text: tdlib::types::FormattedText {
                        text: title,
                        entities: vec![],
                    },
                    animate_custom_emoji: false,
                }
            };

            let folder = tdlib::types::ChatFolder {
                name,
                color_id,
                icon: Some(tdlib::types::ChatFolderIcon { name: icon_name }),
                is_shareable,
                pinned_chat_ids,
                included_chat_ids,
                excluded_chat_ids,
                exclude_muted: sw_muted.is_active(),
                exclude_read: sw_read.is_active(),
                exclude_archived: sw_archived.is_active(),
                include_contacts: sw_contacts.is_active(),
                include_non_contacts: sw_non_contacts.is_active(),
                include_bots: sw_bots.is_active(),
                include_groups: sw_groups.is_active(),
                include_channels: sw_channels.is_active(),
            };
            if !folder.include_contacts
                && !folder.include_non_contacts
                && !folder.include_bots
                && !folder.include_groups
                && !folder.include_channels
                && folder.included_chat_ids.is_empty()
            {
                toast_overlay.add_toast(adw::Toast::new(&gettext("Enable at least one included chat type")));
                return;
            }

            let cb = on_saved.clone();
            utils::spawn(clone!(@weak dialog, @weak toast_overlay => async move {
                let res = if let Some(fid) = existing_folder_id {
                    tdlib::functions::edit_chat_folder(fid, folder, client_id).await
                } else {
                    tdlib::functions::create_chat_folder(folder, client_id).await
                };
                match res {
                    Ok(_) => {
                        if let Some(cb) = cb {
                            cb();
                        }
                        dialog.close();
                    }
                    Err(e) => toast_overlay.add_toast(adw::Toast::new(&e.message)),
                }
            }));
        }
    ));

    let key_ctrl = gtk::EventControllerKey::new();
    key_ctrl.connect_key_pressed(clone!(@weak dialog => @default-return glib::Propagation::Proceed, move |_, key, _, _| {
        if key == gtk::gdk::Key::Escape {
            dialog.close();
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    }));
    dialog.add_controller(key_ctrl);
    dialog.present();
}

