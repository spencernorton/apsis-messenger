use super::*;

const AUTO_DELETE_SECONDS: [i32; 5] = [0, 86_400, 604_800, 2_592_000, 31_536_000];

fn auto_delete_labels() -> Vec<String> {
    vec![
        gettext("Off"),
        gettext("1 Day"),
        gettext("1 Week"),
        gettext("1 Month"),
        gettext("1 Year"),
    ]
}

fn auto_delete_preset_index(seconds: i32) -> Option<usize> {
    AUTO_DELETE_SECONDS.iter().position(|&value| value == seconds)
}

fn auto_delete_custom_label(seconds: i32) -> String {
    let (count, unit) = if seconds % 86_400 == 0 {
        (seconds / 86_400, gettext("days"))
    } else if seconds % 3_600 == 0 {
        (seconds / 3_600, gettext("hours"))
    } else {
        (seconds / 60, gettext("minutes"))
    };
    gettext_f(
        "Custom ({count} {unit})",
        &[("count", &count.to_string()), ("unit", &unit)],
    )
}

impl ChatInfoWindow {
    pub(super) fn current_user_can_admin(&self) -> bool {
        let Some(chat) = self.chat() else {
            return false;
        };
        match chat.chat_type() {
            model::ChatType::BasicGroup(data) => matches!(
                data.status().0,
                tdlib::enums::ChatMemberStatus::Creator(_)
                    | tdlib::enums::ChatMemberStatus::Administrator(_)
            ),
            model::ChatType::Supergroup(data) => matches!(
                data.status().0,
                tdlib::enums::ChatMemberStatus::Creator(_)
                    | tdlib::enums::ChatMemberStatus::Administrator(_)
            ),
            _ => false,
        }
    }

    /// Whether the current user may ban and restrict members.
    fn can_restrict_members(&self) -> bool {
        match self.own_member_status() {
            Some(tdlib::enums::ChatMemberStatus::Creator(_)) => true,
            Some(tdlib::enums::ChatMemberStatus::Administrator(a)) => a.rights.can_restrict_members,
            _ => false,
        }
    }

    pub(super) fn append_group_admin_section(&self, current_description: String) {
        if self.imp().admin_section_added.replace(true) {
            return;
        }
        if !self.current_user_can_admin() {
            return;
        }
        let Some(chat) = self.chat().cloned() else {
            return;
        };
        let imp = self.imp();

        let title_row = adw::ActionRow::builder()
            .title(gettext("Edit Title…"))
            .subtitle(utils::escape(&chat.title()))
            .activatable(true)
            .build();
        title_row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
        title_row.connect_activated(clone!(#[weak(rename_to = obj)] self, move |_| {
            if let Some(current) = obj.chat().cloned() {
                obj.show_edit_chat_text_dialog(true, current.title());
            }
        }));
        imp.info_list.append(&title_row);

        let description_preview = if current_description.trim().is_empty() {
            gettext("No description")
        } else {
            current_description
                .lines()
                .next()
                .unwrap_or("")
                .trim()
                .to_string()
        };
        let description_row = adw::ActionRow::builder()
            .title(gettext("Edit Description…"))
            .subtitle(utils::escape(&description_preview))
            .activatable(true)
            .build();
        description_row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
        let description_for_dialog = current_description.clone();
        description_row.connect_activated(clone!(#[weak(rename_to = obj)] self, move |_| {
            obj.show_edit_chat_text_dialog(false, description_for_dialog.clone());
        }));
        imp.info_list.append(&description_row);

        let auto_delete_labels = auto_delete_labels();
        let auto_delete_refs: Vec<&str> = auto_delete_labels.iter().map(String::as_str).collect();
        let auto_delete_model = gtk::StringList::new(&auto_delete_refs);
        let auto_delete_row = adw::ComboRow::builder()
            .title(gettext("Auto-Delete Timer"))
            .subtitle(gettext("Automatically delete new messages after this time"))
            .model(&auto_delete_model)
            .selected(0)
            .build();
        imp.info_list.append(&auto_delete_row);
        self.wire_auto_delete_row(&auto_delete_row, &chat);

        let is_channel = matches!(
            chat.chat_type(),
            model::ChatType::Supergroup(ref data) if data.is_channel()
        );
        let add_member_row = adw::ActionRow::builder()
            .title(if is_channel {
                gettext("Add Subscriber…")
            } else {
                gettext("Add Member…")
            })
            .subtitle(gettext("By @username or numeric user ID"))
            .activatable(true)
            .build();
        add_member_row.add_suffix(&gtk::Image::from_icon_name("list-add-symbolic"));
        add_member_row.connect_activated(clone!(#[weak(rename_to = obj)] self, move |_| {
            obj.show_add_member_dialog();
        }));
        imp.info_list.append(&add_member_row);
    }

    pub(super) fn wire_auto_delete_row(&self, combo: &adw::ComboRow, chat: &model::Chat) {
        let chat_id = chat.id();
        let client_id = chat.session_().client_().id();
        let applying = Rc::new(Cell::new(false));
        // The entry the row shows for what the server has; a failed change goes back to it.
        let confirmed = Rc::new(Cell::new(0u32));
        // The latest preset the user picked and whether a request is running: changes
        // are sent one at a time so a quick revert is never lost.
        let wanted = Rc::new(Cell::new(0u32));
        let in_flight = Rc::new(Cell::new(false));

        combo.connect_notify_local(
            Some("selected"),
            clone!(#[weak(rename_to = obj)] self, #[weak] combo, #[strong] applying, #[strong] confirmed, #[strong] wanted, #[strong] in_flight, move |_, _| {
                if applying.get() {
                    return;
                }
                let selected = combo.selected();
                // Entries past the presets stand for a custom time set elsewhere.
                if AUTO_DELETE_SECONDS.get(selected as usize).is_none() {
                    return;
                }
                wanted.set(selected);
                if in_flight.get() || selected == confirmed.get() {
                    return;
                }
                in_flight.set(true);
                utils::spawn(clone!(#[weak] obj, #[weak] combo, #[strong] applying, #[strong] confirmed, #[strong] wanted, #[strong] in_flight, async move {
                    while wanted.get() != confirmed.get() {
                        let choice = wanted.get();
                        let Some(&seconds) = AUTO_DELETE_SECONDS.get(choice as usize) else {
                            wanted.set(confirmed.get());
                            break;
                        };
                        match tdlib::functions::set_chat_message_auto_delete_time(
                            chat_id,
                            seconds,
                            client_id,
                        )
                        .await
                        {
                            Ok(()) => {
                                confirmed.set(choice);
                                obj.imp()
                                    .toast_overlay
                                    .add_toast(utils::toast(&gettext("Auto-delete timer updated")));
                            }
                            Err(e) => {
                                wanted.set(confirmed.get());
                                obj.imp().toast_overlay.add_toast(utils::toast(
                                    &gettext_f(
                                        "Could not set auto-delete timer: {error}",
                                        &[("error", &e.message)],
                                    ),
                                ));
                                break;
                            }
                        }
                    }
                    in_flight.set(false);
                    if combo.selected() != confirmed.get() {
                        applying.set(true);
                        combo.set_selected(confirmed.get());
                        applying.set(false);
                    }
                }));
            }),
        );

        utils::spawn(clone!(#[weak] combo, #[strong] applying, #[strong] confirmed, #[strong] wanted, async move {
            if let Ok(tdlib::enums::Chat::Chat(current)) =
                tdlib::functions::get_chat(chat_id, client_id).await
            {
                applying.set(true);
                let index = match auto_delete_preset_index(current.message_auto_delete_time) {
                    Some(index) => index as u32,
                    None => {
                        // A time the presets do not offer: show it instead of "Off".
                        if let Some(list) = combo.model().and_downcast::<gtk::StringList>() {
                            list.append(&auto_delete_custom_label(current.message_auto_delete_time));
                            list.n_items() - 1
                        } else {
                            0
                        }
                    }
                };
                confirmed.set(index);
                wanted.set(index);
                combo.set_selected(index);
                applying.set(false);
            }
        }));
    }

    pub(super) fn show_edit_chat_text_dialog(&self, is_title: bool, current: String) {
        let Some(chat) = self.chat().cloned() else {
            return;
        };
        let chat_id = chat.id();
        let client_id = chat.session_().client_().id();

        let dialog = adw::Window::builder()
            .title(if is_title {
                gettext("Edit Title")
            } else {
                gettext("Edit Description")
            })
            .modal(true)
            .transient_for(self)
            .default_width(400)
            .build();

        let toolbar_view = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();
        let save_button = gtk::Button::builder()
            .label(gettext("_Save"))
            .use_underline(true)
            .build();
        save_button.add_css_class("suggested-action");
        header.pack_end(&save_button);
        toolbar_view.add_top_bar(&header);

        let form = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .margin_top(12)
            .margin_bottom(16)
            .margin_start(16)
            .margin_end(16)
            .build();
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .build();
        list.add_css_class("boxed-list");
        let entry_row = adw::EntryRow::builder()
            .title(gettext("Title"))
            .text(if is_title { current.as_str() } else { "" })
            .build();
        // A description may span several lines, which a single-line row would flatten.
        let description_view = gtk::TextView::builder()
            .wrap_mode(gtk::WrapMode::WordChar)
            .accepts_tab(false)
            .top_margin(8)
            .bottom_margin(8)
            .left_margin(10)
            .right_margin(10)
            .build();
        description_view.buffer().set_text(if is_title { "" } else { &current });
        let description_scroll = gtk::ScrolledWindow::builder()
            .child(&description_view)
            .min_content_height(120)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .build();
        description_scroll.add_css_class("card");
        if is_title {
            list.append(&entry_row);
            form.append(&list);
        } else {
            form.append(&description_scroll);
        }
        toolbar_view.set_content(Some(&form));
        dialog.set_content(Some(&toolbar_view));

        // Only the widget of the active mode is parented in the dialog; the other one is
        // dropped at the end of this function, so a weak reference to it never upgrades.
        let read_value: Rc<dyn Fn() -> Option<String>> = if is_title {
            let weak = entry_row.downgrade();
            Rc::new(move || weak.upgrade().map(|row| row.text().trim().to_string()))
        } else {
            let weak = description_view.downgrade();
            Rc::new(move || {
                weak.upgrade().map(|view| {
                    let buffer = view.buffer();
                    buffer
                        .text(&buffer.start_iter(), &buffer.end_iter(), false)
                        .trim()
                        .to_string()
                })
            })
        };
        save_button.connect_clicked(clone!(#[weak(rename_to = obj)] self, #[weak] dialog, move |_| {
                let Some(value) = read_value() else {
                    return;
                };
                if is_title && value.is_empty() {
                    obj.imp()
                        .toast_overlay
                        .add_toast(utils::toast(&gettext("Title cannot be empty")));
                    return;
                }
                dialog.close();
                utils::spawn(clone!(#[weak] obj, async move {
                    let result = if is_title {
                        tdlib::functions::set_chat_title(chat_id, value, client_id).await
                    } else {
                        tdlib::functions::set_chat_description(chat_id, value, client_id).await
                    };
                    match result {
                        Ok(()) => {
                            obj.imp().toast_overlay.add_toast(utils::toast(&if is_title {
                                gettext("Title updated")
                            } else {
                                gettext("Description updated")
                            }));
                        }
                        Err(e) => {
                            obj.imp().toast_overlay.add_toast(utils::toast(&e.message));
                        }
                    }
                }));
            }
        ));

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
        if is_title {
            entry_row.grab_focus();
        } else {
            description_view.grab_focus();
        }
    }

    pub(super) fn show_add_member_dialog(&self) {
        let Some(chat) = self.chat().cloned() else {
            return;
        };
        let chat_id = chat.id();
        let client_id = chat.session_().client_().id();

        let dialog = adw::Window::builder()
            .title(gettext("Add Member"))
            .modal(true)
            .transient_for(self)
            .default_width(400)
            .build();

        let toolbar_view = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();
        let add_button = gtk::Button::builder()
            .label(gettext("_Add"))
            .use_underline(true)
            .build();
        add_button.add_css_class("suggested-action");
        header.pack_end(&add_button);
        toolbar_view.add_top_bar(&header);

        let form = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(8)
            .margin_top(12)
            .margin_bottom(16)
            .margin_start(16)
            .margin_end(16)
            .build();
        let hint = gtk::Label::builder()
            .label(gettext("Enter a public @username or a numeric Telegram user ID."))
            .wrap(true)
            .xalign(0.0)
            .build();
        hint.add_css_class("caption");
        hint.add_css_class("dim-label");
        form.append(&hint);

        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .build();
        list.add_css_class("boxed-list");
        let entry_row = adw::EntryRow::builder()
            .title(gettext("@username or User ID"))
            .build();
        list.append(&entry_row);
        form.append(&list);
        toolbar_view.set_content(Some(&form));
        dialog.set_content(Some(&toolbar_view));

        add_button.connect_clicked(clone!(#[weak(rename_to = obj)] self, #[weak] dialog, #[weak] entry_row, move |_| {
                let input = entry_row.text().trim().to_string();
                if input.is_empty() {
                    obj.imp()
                        .toast_overlay
                        .add_toast(utils::toast(&gettext("Enter a username or user ID")));
                    return;
                }
                dialog.close();
                utils::spawn(clone!(#[weak] obj, async move {
                    let resolved: Result<i64, String> =
                        if let Ok(numeric_id) = input.trim_start_matches('@').parse::<i64>() {
                            if numeric_id > 0 {
                                Ok(numeric_id)
                            } else {
                                Err(gettext("User ID must be a positive number"))
                            }
                        } else {
                            let username = input.trim_start_matches('@').to_string();
                            match tdlib::functions::search_public_chat(username, client_id).await {
                                Ok(tdlib::enums::Chat::Chat(found)) => match found.r#type {
                                    tdlib::enums::ChatType::Private(private) => {
                                        Ok(private.user_id)
                                    }
                                    _ => Err(gettext("That username belongs to a chat, not a user")),
                                },
                                Err(e) => Err(e.message),
                            }
                        };

                    match resolved {
                        Ok(user_id) => {
                            match tdlib::functions::add_chat_member(chat_id, user_id, 100, client_id)
                                .await
                            {
                                Ok(tdlib::enums::FailedToAddMembers::FailedToAddMembers(failed))
                                    if !failed.failed_to_add_members.is_empty() =>
                                {
                                    obj.imp().toast_overlay.add_toast(utils::toast(&gettext(
                                        "Their privacy settings don't allow adding them",
                                    )));
                                }
                                Ok(_) => {
                                    obj.imp()
                                        .toast_overlay
                                        .add_toast(utils::toast(&gettext("Member added")));
                                    obj.reload_members();
                                }
                                Err(e) => {
                                    obj.imp().toast_overlay.add_toast(utils::toast(
                                        &gettext_f(
                                            "Could not add member: {error}",
                                            &[("error", &e.message)],
                                        ),
                                    ));
                                }
                            }
                        }
                        Err(message) => {
                            obj.imp()
                                .toast_overlay
                                .add_toast(utils::toast(&message));
                        }
                    }
                }));
            }
        ));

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
        entry_row.grab_focus();
    }

    pub(super) fn append_group_management_rows(&self, slow_mode_delay: Option<i32>) {
        if self.imp().group_mgmt_added.replace(true) {
            return;
        }
        let Some(chat) = self.chat().cloned() else {
            return;
        };
        let imp = self.imp();
        let can_admin = self.current_user_can_admin();
        let is_supergroup = matches!(chat.chat_type(), model::ChatType::Supergroup(_));

        if can_admin {
            match chat.chat_type() {
                model::ChatType::Supergroup(sg) if !sg.is_channel() => {
                    let topics_row = adw::SwitchRow::builder()
                        .title(gettext("Topics (Forum)"))
                        .subtitle(gettext(
                            "Organize group discussions into separate topic threads",
                        ))
                        .active(sg.is_forum())
                        .build();
                    imp.info_list.append(&topics_row);
                    self.wire_forum_topics_switch(&topics_row, &chat, &sg);
                }
                model::ChatType::BasicGroup(_) => {
                    let topics_row = adw::ActionRow::builder()
                        .title(gettext("Enable Topics (Convert to Forum)…"))
                        .subtitle(gettext(
                            "Upgrade this group to organize messages into topic threads",
                        ))
                        .activatable(true)
                        .build();
                    topics_row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
                    topics_row.connect_activated(clone!(#[weak(rename_to = obj)] self, move |_| {
                        obj.confirm_upgrade_basic_group_to_forum();
                    }));
                    imp.info_list.append(&topics_row);
                }
                _ => {}
            }
        }

        if can_admin && is_supergroup {
            let slow_model = gtk::StringList::new(&[
                &gettext("Off"),
                &gettext("10 seconds"),
                &gettext("30 seconds"),
                &gettext("1 minute"),
                &gettext("5 minutes"),
                &gettext("15 minutes"),
                &gettext("1 hour"),
            ]);
            let current = slow_mode_delay.unwrap_or(0);
            let selected = SLOW_MODE_SECONDS
                .iter()
                .position(|&value| value == current)
                .unwrap_or(0) as u32;
            let slow_row = adw::ComboRow::builder()
                .title(gettext("Slow Mode"))
                .subtitle(gettext("Minimum delay between messages from each member"))
                .model(&slow_model)
                .selected(selected)
                .build();
            imp.info_list.append(&slow_row);
            self.wire_slow_mode_row(&slow_row, &chat);
        }

        if can_admin {
            let permissions_row = adw::ActionRow::builder()
                .title(gettext("Member Permissions…"))
                .subtitle(gettext("Default permissions for all members"))
                .activatable(true)
                .build();
            permissions_row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
            permissions_row.connect_activated(clone!(#[weak(rename_to = obj)] self, move |_| {
                obj.show_member_permissions_dialog();
            }));
            imp.info_list.append(&permissions_row);

            if is_supergroup && self.can_restrict_members() {
                let blocked_row = adw::ActionRow::builder()
                    .title(gettext("Banned and Restricted…"))
                    .subtitle(gettext("Unban members or lift their restrictions"))
                    .activatable(true)
                    .build();
                blocked_row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
                blocked_row.connect_activated(clone!(#[weak(rename_to = obj)] self, move |_| {
                    obj.show_blocked_members_dialog();
                }));
                imp.info_list.append(&blocked_row);
            }

            let invites_row = adw::ActionRow::builder()
                .title(utils::escape(&gettext("Invite Links & QR…")))
                .subtitle(gettext("Create, share and revoke invite links"))
                .activatable(true)
                .build();
            invites_row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
            invites_row.connect_activated(clone!(#[weak(rename_to = obj)] self, move |_| {
                obj.show_invite_links_dialog();
            }));
            imp.info_list.append(&invites_row);

            let join_row = adw::ActionRow::builder()
                .title(gettext("Pending Join Requests…"))
                .subtitle(gettext("Approve or decline people waiting to join"))
                .activatable(true)
                .build();
            join_row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
            join_row.connect_activated(clone!(#[weak(rename_to = obj)] self, move |_| {
                obj.show_join_requests_dialog();
            }));
            imp.info_list.append(&join_row);
        }

        let pinned_row = adw::ActionRow::builder()
            .title(gettext("Pinned Messages…"))
            .subtitle(gettext("View and manage pinned messages"))
            .activatable(true)
            .build();
        pinned_row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
        pinned_row.connect_activated(clone!(#[weak(rename_to = obj)] self, move |_| {
            obj.show_pinned_messages_dialog();
        }));
        imp.info_list.append(&pinned_row);
    }

    pub(super) fn wire_forum_topics_switch(
        &self,
        row: &adw::SwitchRow,
        chat: &model::Chat,
        supergroup: &model::Supergroup,
    ) {
        let supergroup_id = supergroup.id();
        let client_id = chat.session_().client_().id();
        let applying = Rc::new(Cell::new(false));

        row.connect_active_notify(clone!(#[weak(rename_to = obj)] self, #[strong] applying, move |switch_row| {
                if applying.get() {
                    return;
                }
                let desired = switch_row.is_active();
                utils::spawn(clone!(#[weak] obj, #[weak] switch_row, #[strong] applying, async move {
                        match tdlib::functions::toggle_supergroup_is_forum(
                            supergroup_id,
                            desired,
                            false,
                            false,
                            client_id,
                        )
                        .await
                        {
                            Ok(()) => {
                                obj.imp().toast_overlay.add_toast(utils::toast(&if desired {
                                    gettext("Topics enabled for this group")
                                } else {
                                    gettext("Topics disabled for this group")
                                }));
                            }
                            Err(e) => {
                                applying.set(true);
                                switch_row.set_active(!desired);
                                applying.set(false);
                                obj.imp().toast_overlay.add_toast(utils::toast(
                                    &gettext_f(
                                        "Could not update Topics: {error}",
                                        &[("error", &e.message)],
                                    ),
                                ));
                            }
                        }
                    }
                ));
            }
        ));
    }

    pub(super) fn confirm_upgrade_basic_group_to_forum(&self) {
        let Some(chat) = self.chat().cloned() else {
            return;
        };
        let chat_id = chat.id();
        let client_id = chat.session_().client_().id();
        let parent: gtk::Window = self.clone().upcast();
        let weak_self = self.downgrade();
        ui::helpers::show_confirm_dialog(
            Some(&parent),
            &gettext("Enable Topics in Group?"),
            &gettext(
                "This converts the group into a supergroup with Topics enabled so members can create and open separate topic threads.",
            ),
            &gettext("Enable Topics"),
            false,
            move || {
                let Some(obj) = weak_self.upgrade() else {
                    return;
                };
                let parent_win = obj.transient_for();
                utils::spawn(clone!(#[weak] obj, async move {
                    match tdlib::functions::upgrade_basic_group_chat_to_supergroup_chat(
                        chat_id,
                        client_id,
                    )
                    .await
                    {
                        Ok(tdlib::enums::Chat::Chat(upgraded)) => {
                            let new_chat_id = upgraded.id;
                            let sg_id = match upgraded.r#type {
                                tdlib::enums::ChatType::Supergroup(sg) => Some(sg.supergroup_id),
                                _ => None,
                            };
                            if let Some(supergroup_id) = sg_id {
                                match tdlib::functions::toggle_supergroup_is_forum(
                                    supergroup_id,
                                    true,
                                    false,
                                    false,
                                    client_id,
                                )
                                .await
                                {
                                    Ok(()) => {
                                        obj.close();
                                        if let Some(win) = parent_win.and_downcast::<ui::Window>() {
                                            win.select_chat(client_id, new_chat_id);
                                        }
                                    }
                                    Err(e) => {
                                        obj.imp().toast_overlay.add_toast(utils::toast(
                                            &gettext_f(
                                                "Group upgraded, but could not enable Topics: {error}",
                                                &[("error", &e.message)],
                                            ),
                                        ));
                                    }
                                }
                            }
                        }
                        Err(e) => {
                            obj.imp().toast_overlay.add_toast(utils::toast(&gettext_f(
                                "Could not enable Topics: {error}",
                                &[("error", &e.message)],
                            )));
                        }
                    }
                }));
            },
        );
    }

    pub(super) fn wire_slow_mode_row(&self, combo: &adw::ComboRow, chat: &model::Chat) {
        let chat_id = chat.id();
        let client_id = chat.session_().client_().id();
        let applying = Rc::new(Cell::new(false));

        combo.connect_notify_local(
            Some("selected"),
            clone!(#[weak(rename_to = obj)] self, #[weak] combo, #[strong] applying, move |_, _| {
                if applying.get() {
                    return;
                }
                let Some(&seconds) = SLOW_MODE_SECONDS.get(combo.selected() as usize) else {
                    return;
                };
                utils::spawn(clone!(#[weak] obj, async move {
                    match tdlib::functions::set_chat_slow_mode_delay(chat_id, seconds, client_id)
                        .await
                    {
                        Ok(()) => {
                            obj.imp()
                                .toast_overlay
                                .add_toast(utils::toast(&gettext("Slow mode updated")));
                        }
                        Err(e) => {
                            obj.imp().toast_overlay.add_toast(utils::toast(&gettext_f(
                                "Could not set slow mode: {error}",
                                &[("error", &e.message)],
                            )));
                        }
                    }
                }));
            }),
        );
    }

    pub(super) fn show_member_permissions_dialog(&self) {
        let Some(chat) = self.chat().cloned() else {
            return;
        };
        let chat_id = chat.id();
        let client_id = chat.session_().client_().id();
        let mut current = chat.permissions().0.clone();

        let dialog = adw::Window::builder()
            .title(gettext("Member Permissions"))
            .modal(true)
            .transient_for(self)
            .default_width(460)
            .default_height(620)
            .build();

        let toast_overlay = adw::ToastOverlay::new();
        let toolbar_view = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();
        let save_content = adw::ButtonContent::builder()
            .icon_name("document-save-symbolic")
            .label(gettext("Save"))
            .build();
        let save_button = gtk::Button::builder().child(&save_content).build();
        save_button.add_css_class("suggested-action");
        header.pack_end(&save_button);
        toolbar_view.add_top_bar(&header);

        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(10)
            .margin_top(12)
            .margin_bottom(16)
            .margin_start(12)
            .margin_end(12)
            .build();

        let hint = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(pango::WrapMode::WordChar)
            .label(gettext(
                "These defaults apply to every member. Administrators are not affected.",
            ))
            .build();
        hint.add_css_class("caption");
        hint.add_css_class("dim-label");
        content.append(&hint);

        let group = adw::PreferencesGroup::new();
        let rows = member_permissions().map(|(title, permission)| {
            let row = adw::SwitchRow::builder()
                .title(utils::escape(&title))
                .active(*permission(&mut current))
                .build();
            group.add(&row);
            (row, permission)
        });
        content.append(&group);

        let scrolled = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&content)
            .build();
        toolbar_view.set_content(Some(&scrolled));
        toast_overlay.set_child(Some(&toolbar_view));
        dialog.set_content(Some(&toast_overlay));

        save_button.connect_clicked(clone!(#[weak(rename_to = obj)] self, #[weak] dialog, #[weak] chat, move |_| {
                let permissions = with_moved_switches(
                    chat.permissions().0,
                    current.clone(),
                    rows.iter().map(|(row, permission)| (row.is_active(), *permission)),
                );

                dialog.close();
                utils::spawn(clone!(#[weak] obj, async move {
                    match tdlib::functions::set_chat_permissions(chat_id, permissions, client_id)
                        .await
                    {
                        Ok(()) => {
                            obj.imp()
                                .toast_overlay
                                .add_toast(utils::toast(&gettext("Permissions updated")));
                        }
                        Err(e) => {
                            obj.imp().toast_overlay.add_toast(utils::toast(&gettext_f(
                                "Could not update permissions: {error}",
                                &[("error", &e.message)],
                            )));
                        }
                    }
                }));
            }
        ));

        let key_controller = gtk::EventControllerKey::new();
        key_controller.connect_key_pressed(clone!(#[weak] dialog, #[upgrade_or] glib::Propagation::Proceed,
            move |_, key, _, _| {
                if key == gdk::Key::Escape {
                    dialog.close();
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            }
        ));
        dialog.add_controller(key_controller);
        dialog.present();
    }

    pub(super) fn show_invite_links_dialog(&self) {
        let Some(chat) = self.chat().cloned() else {
            return;
        };
        let chat_id = chat.id();
        let session = chat.session_();
        let client_id = session.client_().id();
        let me_id = session.me_().id();

        let dialog = adw::Window::builder()
            .title(gettext("Invite Links"))
            .modal(true)
            .transient_for(self)
            .default_width(540)
            .default_height(640)
            .build();

        let toast_overlay = adw::ToastOverlay::new();
        let toolbar_view = adw::ToolbarView::new();
        toolbar_view.add_top_bar(&adw::HeaderBar::new());

        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .margin_top(12)
            .margin_bottom(16)
            .margin_start(12)
            .margin_end(12)
            .build();

        let links_group = adw::PreferencesGroup::builder()
            .title(utils::escape(&gettext("Active Invite Links")))
            .build();
        let links_list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .build();
        links_list.add_css_class("boxed-list");
        let loading_row = adw::ActionRow::builder()
            .title(utils::escape(&gettext("Loading invite links…")))
            .sensitive(false)
            .build();
        links_list.append(&loading_row);
        links_group.add(&links_list);
        content.append(&links_group);

        let create_group = adw::PreferencesGroup::builder()
            .title(utils::escape(&gettext("Create Invite Link")))
            .build();
        let name_row = adw::EntryRow::builder()
            .title(gettext("Name (optional)"))
            .build();
        let expiry_model = gtk::StringList::new(&[
            &gettext("Never"),
            &gettext("1 hour"),
            &gettext("1 day"),
            &gettext("1 week"),
            &gettext("1 month"),
        ]);
        let expiry_row = adw::ComboRow::builder()
            .title(gettext("Expires"))
            .model(&expiry_model)
            .selected(0)
            .build();
        let limit_row = adw::EntryRow::builder()
            .title(gettext("Member Limit (0 = unlimited)"))
            .text("0")
            .build();
        let approval_row = adw::SwitchRow::builder()
            .title(gettext("Require Admin Approval"))
            .subtitle(gettext("New members must be approved before joining"))
            .active(false)
            .build();
        create_group.add(&name_row);
        create_group.add(&expiry_row);
        create_group.add(&limit_row);
        create_group.add(&approval_row);
        content.append(&create_group);

        let create_content = adw::ButtonContent::builder()
            .icon_name("list-add-symbolic")
            .label(gettext("Create Invite Link"))
            .build();
        let create_button = gtk::Button::builder().child(&create_content).build();
        create_button.add_css_class("suggested-action");
        create_button.add_css_class("pill");
        create_button.set_halign(gtk::Align::End);
        content.append(&create_button);

        let scrolled = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&content)
            .build();
        toolbar_view.set_content(Some(&scrolled));
        toast_overlay.set_child(Some(&toolbar_view));
        dialog.set_content(Some(&toast_overlay));

        create_button.connect_clicked(clone!(#[weak(rename_to = obj)] self, #[weak] dialog, #[weak] toast_overlay, #[weak] links_list, #[weak] name_row, #[weak] expiry_row, #[weak] limit_row, #[weak] approval_row, move |_| {
                let name = name_row.text().trim().to_string();
                let expiry_seconds = INVITE_EXPIRY_SECONDS
                    .get(expiry_row.selected() as usize)
                    .copied()
                    .unwrap_or(0);
                let expiration_date = if expiry_seconds == 0 {
                    0
                } else {
                    let now = glib::DateTime::now_utc().map(|t| t.to_unix()).unwrap_or(0);
                    (now + i64::from(expiry_seconds)).clamp(0, i64::from(i32::MAX)) as i32
                };
                let member_limit = limit_row
                    .text()
                    .trim()
                    .parse::<i32>()
                    .unwrap_or(0)
                    .clamp(0, 100_000);
                let creates_join_request = approval_row.is_active();

                utils::spawn(clone!(#[weak] obj, #[weak] dialog, #[weak] toast_overlay, #[weak] links_list, async move {
                        match tdlib::functions::create_chat_invite_link(
                            chat_id,
                            name,
                            expiration_date,
                            member_limit,
                            creates_join_request,
                            client_id,
                        )
                        .await
                        {
                            Ok(_) => {
                                toast_overlay
                                    .add_toast(utils::toast(&gettext("Invite link created")));
                                obj.load_invite_links_into(
                                    links_list.clone(),
                                    chat_id,
                                    me_id,
                                    client_id,
                                    dialog.clone(),
                                );
                            }
                            Err(e) => {
                                toast_overlay.add_toast(utils::toast(&gettext_f(
                                    "Could not create invite link: {error}",
                                    &[("error", &e.message)],
                                )));
                            }
                        }
                    }
                ));
            }
        ));

        let key_controller = gtk::EventControllerKey::new();
        key_controller.connect_key_pressed(clone!(#[weak] dialog, #[upgrade_or] glib::Propagation::Proceed,
            move |_, key, _, _| {
                if key == gdk::Key::Escape {
                    dialog.close();
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            }
        ));
        dialog.add_controller(key_controller);
        dialog.present();

        self.load_invite_links_into(links_list, chat_id, me_id, client_id, dialog);
    }

    pub(super) fn load_invite_links_into(
        &self,
        list: gtk::ListBox,
        chat_id: i64,
        me_id: i64,
        client_id: i32,
        dialog: adw::Window,
    ) {
        utils::spawn(clone!(#[weak(rename_to = obj)] self, #[weak] list, #[weak] dialog, async move {
            let result = tdlib::functions::get_chat_invite_links(
                chat_id,
                me_id,
                false,
                0,
                String::new(),
                50,
                client_id,
            )
            .await;

            while let Some(child) = list.first_child() {
                if let Some(row) = child.downcast_ref::<gtk::ListBoxRow>() {
                    list.remove(row);
                } else {
                    break;
                }
            }

            match result {
                Ok(tdlib::enums::ChatInviteLinks::ChatInviteLinks(links)) => {
                    let active: Vec<_> = links
                        .invite_links
                        .into_iter()
                        .filter(|link| !link.is_revoked)
                        .collect();
                    if active.is_empty() {
                        let row = adw::ActionRow::builder()
                            .title(utils::escape(&gettext("No active invite links")))
                            .sensitive(false)
                            .build();
                        list.append(&row);
                        return;
                    }
                    for link in active {
                        obj.append_invite_link_row(&list, link, chat_id, me_id, client_id, &dialog);
                    }
                }
                Err(e) => {
                    let row = adw::ActionRow::builder()
                        .title(utils::escape(&gettext("Could not load invite links")))
                        .subtitle(utils::escape(&e.message))
                        .sensitive(false)
                        .build();
                    list.append(&row);
                }
            }
        }));
    }

    pub(super) fn append_invite_link_row(
        &self,
        list: &gtk::ListBox,
        link: tdlib::types::ChatInviteLink,
        chat_id: i64,
        me_id: i64,
        client_id: i32,
        dialog: &adw::Window,
    ) {
        let url = link.invite_link.clone();
        let title = if link.name.trim().is_empty() {
            if link.is_primary {
                gettext("Primary Invite Link")
            } else {
                gettext("Invite Link")
            }
        } else {
            link.name.clone()
        };
        let mut subtitle_parts = vec![url.clone()];
        subtitle_parts.push(ngettext_f(
            "{n} member joined",
            "{n} members joined",
            link.member_count.max(0) as u32,
            &[("n", &link.member_count.to_string())],
        ));
        if link.creates_join_request {
            subtitle_parts.push(gettext("requires approval"));
        }
        if link.expiration_date > 0 {
            let when = glib::DateTime::from_unix_utc(link.expiration_date.into())
                .and_then(|t| t.to_local())
                .and_then(|t| t.format("%Y-%m-%d %H:%M"))
                .map(|s| s.to_string())
                .unwrap_or_default();
            if !when.is_empty() {
                subtitle_parts.push(format!("{} {when}", gettext("expires")));
            }
        }

        let row = adw::ActionRow::builder()
            .title(utils::escape(&title))
            .subtitle(utils::escape(&subtitle_parts.join(" · ")))
            .build();
        row.set_subtitle_lines(2);

        let copy_button = icon_only_button("edit-copy-symbolic", &gettext("Copy Link"));
        let url_copy = url.clone();
        copy_button.connect_clicked(clone!(#[weak(rename_to = obj)] self, move |button| {
            button.clipboard().set_text(&url_copy);
            obj.imp()
                .toast_overlay
                .add_toast(utils::toast(&gettext("Copied invite link")));
        }));
        row.add_suffix(&copy_button);

        let qr_button = icon_only_button("view-grid-symbolic", &gettext("QR Code"));
        let url_qr = url.clone();
        qr_button.connect_clicked(clone!(#[weak(rename_to = obj)] self, move |_| {
            obj.show_qr_dialog(&url_qr);
        }));
        row.add_suffix(&qr_button);

        if !link.is_primary {
            let revoke_button = icon_only_button("user-trash-symbolic", &gettext("Revoke Link"));
            revoke_button.add_css_class("error");
            let url_revoke = url.clone();
            let list_weak = list.downgrade();
            revoke_button.connect_clicked(clone!(#[weak(rename_to = obj)] self, #[weak] dialog, move |_| {
                    let confirm = adw::MessageDialog::builder()
                        .heading(gettext("Revoke Invite Link?"))
                        .body(gettext(
                            "This link will stop working immediately. Members who already joined will not be removed.",
                        ))
                        .transient_for(&dialog)
                        .build();
                    confirm.add_responses(&[
                        ("cancel", &gettext("_Cancel")),
                        ("revoke", &gettext("_Revoke")),
                    ]);
                    confirm.set_default_response(Some("cancel"));
                    confirm.set_close_response("cancel");
                    confirm.set_response_appearance("revoke", adw::ResponseAppearance::Destructive);
                    let url_for_revoke = url_revoke.clone();
                    let list_for_reload = list_weak.clone();
                    confirm.choose(
                        gtk::gio::Cancellable::NONE,
                        clone!(#[weak] obj, #[weak] dialog, move |response| {
                            if response != "revoke" {
                                return;
                            }
                            utils::spawn(clone!(#[weak] obj, #[weak] dialog, async move {
                                match tdlib::functions::revoke_chat_invite_link(
                                    chat_id,
                                    url_for_revoke,
                                    client_id,
                                )
                                .await
                                {
                                    Ok(_) => {
                                        obj.imp()
                                            .toast_overlay
                                            .add_toast(utils::toast(&gettext("Invite link revoked")));
                                        if let Some(list) = list_for_reload.upgrade() {
                                            obj.load_invite_links_into(
                                                list,
                                                chat_id,
                                                me_id,
                                                client_id,
                                                dialog.clone(),
                                            );
                                        }
                                    }
                                    Err(e) => {
                                        obj.imp().toast_overlay.add_toast(utils::toast(
                                            &gettext_f(
                                                "Could not revoke invite link: {error}",
                                                &[("error", &e.message)],
                                            ),
                                        ));
                                    }
                                }
                            }));
                        }),
                    );
                }
            ));
            row.add_suffix(&revoke_button);
        }

        list.append(&row);
    }

    pub(super) fn show_join_requests_dialog(&self) {
        let Some(chat) = self.chat().cloned() else {
            return;
        };
        let chat_id = chat.id();
        let session = chat.session_();
        let client_id = session.client_().id();

        let dialog = adw::Window::builder()
            .title(gettext("Pending Join Requests"))
            .modal(true)
            .transient_for(self)
            .default_width(520)
            .default_height(560)
            .build();

        let toast_overlay = adw::ToastOverlay::new();
        let toolbar_view = adw::ToolbarView::new();
        toolbar_view.add_top_bar(&adw::HeaderBar::new());

        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .margin_top(12)
            .margin_bottom(16)
            .margin_start(12)
            .margin_end(12)
            .build();

        let bulk_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .halign(gtk::Align::End)
            .build();
        let approve_all_content = adw::ButtonContent::builder()
            .icon_name("object-select-symbolic")
            .label(gettext("Approve All"))
            .build();
        let approve_all_button = gtk::Button::builder().child(&approve_all_content).build();
        approve_all_button.add_css_class("suggested-action");
        approve_all_button.add_css_class("pill");
        let decline_all_content = adw::ButtonContent::builder()
            .icon_name("window-close-symbolic")
            .label(gettext("Decline All"))
            .build();
        let decline_all_button = gtk::Button::builder().child(&decline_all_content).build();
        decline_all_button.add_css_class("destructive-action");
        decline_all_button.add_css_class("pill");
        bulk_box.append(&approve_all_button);
        bulk_box.append(&decline_all_button);
        content.append(&bulk_box);

        let group = adw::PreferencesGroup::builder()
            .title(utils::escape(&gettext("Waiting for Approval")))
            .build();
        let requests_list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .build();
        requests_list.add_css_class("boxed-list");
        let loading_row = adw::ActionRow::builder()
            .title(utils::escape(&gettext("Loading join requests…")))
            .sensitive(false)
            .build();
        requests_list.append(&loading_row);
        group.add(&requests_list);
        content.append(&group);

        let scrolled = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&content)
            .build();
        toolbar_view.set_content(Some(&scrolled));
        toast_overlay.set_child(Some(&toolbar_view));
        dialog.set_content(Some(&toast_overlay));

        for (button, approve) in [(&approve_all_button, true), (&decline_all_button, false)] {
            button.connect_clicked(clone!(#[weak(rename_to = obj)] self, #[weak] dialog, #[weak] toast_overlay, #[weak] requests_list, move |_| {
                    utils::spawn(clone!(#[weak] obj, #[weak] dialog, #[weak] toast_overlay, #[weak] requests_list, async move {
                            if !confirm_all_join_requests(&dialog, &toast_overlay, chat_id, approve, client_id).await {
                                return;
                            }
                            match tdlib::functions::process_chat_join_requests(
                                chat_id,
                                String::new(),
                                approve,
                                client_id,
                            )
                            .await
                            {
                                Ok(()) => {
                                    toast_overlay.add_toast(utils::toast(&if approve {
                                        gettext("All join requests approved")
                                    } else {
                                        gettext("All join requests declined")
                                    }));
                                    if approve {
                                        obj.reload_members();
                                    }
                                    obj.load_join_requests_into(
                                        requests_list.clone(),
                                        chat_id,
                                        client_id,
                                        toast_overlay.clone(),
                                    );
                                }
                                Err(e) => {
                                    toast_overlay.add_toast(utils::toast(&gettext_f(
                                        "Could not process join requests: {error}",
                                        &[("error", &e.message)],
                                    )));
                                }
                            }
                        }
                    ));
                }
            ));
        }

        let key_controller = gtk::EventControllerKey::new();
        key_controller.connect_key_pressed(clone!(#[weak] dialog, #[upgrade_or] glib::Propagation::Proceed,
            move |_, key, _, _| {
                if key == gdk::Key::Escape {
                    dialog.close();
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            }
        ));
        dialog.add_controller(key_controller);
        dialog.present();

        self.load_join_requests_into(requests_list, chat_id, client_id, toast_overlay);
    }

    pub(super) fn load_join_requests_into(
        &self,
        list: gtk::ListBox,
        chat_id: i64,
        client_id: i32,
        toast_overlay: adw::ToastOverlay,
    ) {
        let Some(session) = self.chat().map(|chat| chat.session_()) else {
            return;
        };
        utils::spawn(clone!(#[weak(rename_to = obj)] self, #[weak] list, #[strong] session, #[weak] toast_overlay, async move {
            let result = tdlib::functions::get_chat_join_requests(
                chat_id,
                String::new(),
                String::new(),
                None,
                50,
                client_id,
            )
            .await;

            while let Some(child) = list.first_child() {
                if let Some(row) = child.downcast_ref::<gtk::ListBoxRow>() {
                    list.remove(row);
                } else {
                    break;
                }
            }

            match result {
                Ok(tdlib::enums::ChatJoinRequests::ChatJoinRequests(requests)) => {
                    if requests.requests.is_empty() {
                        let row = adw::ActionRow::builder()
                            .title(utils::escape(&gettext("No pending join requests")))
                            .sensitive(false)
                            .build();
                        list.append(&row);
                        return;
                    }
                    for request in requests.requests {
                        append_join_request_row(
                            &obj,
                            &list,
                            &session,
                            request,
                            chat_id,
                            client_id,
                            &toast_overlay,
                        );
                    }
                }
                Err(e) => {
                    let row = adw::ActionRow::builder()
                        .title(utils::escape(&gettext("Could not load join requests")))
                        .subtitle(utils::escape(&e.message))
                        .sensitive(false)
                        .build();
                    list.append(&row);
                }
            }
        }));
    }

    pub(super) fn show_pinned_messages_dialog(&self) {
        let Some(chat) = self.chat().cloned() else {
            return;
        };
        let chat_id = chat.id();
        let client_id = chat.session_().client_().id();

        let dialog = adw::Window::builder()
            .title(gettext("Pinned Messages"))
            .modal(true)
            .transient_for(self)
            .default_width(500)
            .default_height(560)
            .build();

        let toast_overlay = adw::ToastOverlay::new();
        let toolbar_view = adw::ToolbarView::new();
        toolbar_view.add_top_bar(&adw::HeaderBar::new());

        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(10)
            .margin_top(12)
            .margin_bottom(16)
            .margin_start(12)
            .margin_end(12)
            .build();

        let pinned_list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .build();
        pinned_list.add_css_class("boxed-list");
        let loading_row = adw::ActionRow::builder()
            .title(utils::escape(&gettext("Loading pinned messages…")))
            .sensitive(false)
            .build();
        pinned_list.append(&loading_row);
        content.append(&pinned_list);

        let scrolled = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&content)
            .build();
        toolbar_view.set_content(Some(&scrolled));
        toast_overlay.set_child(Some(&toolbar_view));
        dialog.set_content(Some(&toast_overlay));

        let key_controller = gtk::EventControllerKey::new();
        key_controller.connect_key_pressed(clone!(#[weak] dialog, #[upgrade_or] glib::Propagation::Proceed,
            move |_, key, _, _| {
                if key == gdk::Key::Escape {
                    dialog.close();
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            }
        ));
        dialog.add_controller(key_controller);
        dialog.present();

        utils::spawn(clone!(#[weak(rename_to = obj)] self, #[weak] dialog, #[weak] toast_overlay, #[weak] pinned_list, #[weak] chat, async move {
                let result = tdlib::functions::search_chat_messages(
                    chat_id,
                    None,
                    String::new(),
                    None,
                    0,
                    0,
                    50,
                    Some(tdlib::enums::SearchMessagesFilter::Pinned),
                    client_id,
                )
                .await;

                while let Some(child) = pinned_list.first_child() {
                    if let Some(row) = child.downcast_ref::<gtk::ListBoxRow>() {
                        pinned_list.remove(row);
                    } else {
                        break;
                    }
                }

                match result {
                    Ok(tdlib::enums::FoundChatMessages::FoundChatMessages(found)) => {
                        if found.messages.is_empty() {
                            let row = adw::ActionRow::builder()
                                .title(utils::escape(&gettext("No pinned messages")))
                                .sensitive(false)
                                .build();
                            pinned_list.append(&row);
                            return;
                        }
                        for raw_msg in found.messages {
                            let msg_id = raw_msg.id;
                            let ts = glib::DateTime::from_unix_utc(raw_msg.date.into())
                                .and_then(|t| t.to_local())
                                .and_then(|t| t.format("%Y-%m-%d %H:%M"))
                                .map(|s| s.to_string())
                                .unwrap_or_default();
                            let (title, detail, icon_name) =
                                summarize_shared_item(&raw_msg.content, &ts);

                            let row = adw::ActionRow::builder()
                                .title(utils::escape(&title))
                                .subtitle(utils::escape(&detail))
                                .activatable(true)
                                .build();
                            row.add_prefix(&gtk::Image::from_icon_name(icon_name));

                            let unpin_button = gtk::Button::with_label(&gettext("Unpin"));
                            unpin_button.add_css_class("flat");
                            unpin_button.add_css_class("pill");
                            unpin_button.set_valign(gtk::Align::Center);
                            unpin_button.connect_clicked(clone!(#[weak] pinned_list, #[weak] toast_overlay, #[weak] row, move |_| {
                                    utils::spawn(clone!(#[weak] pinned_list, #[weak] toast_overlay, #[weak] row, async move {
                                            match tdlib::functions::unpin_chat_message(
                                                chat_id,
                                                msg_id,
                                                client_id,
                                            )
                                            .await
                                            {
                                                Ok(()) => {
                                                    pinned_list.remove(&row);
                                                    toast_overlay.add_toast(utils::toast(
                                                        &gettext("Message unpinned"),
                                                    ));
                                                }
                                                Err(e) => {
                                                    toast_overlay.add_toast(utils::toast(
                                                        &gettext_f(
                                                            "Could not unpin message: {error}",
                                                            &[("error", &e.message)],
                                                        ),
                                                    ));
                                                }
                                            }
                                        }
                                    ));
                                }
                            ));
                            row.add_suffix(&unpin_button);

                            let chat_for_jump = chat.clone();
                            row.connect_activated(clone!(#[weak] obj, #[weak] dialog, move |_| {
                                    let parent_win = obj.transient_for();
                                    dialog.close();
                                    obj.close();
                                    if let Some(win) = parent_win.and_downcast::<ui::Window>() {
                                        if let Some(session_ui) = find_active_session(&win) {
                                            session_ui.select_chat_and_message(
                                                chat_for_jump.id(),
                                                msg_id,
                                            );
                                        }
                                    }
                                }
                            ));

                            pinned_list.append(&row);
                        }
                    }
                    Err(e) => {
                        let row = adw::ActionRow::builder()
                            .title(utils::escape(&gettext("Could not load pinned messages")))
                            .subtitle(utils::escape(&e.message))
                            .sensitive(false)
                            .build();
                        pinned_list.append(&row);
                    }
                }
            }
        ));
    }

    pub(super) fn build_member_admin_button(
        &self,
        row: &adw::ActionRow,
        user_id: i64,
        name: &str,
        actions: MemberActions,
        target: &tdlib::enums::ChatMemberStatus,
    ) -> gtk::MenuButton {
        let button = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .valign(gtk::Align::Center)
            .tooltip_text(gettext("Admin Actions"))
            .build();
        button.add_css_class("flat");

        let popover = gtk::Popover::new();
        let box_ = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(6)
            .margin_end(6)
            .build();
        let name = name.to_string();

        if actions.promote || actions.edit_rights {
            let current_rights = match target {
                tdlib::enums::ChatMemberStatus::Administrator(a) => Some(a.rights.clone()),
                _ => None,
            };
            let rights_button = gtk::Button::with_label(&if actions.edit_rights {
                gettext("Edit Admin Rights…")
            } else {
                gettext("Promote to Admin…")
            });
            rights_button.add_css_class("flat");
            rights_button.set_halign(gtk::Align::Fill);
            let rights_name = name.clone();
            rights_button.connect_clicked(clone!(#[weak(rename_to = obj)] self, #[weak] popover, move |_| {
                popover.popdown();
                obj.show_admin_rights_dialog(user_id, &rights_name, current_rights.clone());
            }));
            box_.append(&rights_button);
        }

        if actions.demote {
            let demote_button = gtk::Button::with_label(&gettext("Demote to Member"));
            demote_button.add_css_class("flat");
            demote_button.set_halign(gtk::Align::Fill);
            let demote_name = name.clone();
            demote_button.connect_clicked(clone!(#[weak(rename_to = obj)] self, #[weak] popover, move |_| {
                popover.popdown();
                obj.confirm_role_change(user_id, &demote_name, true);
            }));
            box_.append(&demote_button);
        }

        if actions.restrict {
            let restrict_button = gtk::Button::with_label(&gettext("Restrict (Read-Only)…"));
            restrict_button.add_css_class("flat");
            restrict_button.set_halign(gtk::Align::Fill);
            let restrict_name = name.clone();
            restrict_button.connect_clicked(clone!(#[weak(rename_to = obj)] self, #[weak] popover, move |_| {
                popover.popdown();
                obj.show_restrict_member_dialog(user_id, &restrict_name);
            }));
            box_.append(&restrict_button);
        }

        if actions.ban {
            let ban_button = gtk::Button::with_label(&gettext("Remove / Ban"));
            ban_button.add_css_class("flat");
            ban_button.add_css_class("error");
            ban_button.set_halign(gtk::Align::Fill);
            let ban_name = name.clone();
            ban_button.connect_clicked(clone!(#[weak(rename_to = obj)] self, #[weak] popover, #[weak] row, move |_| {
                popover.popdown();
                obj.show_ban_member_dialog(user_id, &ban_name, &row);
            }));
            box_.append(&ban_button);
        }

        popover.set_child(Some(&box_));
        button.set_popover(Some(&popover));
        button
    }

    /// Promoting hands out many rights at once, so it asks first; demoting asks too.
    fn confirm_role_change(&self, user_id: i64, name: &str, demote: bool) {
        let (heading, body, label) = if demote {
            (
                gettext("Demote to Member?"),
                gettext_f(
                    "{name} will lose all administrator rights.",
                    &[("name", name)],
                ),
                gettext("_Demote"),
            )
        } else {
            (
                gettext("Promote to Admin?"),
                gettext_f(
                    "{name} will be able to change chat info, delete messages, ban and restrict members, invite users, pin messages and manage topics and video chats.",
                    &[("name", name)],
                ),
                gettext("_Promote"),
            )
        };
        crate::ui::helpers::show_confirm_dialog(
            Some(self),
            &heading,
            &body,
            &label,
            demote,
            clone!(#[weak(rename_to = obj)] self, move || {
                let status = if demote {
                    tdlib::enums::ChatMemberStatus::Member(tdlib::types::ChatMemberStatusMember {
                        member_until_date: 0,
                    })
                } else {
                    administrator_status()
                };
                obj.set_member_status(user_id, status, false, None);
            }),
        );
    }

    /// Chooses which rights a new or existing administrator gets.
    fn show_admin_rights_dialog(
        &self,
        user_id: i64,
        name: &str,
        current: Option<tdlib::types::ChatAdministratorRights>,
    ) {
        let is_channel = matches!(
            self.chat().map(|c| c.chat_type()),
            Some(model::ChatType::Supergroup(ref sg)) if sg.is_channel()
        );
        let editing = current.is_some();
        let base = current.unwrap_or_else(default_new_admin_rights);

        let dialog = adw::Window::builder()
            .title(if editing {
                gettext("Admin Rights")
            } else {
                gettext("Promote to Admin")
            })
            .modal(true)
            .transient_for(self)
            .default_width(400)
            .build();
        let toolbar_view = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();
        let save_button = gtk::Button::builder()
            .label(gettext("_Save"))
            .use_underline(true)
            .build();
        save_button.add_css_class("suggested-action");
        header.pack_end(&save_button);
        toolbar_view.add_top_bar(&header);

        let form = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(8)
            .margin_top(12)
            .margin_bottom(16)
            .margin_start(16)
            .margin_end(16)
            .build();
        let hint = gtk::Label::builder()
            .label(gettext_f(
                "Choose what {name} may do as an administrator.",
                &[("name", name)],
            ))
            .wrap(true)
            .xalign(0.0)
            .build();
        hint.add_css_class("dim-label");
        form.append(&hint);
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .build();
        list.add_css_class("boxed-list");
        let mut switches: Vec<(AdminRight, adw::SwitchRow)> = Vec::new();
        for (right, label) in admin_right_labels(is_channel) {
            let row = adw::SwitchRow::builder()
                .title(label)
                .active(admin_right(&base, right))
                .build();
            list.append(&row);
            switches.push((right, row));
        }
        form.append(&list);
        let scroll = gtk::ScrolledWindow::builder()
            .child(&form)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(560)
            .build();
        toolbar_view.set_content(Some(&scroll));
        dialog.set_content(Some(&toolbar_view));

        save_button.connect_clicked(clone!(#[weak(rename_to = obj)] self, #[weak] dialog, move |_| {
            let mut rights = base.clone();
            for (right, row) in &switches {
                set_admin_right(&mut rights, *right, row.is_active());
            }
            if !any_admin_right(&rights) {
                obj.imp().toast_overlay.add_toast(utils::toast(&gettext(
                    "Choose at least one right, or demote the member instead",
                )));
                return;
            }
            dialog.close();
            let status = tdlib::enums::ChatMemberStatus::Administrator(
                tdlib::types::ChatMemberStatusAdministrator {
                    can_be_edited: true,
                    rights,
                },
            );
            obj.set_member_status(user_id, status, false, None);
        }));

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
    }

    fn show_restrict_member_dialog(&self, user_id: i64, name: &str) {
        let dialog = adw::AlertDialog::new(
            Some(&gettext("Restrict Member?")),
            Some(&gettext_f(
                "{name} will be able to read the chat but not send anything.",
                &[("name", name)],
            )),
        );
        dialog.add_responses(&[
            ("cancel", &gettext("_Cancel")),
            ("restrict", &gettext("_Restrict")),
        ]);
        dialog.set_response_appearance("restrict", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        let labels: Vec<String> = restriction_labels();
        let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
        let duration = gtk::DropDown::from_strings(&label_refs);
        dialog.set_extra_child(Some(&duration));

        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            if dialog.choose_future(&obj).await != "restrict" || crate::ui::app_is_locked() {
                return;
            }
            let now = glib::DateTime::now_utc()
                .ok()
                .and_then(|t| i32::try_from(t.to_unix()).ok())
                .unwrap_or(0);
            let until = restriction_until(now, duration.selected() as usize);
            let status = tdlib::enums::ChatMemberStatus::Restricted(
                tdlib::types::ChatMemberStatusRestricted {
                    is_member: true,
                    restricted_until_date: until,
                    permissions: read_only_permissions(),
                },
            );
            obj.set_member_status(user_id, status, false, None);
        }));
    }

    pub(super) fn show_ban_member_dialog(&self, user_id: i64, name: &str, row: &adw::ActionRow) {
        let dialog = adw::MessageDialog::builder()
            .heading(gettext("Ban Member?"))
            .body(gettext_f(
                "{name} will be removed from the chat and will not be able to rejoin unless unbanned.",
                &[("name", name)],
            ))
            .transient_for(self)
            .build();
        dialog.add_responses(&[
            ("cancel", &gettext("_Cancel")),
            ("ban", &gettext("_Ban")),
        ]);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        dialog.set_response_appearance("ban", adw::ResponseAppearance::Destructive);

        let row_weak = row.downgrade();
        dialog.choose(
            gtk::gio::Cancellable::NONE,
            clone!(#[weak(rename_to = obj)] self, move |response| {
                if response != "ban" {
                    return;
                }
                let status = tdlib::enums::ChatMemberStatus::Banned(
                    tdlib::types::ChatMemberStatusBanned {
                        banned_until_date: 0,
                    },
                );
                obj.set_member_status(user_id, status, true, row_weak.upgrade());
            }),
        );
    }

    pub(super) fn set_member_status(
        &self,
        user_id: i64,
        status: tdlib::enums::ChatMemberStatus,
        remove_row_on_success: bool,
        row: Option<adw::ActionRow>,
    ) {
        let Some(chat) = self.chat().cloned() else {
            return;
        };
        let chat_id = chat.id();
        let client_id = chat.session_().client_().id();
        let member_id = tdlib::enums::MessageSender::User(tdlib::types::MessageSenderUser {
            user_id,
        });

        utils::spawn(clone!(#[weak(rename_to = obj)] self, #[weak] chat, async move {
            match tdlib::functions::set_chat_member_status(chat_id, member_id, status, client_id)
                .await
            {
                Ok(()) => {
                    chat.invalidate_administrators();
                    chat.refresh_administrators();
                    if remove_row_on_success {
                        if let Some(row) = row {
                            obj.imp().members_list.remove(&row);
                        }
                    }
                    // Roles changed: list the members again so the menus match.
                    obj.reload_members();
                    obj.imp()
                        .toast_overlay
                        .add_toast(utils::toast(&gettext("Member updated")));
                }
                Err(e) => {
                    obj.imp().toast_overlay.add_toast(utils::toast(&gettext_f(
                        "Could not update member: {error}",
                        &[("error", &e.message)],
                    )));
                }
            }
        }));
    }

    /// The current user's own rank in this group or channel.
    pub(super) fn own_member_status(&self) -> Option<tdlib::enums::ChatMemberStatus> {
        match self.chat()?.chat_type() {
            model::ChatType::BasicGroup(data) => Some(data.status().0),
            model::ChatType::Supergroup(data) => Some(data.status().0),
            _ => None,
        }
    }

    /// Lists banned or restricted members (supergroups) so they can be unbanned or released.
    pub(super) fn show_blocked_members_dialog(&self) {
        let Some(chat) = self.chat().cloned() else {
            return;
        };
        let model::ChatType::Supergroup(supergroup) = chat.chat_type() else {
            return;
        };
        let supergroup_id = supergroup.id();
        let client_id = chat.session_().client_().id();

        let dialog = adw::Window::builder()
            .title(gettext("Banned and Restricted"))
            .modal(true)
            .transient_for(self)
            .default_width(420)
            .default_height(520)
            .build();
        let toast_overlay = adw::ToastOverlay::new();
        let toolbar_view = adw::ToolbarView::new();
        toolbar_view.add_top_bar(&adw::HeaderBar::new());

        let content = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(8)
            .margin_top(12)
            .margin_bottom(16)
            .margin_start(16)
            .margin_end(16)
            .build();
        let kind_row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .halign(gtk::Align::Center)
            .build();
        kind_row.add_css_class("linked");
        let banned_toggle = gtk::ToggleButton::with_label(&gettext("Banned"));
        let restricted_toggle = gtk::ToggleButton::with_label(&gettext("Restricted"));
        restricted_toggle.set_group(Some(&banned_toggle));
        banned_toggle.set_active(true);
        kind_row.append(&banned_toggle);
        kind_row.append(&restricted_toggle);
        content.append(&kind_row);

        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .build();
        list.add_css_class("boxed-list");
        let more_button = gtk::Button::with_label(&gettext("Show More"));
        more_button.add_css_class("pill");
        more_button.set_halign(gtk::Align::Center);
        more_button.set_visible(false);
        let scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .build();
        let list_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
        list_box.append(&list);
        list_box.append(&more_button);
        scroll.set_child(Some(&list_box));
        content.append(&scroll);
        toolbar_view.set_content(Some(&content));
        toast_overlay.set_child(Some(&toolbar_view));
        dialog.set_content(Some(&toast_overlay));

        // (offset of the next page, generation to drop outdated answers)
        let state = Rc::new(Cell::new((0i32, 0u64)));
        let load: Rc<dyn Fn(bool)> = Rc::new(clone!(#[weak(rename_to = obj)] self, #[weak] list, #[weak] more_button, #[weak] toast_overlay, #[weak] restricted_toggle, #[strong] state, move |reset: bool| {
                let (mut offset, mut seq) = state.get();
                if reset {
                    offset = 0;
                    seq = seq.wrapping_add(1);
                    state.set((offset, seq));
                }
                let restricted = restricted_toggle.is_active();
                let filter = if restricted {
                    tdlib::enums::SupergroupMembersFilter::Restricted(
                        tdlib::types::SupergroupMembersFilterRestricted { query: String::new() },
                    )
                } else {
                    tdlib::enums::SupergroupMembersFilter::Banned(
                        tdlib::types::SupergroupMembersFilterBanned { query: String::new() },
                    )
                };
                let state = state.clone();
                utils::spawn(clone!(#[weak] obj, #[weak] list, #[weak] more_button, #[weak] toast_overlay, async move {
                    let result = tdlib::functions::get_supergroup_members(
                        supergroup_id,
                        Some(filter),
                        offset,
                        MEMBER_PAGE,
                        client_id,
                    )
                    .await;
                    if state.get().1 != seq {
                        return;
                    }
                    if offset == 0 {
                        while let Some(child) = list.first_child() {
                            list.remove(&child);
                        }
                    }
                    let members = match result {
                        Ok(tdlib::enums::ChatMembers::ChatMembers(m)) => m.members,
                        Err(e) => {
                            toast_overlay.add_toast(utils::toast(&e.message));
                            return;
                        }
                    };
                    let fetched = members.len() as i32;
                    state.set((offset + fetched, seq));
                    more_button.set_visible(fetched >= MEMBER_PAGE);
                    if offset == 0 && members.is_empty() {
                        let empty = adw::ActionRow::builder()
                            .title(if restricted {
                                gettext("No restricted members")
                            } else {
                                gettext("No banned members")
                            })
                            .sensitive(false)
                            .build();
                        list.append(&empty);
                        return;
                    }
                    let session = obj.chat().map(|c| c.session_());
                    for member in members {
                        let tdlib::enums::MessageSender::User(u) = &member.member_id else {
                            continue;
                        };
                        let name = session
                            .as_ref()
                            .and_then(|s| s.try_user(u.user_id))
                            .map(|user| strings::user_display_name(&user, true))
                            .unwrap_or_else(|| u.user_id.to_string());
                        let detail = blocked_member_detail(&member.status);
                        let row = adw::ActionRow::builder()
                            .title(utils::escape(&name))
                            .subtitle(utils::escape(&detail))
                            .build();
                        let release = gtk::Button::builder()
                            .label(if restricted {
                                gettext("Lift Restrictions")
                            } else {
                                gettext("Unban")
                            })
                            .valign(gtk::Align::Center)
                            .build();
                        release.add_css_class("flat");
                        let status = released_status(&member.status);
                        let user_id = u.user_id;
                        release.connect_clicked(clone!(#[weak] obj, #[weak] row, #[weak] list, move |button| {
                            button.set_sensitive(false);
                            let Some(chat) = obj.chat().cloned() else { return; };
                            let status = status.clone();
                            utils::spawn(clone!(#[weak] obj, #[weak] row, #[weak] list, #[weak] button, async move {
                                let member_id = tdlib::enums::MessageSender::User(
                                    tdlib::types::MessageSenderUser { user_id },
                                );
                                match tdlib::functions::set_chat_member_status(
                                    chat.id(),
                                    member_id,
                                    status,
                                    chat.session_().client_().id(),
                                )
                                .await
                                {
                                    Ok(()) => {
                                        list.remove(&row);
                                        obj.reload_members();
                                    }
                                    Err(e) => {
                                        button.set_sensitive(true);
                                        obj.imp().toast_overlay.add_toast(utils::toast(&e.message));
                                    }
                                }
                            }));
                        }));
                        row.add_suffix(&release);
                        list.append(&row);
                    }
                }));
            }
        ));
        let load_toggle = load.clone();
        restricted_toggle.connect_toggled(move |_| load_toggle(true));
        let load_more = load.clone();
        more_button.connect_clicked(move |_| load_more(false));
        load(true);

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
    }
}

const MEMBER_PAGE: i32 = 40;

/// The administrator rights the dialog lets the user toggle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AdminRight {
    ChangeInfo,
    PostMessages,
    EditMessages,
    DeleteMessages,
    RestrictMembers,
    InviteUsers,
    PinMessages,
    ManageTopics,
    ManageVideoChats,
    PromoteMembers,
    Anonymous,
}

fn admin_right_labels(is_channel: bool) -> Vec<(AdminRight, String)> {
    use AdminRight::*;
    let mut rows = vec![(ChangeInfo, gettext("Change Chat Info"))];
    if is_channel {
        rows.push((PostMessages, gettext("Post Messages")));
        rows.push((EditMessages, gettext("Edit Messages of Others")));
    }
    rows.push((DeleteMessages, gettext("Delete Messages")));
    rows.push((RestrictMembers, gettext("Ban and Restrict Members")));
    rows.push((InviteUsers, gettext("Invite Users")));
    if !is_channel {
        rows.push((PinMessages, gettext("Pin Messages")));
        rows.push((ManageTopics, gettext("Manage Topics")));
    }
    rows.push((ManageVideoChats, gettext("Manage Video Chats")));
    rows.push((PromoteMembers, gettext("Add New Admins")));
    rows.push((Anonymous, gettext("Remain Anonymous")));
    rows
}

pub(super) fn admin_right(r: &tdlib::types::ChatAdministratorRights, right: AdminRight) -> bool {
    use AdminRight::*;
    match right {
        ChangeInfo => r.can_change_info,
        PostMessages => r.can_post_messages,
        EditMessages => r.can_edit_messages,
        DeleteMessages => r.can_delete_messages,
        RestrictMembers => r.can_restrict_members,
        InviteUsers => r.can_invite_users,
        PinMessages => r.can_pin_messages,
        ManageTopics => r.can_manage_topics,
        ManageVideoChats => r.can_manage_video_chats,
        PromoteMembers => r.can_promote_members,
        Anonymous => r.is_anonymous,
    }
}

pub(super) fn set_admin_right(r: &mut tdlib::types::ChatAdministratorRights, right: AdminRight, on: bool) {
    use AdminRight::*;
    match right {
        ChangeInfo => r.can_change_info = on,
        PostMessages => r.can_post_messages = on,
        EditMessages => r.can_edit_messages = on,
        DeleteMessages => r.can_delete_messages = on,
        RestrictMembers => r.can_restrict_members = on,
        InviteUsers => r.can_invite_users = on,
        PinMessages => r.can_pin_messages = on,
        ManageTopics => r.can_manage_topics = on,
        ManageVideoChats => r.can_manage_video_chats = on,
        PromoteMembers => r.can_promote_members = on,
        Anonymous => r.is_anonymous = on,
    }
    // Any single right implies being allowed to manage the chat.
    r.can_manage_chat = any_admin_right(r);
}

fn any_admin_right(r: &tdlib::types::ChatAdministratorRights) -> bool {
    use AdminRight::*;
    [
        ChangeInfo, PostMessages, EditMessages, DeleteMessages, RestrictMembers, InviteUsers,
        PinMessages, ManageTopics, ManageVideoChats, PromoteMembers,
    ]
    .iter()
    .any(|right| admin_right(r, *right))
}

/// Starting point for a new admin: everyday moderation rights, nothing that hands on power.
fn default_new_admin_rights() -> tdlib::types::ChatAdministratorRights {
    match administrator_status() {
        tdlib::enums::ChatMemberStatus::Administrator(a) => a.rights,
        _ => Default::default(),
    }
}

/// What the current user may do to one member of the chat.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct MemberActions {
    pub(super) promote: bool,
    /// Change the rights of an admin the current user may edit.
    pub(super) edit_rights: bool,
    pub(super) demote: bool,
    pub(super) restrict: bool,
    pub(super) ban: bool,
}

impl MemberActions {
    pub(super) fn any(&self) -> bool {
        self.promote || self.edit_rights || self.demote || self.restrict || self.ban
    }
}

/// Gates the member menu on the current user's own rights and the member's rank.
pub(super) fn member_actions(
    own: &tdlib::enums::ChatMemberStatus,
    target: &tdlib::enums::ChatMemberStatus,
) -> MemberActions {
    use tdlib::enums::ChatMemberStatus as S;
    let (can_promote, can_restrict) = match own {
        S::Creator(_) => (true, true),
        S::Administrator(a) => (a.rights.can_promote_members, a.rights.can_restrict_members),
        _ => (false, false),
    };
    match target {
        // Nobody edits the owner.
        S::Creator(_) => MemberActions::default(),
        // An admin is demoted first; only whoever may edit them can do that.
        S::Administrator(t) => MemberActions {
            edit_rights: can_promote && t.can_be_edited,
            demote: can_promote && t.can_be_edited,
            ..Default::default()
        },
        _ => MemberActions {
            promote: can_promote,
            restrict: can_restrict,
            ban: can_restrict,
            ..Default::default()
        },
    }
}

/// All permissions off: the member can read but not send anything.
pub(super) fn read_only_permissions() -> tdlib::types::ChatPermissions {
    tdlib::types::ChatPermissions::default()
}

/// Asks before every waiting request is answered at once: the list shows only the first ones, and
/// nothing takes the answer back.
async fn confirm_all_join_requests(
    parent: &adw::Window,
    toast_overlay: &adw::ToastOverlay,
    chat_id: i64,
    approve: bool,
    client_id: i32,
) -> bool {
    let waiting = match tdlib::functions::get_chat_join_requests(
        chat_id,
        String::new(),
        String::new(),
        None,
        1,
        client_id,
    )
    .await
    {
        Ok(tdlib::enums::ChatJoinRequests::ChatJoinRequests(requests)) => requests.total_count,
        Err(e) => {
            toast_overlay.add_toast(utils::toast(&gettext_f(
                "Could not process join requests: {error}",
                &[("error", &e.message)],
            )));
            return false;
        }
    };
    if waiting <= 0 {
        toast_overlay.add_toast(utils::toast(&gettext("No pending join requests")));
        return false;
    }

    let num = waiting.to_string();
    let args = [("num", num.as_str())];
    let (heading, body, label, appearance) = if approve {
        (
            gettext("Approve All Requests?"),
            ngettext_f(
                "{num} person will join this chat.",
                "{num} people will join this chat, also those not listed here.",
                waiting as u32,
                &args,
            ),
            gettext("_Approve All"),
            adw::ResponseAppearance::Suggested,
        )
    } else {
        (
            gettext("Decline All Requests?"),
            ngettext_f(
                "{num} person will be turned away.",
                "{num} people will be turned away, also those not listed here.",
                waiting as u32,
                &args,
            ),
            gettext("_Decline All"),
            adw::ResponseAppearance::Destructive,
        )
    };
    let dialog = adw::AlertDialog::new(Some(&heading), Some(&body));
    dialog.add_responses(&[("cancel", &gettext("_Cancel")), ("all", &label)]);
    dialog.set_response_appearance("all", appearance);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    dialog.choose_future(parent).await == "all" && !crate::ui::app_is_locked()
}

type Permission = fn(&mut tdlib::types::ChatPermissions) -> &mut bool;

/// Everything a group can let its members do, by the name of its switch.
fn member_permissions() -> [(String, Permission); 16] {
    [
        (gettext("Send Messages"), |p| &mut p.can_send_basic_messages),
        (gettext("Send Photos"), |p| &mut p.can_send_photos),
        (gettext("Send Videos"), |p| &mut p.can_send_videos),
        (gettext("Send Video Messages"), |p| &mut p.can_send_video_notes),
        (gettext("Send Music"), |p| &mut p.can_send_audios),
        (gettext("Send Voice Notes"), |p| &mut p.can_send_voice_notes),
        (gettext("Send Documents"), |p| &mut p.can_send_documents),
        (gettext("Send Polls"), |p| &mut p.can_send_polls),
        (gettext("Send Stickers, GIFs & Games"), |p| &mut p.can_send_other_messages),
        (gettext("Add Link Previews"), |p| &mut p.can_add_link_previews),
        (gettext("Add Reactions"), |p| &mut p.can_react_to_messages),
        (gettext("Change Own Tag"), |p| &mut p.can_edit_tag),
        (gettext("Invite Users"), |p| &mut p.can_invite_users),
        (gettext("Pin Messages"), |p| &mut p.can_pin_messages),
        (gettext("Change Chat Info"), |p| &mut p.can_change_info),
        (gettext("Create Topics"), |p| &mut p.can_create_topics),
    ]
}

/// `now` with the switches moved since the dialog showed `opened_with`: another administrator
/// may have changed the others meanwhile.
fn with_moved_switches(
    mut now: tdlib::types::ChatPermissions,
    mut opened_with: tdlib::types::ChatPermissions,
    switches: impl Iterator<Item = (bool, Permission)>,
) -> tdlib::types::ChatPermissions {
    for (on, permission) in switches {
        if on != *permission(&mut opened_with) {
            *permission(&mut now) = on;
        }
    }
    now
}

const RESTRICTION_SECONDS: [i32; 5] = [0, 3_600, 86_400, 604_800, 2_592_000];

fn restriction_labels() -> Vec<String> {
    vec![
        gettext("Forever"),
        gettext("1 hour"),
        gettext("1 day"),
        gettext("1 week"),
        gettext("1 month"),
    ]
}

/// `restricted_until_date` for a duration choice; 0 means no end.
pub(super) fn restriction_until(now: i32, choice: usize) -> i32 {
    match RESTRICTION_SECONDS.get(choice) {
        Some(&seconds) if seconds > 0 => now.saturating_add(seconds),
        _ => 0,
    }
}

/// The status that lifts a ban or restriction: back to a member, or out when they were not in.
pub(super) fn released_status(current: &tdlib::enums::ChatMemberStatus) -> tdlib::enums::ChatMemberStatus {
    use tdlib::enums::ChatMemberStatus as S;
    match current {
        S::Restricted(r) if r.is_member => S::Member(tdlib::types::ChatMemberStatusMember {
            member_until_date: 0,
        }),
        _ => S::Left,
    }
}

fn blocked_member_detail(status: &tdlib::enums::ChatMemberStatus) -> String {
    use tdlib::enums::ChatMemberStatus as S;
    let until = match status {
        S::Banned(b) => b.banned_until_date,
        S::Restricted(r) => r.restricted_until_date,
        _ => 0,
    };
    if until == 0 {
        return gettext("Permanently");
    }
    glib::DateTime::from_unix_utc(until.into())
        .and_then(|t| t.to_local())
        .and_then(|t| t.format("%Y-%m-%d %H:%M"))
        .map(|t| gettext_f("Until {date}", &[("date", t.as_str())]))
        .unwrap_or_else(|_| gettext("Temporarily"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tdlib::enums::ChatMemberStatus as S;
    use tdlib::types as T;

    fn admin(can_promote: bool, can_restrict: bool, can_be_edited: bool) -> S {
        S::Administrator(T::ChatMemberStatusAdministrator {
            can_be_edited,
            rights: T::ChatAdministratorRights {
                can_promote_members: can_promote,
                can_restrict_members: can_restrict,
                ..Default::default()
            },
        })
    }

    fn member() -> S {
        S::Member(T::ChatMemberStatusMember::default())
    }

    #[test]
    fn saving_permissions_keeps_what_another_admin_changed() {
        let with = |photos, polls| T::ChatPermissions {
            can_send_photos: photos,
            can_send_polls: polls,
            ..Default::default()
        };
        // Opened with both on; polls were switched off here, photos elsewhere.
        let switches: [(bool, Permission); 2] =
            [(true, |p| &mut p.can_send_photos), (false, |p| &mut p.can_send_polls)];
        let saved = with_moved_switches(with(false, true), with(true, true), switches.into_iter());
        assert_eq!(saved, with(false, false));
    }

    #[test]
    fn every_permission_has_its_own_switch() {
        // Named one by one, so that a permission Telegram adds later stops this from compiling.
        let all = T::ChatPermissions {
            can_send_basic_messages: true,
            can_send_audios: true,
            can_send_documents: true,
            can_send_photos: true,
            can_send_videos: true,
            can_send_video_notes: true,
            can_send_voice_notes: true,
            can_send_polls: true,
            can_send_other_messages: true,
            can_add_link_previews: true,
            can_react_to_messages: true,
            can_edit_tag: true,
            can_change_info: true,
            can_invite_users: true,
            can_pin_messages: true,
            can_create_topics: true,
        };
        let mut permissions = T::ChatPermissions::default();
        for (title, permission) in member_permissions() {
            assert!(!*permission(&mut permissions), "{title} shares its permission");
            *permission(&mut permissions) = true;
        }
        assert_eq!(permissions, all);
    }

    #[test]
    fn actions_follow_own_rights() {
        let own_creator = S::Creator(T::ChatMemberStatusCreator::default());
        let all = member_actions(&own_creator, &member());
        assert!(all.promote && all.restrict && all.ban && !all.demote);

        // An admin without the promote right cannot promote, one without restrict cannot ban.
        let a = member_actions(&admin(false, true, false), &member());
        assert!(!a.promote && a.restrict && a.ban);
        let b = member_actions(&admin(true, false, false), &member());
        assert!(b.promote && !b.restrict && !b.ban);
        assert!(!member_actions(&member(), &member()).any());
    }

    #[test]
    fn admins_and_owner_are_protected() {
        let own = admin(true, true, true);
        let owner = S::Creator(T::ChatMemberStatusCreator::default());
        assert!(!member_actions(&own, &owner).any());
        // Another admin: only demotion, and only when the current user may edit them.
        let editable = member_actions(&own, &admin(false, false, true));
        assert_eq!(
            editable,
            MemberActions { edit_rights: true, demote: true, ..Default::default() }
        );
        assert!(!member_actions(&own, &admin(false, false, false)).any());
    }

    #[test]
    fn read_only_clears_every_send_permission() {
        let p = read_only_permissions();
        assert!(!p.can_send_basic_messages && !p.can_send_audios && !p.can_send_documents);
        assert!(!p.can_send_photos && !p.can_send_videos && !p.can_send_video_notes);
        assert!(!p.can_send_voice_notes && !p.can_send_polls && !p.can_send_other_messages);
        assert!(!p.can_add_link_previews && !p.can_pin_messages && !p.can_invite_users);
    }

    #[test]
    fn restriction_duration_and_release() {
        assert_eq!(restriction_until(1000, 0), 0);
        assert_eq!(restriction_until(1000, 2), 1000 + 86_400);
        assert_eq!(restriction_until(1000, 99), 0);
        let restricted_in = S::Restricted(T::ChatMemberStatusRestricted {
            is_member: true,
            restricted_until_date: 0,
            permissions: Default::default(),
        });
        assert!(matches!(released_status(&restricted_in), S::Member(_)));
        let banned = S::Banned(T::ChatMemberStatusBanned::default());
        assert!(matches!(released_status(&banned), S::Left));
    }

    #[test]
    fn admin_right_toggles_round_trip() {
        let mut r = tdlib::types::ChatAdministratorRights::default();
        assert!(!any_admin_right(&r));
        set_admin_right(&mut r, AdminRight::DeleteMessages, true);
        assert!(admin_right(&r, AdminRight::DeleteMessages));
        assert!(r.can_manage_chat);
        set_admin_right(&mut r, AdminRight::DeleteMessages, false);
        assert!(!any_admin_right(&r) && !r.can_manage_chat);
        // Anonymity alone is not a right to do anything.
        set_admin_right(&mut r, AdminRight::Anonymous, true);
        assert!(!any_admin_right(&r));
    }

    #[test]
    fn auto_delete_presets() {
        assert_eq!(auto_delete_preset_index(0), Some(0));
        assert_eq!(auto_delete_preset_index(604_800), Some(2));
        assert_eq!(auto_delete_preset_index(12_345), None);
    }
}

#[cfg(feature = "qa")]
pub(crate) fn build_group_management_sandbox_window(parent: Option<&gtk::Window>) -> adw::Window {
    let window = adw::Window::builder()
        .title(gettext("Group Management — QA Sandbox"))
        .default_width(560)
        .default_height(760)
        .build();
    if let Some(parent) = parent {
        window.set_transient_for(Some(parent));
    }

    let toast_overlay = adw::ToastOverlay::new();
    let toolbar_view = adw::ToolbarView::new();
    toolbar_view.add_top_bar(&adw::HeaderBar::new());

    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(14)
        .margin_top(12)
        .margin_bottom(16)
        .margin_start(12)
        .margin_end(12)
        .build();

    // Slow mode
    let slow_group = adw::PreferencesGroup::builder()
        .title(utils::escape(&gettext("Slow Mode")))
        .build();
    let slow_model = gtk::StringList::new(&[
        &gettext("Off"),
        &gettext("10 seconds"),
        &gettext("30 seconds"),
        &gettext("1 minute"),
        &gettext("5 minutes"),
        &gettext("15 minutes"),
        &gettext("1 hour"),
    ]);
    let slow_row = adw::ComboRow::builder()
        .title(gettext("Slow Mode"))
        .subtitle(gettext("Minimum delay between messages from each member"))
        .model(&slow_model)
        .selected(2)
        .build();
    slow_row.connect_notify_local(
        Some("selected"),
        clone!(#[weak] toast_overlay, #[weak] slow_row, move |_, _| {
            let seconds = SLOW_MODE_SECONDS
                .get(slow_row.selected() as usize)
                .copied()
                .unwrap_or(0);
            toast_overlay.add_toast(utils::toast(&gettext_f(
                "Demo: slow mode set to {seconds}s",
                &[("seconds", &seconds.to_string())],
            )));
        }),
    );
    slow_group.add(&slow_row);
    content.append(&slow_group);

    // Member permissions
    let permissions_group = adw::PreferencesGroup::builder()
        .title(utils::escape(&gettext("Member Permissions")))
        .description(gettext("Demo toggles — the live dialog edits all permissions"))
        .build();
    for (title, active) in [
        (gettext("Send Messages"), true),
        (gettext("Send Photos"), true),
        (gettext("Send Videos"), true),
        (gettext("Send Polls"), false),
        (gettext("Invite Users"), true),
        (gettext("Pin Messages"), false),
    ] {
        let row = adw::SwitchRow::builder().title(title).active(active).build();
        permissions_group.add(&row);
    }
    content.append(&permissions_group);

    // Invite links + QR
    let invites_group = adw::PreferencesGroup::builder()
        .title(utils::escape(&gettext("Invite Links & QR")))
        .build();
    let invites_list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .build();
    invites_list.add_css_class("boxed-list");
    for (title, url, meta) in [
        (
            gettext("Primary Invite Link"),
            "https://t.me/+AbCdEfGhIjKlMnOp",
            gettext("128 members joined"),
        ),
        (
            gettext("Event — November Meetup"),
            "https://t.me/+QrStUvWxYz012345",
            gettext("12 members joined · requires approval"),
        ),
    ] {
        let row = adw::ActionRow::builder()
            .title(utils::escape(&title))
            .subtitle(utils::escape(&format!("{url} · {meta}")))
            .build();
        row.set_subtitle_lines(2);

        let copy_button = icon_only_button("edit-copy-symbolic", &gettext("Copy Link"));
        let url_copy = url.to_string();
        copy_button.connect_clicked(clone!(#[weak] toast_overlay, move |button| {
            button.clipboard().set_text(&url_copy);
            toast_overlay.add_toast(utils::toast(&gettext("Copied invite link")));
        }));
        row.add_suffix(&copy_button);

        let qr_button = icon_only_button("view-grid-symbolic", &gettext("QR Code"));
        let url_qr = url.to_string();
        qr_button.connect_clicked(clone!(#[weak] window, #[weak] toast_overlay, move |_| {
            show_demo_qr_dialog(window.upcast_ref(), &url_qr, &toast_overlay);
        }));
        row.add_suffix(&qr_button);
        invites_list.append(&row);
    }
    invites_group.add(&invites_list);
    content.append(&invites_group);

    // Pending join requests
    let bulk_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .halign(gtk::Align::End)
        .build();
    let approve_all_content = adw::ButtonContent::builder()
        .icon_name("object-select-symbolic")
        .label(gettext("Approve All"))
        .build();
    let approve_all_button = gtk::Button::builder().child(&approve_all_content).build();
    approve_all_button.add_css_class("suggested-action");
    approve_all_button.add_css_class("pill");
    let decline_all_content = adw::ButtonContent::builder()
        .icon_name("window-close-symbolic")
        .label(gettext("Decline All"))
        .build();
    let decline_all_button = gtk::Button::builder().child(&decline_all_content).build();
    decline_all_button.add_css_class("destructive-action");
    decline_all_button.add_css_class("pill");
    bulk_box.append(&approve_all_button);
    bulk_box.append(&decline_all_button);
    content.append(&bulk_box);

    let join_group = adw::PreferencesGroup::builder()
        .title(utils::escape(&gettext("Pending Join Requests")))
        .build();
    let join_list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .build();
    join_list.add_css_class("boxed-list");
    for (name, bio) in [
        ("Ada Lovelace", "Excited to discuss the release plan"),
        ("Grace Hopper", "Compiler nerd, here for the meetup"),
        ("Alan Turing", "Can help with QA automation"),
    ] {
        let row = adw::ActionRow::builder()
            .title(utils::escape(name))
            .subtitle(utils::escape(bio))
            .build();
        row.set_subtitle_lines(2);
        for (label, approve) in [(gettext("Approve"), true), (gettext("Decline"), false)] {
            let button = gtk::Button::with_label(&label);
            button.add_css_class("pill");
            if approve {
                button.add_css_class("suggested-action");
            } else {
                button.add_css_class("destructive-action");
            }
            button.set_valign(gtk::Align::Center);
            button.connect_clicked(clone!(#[weak] join_list, #[weak] toast_overlay, #[weak] row, move |_| {
                    join_list.remove(&row);
                    toast_overlay.add_toast(utils::toast(&if approve {
                        gettext("Demo: join request approved")
                    } else {
                        gettext("Demo: join request declined")
                    }));
                }
            ));
            row.add_suffix(&button);
        }
        join_list.append(&row);
    }
    join_group.add(&join_list);
    content.append(&join_group);

    for (button, approve) in [(&approve_all_button, true), (&decline_all_button, false)] {
        button.connect_clicked(clone!(#[weak] join_list, #[weak] toast_overlay, move |_| {
            while let Some(child) = join_list.first_child() {
                if let Some(row) = child.downcast_ref::<gtk::ListBoxRow>() {
                    join_list.remove(row);
                } else {
                    break;
                }
            }
            toast_overlay.add_toast(utils::toast(&if approve {
                gettext("Demo: all join requests approved")
            } else {
                gettext("Demo: all join requests declined")
            }));
        }));
    }

    // Pinned messages
    let pinned_group = adw::PreferencesGroup::builder()
        .title(utils::escape(&gettext("Pinned Messages")))
        .build();
    let pinned_list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .build();
    pinned_list.add_css_class("boxed-list");
    for title in [
        gettext("Release checklist — v0.8.0"),
        gettext("Community guidelines (please read)"),
    ] {
        let row = adw::ActionRow::builder()
            .title(utils::escape(&title))
            .subtitle(utils::escape(&gettext("Pinned by an admin")))
            .activatable(true)
            .build();
        row.add_prefix(&gtk::Image::from_icon_name("mail-attachment-symbolic"));
        let unpin_button = gtk::Button::with_label(&gettext("Unpin"));
        unpin_button.add_css_class("flat");
        unpin_button.add_css_class("pill");
        unpin_button.set_valign(gtk::Align::Center);
        unpin_button.connect_clicked(clone!(#[weak] pinned_list, #[weak] toast_overlay, #[weak] row, move |_| {
                pinned_list.remove(&row);
                toast_overlay.add_toast(utils::toast(&gettext("Demo: message unpinned")));
            }
        ));
        row.add_suffix(&unpin_button);
        pinned_list.append(&row);
    }
    pinned_group.add(&pinned_list);
    content.append(&pinned_group);

    let scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&content)
        .build();
    toolbar_view.set_content(Some(&scrolled));
    toast_overlay.set_child(Some(&toolbar_view));
    window.set_content(Some(&toast_overlay));

    let key_controller = gtk::EventControllerKey::new();
    key_controller.connect_key_pressed(clone!(#[weak] window, #[upgrade_or] glib::Propagation::Proceed,
        move |_, key, _, _| {
            if key == gdk::Key::Escape {
                window.close();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        }
    ));
    window.add_controller(key_controller);
    window.present();
    window
}

impl ChatInfoWindow {
    #[cfg(feature = "qa")]
    pub(crate) fn build_group_management_sandbox_window(parent: Option<&gtk::Window>) -> adw::Window {
        build_group_management_sandbox_window(parent)
    }
}
