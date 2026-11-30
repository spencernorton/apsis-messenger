use super::*;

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
        title_row.connect_activated(clone!(@weak self as obj => move |_| {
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
        description_row.connect_activated(clone!(@weak self as obj => move |_| {
            obj.show_edit_chat_text_dialog(false, description_for_dialog.clone());
        }));
        imp.info_list.append(&description_row);

        let auto_delete_model = gtk::StringList::new(&[
            "Off",
            "1 Day (86400s)",
            "1 Week (604800s)",
            "1 Month (2592000s)",
            "1 Year (31536000s)",
        ]);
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
        add_member_row.connect_activated(clone!(@weak self as obj => move |_| {
            obj.show_add_member_dialog();
        }));
        imp.info_list.append(&add_member_row);
    }

    pub(super) fn wire_auto_delete_row(&self, combo: &adw::ComboRow, chat: &model::Chat) {
        const AUTO_DELETE_SECONDS: [i32; 5] = [0, 86_400, 604_800, 2_592_000, 31_536_000];
        let chat_id = chat.id();
        let client_id = chat.session_().client_().id();
        let applying = Rc::new(Cell::new(false));

        combo.connect_notify_local(
            Some("selected"),
            clone!(@weak self as obj, @weak combo, @strong applying => move |_, _| {
                if applying.get() {
                    return;
                }
                let Some(&seconds) = AUTO_DELETE_SECONDS.get(combo.selected() as usize) else {
                    return;
                };
                utils::spawn(clone!(@weak obj => async move {
                    match tdlib::functions::set_chat_message_auto_delete_time(
                        chat_id,
                        seconds,
                        client_id,
                    )
                    .await
                    {
                        Ok(()) => {
                            obj.imp()
                                .toast_overlay
                                .add_toast(adw::Toast::new(&gettext("Auto-delete timer updated")));
                        }
                        Err(e) => {
                            obj.imp().toast_overlay.add_toast(adw::Toast::new(
                                &gettext_f(
                                    "Could not set auto-delete timer: {error}",
                                    &[("error", &e.message)],
                                ),
                            ));
                        }
                    }
                }));
            }),
        );

        utils::spawn(clone!(@weak combo, @strong applying => async move {
            if let Ok(tdlib::enums::Chat::Chat(current)) =
                tdlib::functions::get_chat(chat_id, client_id).await
            {
                let index = AUTO_DELETE_SECONDS
                    .iter()
                    .position(|&value| value == current.message_auto_delete_time)
                    .unwrap_or(0) as u32;
                applying.set(true);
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
            .title(if is_title {
                gettext("Title")
            } else {
                gettext("Description")
            })
            .text(current)
            .build();
        list.append(&entry_row);
        form.append(&list);
        toolbar_view.set_content(Some(&form));
        dialog.set_content(Some(&toolbar_view));

        save_button.connect_clicked(clone!(
            @weak self as obj,
            @weak dialog,
            @weak entry_row => move |_| {
                let value = entry_row.text().trim().to_string();
                if is_title && value.is_empty() {
                    obj.imp()
                        .toast_overlay
                        .add_toast(adw::Toast::new(&gettext("Title cannot be empty")));
                    return;
                }
                dialog.close();
                utils::spawn(clone!(@weak obj => async move {
                    let result = if is_title {
                        tdlib::functions::set_chat_title(chat_id, value, client_id).await
                    } else {
                        tdlib::functions::set_chat_description(chat_id, value, client_id).await
                    };
                    match result {
                        Ok(()) => {
                            obj.imp().toast_overlay.add_toast(adw::Toast::new(&if is_title {
                                gettext("Title updated")
                            } else {
                                gettext("Description updated")
                            }));
                        }
                        Err(e) => {
                            obj.imp().toast_overlay.add_toast(adw::Toast::new(&e.message));
                        }
                    }
                }));
            }
        ));

        let key_ctrl = gtk::EventControllerKey::new();
        key_ctrl.connect_key_pressed(clone!(@weak dialog => @default-return glib::Propagation::Proceed, move |_, key, _, _| {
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

        add_button.connect_clicked(clone!(
            @weak self as obj,
            @weak dialog,
            @weak entry_row => move |_| {
                let input = entry_row.text().trim().to_string();
                if input.is_empty() {
                    obj.imp()
                        .toast_overlay
                        .add_toast(adw::Toast::new(&gettext("Enter a username or user ID")));
                    return;
                }
                dialog.close();
                utils::spawn(clone!(@weak obj => async move {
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
                                    obj.imp().toast_overlay.add_toast(adw::Toast::new(&gettext(
                                        "Their privacy settings don't allow adding them",
                                    )));
                                }
                                Ok(_) => {
                                    obj.imp()
                                        .toast_overlay
                                        .add_toast(adw::Toast::new(&gettext("Member added")));
                                }
                                Err(e) => {
                                    obj.imp().toast_overlay.add_toast(adw::Toast::new(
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
                                .add_toast(adw::Toast::new(&message));
                        }
                    }
                }));
            }
        ));

        let key_ctrl = gtk::EventControllerKey::new();
        key_ctrl.connect_key_pressed(clone!(@weak dialog => @default-return glib::Propagation::Proceed, move |_, key, _, _| {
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
                    topics_row.connect_activated(clone!(@weak self as obj => move |_| {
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
            permissions_row.connect_activated(clone!(@weak self as obj => move |_| {
                obj.show_member_permissions_dialog();
            }));
            imp.info_list.append(&permissions_row);

            let invites_row = adw::ActionRow::builder()
                .title(gettext("Invite Links & QR…"))
                .subtitle(gettext("Create, share and revoke invite links"))
                .activatable(true)
                .build();
            invites_row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
            invites_row.connect_activated(clone!(@weak self as obj => move |_| {
                obj.show_invite_links_dialog();
            }));
            imp.info_list.append(&invites_row);

            let join_row = adw::ActionRow::builder()
                .title(gettext("Pending Join Requests…"))
                .subtitle(gettext("Approve or decline people waiting to join"))
                .activatable(true)
                .build();
            join_row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
            join_row.connect_activated(clone!(@weak self as obj => move |_| {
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
        pinned_row.connect_activated(clone!(@weak self as obj => move |_| {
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

        row.connect_active_notify(clone!(
            @weak self as obj,
            @strong applying => move |switch_row| {
                if applying.get() {
                    return;
                }
                let desired = switch_row.is_active();
                utils::spawn(clone!(
                    @weak obj,
                    @weak switch_row,
                    @strong applying => async move {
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
                                obj.imp().toast_overlay.add_toast(adw::Toast::new(&if desired {
                                    gettext("Topics enabled for this group")
                                } else {
                                    gettext("Topics disabled for this group")
                                }));
                            }
                            Err(e) => {
                                applying.set(true);
                                switch_row.set_active(!desired);
                                applying.set(false);
                                obj.imp().toast_overlay.add_toast(adw::Toast::new(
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
                utils::spawn(clone!(@weak obj => async move {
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
                                        obj.imp().toast_overlay.add_toast(adw::Toast::new(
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
                            obj.imp().toast_overlay.add_toast(adw::Toast::new(&gettext_f(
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
            clone!(@weak self as obj, @weak combo, @strong applying => move |_, _| {
                if applying.get() {
                    return;
                }
                let Some(&seconds) = SLOW_MODE_SECONDS.get(combo.selected() as usize) else {
                    return;
                };
                utils::spawn(clone!(@weak obj => async move {
                    match tdlib::functions::set_chat_slow_mode_delay(chat_id, seconds, client_id)
                        .await
                    {
                        Ok(()) => {
                            obj.imp()
                                .toast_overlay
                                .add_toast(adw::Toast::new(&gettext("Slow mode updated")));
                        }
                        Err(e) => {
                            obj.imp().toast_overlay.add_toast(adw::Toast::new(&gettext_f(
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
        let current = chat.permissions().0.clone();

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
        let basic_row = adw::SwitchRow::builder()
            .title(gettext("Send Messages"))
            .active(current.can_send_basic_messages)
            .build();
        let photos_row = adw::SwitchRow::builder()
            .title(gettext("Send Photos"))
            .active(current.can_send_photos)
            .build();
        let videos_row = adw::SwitchRow::builder()
            .title(gettext("Send Videos"))
            .active(current.can_send_videos)
            .build();
        let documents_row = adw::SwitchRow::builder()
            .title(gettext("Send Documents"))
            .active(current.can_send_documents)
            .build();
        let voice_row = adw::SwitchRow::builder()
            .title(gettext("Send Voice Notes"))
            .active(current.can_send_voice_notes)
            .build();
        let polls_row = adw::SwitchRow::builder()
            .title(gettext("Send Polls"))
            .active(current.can_send_polls)
            .build();
        let other_row = adw::SwitchRow::builder()
            .title(gettext("Send Stickers, GIFs & Games"))
            .active(current.can_send_other_messages)
            .build();
        let previews_row = adw::SwitchRow::builder()
            .title(gettext("Add Link Previews"))
            .active(current.can_add_link_previews)
            .build();
        let invite_row = adw::SwitchRow::builder()
            .title(gettext("Invite Users"))
            .active(current.can_invite_users)
            .build();
        let pin_row = adw::SwitchRow::builder()
            .title(gettext("Pin Messages"))
            .active(current.can_pin_messages)
            .build();
        let info_row = adw::SwitchRow::builder()
            .title(gettext("Change Chat Info"))
            .active(current.can_change_info)
            .build();
        let topics_row = adw::SwitchRow::builder()
            .title(gettext("Create Topics"))
            .active(current.can_create_topics)
            .build();

        group.add(&basic_row);
        group.add(&photos_row);
        group.add(&videos_row);
        group.add(&documents_row);
        group.add(&voice_row);
        group.add(&polls_row);
        group.add(&other_row);
        group.add(&previews_row);
        group.add(&invite_row);
        group.add(&pin_row);
        group.add(&info_row);
        group.add(&topics_row);
        content.append(&group);

        let scrolled = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&content)
            .build();
        toolbar_view.set_content(Some(&scrolled));
        toast_overlay.set_child(Some(&toolbar_view));
        dialog.set_content(Some(&toast_overlay));

        save_button.connect_clicked(clone!(
            @weak self as obj,
            @weak dialog,
            @weak basic_row,
            @weak photos_row,
            @weak videos_row,
            @weak documents_row,
            @weak voice_row,
            @weak polls_row,
            @weak other_row,
            @weak previews_row,
            @weak invite_row,
            @weak pin_row,
            @weak info_row,
            @weak topics_row => move |_| {
                let mut permissions = current.clone();
                permissions.can_send_basic_messages = basic_row.is_active();
                permissions.can_send_photos = photos_row.is_active();
                permissions.can_send_videos = videos_row.is_active();
                permissions.can_send_documents = documents_row.is_active();
                permissions.can_send_voice_notes = voice_row.is_active();
                permissions.can_send_polls = polls_row.is_active();
                permissions.can_send_other_messages = other_row.is_active();
                permissions.can_add_link_previews = previews_row.is_active();
                permissions.can_invite_users = invite_row.is_active();
                permissions.can_pin_messages = pin_row.is_active();
                permissions.can_change_info = info_row.is_active();
                permissions.can_create_topics = topics_row.is_active();

                dialog.close();
                utils::spawn(clone!(@weak obj => async move {
                    match tdlib::functions::set_chat_permissions(chat_id, permissions, client_id)
                        .await
                    {
                        Ok(()) => {
                            obj.imp()
                                .toast_overlay
                                .add_toast(adw::Toast::new(&gettext("Permissions updated")));
                        }
                        Err(e) => {
                            obj.imp().toast_overlay.add_toast(adw::Toast::new(&gettext_f(
                                "Could not update permissions: {error}",
                                &[("error", &e.message)],
                            )));
                        }
                    }
                }));
            }
        ));

        let key_controller = gtk::EventControllerKey::new();
        key_controller.connect_key_pressed(clone!(
            @weak dialog => @default-return glib::Propagation::Proceed,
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

        create_button.connect_clicked(clone!(
            @weak self as obj,
            @weak dialog,
            @weak toast_overlay,
            @weak links_list,
            @weak name_row,
            @weak expiry_row,
            @weak limit_row,
            @weak approval_row => move |_| {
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

                utils::spawn(clone!(
                    @weak obj,
                    @weak dialog,
                    @weak toast_overlay,
                    @weak links_list => async move {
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
                                    .add_toast(adw::Toast::new(&gettext("Invite link created")));
                                obj.load_invite_links_into(
                                    links_list.clone(),
                                    chat_id,
                                    me_id,
                                    client_id,
                                    dialog.clone(),
                                );
                            }
                            Err(e) => {
                                toast_overlay.add_toast(adw::Toast::new(&gettext_f(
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
        key_controller.connect_key_pressed(clone!(
            @weak dialog => @default-return glib::Propagation::Proceed,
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
        utils::spawn(clone!(@weak self as obj, @weak list, @weak dialog => async move {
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
        copy_button.connect_clicked(clone!(@weak self as obj => move |button| {
            button.clipboard().set_text(&url_copy);
            obj.imp()
                .toast_overlay
                .add_toast(adw::Toast::new(&gettext("Copied invite link")));
        }));
        row.add_suffix(&copy_button);

        let qr_button = icon_only_button("view-grid-symbolic", &gettext("QR Code"));
        let url_qr = url.clone();
        qr_button.connect_clicked(clone!(@weak self as obj => move |_| {
            obj.show_qr_dialog(&url_qr);
        }));
        row.add_suffix(&qr_button);

        if !link.is_primary {
            let revoke_button = icon_only_button("user-trash-symbolic", &gettext("Revoke Link"));
            revoke_button.add_css_class("error");
            let url_revoke = url.clone();
            let list_weak = list.downgrade();
            revoke_button.connect_clicked(clone!(
                @weak self as obj,
                @weak dialog => move |_| {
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
                        clone!(@weak obj, @weak dialog => move |response| {
                            if response != "revoke" {
                                return;
                            }
                            utils::spawn(clone!(@weak obj, @weak dialog => async move {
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
                                            .add_toast(adw::Toast::new(&gettext("Invite link revoked")));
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
                                        obj.imp().toast_overlay.add_toast(adw::Toast::new(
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
            .icon_name("emblem-ok-symbolic")
            .label(gettext("Approve All"))
            .build();
        let approve_all_button = gtk::Button::builder().child(&approve_all_content).build();
        approve_all_button.add_css_class("suggested-action");
        approve_all_button.add_css_class("pill");
        let decline_all_content = adw::ButtonContent::builder()
            .icon_name("dialog-cancel-symbolic")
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
            button.connect_clicked(clone!(
                @weak self as obj,
                @weak toast_overlay,
                @weak requests_list => move |_| {
                    utils::spawn(clone!(
                        @weak obj,
                        @weak toast_overlay,
                        @weak requests_list => async move {
                            match tdlib::functions::process_chat_join_requests(
                                chat_id,
                                String::new(),
                                approve,
                                client_id,
                            )
                            .await
                            {
                                Ok(()) => {
                                    toast_overlay.add_toast(adw::Toast::new(&if approve {
                                        gettext("All join requests approved")
                                    } else {
                                        gettext("All join requests declined")
                                    }));
                                    obj.load_join_requests_into(
                                        requests_list.clone(),
                                        chat_id,
                                        client_id,
                                        toast_overlay.clone(),
                                    );
                                }
                                Err(e) => {
                                    toast_overlay.add_toast(adw::Toast::new(&gettext_f(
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
        key_controller.connect_key_pressed(clone!(
            @weak dialog => @default-return glib::Propagation::Proceed,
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
        utils::spawn(clone!(@weak list, @strong session, @weak toast_overlay => async move {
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
        key_controller.connect_key_pressed(clone!(
            @weak dialog => @default-return glib::Propagation::Proceed,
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

        utils::spawn(clone!(
            @weak self as obj,
            @weak dialog,
            @weak toast_overlay,
            @weak pinned_list,
            @weak chat => async move {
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
                            unpin_button.connect_clicked(clone!(
                                @weak pinned_list,
                                @weak toast_overlay,
                                @weak row => move |_| {
                                    utils::spawn(clone!(
                                        @weak pinned_list,
                                        @weak toast_overlay,
                                        @weak row => async move {
                                            match tdlib::functions::unpin_chat_message(
                                                chat_id,
                                                msg_id,
                                                client_id,
                                            )
                                            .await
                                            {
                                                Ok(()) => {
                                                    pinned_list.remove(&row);
                                                    toast_overlay.add_toast(adw::Toast::new(
                                                        &gettext("Message unpinned"),
                                                    ));
                                                }
                                                Err(e) => {
                                                    toast_overlay.add_toast(adw::Toast::new(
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
                            row.connect_activated(clone!(
                                @weak obj,
                                @weak dialog => move |_| {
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
        member_is_admin: bool,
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

        let promote_button = gtk::Button::with_label(&if member_is_admin {
            gettext("Demote to Member")
        } else {
            gettext("Promote to Admin")
        });
        promote_button.add_css_class("flat");
        promote_button.set_halign(gtk::Align::Fill);
        promote_button.connect_clicked(clone!(@weak self as obj, @weak popover => move |_| {
            popover.popdown();
            let status = if member_is_admin {
                tdlib::enums::ChatMemberStatus::Member(tdlib::types::ChatMemberStatusMember {
                    member_until_date: 0,
                })
            } else {
                administrator_status()
            };
            obj.set_member_status(user_id, status, false, None);
        }));
        box_.append(&promote_button);

        let restrict_button = gtk::Button::with_label(&gettext("Restrict (Read-Only)"));
        restrict_button.add_css_class("flat");
        restrict_button.set_halign(gtk::Align::Fill);
        restrict_button.connect_clicked(clone!(@weak self as obj, @weak popover => move |_| {
            popover.popdown();
            if let Some(chat) = obj.chat().cloned() {
                let mut permissions = chat.permissions().0.clone();
                permissions.can_send_basic_messages = false;
                permissions.can_pin_messages = false;
                let status = tdlib::enums::ChatMemberStatus::Restricted(
                    tdlib::types::ChatMemberStatusRestricted {
                        is_member: true,
                        restricted_until_date: 0,
                        permissions,
                    },
                );
                obj.set_member_status(user_id, status, false, None);
            }
        }));
        box_.append(&restrict_button);

        let ban_button = gtk::Button::with_label(&gettext("Remove / Ban"));
        ban_button.add_css_class("flat");
        ban_button.add_css_class("error");
        ban_button.set_halign(gtk::Align::Fill);
        ban_button.connect_clicked(clone!(@weak self as obj, @weak popover, @weak row => move |_| {
            popover.popdown();
            obj.show_ban_member_dialog(user_id, &row);
        }));
        box_.append(&ban_button);

        popover.set_child(Some(&box_));
        button.set_popover(Some(&popover));
        button
    }

    pub(super) fn show_ban_member_dialog(&self, user_id: i64, row: &adw::ActionRow) {
        let dialog = adw::MessageDialog::builder()
            .heading(gettext("Ban Member?"))
            .body(gettext(
                "This user will be removed from the chat and will not be able to rejoin unless unbanned.",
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
            clone!(@weak self as obj => move |response| {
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

        utils::spawn(clone!(@weak self as obj, @weak chat => async move {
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
                    obj.imp()
                        .toast_overlay
                        .add_toast(adw::Toast::new(&gettext("Member updated")));
                }
                Err(e) => {
                    obj.imp().toast_overlay.add_toast(adw::Toast::new(&gettext_f(
                        "Could not update member: {error}",
                        &[("error", &e.message)],
                    )));
                }
            }
        }));
    }


}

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
        clone!(@weak toast_overlay, @weak slow_row => move |_, _| {
            let seconds = SLOW_MODE_SECONDS
                .get(slow_row.selected() as usize)
                .copied()
                .unwrap_or(0);
            toast_overlay.add_toast(adw::Toast::new(&gettext_f(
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
        .description(gettext("Demo toggles — the live dialog edits all 12 permissions"))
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
        copy_button.connect_clicked(clone!(@weak toast_overlay => move |button| {
            button.clipboard().set_text(&url_copy);
            toast_overlay.add_toast(adw::Toast::new(&gettext("Copied invite link")));
        }));
        row.add_suffix(&copy_button);

        let qr_button = icon_only_button("view-grid-symbolic", &gettext("QR Code"));
        let url_qr = url.to_string();
        qr_button.connect_clicked(clone!(@weak window, @weak toast_overlay => move |_| {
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
        .icon_name("emblem-ok-symbolic")
        .label(gettext("Approve All"))
        .build();
    let approve_all_button = gtk::Button::builder().child(&approve_all_content).build();
    approve_all_button.add_css_class("suggested-action");
    approve_all_button.add_css_class("pill");
    let decline_all_content = adw::ButtonContent::builder()
        .icon_name("dialog-cancel-symbolic")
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
            button.connect_clicked(clone!(
                @weak join_list,
                @weak toast_overlay,
                @weak row => move |_| {
                    join_list.remove(&row);
                    toast_overlay.add_toast(adw::Toast::new(&if approve {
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
        button.connect_clicked(clone!(@weak join_list, @weak toast_overlay => move |_| {
            while let Some(child) = join_list.first_child() {
                if let Some(row) = child.downcast_ref::<gtk::ListBoxRow>() {
                    join_list.remove(row);
                } else {
                    break;
                }
            }
            toast_overlay.add_toast(adw::Toast::new(&if approve {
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
        unpin_button.connect_clicked(clone!(
            @weak pinned_list,
            @weak toast_overlay,
            @weak row => move |_| {
                pinned_list.remove(&row);
                toast_overlay.add_toast(adw::Toast::new(&gettext("Demo: message unpinned")));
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
    key_controller.connect_key_pressed(clone!(
        @weak window => @default-return glib::Propagation::Proceed,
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
    pub(crate) fn build_group_management_sandbox_window(parent: Option<&gtk::Window>) -> adw::Window {
        build_group_management_sandbox_window(parent)
    }
}
