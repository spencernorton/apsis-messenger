use std::cell::RefCell;

use super::*;

impl PreferencesWindow {
    pub(super) fn refresh_passcode_status(&self) {
        let imp = self.imp();
        let active = security::is_passcode_configured();
        let sub = if active {
            gettext("Enabled — screen lock, press Ctrl+L to lock")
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

        save_btn.connect_clicked(clone!(#[weak(rename_to = obj)] self, #[weak] dialog, #[weak] current_row, #[weak] new_row, #[weak] confirm_row, move |_| {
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
                let record = match security::derive_passcode_record(&p1) {
                    Ok(record) => record,
                    Err(e) => {
                        log::error!("Could not derive the passcode record: {e}");
                        obj.add_toast(adw::Toast::new(&gettext(
                            "Could not set the passcode: no secure random source is available",
                        )));
                        return;
                    }
                };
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

        rm_btn.connect_clicked(clone!(#[weak(rename_to = obj)] self, #[weak] dialog, #[weak] cur_row, move |_| {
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

    // --- Telegram Cloud Privacy Rules ---
    pub(super) async fn refresh_privacy_rules(&self) {
        let Some(cid) = self.client_id() else {
            return;
        };
        let imp = self.imp();
        let generation = imp.privacy_refresh_gen.get().wrapping_add(1);
        imp.privacy_refresh_gen.set(generation);

        let items = [
            (tdlib::enums::UserPrivacySetting::ShowStatus, gettext("Last Seen and Online")),
            (tdlib::enums::UserPrivacySetting::ShowPhoneNumber, gettext("Phone Number")),
            (tdlib::enums::UserPrivacySetting::ShowProfilePhoto, gettext("Profile Photo")),
            (tdlib::enums::UserPrivacySetting::ShowBio, gettext("Bio")),
            (tdlib::enums::UserPrivacySetting::ShowLinkInForwardedMessages, gettext("Forwarded Message Links")),
            (tdlib::enums::UserPrivacySetting::AllowCalls, gettext("Voice and Video Calls")),
            (tdlib::enums::UserPrivacySetting::AllowChatInvites, gettext("Group and Channel Invites")),
        ];

        let mut rows: Vec<adw::ComboRow> = Vec::new();
        for (setting, label) in items {
            let fetched = tdlib::functions::get_user_privacy_setting_rules(setting.clone(), cid).await;
            if imp.privacy_refresh_gen.get() != generation {
                // A newer refresh superseded this one.
                return;
            }
            let loaded_rules = match fetched {
                Ok(tdlib::enums::UserPrivacySettingRules::UserPrivacySettingRules(r)) => Some(r.rules),
                Err(e) => {
                    log::warn!("getUserPrivacySettingRules failed: {}", e.message);
                    None
                }
            };
            let (cur_idx, exceptions) = loaded_rules
                .as_deref()
                .map(privacy_choice)
                .unwrap_or((1, 0));

            let choices = gtk::StringList::new(&[
                &gettext("Everyone"),
                &gettext("My Contacts"),
                &gettext("Nobody"),
            ]);
            let combo = adw::ComboRow::builder()
                .title(label)
                .model(&choices)
                .selected(cur_idx)
                .build();
            if exceptions > 0 {
                combo.set_subtitle(&gettext("Custom — exceptions are kept"));
            }
            let Some(loaded_rules) = loaded_rules else {
                // Never write over rules we could not read.
                combo.set_sensitive(false);
                combo.set_subtitle(&gettext("Could not load this setting"));
                rows.push(combo);
                continue;
            };

            let rules_cache = Rc::new(RefCell::new(loaded_rules));
            // What the server has, the latest choice the user made, and whether a
            // request is running. Changes are sent one at a time; a choice made while
            // one is pending is sent after it, so a quick revert is never lost.
            let current = Rc::new(Cell::new(cur_idx));
            let wanted = Rc::new(Cell::new(cur_idx));
            let in_flight = Rc::new(Cell::new(false));
            let reverting = Rc::new(Cell::new(false));
            let setting_for_cb = setting.clone();
            combo.connect_selected_notify(clone!(#[weak(rename_to = obj)] self, move |row| {
                if reverting.get() {
                    return;
                }
                let Some(client_id) = obj.client_id() else { return; };
                wanted.set(row.selected());
                if in_flight.get() || wanted.get() == current.get() {
                    return;
                }
                in_flight.set(true);
                let setting_c = setting_for_cb.clone();
                let rules_cache = rules_cache.clone();
                let current = current.clone();
                let wanted = wanted.clone();
                let in_flight = in_flight.clone();
                let reverting = reverting.clone();
                utils::spawn(clone!(#[weak] obj, #[weak] row, async move {
                    while wanted.get() != current.get() {
                        let choice = wanted.get();
                        let new_rules = privacy_rules_for_choice(&rules_cache.borrow(), choice);
                        let rules = tdlib::types::UserPrivacySettingRules { rules: new_rules.clone() };
                        match tdlib::functions::set_user_privacy_setting_rules(setting_c.clone(), rules, client_id).await {
                            Ok(()) => {
                                *rules_cache.borrow_mut() = new_rules;
                                current.set(choice);
                            }
                            Err(e) => {
                                obj.add_toast(adw::Toast::new(&e.message));
                                wanted.set(current.get());
                                break;
                            }
                        }
                    }
                    in_flight.set(false);
                    if row.selected() != current.get() {
                        reverting.set(true);
                        row.set_selected(current.get());
                        reverting.set(false);
                    }
                }));
            }));
            rows.push(combo);
        }

        let list = &*imp.privacy_rules_list;
        while let Some(c) = list.first_child() {
            list.remove(&c);
        }
        for row in rows {
            list.append(&row);
        }
    }

    // --- Active Devices & Sessions ---
    pub(super) async fn refresh_active_sessions(&self) {
        let Some(cid) = self.client_id() else {
            return;
        };
        let imp = self.imp();
        let generation = imp.sessions_refresh_gen.get().wrapping_add(1);
        imp.sessions_refresh_gen.set(generation);

        let result = tdlib::functions::get_active_sessions(cid).await;
        if imp.sessions_refresh_gen.get() != generation {
            return;
        }
        let Ok(tdlib::enums::Sessions::Sessions(data)) = result else {
            return;
        };

        let list = &*imp.active_sessions_list;
        while let Some(c) = list.first_child() {
            list.remove(&c);
        }

        let mut others = 0usize;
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
                others += 1;
                let sid = s.id;
                let term_btn = gtk::Button::builder()
                    .label(gettext("Terminate"))
                    .valign(gtk::Align::Center)
                    .build();
                term_btn.add_css_class("destructive-action");
                term_btn.add_css_class("flat");
                term_btn.connect_clicked(clone!(#[weak(rename_to = obj)] self, move |_| {
                    let title = title.clone();
                    crate::ui::helpers::show_confirm_dialog(
                        Some(&obj),
                        &gettext("Terminate Session?"),
                        &gettext_f(
                            "“{device}” will be signed out of your account.",
                            &[("device", &title)],
                        ),
                        &gettext("_Terminate"),
                        true,
                        clone!(#[weak] obj, move || {
                            let Some(client_id) = obj.client_id() else { return; };
                            utils::spawn(clone!(#[weak] obj, async move {
                                match tdlib::functions::terminate_session(sid, client_id).await {
                                    Ok(_) => {
                                        obj.add_toast(adw::Toast::new(&gettext("Terminated remote session")));
                                        obj.refresh_active_sessions().await;
                                    }
                                    Err(e) => obj.add_toast(adw::Toast::new(&e.message)),
                                }
                            }));
                        }),
                    );
                }));
                row.add_suffix(&term_btn);
            }
            list.append(&row);
        }
        imp.terminate_other_sessions_button.set_sensitive(others > 0);
    }

    pub(super) fn confirm_terminate_other_sessions(&self) {
        crate::ui::helpers::show_confirm_dialog(
            Some(self),
            &gettext("Terminate All Other Sessions?"),
            &gettext("Every device except this one will be signed out of your account."),
            &gettext("_Terminate All"),
            true,
            clone!(#[weak(rename_to = obj)] self, move || {
                let Some(client_id) = obj.client_id() else { return; };
                utils::spawn(clone!(#[weak] obj, async move {
                    match tdlib::functions::terminate_all_other_sessions(client_id).await {
                        Ok(()) => {
                            obj.add_toast(adw::Toast::new(&gettext("Terminated all other sessions")));
                            obj.refresh_active_sessions().await;
                        }
                        Err(e) => obj.add_toast(adw::Toast::new(&e.message)),
                    }
                }));
            }),
        );
    }
}

fn is_primary_privacy_rule(rule: &tdlib::enums::UserPrivacySettingRule) -> bool {
    use tdlib::enums::UserPrivacySettingRule as R;
    matches!(rule, R::AllowAll | R::AllowContacts | R::RestrictAll)
}

/// Maps fetched rules to the simple chooser: the index (0 Everyone, 1 My Contacts, 2 Nobody)
/// of the first catch-all rule, and the number of other rules (per-user or per-chat
/// exceptions, bots, premium users) that the chooser cannot express and must keep.
pub(super) fn privacy_choice(rules: &[tdlib::enums::UserPrivacySettingRule]) -> (u32, usize) {
    use tdlib::enums::UserPrivacySettingRule as R;
    let idx = rules
        .iter()
        .find_map(|r| match r {
            R::AllowAll => Some(0),
            R::AllowContacts => Some(1),
            R::RestrictAll => Some(2),
            _ => None,
        })
        .unwrap_or(2);
    let exceptions = rules.iter().filter(|r| !is_primary_privacy_rule(r)).count();
    (idx, exceptions)
}

/// Builds the rule list for a chooser value: every existing exception rule is kept in its
/// original order and only the catch-all is replaced (and always comes last).
pub(super) fn privacy_rules_for_choice(
    existing: &[tdlib::enums::UserPrivacySettingRule],
    choice: u32,
) -> Vec<tdlib::enums::UserPrivacySettingRule> {
    use tdlib::enums::UserPrivacySettingRule as R;
    let mut rules: Vec<R> = existing
        .iter()
        .filter(|r| !is_primary_privacy_rule(r))
        .cloned()
        .collect();
    rules.push(match choice {
        0 => R::AllowAll,
        1 => R::AllowContacts,
        _ => R::RestrictAll,
    });
    rules
}

#[cfg(test)]
mod tests {
    use super::*;
    use tdlib::enums::UserPrivacySettingRule as R;

    fn users(ids: &[i64]) -> tdlib::types::UserPrivacySettingRuleRestrictUsers {
        tdlib::types::UserPrivacySettingRuleRestrictUsers {
            user_ids: ids.to_vec(),
        }
    }

    #[test]
    fn choice_reads_first_catch_all_and_counts_exceptions() {
        assert_eq!(privacy_choice(&[]), (2, 0));
        assert_eq!(privacy_choice(&[R::AllowAll]), (0, 0));
        assert_eq!(
            privacy_choice(&[R::RestrictUsers(users(&[1])), R::AllowContacts]),
            (1, 1)
        );
    }

    #[test]
    fn changing_the_choice_keeps_exceptions() {
        let existing = vec![R::RestrictUsers(users(&[7, 8])), R::AllowContacts];
        let out = privacy_rules_for_choice(&existing, 0);
        assert_eq!(out, vec![R::RestrictUsers(users(&[7, 8])), R::AllowAll]);
        let out = privacy_rules_for_choice(&existing, 2);
        assert_eq!(out, vec![R::RestrictUsers(users(&[7, 8])), R::RestrictAll]);
        assert_eq!(privacy_rules_for_choice(&[], 1), vec![R::AllowContacts]);
    }
}
