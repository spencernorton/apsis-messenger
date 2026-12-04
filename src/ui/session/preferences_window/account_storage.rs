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

    pub(super) async fn remove_profile_photo(&self) {
        let (Some(cid), Some(sess)) = (self.client_id(), self.session_model()) else {
            return;
        };
        let me_id = sess.me_().id();
        let photo_id = match tdlib::functions::get_user_profile_photos(me_id, 0, 1, cid).await {
            Ok(tdlib::enums::ChatPhotos::ChatPhotos(p)) => p.photos.first().map(|ph| ph.id),
            Err(e) => {
                self.add_toast(adw::Toast::new(&e.message));
                return;
            }
        };
        let Some(photo_id) = photo_id else {
            self.add_toast(adw::Toast::new(&gettext("You have no profile photo")));
            return;
        };
        if !self
            .confirm_action(
                &gettext("Remove Profile Photo?"),
                &gettext("Your current profile photo will be removed."),
                &gettext("_Remove"),
            )
            .await
        {
            return;
        }
        match tdlib::functions::delete_profile_photo(photo_id, cid).await {
            Ok(()) => self.add_toast(adw::Toast::new(&gettext("Removed profile photo"))),
            Err(e) => self.add_toast(adw::Toast::new(&e.message)),
        }
    }

    /// Validates, availability-checks and saves the username typed into the profile row.
    pub(super) async fn apply_username(&self) {
        let (Some(cid), Some(sess)) = (self.client_id(), self.session_model()) else {
            return;
        };
        let uname = self
            .imp()
            .profile_username_row
            .text()
            .trim()
            .trim_start_matches('@')
            .to_string();
        let current = sess.me_().username();
        if uname == current {
            return;
        }
        if uname.is_empty() {
            if !self
                .confirm_action(
                    &gettext("Remove Username?"),
                    &gettext("People will no longer be able to find you by @username."),
                    &gettext("_Remove"),
                )
                .await
            {
                self.imp().profile_username_row.set_text(&current);
                return;
            }
        } else if let Err(problem) = validate_username(&uname) {
            self.add_toast(adw::Toast::new(&problem.message()));
            return;
        } else {
            match tdlib::functions::check_chat_username(sess.me_().id(), uname.clone(), cid).await {
                Ok(tdlib::enums::CheckChatUsernameResult::Ok) => {}
                Ok(tdlib::enums::CheckChatUsernameResult::UsernameInvalid) => {
                    self.add_toast(adw::Toast::new(&gettext("This username is not valid")));
                    return;
                }
                Ok(tdlib::enums::CheckChatUsernameResult::UsernameOccupied) => {
                    self.add_toast(adw::Toast::new(&gettext("This username is already taken")));
                    return;
                }
                Ok(_) => {
                    self.add_toast(adw::Toast::new(&gettext("This username cannot be used")));
                    return;
                }
                Err(e) => {
                    self.add_toast(adw::Toast::new(&e.message));
                    return;
                }
            }
        }
        match tdlib::functions::set_username(uname, cid).await {
            Ok(_) => self.add_toast(adw::Toast::new(&gettext("Updated Telegram username"))),
            Err(e) => self.add_toast(adw::Toast::new(&e.message)),
        }
    }

    // --- Chat folders manager ---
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
            let folder_title = chat_list.title();
            del_btn.connect_clicked(clone!(@weak self as obj => move |_| {
                let folder_title = folder_title.clone();
                utils::spawn(clone!(@weak obj => async move {
                    if !obj
                        .confirm_action(
                            &gettext("Delete Folder?"),
                            &gettext_f(
                                "The folder “{name}” will be deleted. Its chats are not deleted.",
                                &[("name", &folder_title)],
                            ),
                            &gettext("_Delete"),
                        )
                        .await
                    {
                        return;
                    }
                    let Some(cid) = obj.client_id() else { return; };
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
                        let chat_title = title.clone();
                        purge_btn.connect_clicked(clone!(@weak self as obj => move |_| {
                            let chat_title = chat_title.clone();
                            utils::spawn(clone!(@weak obj => async move {
                                if !obj
                                    .confirm_action(
                                        &gettext("Clear Cached Media?"),
                                        &gettext_f(
                                            "Cached files of “{chat}” are removed from this device. They can be downloaded again.",
                                            &[("chat", &chat_title)],
                                        ),
                                        &gettext("_Clear"),
                                    )
                                    .await
                                {
                                    return;
                                }
                                let Some(cid) = obj.client_id() else { return; };
                                match tdlib::functions::optimize_storage(
                                    0, 0, 0, 0,
                                    Vec::new(),
                                    vec![chat_id],
                                    Vec::new(),
                                    false,
                                    10,
                                    cid,
                                ).await {
                                    Ok(_) => {
                                        obj.calculate_cache_size().await;
                                        obj.add_toast(adw::Toast::new(&gettext("Cleared chat media cache")));
                                    }
                                    Err(e) => {
                                        log::warn!("optimizeStorage for chat {chat_id} failed: {}", e.message);
                                        obj.add_toast(adw::Toast::new(&e.message));
                                    }
                                }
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

    /// Asks for confirmation of a destructive action; true when the user confirmed.
    pub(super) async fn confirm_action(&self, heading: &str, body: &str, label: &str) -> bool {
        let dialog = adw::AlertDialog::new(Some(heading), Some(body));
        dialog.add_responses(&[("cancel", &gettext("_Cancel")), ("confirm", label)]);
        dialog.set_response_appearance("confirm", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        dialog.choose_future(self).await == "confirm" && !crate::ui::app_is_locked()
    }

    pub(super) async fn clear_cache(&self) {
        let Some(client_id) = self.client_id() else {
            return;
        };
        if !self
            .confirm_action(
                &gettext("Clear Cache?"),
                &gettext("Cached media and files are removed from this device. They can be downloaded again."),
                &gettext("_Clear Cache"),
            )
            .await
        {
            return;
        }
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
                self.add_toast(adw::Toast::new(&e.message));
            }
        }
    }

}
#[derive(Debug, PartialEq)]
pub(super) enum UsernameProblem {
    Length,
    Start,
    Characters,
    Underscores,
}

impl UsernameProblem {
    fn message(&self) -> String {
        match self {
            Self::Length => gettext("A username must be 5 to 32 characters long"),
            Self::Start => gettext("A username must start with a letter"),
            Self::Characters => gettext("Use only letters, digits and underscores"),
            Self::Underscores => gettext("A username cannot end with or repeat underscores"),
        }
    }
}

/// Local username rules; the server check (`checkChatUsername`) stays authoritative.
pub(super) fn validate_username(name: &str) -> Result<(), UsernameProblem> {
    let len = name.chars().count();
    if !(5..=32).contains(&len) {
        return Err(UsernameProblem::Length);
    }
    if !name.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
        return Err(UsernameProblem::Start);
    }
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err(UsernameProblem::Characters);
    }
    if name.ends_with('_') || name.contains("__") {
        return Err(UsernameProblem::Underscores);
    }
    Ok(())
}

/// Index into the folder icon combo (entry 0 is "Automatic", i.e. no icon chosen).
fn folder_icon_selection(icon: Option<&str>) -> u32 {
    match icon {
        None => 0,
        Some(name) => FOLDER_ICONS
            .iter()
            .position(|&n| n == name)
            .map_or(0, |pos| pos as u32 + 1),
    }
}

/// The icon to save for a combo index; `None` keeps TDLib's default icon for the folder.
fn folder_icon_for_selection(selected: u32) -> Option<String> {
    (selected as usize)
        .checked_sub(1)
        .and_then(|i| FOLDER_ICONS.get(i))
        .map(|name| (*name).to_string())
}

/// A chat can be pinned, always included or always excluded, never two of those at once.
fn assign_chat_set(
    target: &mut Vec<i64>,
    others: [&mut Vec<i64>; 2],
    chosen: Vec<i64>,
) {
    for set in others {
        set.retain(|id| !chosen.contains(id));
    }
    *target = chosen;
}

/// Fields of a chat folder the editor dialog does not expose as plain widgets.
#[derive(Clone, Default)]
struct FolderDraft {
    pinned: Vec<i64>,
    included: Vec<i64>,
    excluded: Vec<i64>,
    shareable: bool,
    color_id: i32,
    name: tdlib::types::ChatFolderName,
    /// An existing folder is only editable once its current state was loaded.
    loaded: bool,
}

async fn chat_title(client_id: i32, chat_id: i64) -> String {
    match tdlib::functions::get_chat(chat_id, client_id).await {
        Ok(tdlib::enums::Chat::Chat(c)) => c.title,
        Err(_) => format!("Chat {chat_id}"),
    }
}

/// Lets the user choose chats (checkbox list with search) and reports the new selection.
fn pick_folder_chats(
    parent: &adw::Window,
    client_id: i32,
    title: &str,
    initial: Vec<i64>,
    on_done: Rc<dyn Fn(Vec<i64>)>,
) {
    let dialog = adw::Window::builder()
        .title(title)
        .modal(true)
        .transient_for(parent)
        .default_width(380)
        .default_height(520)
        .build();
    let tv = adw::ToolbarView::new();
    let hb = adw::HeaderBar::new();
    let done_btn = gtk::Button::builder()
        .label(gettext("_Done"))
        .use_underline(true)
        .build();
    done_btn.add_css_class("suggested-action");
    hb.pack_end(&done_btn);
    tv.add_top_bar(&hb);

    let search = gtk::SearchEntry::builder()
        .placeholder_text(gettext("Search chats"))
        .margin_top(8)
        .margin_start(12)
        .margin_end(12)
        .build();
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .build();
    list.add_css_class("boxed-list");
    let sc = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .margin_top(8)
        .margin_bottom(12)
        .margin_start(12)
        .margin_end(12)
        .child(&list)
        .build();
    let vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);
    vbox.append(&search);
    vbox.append(&sc);
    tv.set_content(Some(&vbox));
    dialog.set_content(Some(&tv));

    let selected = Rc::new(std::cell::RefCell::new(initial.clone()));
    let rows: Rc<std::cell::RefCell<Vec<(adw::ActionRow, String)>>> =
        Rc::new(std::cell::RefCell::new(Vec::new()));

    search.connect_search_changed(clone!(@weak list, @strong rows => move |entry| {
        let q = entry.text().to_lowercase();
        for (row, title) in rows.borrow().iter() {
            row.set_visible(q.is_empty() || title.to_lowercase().contains(&q));
        }
        let _ = &list;
    }));

    done_btn.connect_clicked(clone!(@weak dialog, @strong selected, @strong on_done => move |_| {
        on_done(selected.borrow().clone());
        dialog.close();
    }));

    utils::spawn(clone!(@weak list, @strong selected, @strong rows => async move {
        let mut ids: Vec<i64> = Vec::new();
        for chat_list in [tdlib::enums::ChatList::Main, tdlib::enums::ChatList::Archive] {
            if let Ok(tdlib::enums::Chats::Chats(c)) =
                tdlib::functions::get_chats(Some(chat_list), 500, client_id).await
            {
                for id in c.chat_ids {
                    if !ids.contains(&id) {
                        ids.push(id);
                    }
                }
            }
        }
        // Already chosen chats stay selectable even when they are not in the loaded lists.
        for id in &initial {
            if !ids.contains(id) {
                ids.push(*id);
            }
        }
        for id in ids {
            let title = chat_title(client_id, id).await;
            let check = gtk::CheckButton::builder()
                .active(selected.borrow().contains(&id))
                .valign(gtk::Align::Center)
                .build();
            let row = adw::ActionRow::builder()
                .title(utils::escape(&title))
                .activatable_widget(&check)
                .build();
            row.add_prefix(&check);
            check.connect_toggled(clone!(@strong selected => move |c| {
                let mut sel = selected.borrow_mut();
                sel.retain(|x| *x != id);
                if c.is_active() {
                    sel.push(id);
                }
            }));
            rows.borrow_mut().push((row.clone(), title));
            list.append(&row);
        }
    }));

    dialog.present();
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
        .sensitive(existing_folder_id.is_none())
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
    let icon_labels: Vec<String> = std::iter::once(gettext("Automatic"))
        .chain(FOLDER_ICONS.iter().map(|n| (*n).to_string()))
        .collect();
    let icon_label_refs: Vec<&str> = icon_labels.iter().map(String::as_str).collect();
    let icon_list = gtk::StringList::new(&icon_label_refs);
    let icon_row = adw::ComboRow::builder()
        .title(gettext("Folder Icon"))
        .model(&icon_list)
        .selected(folder_icon_selection(Some("Custom")))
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

    // Fields kept as loaded unless the user changes them (color -1 = none, as for a new folder).
    let draft = Rc::new(std::cell::RefCell::new(FolderDraft {
        color_id: -1,
        loaded: existing_folder_id.is_none(),
        ..Default::default()
    }));

    // Specific chats: pinned, always included, always excluded.
    let group_chats = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .build();
    group_chats.add_css_class("boxed-list");
    let chat_rows: [(adw::ActionRow, &'static str); 3] = [
        (adw::ActionRow::builder().build(), "pinned"),
        (adw::ActionRow::builder().build(), "included"),
        (adw::ActionRow::builder().build(), "excluded"),
    ];
    // The rows own their Choose buttons, whose callbacks own this closure: it must only
    // reference the rows weakly or closing the editor would leave the whole cycle alive.
    let weak_rows: Vec<(glib::WeakRef<adw::ActionRow>, &'static str)> = chat_rows
        .iter()
        .map(|(row, kind)| (row.downgrade(), *kind))
        .collect();
    let refresh_chat_rows = Rc::new(clone!(@strong draft => move || {
        let d = draft.borrow();
        for (row, kind) in &weak_rows {
            let Some(row) = row.upgrade() else {
                continue;
            };
            let (title, n) = match *kind {
                "pinned" => (gettext("Pinned Chats"), d.pinned.len()),
                "included" => (gettext("Always Included Chats"), d.included.len()),
                _ => (gettext("Always Excluded Chats"), d.excluded.len()),
            };
            row.set_title(&title);
            row.set_subtitle(&gettext_f("{count} chats", &[("count", &n.to_string())]));
        }
    }));
    refresh_chat_rows();
    for (row, kind) in chat_rows.iter() {
        let choose = gtk::Button::builder()
            .label(gettext("Choose…"))
            .valign(gtk::Align::Center)
            .build();
        choose.add_css_class("flat");
        let kind = *kind;
        choose.connect_clicked(clone!(
            @weak dialog,
            @strong draft,
            @strong refresh_chat_rows => move |_| {
                if !draft.borrow().loaded {
                    return;
                }
                let (title, initial) = {
                    let d = draft.borrow();
                    match kind {
                        "pinned" => (gettext("Pinned Chats"), d.pinned.clone()),
                        "included" => (gettext("Always Included Chats"), d.included.clone()),
                        _ => (gettext("Always Excluded Chats"), d.excluded.clone()),
                    }
                };
                let on_done: Rc<dyn Fn(Vec<i64>)> = Rc::new(clone!(
                    @strong draft,
                    @strong refresh_chat_rows => move |chosen: Vec<i64>| {
                        {
                            let mut guard = draft.borrow_mut();
                            let d = &mut *guard;
                            match kind {
                                "pinned" => assign_chat_set(&mut d.pinned, [&mut d.included, &mut d.excluded], chosen),
                                "included" => assign_chat_set(&mut d.included, [&mut d.pinned, &mut d.excluded], chosen),
                                _ => assign_chat_set(&mut d.excluded, [&mut d.pinned, &mut d.included], chosen),
                            }
                        }
                        refresh_chat_rows();
                    }
                ));
                pick_folder_chats(&dialog, client_id, &title, initial, on_done);
            }
        ));
        row.add_suffix(&choose);
        group_chats.append(row);
    }
    vbox.append(&group_chats);

    sc.set_child(Some(&vbox));
    tv.set_content(Some(&sc));
    toast_overlay.set_child(Some(&tv));
    dialog.set_content(Some(&toast_overlay));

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
        let draft_c = draft.clone();
        let save_c = save_btn.clone();
        let toast_c = toast_overlay.clone();
        let refresh_c = refresh_chat_rows.clone();
        utils::spawn(async move {
            match tdlib::functions::get_chat_folder(fid, client_id).await {
                Ok(tdlib::enums::ChatFolder::ChatFolder(f)) => {
                    title_row_c.set_text(&f.name.text.text);
                    icon_row_c.set_selected(folder_icon_selection(
                        f.icon.as_ref().map(|i| i.name.as_str()),
                    ));
                    sw_contacts_c.set_active(f.include_contacts);
                    sw_non_contacts_c.set_active(f.include_non_contacts);
                    sw_groups_c.set_active(f.include_groups);
                    sw_channels_c.set_active(f.include_channels);
                    sw_bots_c.set_active(f.include_bots);
                    sw_muted_c.set_active(f.exclude_muted);
                    sw_read_c.set_active(f.exclude_read);
                    sw_archived_c.set_active(f.exclude_archived);
                    draft_c.replace(FolderDraft {
                        pinned: f.pinned_chat_ids,
                        included: f.included_chat_ids,
                        excluded: f.excluded_chat_ids,
                        shareable: f.is_shareable,
                        color_id: f.color_id,
                        name: f.name,
                        loaded: true,
                    });
                    refresh_c();
                    save_c.set_sensitive(true);
                }
                Err(e) => {
                    // Saving without the current state would wipe the folder's chats.
                    log::warn!("getChatFolder {fid} failed: {}", e.message);
                    toast_c.add_toast(adw::Toast::new(&gettext("Could not load this folder")));
                }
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
            if !draft.borrow().loaded {
                return;
            }
            let title: String = title_row.text().trim().chars().take(12).collect();
            if title.is_empty() {
                toast_overlay.add_toast(adw::Toast::new(&gettext("Enter a folder name")));
                return;
            }
            let icon = folder_icon_for_selection(icon_row.selected())
                .map(|name| tdlib::types::ChatFolderIcon { name });
            let FolderDraft {
                pinned: pinned_chat_ids,
                included: included_chat_ids,
                excluded: excluded_chat_ids,
                shareable: is_shareable,
                color_id,
                name,
                ..
            } = draft.borrow().clone();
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
                icon,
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
                && folder.pinned_chat_ids.is_empty()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn username_rules() {
        assert_eq!(validate_username("abcde"), Ok(()));
        assert_eq!(validate_username("abc"), Err(UsernameProblem::Length));
        assert_eq!(validate_username("1abcde"), Err(UsernameProblem::Start));
        assert_eq!(validate_username("ab-cde"), Err(UsernameProblem::Characters));
        assert_eq!(validate_username("abcde_"), Err(UsernameProblem::Underscores));
        assert_eq!(validate_username("ab__cde"), Err(UsernameProblem::Underscores));
    }

    #[test]
    fn folder_icon_none_round_trips() {
        assert_eq!(folder_icon_selection(None), 0);
        assert_eq!(folder_icon_for_selection(0), None);
        let custom = folder_icon_selection(Some("Custom"));
        assert_eq!(folder_icon_for_selection(custom).as_deref(), Some("Custom"));
        // An icon this build does not list is treated as automatic, never as a wrong icon.
        assert_eq!(folder_icon_selection(Some("Unknown")), 0);
        assert_eq!(folder_icon_for_selection(9999), None);
    }

    #[test]
    fn chat_can_only_be_in_one_folder_set() {
        let mut pinned = vec![1, 2];
        let mut included = vec![3, 4];
        let mut excluded = vec![5];
        assign_chat_set(&mut included, [&mut pinned, &mut excluded], vec![2, 5, 9]);
        assert_eq!(included, vec![2, 5, 9]);
        assert_eq!(pinned, vec![1]);
        assert!(excluded.is_empty());
    }
}
