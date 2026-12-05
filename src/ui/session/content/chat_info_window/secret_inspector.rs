use super::*;

impl ChatInfoWindow {
    pub(super) fn setup_secret_inspector(&self, secret: &model::SecretChat) {
        if self.imp().secret_section_added.replace(true) {
            return;
        }
        let Some(chat) = self.chat().cloned() else {
            return;
        };
        let secret_chat_id = secret.id();
        let chat_id = chat.id();
        let client_id = chat.session_().client_().id();

        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            let Ok(tdlib::enums::SecretChat::SecretChat(data)) =
                tdlib::functions::get_secret_chat(secret_chat_id, client_id).await
            else {
                return;
            };

            // No picture is better than a wrong one: an unreadable hash shows nothing to compare.
            let key_bytes = crate::secret_chat::decode_secret_key_hash(&data.key_hash);
            let grid = key_bytes.as_deref().map(crate::secret_chat::identicon_grid_12x12);
            let state_text = match data.state {
                tdlib::enums::SecretChatState::Pending => gettext("Waiting for partner"),
                tdlib::enums::SecretChatState::Ready => gettext("Ready (E2EE active)"),
                tdlib::enums::SecretChatState::Closed => gettext("Closed"),
            };
            let is_closed = matches!(data.state, tdlib::enums::SecretChatState::Closed);
            let direction_text = if data.is_outbound {
                gettext("You started this secret chat")
            } else {
                gettext("Your partner started this secret chat")
            };

            let content = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(8)
                .margin_top(10)
                .margin_bottom(10)
                .margin_start(12)
                .margin_end(12)
                .build();

            let heading = gtk::Label::builder()
                .label(gettext("🔒 End-to-End Encryption Key"))
                .xalign(0.0)
                .build();
            heading.add_css_class("heading");
            content.append(&heading);

            let hint = gtk::Label::builder()
                .label(if key_bytes.is_some() {
                    gettext(
                        "Compare this picture and the key below with what your partner's app shows, in person or over a channel you trust. If they differ, someone may be reading this chat.",
                    )
                } else {
                    gettext("The encryption key of this chat could not be read, so there is nothing to compare yet.")
                })
                .wrap(true)
                .xalign(0.0)
                .build();
            hint.add_css_class("caption");
            hint.add_css_class("dim-label");
            content.append(&hint);

            let identicon = gtk::DrawingArea::builder()
                .content_width(144)
                .content_height(144)
                .halign(gtk::Align::Center)
                .build();
            identicon.set_visible(grid.is_some());
            let grid = grid.unwrap_or([0u8; 144]);
            identicon.set_draw_func(move |_, cr, width, height| {
                let cell = (width.min(height) as f64) / 12.0;
                if cell <= 0.0 {
                    return;
                }
                for (index, &palette_idx) in grid.iter().enumerate() {
                    let (r, g, b) = crate::secret_chat::IDENTICON_PALETTE[(palette_idx as usize) & 3];
                    let x = (index % 12) as f64 * cell;
                    let y = (index / 12) as f64 * cell;
                    cr.set_source_rgb(r, g, b);
                    cr.rectangle(x, y, cell + 0.5, cell + 0.5);
                    let _ = cr.fill();
                }
            });
            content.append(&identicon);


            let fingerprint = gtk::Label::builder()
                .label(key_bytes.as_deref().map(crate::secret_chat::format_key_fingerprint_hex).unwrap_or_default())
                .visible(key_bytes.is_some())
                .selectable(true)
                .wrap(true)
                .xalign(0.5)
                .build();
            fingerprint.add_css_class("monospace");
            fingerprint.add_css_class("caption");
            content.append(&fingerprint);

            let layer = gtk::Label::builder()
                .label(format!(
                    "{} {} · {} · {}",
                    gettext("Secret Chat Layer"),
                    data.layer,
                    state_text,
                    direction_text
                ))
                .wrap(true)
                .xalign(0.0)
                .build();
            layer.add_css_class("caption");
            layer.add_css_class("dim-label");
            content.append(&layer);

            let row = gtk::ListBoxRow::builder()
                .selectable(false)
                .activatable(false)
                .child(&content)
                .build();
            obj.imp().info_list.append(&row);

            // Secret Chat Self-Destruct Timer selector
            let ttl_labels: Vec<&str> = crate::secret_chat::SECRET_TTL_PRESETS
                .iter()
                .map(|(_, l)| *l)
                .collect();
            let ttl_model = gtk::StringList::new(&ttl_labels);
            let ttl_row = adw::ComboRow::builder()
                .title(gettext("Self-Destruct Timer"))
                .subtitle(gettext("Auto-delete messages after reading"))
                .model(&ttl_model)
                .sensitive(!is_closed)
                .build();
            let syncing_ttl = Rc::new(Cell::new(true));
            if let Ok(tdlib::enums::Chat::Chat(info)) =
                tdlib::functions::get_chat(chat_id, client_id).await
            {
                if let Some(pos) = crate::secret_chat::SECRET_TTL_PRESETS
                    .iter()
                    .position(|(s, _)| *s == info.message_auto_delete_time)
                {
                    ttl_row.set_selected(pos as u32);
                }
            }
            syncing_ttl.set(false);
            let syncing_c = syncing_ttl.clone();
            ttl_row.connect_selected_notify(clone!(#[weak] obj, move |combo| {
                if syncing_c.get() {
                    return;
                }
                let secs = crate::secret_chat::SECRET_TTL_PRESETS
                    .get(combo.selected() as usize)
                    .map(|(s, _)| *s)
                    .unwrap_or(0);
                utils::spawn(clone!(#[weak] obj, async move {
                    match tdlib::functions::set_chat_message_auto_delete_time(chat_id, secs, client_id).await {
                        Ok(()) => {
                            let short = crate::secret_chat::format_ttl_short(secs);
                            obj.imp().toast_overlay.add_toast(adw::Toast::new(&format!("Self-destruct timer: {short}")));
                        }
                        Err(e) => obj.imp().toast_overlay.add_toast(adw::Toast::new(&e.message)),
                    }
                }));
            }));
            obj.imp().info_list.append(&ttl_row);

            if !is_closed {
                let close_btn = gtk::Button::builder()
                    .label(gettext("Close Secret Chat"))
                    .valign(gtk::Align::Center)
                    .build();
                close_btn.add_css_class("destructive-action");
                close_btn.connect_clicked(clone!(#[weak] obj, move |_| {
                    let parent: gtk::Window = obj.clone().upcast();
                    let weak_obj = obj.downgrade();
                    ui::helpers::show_confirm_dialog(
                        Some(&parent),
                        &gettext("Close Secret Chat?"),
                        &gettext("Permanently end this end-to-end encrypted chat session?"),
                        &gettext("Close Secret Chat"),
                        true,
                        move || {
                            if let Some(obj) = weak_obj.upgrade() {
                                utils::spawn(async move {
                                    match tdlib::functions::close_secret_chat(secret_chat_id, client_id).await {
                                        Ok(()) => {
                                            obj.imp().toast_overlay.add_toast(adw::Toast::new(&gettext("Secret chat closed")));
                                            obj.close();
                                        }
                                        Err(e) => obj.imp().toast_overlay.add_toast(adw::Toast::new(&e.message)),
                                    }
                                });
                            }
                        },
                    );
                }));
                let close_row = adw::ActionRow::builder()
                    .title(gettext("Terminate Encrypted Session"))
                    .subtitle(gettext("Revoke E2EE session keys for this chat"))
                    .build();
                close_row.add_suffix(&close_btn);
                obj.imp().info_list.append(&close_row);
            }

            obj.update_info_list_visibility();
        }));
    }


}
