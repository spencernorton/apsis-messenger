use super::*;

impl PreferencesWindow {
    pub(super) fn refresh_passcode_status(&self) {
        let imp = self.imp();
        let active = security::is_passcode_configured();
        let sub = if active {
            gettext("Enabled — PBKDF2-HMAC-SHA256 (100,000 rounds), press Ctrl+L to lock")
        } else {
            gettext("Disabled — set a passcode to enable Ctrl+L and idle auto-lock")
        };
        imp.passcode_status_row.set_subtitle(&sub);
        imp.remove_passcode_button.set_sensitive(active);
    }

    pub(super) fn show_set_passcode_dialog(&self) {
        let dialog = adw::Window::builder()
            .title(gettext("Set App Passcode"))
            .modal(true)
            .transient_for(self)
            .default_width(380)
            .build();

        let tv = adw::ToolbarView::new();
        let hb = adw::HeaderBar::new();
        let save_btn = gtk::Button::builder()
            .label(gettext("_Save"))
            .use_underline(true)
            .build();
        save_btn.add_css_class("suggested-action");
        hb.pack_end(&save_btn);
        tv.add_top_bar(&hb);

        let vbox = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .margin_top(12)
            .margin_bottom(16)
            .margin_start(16)
            .margin_end(16)
            .build();

        let group = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .build();
        group.add_css_class("boxed-list");

        let has_existing = security::is_passcode_configured();
        let current_row = adw::PasswordEntryRow::builder()
            .title(gettext("Current Passcode"))
            .visible(has_existing)
            .build();
        let new_row = adw::PasswordEntryRow::builder()
            .title(gettext("New Passcode (min 4 characters)"))
            .build();
        let confirm_row = adw::PasswordEntryRow::builder()
            .title(gettext("Confirm New Passcode"))
            .build();

        group.append(&current_row);
        group.append(&new_row);
        group.append(&confirm_row);
        vbox.append(&group);

        save_btn.connect_clicked(clone!(
            @weak self as obj,
            @weak dialog,
            @weak current_row,
            @weak new_row,
            @weak confirm_row => move |_| {
                if let Some(existing) = security::configured_passcode_record() {
                    if !security::verify_passcode(&current_row.text(), &existing) {
                        obj.add_toast(adw::Toast::new(&gettext("Current passcode is incorrect")));
                        return;
                    }
                }
                let p1 = new_row.text().to_string();
                let p2 = confirm_row.text().to_string();
                if p1.chars().count() < 4 {
                    obj.add_toast(adw::Toast::new(&gettext("Passcode must be at least 4 characters")));
                    return;
                }
                if p1 != p2 {
                    obj.add_toast(adw::Toast::new(&gettext("New passcodes do not match")));
                    return;
                }
                let record = security::derive_passcode_record(&p1);
                let s = gio::Settings::new(config::APP_ID);
                if utils::has_setting_key(&s, "app-lock-hash") {
                    let _ = s.set_string("app-lock-hash", &record);
                }
                dialog.close();
                obj.refresh_passcode_status();
                obj.add_toast(adw::Toast::new(&gettext("App passcode enabled (press Ctrl+L to lock)")));
            }
        ));

        tv.set_content(Some(&vbox));
        dialog.set_content(Some(&tv));
        dialog.present();
    }

    pub(super) fn remove_passcode(&self) {
        let Some(existing) = security::configured_passcode_record() else {
            return;
        };
        let dialog = adw::Window::builder()
            .title(gettext("Remove App Passcode"))
            .modal(true)
            .transient_for(self)
            .default_width(360)
            .build();
        let tv = adw::ToolbarView::new();
        let hb = adw::HeaderBar::new();
        let rm_btn = gtk::Button::builder()
            .label(gettext("_Remove"))
            .use_underline(true)
            .build();
        rm_btn.add_css_class("destructive-action");
        hb.pack_end(&rm_btn);
        tv.add_top_bar(&hb);

        let vbox = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .margin_top(12)
            .margin_bottom(16)
            .margin_start(16)
            .margin_end(16)
            .build();
        let group = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .build();
        group.add_css_class("boxed-list");
        let cur_row = adw::PasswordEntryRow::builder()
            .title(gettext("Confirm Current Passcode"))
            .build();
        group.append(&cur_row);
        vbox.append(&group);

        rm_btn.connect_clicked(clone!(@weak self as obj, @weak dialog, @weak cur_row => move |_| {
            if !security::verify_passcode(&cur_row.text(), &existing) {
                obj.add_toast(adw::Toast::new(&gettext("Incorrect passcode")));
                return;
            }
            let s = gio::Settings::new(config::APP_ID);
            if utils::has_setting_key(&s, "app-lock-hash") {
                let _ = s.set_string("app-lock-hash", "");
            }
            dialog.close();
            obj.refresh_passcode_status();
            obj.add_toast(adw::Toast::new(&gettext("App passcode removed")));
        }));

        tv.set_content(Some(&vbox));
        dialog.set_content(Some(&tv));
        dialog.present();
    }

    // --- Telegram Cloud Privacy Rules (docs/scope.md item 6) ---
    pub(super) async fn refresh_privacy_rules(&self) {
        let Some(cid) = self.client_id() else {
            return;
        };
        let list = &*self.imp().privacy_rules_list;
        while let Some(c) = list.first_child() {
            list.remove(&c);
        }

        let items = [
            (tdlib::enums::UserPrivacySetting::ShowStatus, gettext("Last Seen and Online")),
            (tdlib::enums::UserPrivacySetting::ShowPhoneNumber, gettext("Phone Number")),
            (tdlib::enums::UserPrivacySetting::ShowProfilePhoto, gettext("Profile Photo")),
            (tdlib::enums::UserPrivacySetting::ShowBio, gettext("Bio")),
            (tdlib::enums::UserPrivacySetting::ShowLinkInForwardedMessages, gettext("Forwarded Message Links")),
            (tdlib::enums::UserPrivacySetting::AllowCalls, gettext("Voice and Video Calls")),
            (tdlib::enums::UserPrivacySetting::AllowChatInvites, gettext("Group and Channel Invites")),
        ];

        for (setting, label) in items {
            let cur_idx = match tdlib::functions::get_user_privacy_setting_rules(setting.clone(), cid).await {
                Ok(tdlib::enums::UserPrivacySettingRules::UserPrivacySettingRules(r)) => {
                    if r.rules.iter().any(|rule| matches!(rule, tdlib::enums::UserPrivacySettingRule::AllowAll)) {
                        0u32
                    } else if r.rules.iter().any(|rule| matches!(rule, tdlib::enums::UserPrivacySettingRule::AllowContacts)) {
                        1u32
                    } else {
                        2u32
                    }
                }
                Err(_) => 1u32,
            };

            let choices = gtk::StringList::new(&["Everyone", "My Contacts", "Nobody"]);
            let combo = adw::ComboRow::builder()
                .title(label)
                .model(&choices)
                .selected(cur_idx)
                .build();

            let setting_for_cb = setting.clone();
            combo.connect_selected_notify(clone!(@weak self as obj => move |row| {
                let Some(client_id) = obj.client_id() else { return; };
                let rule = match row.selected() {
                    0 => tdlib::enums::UserPrivacySettingRule::AllowAll,
                    1 => tdlib::enums::UserPrivacySettingRule::AllowContacts,
                    _ => tdlib::enums::UserPrivacySettingRule::RestrictAll,
                };
                let setting_c = setting_for_cb.clone();
                utils::spawn(clone!(@weak obj => async move {
                    let rules = tdlib::types::UserPrivacySettingRules { rules: vec![rule] };
                    if let Err(e) = tdlib::functions::set_user_privacy_setting_rules(setting_c, rules, client_id).await {
                        obj.add_toast(adw::Toast::new(&e.message));
                    }
                }));
            }));
            list.append(&combo);
        }
    }

    // --- Active Devices & Sessions (docs/scope.md item 6) ---
    pub(super) async fn refresh_active_sessions(&self) {
        let Some(cid) = self.client_id() else {
            return;
        };
        let list = &*self.imp().active_sessions_list;
        while let Some(c) = list.first_child() {
            list.remove(&c);
        }

        let Ok(tdlib::enums::Sessions::Sessions(data)) =
            tdlib::functions::get_active_sessions(cid).await
        else {
            return;
        };

        for s in data.sessions {
            let title = format!(
                "{} · {} {}",
                s.device_model, s.application_name, s.application_version
            );
            let loc = if s.location.is_empty() {
                s.ip_address.clone()
            } else {
                format!("{} ({})", s.location, s.ip_address)
            };
            let sub = format!("{} {} · {}", s.platform, s.system_version, loc);
            let row = adw::ActionRow::builder()
                .title(utils::escape(&title))
                .subtitle(utils::escape(&sub))
                .build();

            if s.is_current {
                let badge = gtk::Label::builder()
                    .label(gettext("This Device"))
                    .valign(gtk::Align::Center)
                    .build();
                badge.add_css_class("accent");
                badge.add_css_class("caption-heading");
                row.add_suffix(&badge);
            } else {
                let sid = s.id;
                let term_btn = gtk::Button::builder()
                    .label(gettext("Terminate"))
                    .valign(gtk::Align::Center)
                    .build();
                term_btn.add_css_class("destructive-action");
                term_btn.add_css_class("flat");
                term_btn.connect_clicked(clone!(@weak self as obj => move |_| {
                    let Some(client_id) = obj.client_id() else { return; };
                    utils::spawn(clone!(@weak obj => async move {
                        match tdlib::functions::terminate_session(sid, client_id).await {
                            Ok(_) => {
                                obj.add_toast(adw::Toast::new(&gettext("Terminated remote session")));
                                obj.refresh_active_sessions().await;
                            }
                            Err(e) => obj.add_toast(adw::Toast::new(&e.message)),
                        }
                    }));
                }));
                row.add_suffix(&term_btn);
            }
            list.append(&row);
        }
    }

    // --- Profile Editing (docs/scope.md item 6) ---

}
