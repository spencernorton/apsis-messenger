use super::*;

impl ChatHistory {
    pub(crate) fn is_selection_mode(&self) -> bool {
        self.imp().selection_mode.get()
    }

    pub(crate) fn is_message_selected(&self, id: i64) -> bool {
        self.imp().selected_message_ids.borrow().contains(&id)
    }

    pub(crate) fn enter_selection_with(&self, initial_ids: &[i64]) {
        let imp = self.imp();
        imp.selection_mode.set(true);
        {
            let mut set = imp.selected_message_ids.borrow_mut();
            for &id in initial_ids {
                if id != 0 {
                    set.insert(id);
                }
            }
        }
        imp.selection_bar_revealer.set_reveal_child(true);
        self.update_selection_toolbar();
        self.sync_visible_message_rows();
    }

    pub(crate) fn exit_selection_mode(&self) {
        let imp = self.imp();
        if !imp.selection_mode.replace(false) && imp.selected_message_ids.borrow().is_empty() {
            return;
        }
        imp.selected_message_ids.borrow_mut().clear();
        imp.selection_bar_revealer.set_reveal_child(false);
        self.sync_visible_message_rows();
    }

    pub(crate) fn toggle_message_selected(&self, id: i64) {
        self.toggle_messages_selected(&[id]);
    }

    pub(crate) fn toggle_messages_selected(&self, ids: &[i64]) {
        if ids.is_empty() {
            return;
        }
        let all_present = {
            let set = self.imp().selected_message_ids.borrow();
            ids.iter().all(|id| set.contains(id))
        };
        self.set_messages_selected(ids, !all_present);
    }

    pub(crate) fn set_messages_selected(&self, ids: &[i64], selected: bool) {
        {
            let mut set = self.imp().selected_message_ids.borrow_mut();
            for &id in ids {
                if id == 0 {
                    continue;
                }
                if selected {
                    set.insert(id);
                } else {
                    set.remove(&id);
                }
            }
        }
        self.update_selection_toolbar();
        self.sync_visible_message_rows();
    }

    pub(super) fn update_selection_toolbar(&self) {
        let imp = self.imp();
        let count = imp.selected_message_ids.borrow().len();
        imp.selection_count_label
            .set_label(&format!("{count} selected"));
        let has_any = count > 0;
        let can_fwd = self.chat().is_some_and(|c| crate::secret_chat::can_forward_from_chat(&c));
        imp.selection_forward_button.set_sensitive(has_any && can_fwd);
        imp.selection_copy_button.set_sensitive(has_any);
        imp.selection_export_md_button.set_sensitive(has_any);
        imp.selection_delete_button.set_sensitive(has_any);
    }

    pub(super) fn sync_visible_message_rows(&self) {
        let mut child_opt = self.imp().list_view.first_child();
        while let Some(list_child) = child_opt {
            if let Some(hist_row) = list_child
                .first_child()
                .and_downcast::<ui::ChatHistoryRow>()
                .or_else(|| list_child.clone().downcast::<ui::ChatHistoryRow>().ok())
            {
                if let Some(msg_row) = hist_row.child().and_downcast::<ui::MessageRow>() {
                    msg_row.sync_selection_ui();
                }
            }
            child_opt = list_child.next_sibling();
        }
    }

    pub(super) fn collect_export_records(&self, selected_only: bool) -> Vec<ai_local::ExportMessageRecord> {
        let Some(model) = self.imp().model.borrow().clone() else {
            return vec![];
        };
        let selected = self.imp().selected_message_ids.borrow().clone();
        let all_msgs = model.all_messages_chronological();
        let mut out = Vec::new();

        for m in all_msgs {
            if selected_only && !selected.contains(&m.id()) {
                continue;
            }
            let sender = strings::message_sender(&m.sender(), true);
            let timestamp = glib::DateTime::from_unix_utc(m.date().into())
                .and_then(|t| t.to_local())
                .and_then(|t| t.format("%Y-%m-%d %H:%M:%S"))
                .map(|s| s.to_string())
                .unwrap_or_default();
            let reply_to_id = match m.reply_to() {
                Some(model::BoxedMessageReplyTo(tdlib::enums::MessageReplyTo::Message(r))) => {
                    Some(r.message_id)
                }
                _ => None,
            };
            use tdlib::enums::MessageContent::*;
            let (media_kind, text) = match m.content().0 {
                MessageText(c) => (None, c.text.text),
                MessageAnimatedEmoji(c) => (None, c.emoji),
                MessagePhoto(c) => (Some("Photo".to_string()), c.caption.text),
                MessageVideo(c) => (Some(format!("Video ({})", c.video.file_name)), c.caption.text),
                MessageDocument(c) => (
                    Some(format!("File ({})", c.document.file_name)),
                    c.caption.text,
                ),
                MessageVoiceNote(c) => {
                    let tr = ai_local::cached_transcript(c.voice_note.voice.id);
                    let body = match (c.caption.text.trim().is_empty(), tr) {
                        (false, Some(t)) => format!("{}\n[Transcript]: {t}", c.caption.text),
                        (true, Some(t)) => format!("[Transcript]: {t}"),
                        _ => c.caption.text,
                    };
                    (Some(format!("Voice Note ({}s)", c.voice_note.duration)), body)
                }
                MessageAudio(c) => (
                    Some(format!("Audio ({} — {})", c.audio.performer, c.audio.title)),
                    c.caption.text,
                ),
                MessageAnimation(c) => (Some("GIF".to_string()), c.caption.text),
                MessageSticker(c) => (Some(format!("Sticker {}", c.sticker.emoji)), String::new()),
                MessagePoll(c) => (Some("Poll".to_string()), c.poll.question.text),
                _ => (None, strings::message_content(&m)),
            };
            let reactions: Vec<String> = m
                .interaction_info()
                .reactions()
                .0
                .into_iter()
                .filter(|r| r.total_count > 0)
                .map(|r| match r.r#type {
                    tdlib::enums::ReactionType::Emoji(e) => format!("{} {}", e.emoji, r.total_count),
                    _ => format!("✦ {}", r.total_count),
                })
                .collect();

            out.push(ai_local::ExportMessageRecord {
                id: m.id(),
                sender,
                timestamp,
                reply_to_id,
                media_kind,
                text,
                reactions,
            });
        }
        out
    }

    pub(super) fn batch_forward_selected(&self) {
        let Some(window) = self.parent_window() else {
            return;
        };
        let Some(chat) = self.chat() else {
            return;
        };
        if !crate::secret_chat::can_forward_from_chat(&chat) {
            utils::show_toast(
                self,
                gettext("Forwarding messages out of an E2EE Secret Chat is blocked"),
            );
            return;
        }
        let mut ids: Vec<i64> = self.imp().selected_message_ids.borrow().iter().copied().collect();
        ids.sort_unstable();
        if ids.is_empty() {
            return;
        }
        self.exit_selection_mode();
        ui::ForwardWindow::new_batch(&window, &chat.session_(), chat.id(), ids).present();
    }

    pub(super) fn batch_copy_selected(&self) {
        let records = self.collect_export_records(true);
        if records.is_empty() {
            return;
        }
        let mut buf = String::new();
        for rec in &records {
            let body = if !rec.text.trim().is_empty() {
                rec.text.trim().to_string()
            } else if let Some(ref k) = rec.media_kind {
                format!("[{k}]")
            } else {
                continue;
            };
            buf.push_str(&format!("[{}] {}: {}\n", rec.timestamp, rec.sender, body));
        }
        self.clipboard().set_text(buf.trim_end());
        let n = records.len();
        self.exit_selection_mode();
        utils::show_toast(self, format!("Copied {n} messages to clipboard"));
    }

    pub(super) fn batch_delete_selected(&self) {
        let Some(window) = self.parent_window() else {
            return;
        };
        let Some(chat) = self.chat() else {
            return;
        };
        let ids: Vec<i64> = self.imp().selected_message_ids.borrow().iter().copied().collect();
        if ids.is_empty() {
            return;
        }
        let n = ids.len();
        let dialog = adw::MessageDialog::builder()
            .heading(format!("Delete {n} Selected Messages?"))
            .body(gettext("Choose whether to delete for everyone (where permitted) or only for yourself."))
            .transient_for(&window)
            .build();
        dialog.add_responses(&[
            ("cancel", &gettext("_Cancel")),
            ("self", &gettext("Delete for _Me")),
            ("all", &gettext("Delete for _Everyone")),
        ]);
        dialog.set_default_response(Some("cancel"));
        dialog.set_response_appearance("all", adw::ResponseAppearance::Destructive);

        let chat_id = chat.id();
        let client_id = chat.session_().client_().id();
        dialog.choose(
            gio::Cancellable::NONE,
            clone!(@weak self as obj => move |resp| {
                if resp == "self" || resp == "all" {
                    let revoke = resp == "all";
                    let to_del = ids.clone();
                    obj.exit_selection_mode();
                    utils::spawn(async move {
                        let _ = tdlib::functions::delete_messages(chat_id, to_del, revoke, client_id).await;
                    });
                }
            }),
        );
    }

    pub(super) async fn export_transcript(&self, as_json: bool, selected_only: bool) {
        let Some(window) = self.parent_window() else {
            return;
        };
        let Some(chat) = self.chat() else {
            return;
        };
        let records = self.collect_export_records(selected_only);
        if records.is_empty() {
            utils::show_toast(self, gettext("No messages to export"));
            return;
        }
        let title = if chat.is_own_chat() {
            gettext("Saved Messages")
        } else {
            chat.title()
        };
        let safe_stem: String = title
            .chars()
            .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
            .take(36)
            .collect();
        let ext = if as_json { "json" } else { "md" };
        let payload = if as_json {
            ai_local::format_json_transcript(&title, chat.id(), &records)
        } else {
            ai_local::format_markdown_transcript(&title, &records)
        };

        let dialog = gtk::FileDialog::builder()
            .title(gettext("Export Chat Transcript"))
            .initial_name(format!("{safe_stem}_transcript.{ext}"))
            .build();

        if crate::secret_chat::is_secret_chat(&chat) {
            let confirm = adw::MessageDialog::new(
                Some(&window),
                Some(&gettext("Export E2EE Secret Chat Transcript?")),
                Some(&gettext(
                    "Exporting writes decrypted Secret Chat messages to a local 0600 file on disk. Continue only if you intend to save a plaintext copy.",
                )),
            );
            confirm.add_response("cancel", &gettext("_Cancel"));
            confirm.add_response("export", &gettext("Export (0600)"));
            confirm.set_response_appearance("export", adw::ResponseAppearance::Destructive);
            confirm.set_default_response(Some("cancel"));
            let choice = confirm.choose_future().await;
            if choice != "export" {
                return;
            }
        }
        if let Ok(dest) = dialog.save_future(Some(&window)).await {
            if let Some(path) = dest.path() {
                let bytes = payload.into_bytes();
                let res = gio::spawn_blocking(move || utils::write_private_file(&path, &bytes))
                    .await
                    .unwrap_or_else(|_| Err("Background write task failed".to_string()));
                match res {
                    Ok(()) => {
                        if selected_only {
                            self.exit_selection_mode();
                        }
                        utils::show_toast(
                            &window,
                            format!("Exported {} messages to .{} (0600)", records.len(), ext),
                        );
                    }
                    Err(e) => utils::show_toast(
                        &window,
                        gettext_f("Export failed: {error}", &[("error", &e)]),
                    ),
                }
            }
        }
    }

    pub(super) fn show_thread_digest_dialog(&self) {
        let Some(window) = self.parent_window() else {
            return;
        };
        let Some(chat) = self.chat() else {
            return;
        };
        let records = self.collect_export_records(false);
        let title = if chat.is_own_chat() {
            gettext("Saved Messages")
        } else {
            chat.title()
        };
        let digest = ai_local::build_local_thread_digest(&title, &records);

        let dialog = adw::Window::builder()
            .title(format!("Thread Digest — {title}"))
            .modal(true)
            .transient_for(&window)
            .default_width(540)
            .default_height(460)
            .build();

        let tv = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();
        let copy_btn = gtk::Button::builder()
            .label(gettext("_Copy Digest"))
            .use_underline(true)
            .build();
        copy_btn.add_css_class("suggested-action");
        let digest_copy = digest.clone();
        copy_btn.connect_clicked(clone!(@weak dialog, @weak window => move |_| {
            dialog.clipboard().set_text(&digest_copy);
            utils::show_toast(&window, gettext("Thread digest copied"));
            dialog.close();
        }));
        header.pack_start(&copy_btn);
        tv.add_top_bar(&header);

        let buf = gtk::TextBuffer::builder().text(&digest).build();
        let text_view = gtk::TextView::builder()
            .buffer(&buf)
            .editable(false)
            .wrap_mode(gtk::WrapMode::WordChar)
            .top_margin(12)
            .bottom_margin(12)
            .left_margin(14)
            .right_margin(14)
            .build();
        let sc = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&text_view)
            .build();
        tv.set_content(Some(&sc));
        dialog.set_content(Some(&tv));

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
    }


}
