use super::*;

/// TDLib's limit of message ids in one `deleteMessages` call.
const DELETE_BATCH: usize = 100;
/// Messages asked for per page when exporting a whole chat.
const EXPORT_PAGE: i32 = 100;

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

    /// Records of the loaded (or the selected) messages whose text may leave the app, and
    /// how many were left out because their chat restricts saving content or they destroy
    /// themselves.
    pub(super) fn collect_export_records(
        &self,
        selected_only: bool,
    ) -> (Vec<ai_local::ExportMessageRecord>, usize) {
        let Some(model) = self.imp().model.borrow().clone() else {
            return (vec![], 0);
        };
        let selected = self.imp().selected_message_ids.borrow().clone();
        let all_msgs = model.all_messages_chronological();
        let mut out = Vec::new();
        let mut withheld = 0;

        for m in all_msgs {
            if selected_only && !selected.contains(&m.id()) {
                continue;
            }
            if !utils::message_text_may_leave_app(&m) {
                withheld += 1;
                continue;
            }
            out.push(export_record(&m));
        }
        (out, withheld)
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
        let (records, withheld) = self.collect_export_records(true);
        if records.is_empty() {
            if withheld > 0 {
                utils::show_toast(self, gettext("This chat does not allow copying its messages"));
            }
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
        let mut ids: Vec<i64> = self.imp().selected_message_ids.borrow().iter().copied().collect();
        if ids.is_empty() {
            return;
        }
        ids.sort_unstable();
        let chat_id = chat.id();
        let client_id = chat.session_().client_().id();
        utils::spawn(clone!(#[weak(rename_to = obj)] self, #[weak] chat, async move {
            // What may be deleted, and for whom, as TDLib says now (it changes with permissions).
            let mut all_for_self = true;
            let mut all_for_everyone = true;
            for &id in &ids {
                match tdlib::functions::get_message_properties(chat_id, id, client_id).await {
                    Ok(tdlib::enums::MessageProperties::MessageProperties(p)) => {
                        all_for_self &= p.can_be_deleted_only_for_self;
                        all_for_everyone &= p.can_be_deleted_for_all_users;
                    }
                    Err(_) => {
                        all_for_self = false;
                        all_for_everyone = false;
                    }
                }
            }
            if obj.chat().as_ref() != Some(&chat) {
                return;
            }
            if !all_for_self && !all_for_everyone {
                utils::show_toast(
                    &obj,
                    gettext("The selected messages cannot all be deleted at once"),
                );
                return;
            }

            let n = ids.len();
            let dialog = adw::MessageDialog::builder()
                .heading(gettext_f(
                    "Delete {count} Selected Messages?",
                    &[("count", &n.to_string())],
                ))
                .body(if all_for_self && all_for_everyone {
                    gettext("Choose whether to delete for everyone or only for yourself.")
                } else if all_for_everyone {
                    gettext("These messages can only be deleted for everyone.")
                } else {
                    gettext("These messages can only be deleted for yourself.")
                })
                .transient_for(&window)
                .build();
            dialog.add_response("cancel", &gettext("_Cancel"));
            if all_for_self {
                dialog.add_response("self", &gettext("Delete for _Me"));
            }
            if all_for_everyone {
                dialog.add_response("all", &gettext("Delete for _Everyone"));
                dialog.set_response_appearance("all", adw::ResponseAppearance::Destructive);
            }
            dialog.set_default_response(Some("cancel"));
            dialog.set_close_response("cancel");

            let resp = dialog.choose_future().await;
            if (resp != "self" && resp != "all") || crate::ui::app_is_locked() {
                return;
            }
            match Self::delete_messages_chunked(chat_id, ids, resp == "all", client_id).await {
                Ok(()) => obj.exit_selection_mode(),
                Err(e) => {
                    // Keep the selection so the deletion can be retried.
                    log::warn!("Error deleting the selected messages: {e:?}");
                    utils::show_toast(
                        &obj,
                        gettext_f("Couldn't delete the messages: {error}", &[("error", &e.message)]),
                    );
                }
            }
        }));
    }

    /// Deletes `ids` in the batches TDLib accepts (at most 100 a call), stopping at the
    /// first error.
    pub(crate) async fn delete_messages_chunked(
        chat_id: i64,
        ids: Vec<i64>,
        revoke: bool,
        client_id: i32,
    ) -> Result<(), tdlib::types::Error> {
        for chunk in ids.chunks(DELETE_BATCH) {
            tdlib::functions::delete_messages(chat_id, chunk.to_vec(), revoke, client_id).await?;
        }
        Ok(())
    }

    pub(super) async fn export_transcript(&self, as_json: bool, selected_only: bool) {
        let Some(window) = self.parent_window() else {
            return;
        };
        let Some(chat) = self.chat() else {
            return;
        };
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

        // A chat that restricts saving content is never written out.
        if chat.has_protected_content() {
            utils::show_toast(self, gettext("This chat does not allow saving its messages"));
            return;
        }
        if selected_only && self.collect_export_records(true).0.is_empty() {
            utils::show_toast(self, gettext("No messages to export"));
            return;
        }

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
            if choice != "export" || crate::ui::app_is_locked() {
                return;
            }
        }
        let Ok(dest) = dialog.save_future(Some(&window)).await else {
            return;
        };
        // The file chooser is a separate window the lock cannot close: someone at the desk
        // must not be able to finish it and get the transcript written.
        if crate::ui::app_is_locked() {
            return;
        }
        let Some(path) = dest.path() else {
            return;
        };

        // A selection is within the loaded messages; a whole chat or topic is paged through
        // from the server, as the window holds only the recent part of it.
        let records = if selected_only {
            self.collect_export_records(true).0
        } else {
            let Some(records) = self.fetch_full_export_records(&chat, &window).await else {
                return;
            };
            records
        };
        if records.is_empty() {
            utils::show_toast(self, gettext("No messages to export"));
            return;
        }
        // Loading a whole chat takes a while: the lock or the chat's protection may have
        // come on meanwhile.
        if crate::ui::app_is_locked() {
            return;
        }
        let protected_now = match tdlib::functions::get_chat(chat.id(), chat.session_().client_().id()).await {
            Ok(tdlib::enums::Chat::Chat(fresh)) => fresh.has_protected_content,
            Err(_) => true,
        };
        if protected_now || chat.has_protected_content() {
            utils::show_toast(self, gettext("This chat does not allow saving its messages"));
            return;
        }
        // The lock may have come on while TDLib answered.
        if crate::ui::app_is_locked() {
            return;
        }
        let payload = if as_json {
            ai_local::format_json_transcript(&title, chat.id(), &records)
        } else {
            ai_local::format_markdown_transcript(&title, &records)
        };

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

    /// Pages through the whole chat (or the open topic), newest to oldest, with a dialog
    /// that shows how far it is and cancels. `None` when cancelled or it failed (told).
    async fn fetch_full_export_records(
        &self,
        chat: &model::Chat,
        window: &gtk::Window,
    ) -> Option<Vec<ai_local::ExportMessageRecord>> {
        let thread_id = self
            .imp()
            .model
            .borrow()
            .as_ref()
            .map_or(0, model::ChatHistoryModel::thread_filter);
        if thread_id == model::PENDING_TOPIC {
            utils::show_toast(self, gettext("No messages to export"));
            return None;
        }
        let (chat_id, client_id) = (chat.id(), chat.session_().client_().id());

        let progress = gtk::Label::new(Some(&gettext_f(
            "Loaded {count} messages",
            &[("count", "0")],
        )));
        let bar = gtk::ProgressBar::new();
        let extra = gtk::Box::new(gtk::Orientation::Vertical, 8);
        extra.append(&progress);
        extra.append(&bar);
        let dialog = adw::MessageDialog::new(
            Some(window),
            Some(&gettext("Exporting the Whole Chat")),
            Some(&gettext("Every message is loaded before it is written, which takes a while in a long chat.")),
        );
        dialog.set_extra_child(Some(&extra));
        dialog.add_response("cancel", &gettext("_Cancel"));
        dialog.set_close_response("cancel");
        let cancelled = std::rc::Rc::new(std::cell::Cell::new(false));
        dialog.connect_response(
            None,
            clone!(#[strong] cancelled, move |_, _| cancelled.set(true)),
        );
        dialog.present();

        let mut newest_first: Vec<ai_local::ExportMessageRecord> = Vec::new();
        let mut from = 0i64;
        let mut stalled = 0u8;
        let failure = loop {
            if cancelled.get() {
                break None;
            }
            let page = if thread_id != 0 {
                tdlib::functions::get_forum_topic_history(
                    chat_id, thread_id as i32, from, 0, EXPORT_PAGE, client_id,
                )
                .await
            } else {
                tdlib::functions::get_chat_history(chat_id, from, 0, EXPORT_PAGE, false, client_id)
                    .await
            };
            // Cancelled while the request was pending: nothing it brought is wanted.
            if cancelled.get() {
                break None;
            }
            let tdlib::enums::Messages::Messages(data) = match page {
                Ok(page) => page,
                Err(e) => break Some(e.message),
            };
            let mut paged = 0usize;
            let mut oldest = from;
            for td_message in data.messages.into_iter().flatten() {
                if from != 0 && td_message.id >= from {
                    continue;
                }
                if oldest == from || td_message.id < oldest {
                    oldest = td_message.id;
                }
                paged += 1;
                let message = chat.upsert_td_message(td_message);
                // Each page is fresh from TDLib: what may not be saved is left out.
                if utils::message_text_may_leave_app(&message) {
                    newest_first.push(export_record(&message));
                }
            }
            if paged == 0 {
                // TDLib may answer a first request with less than there is; ask once more.
                stalled += 1;
                if stalled >= 2 {
                    // Last check before the caller writes the transcript to disk.
                    if cancelled.get() {
                        break None;
                    }
                    dialog.close();
                    newest_first.reverse();
                    return Some(newest_first);
                }
                glib::timeout_future(std::time::Duration::from_millis(400)).await;
                if cancelled.get() {
                    break None;
                }
                continue;
            }
            stalled = 0;
            from = oldest;
            progress.set_label(&gettext_f(
                "Loaded {count} messages",
                &[("count", &newest_first.len().to_string())],
            ));
            bar.pulse();
        };
        dialog.close();
        if let Some(error) = failure {
            utils::show_toast(
                self,
                gettext_f("Export failed: {error}", &[("error", &error)]),
            );
        } else {
            utils::show_toast(self, gettext("Export cancelled"));
        }
        None
    }

    pub(super) fn show_thread_digest_dialog(&self) {
        let Some(window) = self.parent_window() else {
            return;
        };
        let Some(chat) = self.chat() else {
            return;
        };
        let (records, _) = self.collect_export_records(false);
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
        copy_btn.connect_clicked(clone!(#[weak] dialog, #[weak] window, move |_| {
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

/// One message as the transcript exports show it.
fn export_record(m: &model::Message) -> ai_local::ExportMessageRecord {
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
            // Transcripts are kept per account and never for secret chats.
            let chat = m.chat_();
            let tr = if crate::secret_chat::is_secret_chat(&chat) {
                None
            } else {
                ai_local::TranscriptKey::new(
                    chat.session_().client_().id(),
                    &c.voice_note.voice.remote.unique_id,
                    chat.id(),
                    m.id(),
                )
                .and_then(|k| ai_local::cached_transcript(&k))
            };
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
        _ => (None, strings::message_content(m)),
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

    ai_local::ExportMessageRecord {
        id: m.id(),
        sender,
        timestamp,
        reply_to_id,
        media_kind,
        text,
        reactions,
    }
}
