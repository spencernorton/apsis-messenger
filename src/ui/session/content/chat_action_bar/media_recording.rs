use super::*;

/// Removes a main-loop source only while it is still registered. A source whose
/// callback already returned `Break` is gone, and `SourceId::remove` panics on it.
fn remove_source_if_registered(sid: glib::SourceId) {
    if let Some(source) = glib::MainContext::default().find_source_by_id(&sid) {
        source.destroy();
    }
}

impl ChatActionBar {
    pub(super) fn abort_voice_recorder_process(&self) {
        if let Some(sid) = self.imp().voice_timer_source.take() {
            remove_source_if_registered(sid);
        }
        if let Some((mut child, path, _)) = self.imp().voice_recorder.take() {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(path);
        }
    }

    /// Starts the Opus recorder on `src_elem`; the child dies with the app.
    fn spawn_voice_pipeline(src_elem: &str, out_str: &str) -> std::io::Result<Child> {
        let mut cmd = Command::new("gst-launch-1.0");
        cmd.args([
            "-q",
            "-e",
            src_elem,
            "!",
            "audioconvert",
            "!",
            "audioresample",
            "!",
            "audio/x-raw,rate=48000,channels=1",
            "!",
            "opusenc",
            "bitrate=32000",
            "audio-type=voice",
            "!",
            "oggmux",
            "!",
            "filesink",
            &format!("location={out_str}"),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
        crate::media_probe::die_with_parent(&mut cmd);
        cmd.spawn()
    }

    /// The pipeline can start fine and still exit right away (no PipeWire source, no
    /// microphone): after a short moment, retry once with PulseAudio, then give up.
    async fn check_voice_pipeline(&self, pid: u32, source_index: usize) {
        glib::timeout_future(std::time::Duration::from_millis(300)).await;
        let sources = ["pipewiresrc", "pulsesrc"];
        let exited = {
            let mut guard = self.imp().voice_recorder.borrow_mut();
            match guard.as_mut() {
                Some((child, _, _)) if child.id() == pid => {
                    matches!(child.try_wait(), Ok(Some(_)) | Err(_))
                }
                // Cancelled, finished or replaced meanwhile.
                _ => return,
            }
        };
        if !exited {
            return;
        }
        let Some((mut old, path, started)) = self.imp().voice_recorder.take() else {
            return;
        };
        let _ = old.wait();
        let next = source_index + 1;
        let respawned = match (sources.get(next), path.to_str()) {
            (Some(src), Some(out)) => Self::spawn_voice_pipeline(src, out).ok(),
            _ => None,
        };
        match respawned {
            Some(child) => {
                let new_pid = child.id();
                self.imp().voice_recorder.replace(Some((child, path, started)));
                Box::pin(self.check_voice_pipeline(new_pid, next)).await;
            }
            None => {
                let _ = std::fs::remove_file(&path);
                if let Some(sid) = self.imp().voice_timer_source.take() {
                    remove_source_if_registered(sid);
                }
                self.update_stack_page();
                utils::show_toast(self, gettext("Microphone recorder unavailable: no audio input could be opened"));
            }
        }
    }

    pub(super) fn start_voice_recording(&self) {
        self.abort_voice_recorder_process();
        let Some(out_path) = utils::create_private_temp_file("voice_note", "ogg") else {
            utils::show_toast(self, gettext("Microphone recorder unavailable: no private temporary folder"));
            return;
        };
        let Some(out_str) = out_path.to_str().map(str::to_owned) else {
            let _ = std::fs::remove_file(&out_path);
            return;
        };

        let child = match Self::spawn_voice_pipeline("pipewiresrc", &out_str)
            .or_else(|_| Self::spawn_voice_pipeline("pulsesrc", &out_str))
        {
            Ok(c) => c,
            Err(e) => {
                let _ = std::fs::remove_file(&out_path);
                utils::show_toast(
                    self,
                    gettext_f("Microphone recorder unavailable: {error}", &[("error", &e.to_string())]),
                );
                return;
            }
        };
        let pid = child.id();

        let started = Instant::now();
        self.imp()
            .voice_recorder
            .replace(Some((child, out_path, started)));
        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            obj.check_voice_pipeline(pid, 0).await;
        }));
        self.imp()
            .recording_timer_label
            .set_label(&gettext("0:00 — Recording Opus voice message…"));
        self.imp().action_bar_stack.set_visible_child_name("recording");

        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            obj.send_chat_action(tdlib::enums::ChatAction::RecordingVoiceNote).await;
        }));

        let sid = glib::timeout_add_seconds_local(
            1,
            clone!(#[weak(rename_to = obj)] self, #[upgrade_or] glib::ControlFlow::Break, move || {
                let elapsed = obj
                    .imp()
                    .voice_recorder
                    .borrow()
                    .as_ref()
                    .map(|(_, _, t0)| t0.elapsed().as_secs());
                let Some(secs) = elapsed else {
                    return glib::ControlFlow::Break;
                };
                let mins = secs / 60;
                let rem = secs % 60;
                obj.imp()
                    .recording_timer_label
                    .set_label(&format!("{mins}:{rem:02} — Recording Opus voice message…"));
                if secs % 4 == 0 {
                    utils::spawn(clone!(#[weak] obj, async move {
                        obj.send_chat_action(tdlib::enums::ChatAction::RecordingVoiceNote).await;
                    }));
                }
                glib::ControlFlow::Continue
            }),
        );
        self.imp().voice_timer_source.replace(Some(sid));
    }

    pub(crate) fn cancel_voice_recording(&self) {
        self.abort_voice_recorder_process();
        self.update_stack_page();
        utils::show_toast(self, gettext("Voice recording discarded"));
    }

    pub(super) async fn finish_voice_recording(&self) {
        // The recipient is fixed when recording stops; switching chats while the
        // file is finalized must not redirect it.
        let target = self.send_target();
        if let Some(sid) = self.imp().voice_timer_source.take() {
            remove_source_if_registered(sid);
        }
        let Some((mut child, out_path, started)) = self.imp().voice_recorder.take() else {
            self.update_stack_page();
            return;
        };
        let duration_secs = started.elapsed().as_secs().max(1) as i32;
        self.update_stack_page();

        let finalized = gio::spawn_blocking(move || {
            // SIGINT makes `gst-launch-1.0 -e` finish the Ogg stream; never wait forever for it.
            crate::media_probe::interrupt_child(&child);
            crate::media_probe::wait_or_kill(&mut child, std::time::Duration::from_secs(5));
            std::fs::read(&out_path).map_err(|e| {
                let _ = std::fs::remove_file(&out_path);
                e
            }).map(|bytes| (out_path, bytes))
        })
        .await;

        let Ok(Ok((saved_path, bytes))) = finalized else {
            utils::show_toast(self, gettext("Failed to finalize Opus voice note"));
            return;
        };
        if bytes.len() < 64 {
            let _ = std::fs::remove_file(&saved_path);
            utils::show_toast(self, gettext("Recorded audio was empty — check microphone input"));
            return;
        }

        let wf_path = saved_path.clone();
        let waveform = gio::spawn_blocking(move || ai_local::waveform_from_ogg_file(&wf_path))
            .await
            .unwrap_or_else(|_| ai_local::encode_waveform_from_levels(&[]));
        let Some(path_str) = saved_path.to_str().map(str::to_owned) else {
            return;
        };

        let content = tdlib::enums::InputMessageContent::InputMessageVoiceNote(
            tdlib::types::InputMessageVoiceNote {
                voice_note: tdlib::types::InputVoiceNote {
                    voice_note: tdlib::enums::InputFile::Local(tdlib::types::InputFileLocal {
                        path: path_str,
                    }),
                    duration: duration_secs,
                    waveform,
                },
                caption: None,
                self_destruct_type: None,
            },
        );
        if let Some(target) = target {
            self.send_input_content_to(target, content, None).await;
        }
    }


}

impl ChatActionBar {
    pub(super) fn show_schedule_dialog(&self) {
        let Some(window) = self.root().and_downcast::<gtk::Window>() else {
            return;
        };
        let dialog = adw::Window::builder()
            .title(gettext("Schedule Message"))
            .modal(true)
            .transient_for(&window)
            .default_width(360)
            .build();

        let toolbar_view = adw::ToolbarView::new();
        toolbar_view.add_top_bar(&adw::HeaderBar::new());

        let content_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .margin_top(12)
            .margin_bottom(16)
            .margin_start(16)
            .margin_end(16)
            .build();

        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .build();
        list.add_css_class("boxed-list");

        let now_local = glib::DateTime::now_local().unwrap();
        let now_unix = now_local.to_unix();
        let tomorrow_9am = now_local
            .add_days(1)
            .and_then(|d| glib::DateTime::from_local(d.year(), d.month(), d.day_of_month(), 9, 0, 0.0))
            .map(|d| d.to_unix())
            .unwrap_or(now_unix + 86_400);

        let presets: [(String, i64); 4] = [
            (gettext("In 15 minutes"), now_unix + 15 * 60),
            (gettext("In 1 hour"), now_unix + 3600),
            (gettext("In 3 hours"), now_unix + 3 * 3600),
            (gettext("Tomorrow at 09:00"), tomorrow_9am),
        ];

        for (label, send_ts) in presets {
            let subtitle = glib::DateTime::from_unix_local(send_ts)
                .and_then(|dt| dt.format("%a %b %e, %H:%M"))
                .map(|s| s.to_string())
                .unwrap_or_default();
            let row = adw::ActionRow::builder()
                .title(label)
                .subtitle(subtitle)
                .activatable(true)
                .build();
            row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
            row.connect_activated(clone!(#[weak(rename_to = obj)] self, #[weak] dialog, move |_| {
                dialog.close();
                let opts = tdlib::types::MessageSendOptions {
                    disable_notification: false,
                    from_background: false,
                    update_order_of_installed_sticker_sets: false,
                    scheduling_state: Some(tdlib::enums::MessageSchedulingState::SendAtDate(
                        tdlib::types::MessageSchedulingStateSendAtDate {
                            send_date: send_ts as i32,
                            repeat_period: 0,
                        },
                    )),
                    sending_id: 0,
                    ..Default::default()
                };
                utils::spawn(clone!(#[weak] obj, async move {
                    obj.send_text_message_with_options(Some(opts)).await;
                }));
            }));
            list.append(&row);
        }
        content_box.append(&list);

        let custom_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .build();
        let spin = gtk::SpinButton::with_range(1.0, 10080.0, 5.0);
        spin.set_value(30.0);
        spin.set_hexpand(true);
        let custom_btn = gtk::Button::with_label(&gettext("Schedule (min)"));
        custom_btn.add_css_class("suggested-action");
        custom_btn.connect_clicked(clone!(#[weak(rename_to = obj)] self, #[weak] dialog, #[weak] spin, move |_| {
            let mins = spin.value_as_int().max(1) as i64;
            let ts = glib::DateTime::now_utc().unwrap().to_unix() + mins * 60;
            dialog.close();
            let opts = tdlib::types::MessageSendOptions {
                disable_notification: false,
                from_background: false,
                update_order_of_installed_sticker_sets: false,
                scheduling_state: Some(tdlib::enums::MessageSchedulingState::SendAtDate(
                    tdlib::types::MessageSchedulingStateSendAtDate {
                        send_date: ts as i32,
                        repeat_period: 0,
                    },
                )),
                sending_id: 0,
                ..Default::default()
            };
            utils::spawn(clone!(#[weak] obj, async move {
                obj.send_text_message_with_options(Some(opts)).await;
            }));
        }));
        custom_box.append(&spin);
        custom_box.append(&custom_btn);
        content_box.append(&custom_box);

        toolbar_view.set_content(Some(&content_box));
        dialog.set_content(Some(&toolbar_view));
        let key_ctrl = gtk::EventControllerKey::new();
        key_ctrl.connect_key_pressed(clone!(#[weak] dialog, #[upgrade_or] glib::Propagation::Proceed, move |_, key, _, _| {
            if key == gtk::gdk::Key::Escape {
                dialog.close();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        }));
        dialog.add_controller(key_ctrl);
        dialog.present();
    }

    pub(super) fn refresh_scheduled_button(&self) {
        let Some(chat) = self.chat() else {
            self.imp().scheduled_button.set_visible(false);
            return;
        };
        let chat_id = chat.id();
        let client_id = chat.session_().client_().id();
        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            let count = match tdlib::functions::get_chat_scheduled_messages(chat_id, client_id)
                .await
            {
                Ok(tdlib::enums::Messages::Messages(data)) => data.messages.len(),
                _ => 0,
            };
            // Only apply if still viewing the same chat.
            if obj.chat().map(|c| c.id()) != Some(chat_id) {
                return;
            }
            obj.imp().scheduled_button.set_visible(count > 0);
            obj.imp().scheduled_button.set_tooltip_text(Some(&format!(
                "{} ({count})",
                gettext("Scheduled Messages")
            )));
        }));
    }

    pub(super) fn show_scheduled_dialog(&self) {
        let Some(window) = self.root().and_downcast::<gtk::Window>() else {
            return;
        };
        let Some(chat) = self.chat() else {
            return;
        };
        let chat_id = chat.id();
        let client_id = chat.session_().client_().id();
        let thread_id = self.active_thread_id();

        let dialog = adw::Window::builder()
            .title(gettext("Scheduled Messages"))
            .modal(true)
            .transient_for(&window)
            .default_width(480)
            .default_height(520)
            .build();

        let toolbar_view = adw::ToolbarView::new();
        toolbar_view.add_top_bar(&adw::HeaderBar::new());

        let status_label = gtk::Label::new(Some(&gettext("Loading scheduled messages…")));
        status_label.add_css_class("dim-label");
        status_label.set_wrap(true);

        let list_box = gtk::Box::new(gtk::Orientation::Vertical, 8);
        list_box.set_margin_top(12);
        list_box.set_margin_bottom(12);
        list_box.set_margin_start(12);
        list_box.set_margin_end(12);
        list_box.append(&status_label);

        let scrolled = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&list_box)
            .build();
        toolbar_view.set_content(Some(&scrolled));
        dialog.set_content(Some(&toolbar_view));

        let key_ctrl = gtk::EventControllerKey::new();
        key_ctrl.connect_key_pressed(clone!(#[weak] dialog, #[upgrade_or] glib::Propagation::Proceed, move |_, key, _, _| {
            if key == gtk::gdk::Key::Escape {
                dialog.close();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        }));
        dialog.add_controller(key_ctrl);
        dialog.connect_close_request(clone!(#[weak(rename_to = obj)] self, #[upgrade_or] glib::Propagation::Proceed, move |_| {
            obj.refresh_scheduled_button();
            glib::Propagation::Proceed
        }));
        dialog.present();

        utils::spawn(clone!(#[weak(rename_to = obj)] self, #[weak] dialog, #[weak] list_box, #[weak] status_label, async move {
            let messages = match tdlib::functions::get_chat_scheduled_messages(chat_id, client_id)
                .await
            {
                Ok(tdlib::enums::Messages::Messages(data)) => data.messages,
                Err(e) => {
                    status_label.set_label(&gettext_f(
                        "Failed to load scheduled messages: {error}",
                        &[("error", &e.message)],
                    ));
                    return;
                }
            };
            if messages.is_empty() {
                status_label.set_label(&gettext("No scheduled messages in this chat."));
                return;
            }
            status_label.set_visible(false);
            for msg in messages.into_iter().flatten() {
                let row = Self::build_scheduled_row(&obj, &dialog, &list_box, msg, chat_id, client_id, thread_id);
                list_box.append(&row);
            }
        }));
    }

    pub(super) fn build_scheduled_row(
        host: &ChatActionBar,
        _dialog: &adw::Window,
        list_box: &gtk::Box,
        msg: tdlib::types::Message,
        chat_id: i64,
        client_id: i32,
        fallback_thread_id: i64,
    ) -> gtk::Widget {
        let msg_id = msg.id;
        let msg_thread = utils::forum_topic_id(&msg.topic_id);
        let (preview, text_payload) = Self::scheduled_preview(&msg.content);
        let when = Self::scheduled_when(&msg);

        let card = gtk::Box::new(gtk::Orientation::Vertical, 6);
        card.add_css_class("card");
        card.set_margin_top(4);
        card.set_margin_bottom(4);
        card.set_margin_start(8);
        card.set_margin_end(8);

        let when_label = gtk::Label::new(Some(&when));
        when_label.set_xalign(0.0);
        when_label.add_css_class("caption-heading");
        card.append(&when_label);

        let preview_label = gtk::Label::new(Some(&preview));
        preview_label.set_xalign(0.0);
        preview_label.set_wrap(true);
        preview_label.set_max_width_chars(56);
        card.append(&preview_label);

        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        actions.set_halign(gtk::Align::End);

        let send_now_btn = gtk::Button::with_label(&gettext("Send Now"));
        send_now_btn.add_css_class("suggested-action");
        let delete_btn = gtk::Button::with_label(&gettext("Delete"));
        delete_btn.add_css_class("destructive-action");

        send_now_btn.connect_clicked(clone!(#[weak(rename_to = obj)] host, #[weak] list_box, #[weak] card, move |btn| {
            let Some(text) = text_payload.clone() else {
                utils::show_toast(
                    &obj,
                    gettext("Send Now copies text messages. For media, delete the scheduled copy and resend the file."),
                );
                let _ = btn;
                return;
            };
            btn.set_sensitive(false);
            let effective_thread = if msg_thread != 0 {
                msg_thread
            } else {
                fallback_thread_id
            };
            utils::spawn(clone!(#[weak] obj, #[weak] list_box, #[weak] card, async move {
                let content = tdlib::enums::InputMessageContent::InputMessageText(
                    tdlib::types::InputMessageText {
                        text,
                        link_preview_options: obj.chat().and_then(|c| crate::secret_chat::link_preview_options(&c)),
                        clear_draft: false,
                    },
                );
                match tdlib::functions::send_message(
                    chat_id,
                    utils::forum_topic(effective_thread),
                    None,
                    None,
                    content,
                    client_id,
                )
                .await
                {
                    Ok(_) => {
                        let _ = tdlib::functions::delete_messages(
                            chat_id,
                            vec![msg_id],
                            true,
                            client_id,
                        )
                        .await;
                        list_box.remove(&card);
                        utils::show_toast(&obj, gettext("Scheduled message sent now"));
                        obj.refresh_scheduled_button();
                    }
                    Err(e) => {
                        utils::show_toast(
                            &obj,
                            gettext_f("Failed to send: {error}", &[("error", &e.message)]),
                        );
                    }
                }
            }));
        }));

        delete_btn.connect_clicked(clone!(#[weak(rename_to = obj)] host, #[weak] list_box, #[weak] card, move |btn| {
            btn.set_sensitive(false);
            utils::spawn(clone!(#[weak] obj, #[weak] list_box, #[weak] card, async move {
                match tdlib::functions::delete_messages(chat_id, vec![msg_id], true, client_id)
                    .await
                {
                    Ok(()) => {
                        list_box.remove(&card);
                        obj.refresh_scheduled_button();
                    }
                    Err(e) => {
                        utils::show_toast(
                            &obj,
                            gettext_f("Failed to delete: {error}", &[("error", &e.message)]),
                        );
                    }
                }
            }));
        }));

        actions.append(&send_now_btn);
        actions.append(&delete_btn);
        card.append(&actions);
        card.upcast()
    }

    pub(super) fn scheduled_when(msg: &tdlib::types::Message) -> String {
        match &msg.scheduling_state {
            Some(tdlib::enums::MessageSchedulingState::SendAtDate(d)) => {
                let human = glib::DateTime::from_unix_local(i64::from(d.send_date))
                    .and_then(|dt| dt.format("%a %b %e, %H:%M"))
                    .map(|s| s.to_string())
                    .unwrap_or_default();
                if human.is_empty() {
                    gettext("Scheduled")
                } else {
                    format!("{} · {human}", gettext("Scheduled"))
                }
            }
            Some(tdlib::enums::MessageSchedulingState::SendWhenOnline) => {
                gettext("Scheduled · When online")
            }
            _ => {
                let human = glib::DateTime::from_unix_local(i64::from(msg.date))
                    .and_then(|dt| dt.format("%a %b %e, %H:%M"))
                    .map(|s| s.to_string())
                    .unwrap_or_default();
                if human.is_empty() {
                    gettext("Scheduled")
                } else {
                    format!("{} · {human}", gettext("Scheduled"))
                }
            }
        }
    }

    pub(super) fn scheduled_preview(
        content: &tdlib::enums::MessageContent,
    ) -> (String, Option<tdlib::types::FormattedText>) {
        use tdlib::enums::MessageContent::*;
        match content {
            MessageAnimatedEmoji(data) => (data.emoji.clone(), None),
            MessageText(data) => {
                let t = data.text.text.clone();
                let short: String = t.chars().take(180).collect();
                (short, Some(data.text.clone()))
            }
            MessagePhoto(data) => {
                let cap = data.caption.text.clone();
                let label = if cap.is_empty() {
                    gettext("Photo")
                } else {
                    format!("{} — {cap}", gettext("Photo"))
                };
                (label, None)
            }
            MessageVideo(data) => {
                let cap = data.caption.text.clone();
                let label = if cap.is_empty() {
                    gettext("Video")
                } else {
                    format!("{} — {cap}", gettext("Video"))
                };
                (label, None)
            }
            MessageDocument(data) => {
                let name = if data.document.file_name.is_empty() {
                    gettext("File")
                } else {
                    crate::utils::sanitize_file_name_for_display(&data.document.file_name)
                };
                (name, None)
            }
            MessageAudio(data) => {
                let title = if data.audio.title.is_empty() {
                    gettext("Audio")
                } else {
                    data.audio.title.clone()
                };
                (title, None)
            }
            MessageVoiceNote(_) => (gettext("Voice Message"), None),
            MessageVideoNote(_) => (gettext("Video Message"), None),
            MessageAnimation(_) => (gettext("GIF"), None),
            MessageSticker(data) => {
                let e = data.sticker.emoji.clone();
                let label = if e.is_empty() {
                    gettext("Sticker")
                } else {
                    format!("{} {e}", gettext("Sticker"))
                };
                (label, None)
            }
            MessagePoll(data) => {
                (format!("{} — {}", gettext("Poll"), data.poll.question.text), None)
            }
            _ => (gettext("Message"), None),
        }
    }

    pub(super) fn show_video_note_dialog(&self) {
        let Some(window) = self.root().and_downcast::<gtk::Window>() else {
            return;
        };
        if self.chat().is_none() {
            return;
        }

        let dialog = adw::Window::builder()
            .title(gettext("Record Round Video Note"))
            .modal(true)
            .transient_for(&window)
            .default_width(360)
            .build();

        let toolbar_view = adw::ToolbarView::new();
        toolbar_view.add_top_bar(&adw::HeaderBar::new());

        let body = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .margin_top(16)
            .margin_bottom(16)
            .margin_start(16)
            .margin_end(16)
            .build();

        let status_label = gtk::Label::new(Some(&gettext("Starting camera…")));
        status_label.set_wrap(true);
        status_label.add_css_class("dim-label");
        body.append(&status_label);

        let timer_label = gtk::Label::new(Some("00:00 / 01:00"));
        timer_label.add_css_class("title-2");
        timer_label.add_css_class("numeric");
        body.append(&timer_label);

        let hint_label = gtk::Label::new(Some(&gettext(
            "Records a 384×384 circular video note (up to 60 seconds) from your camera and microphone.",
        )));
        hint_label.set_wrap(true);
        hint_label.add_css_class("dim-label");
        body.append(&hint_label);

        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        buttons.set_halign(gtk::Align::End);
        let cancel_btn = gtk::Button::with_label(&gettext("Cancel"));
        let stop_btn = gtk::Button::with_label(&gettext("Stop & Send Video Note"));
        stop_btn.add_css_class("suggested-action");
        stop_btn.set_sensitive(false);
        buttons.append(&cancel_btn);
        buttons.append(&stop_btn);
        body.append(&buttons);

        toolbar_view.set_content(Some(&body));
        dialog.set_content(Some(&toolbar_view));

        let recorder: std::rc::Rc<RefCell<Option<crate::media_probe::VideoNoteRecorder>>> =
            std::rc::Rc::new(RefCell::new(None));
        let timer_src: std::rc::Rc<RefCell<Option<glib::SourceId>>> =
            std::rc::Rc::new(RefCell::new(None));
        // Set when the dialog is cancelled or closed, possibly while the camera still starts.
        let cancelled = std::rc::Rc::new(std::cell::Cell::new(false));

        // Start the camera off the main thread (pipeline probing sleeps briefly).
        let recorder_start = recorder.clone();
        let timer_start = timer_src.clone();
        let cancelled_start = cancelled.clone();
        utils::spawn(clone!(#[weak(rename_to = obj)] self, #[weak] dialog, #[weak] status_label, #[weak] timer_label, #[weak] stop_btn, async move {
            let started = gio::spawn_blocking(|| crate::media_probe::VideoNoteRecorder::start(None)).await;
            match started {
                Ok(Ok(rec)) => {
                    // Cancelled while the camera was starting: dropping the recorder stops
                    // it and removes its file; nothing is sent.
                    if cancelled_start.get() {
                        drop(rec);
                        return;
                    }
                    *recorder_start.borrow_mut() = Some(rec);
                    status_label.set_label(&gettext("Recording…"));
                    stop_btn.set_sensitive(true);
                    // Elapsed timer, capped at 60s with auto stop-and-send.
                    let recorder_tick = recorder_start.clone();
                    let timer_tick = timer_start.clone();
                    let sid = glib::timeout_add_seconds_local(
                        1,
                        clone!(#[weak] obj, #[weak] dialog, #[weak] timer_label, #[upgrade_or] glib::ControlFlow::Break, move || {
                            let secs = recorder_tick
                                .borrow()
                                .as_ref()
                                .map(|r| r.elapsed_secs());
                            let Some(secs) = secs else {
                                timer_tick.borrow_mut().take();
                                return glib::ControlFlow::Break;
                            };
                            timer_label.set_label(&format!("{:02}:{:02} / 01:00", secs / 60, secs % 60));
                            if secs >= 60 {
                                // Returning Break destroys this source; forget its id.
                                timer_tick.borrow_mut().take();
                                if let Some(rec) = recorder_tick.borrow_mut().take() {
                                    obj.finalize_and_send_video_note(rec, &dialog);
                                }
                                return glib::ControlFlow::Break;
                            }
                            glib::ControlFlow::Continue
                        }),
                    );
                    *timer_start.borrow_mut() = Some(sid);
                }
                Ok(Err(e)) => {
                    status_label.set_label(&gettext_f(
                        "Camera unavailable: {error}",
                        &[("error", &e)],
                    ));
                }
                Err(_) => {
                    status_label.set_label(&gettext("Camera unavailable"));
                }
            }
        }));

        let recorder_cancel = recorder.clone();
        let timer_cancel = timer_src.clone();
        let cancelled_btn = cancelled.clone();
        cancel_btn.connect_clicked(clone!(#[weak] dialog, move |_| {
            cancelled_btn.set(true);
            let rec_opt = recorder_cancel.borrow_mut().take();
            if let Some(sid) = timer_cancel.borrow_mut().take() {
                remove_source_if_registered(sid);
            }
            if let Some(rec) = rec_opt {
                utils::spawn(async move {
                    let _ = gio::spawn_blocking(move || rec.cancel()).await;
                });
            }
            dialog.close();
        }));

        let recorder_stop = recorder.clone();
        let timer_stop = timer_src.clone();
        stop_btn.connect_clicked(clone!(#[weak(rename_to = obj)] self, #[weak] dialog, move |btn| {
            btn.set_sensitive(false);
            if let Some(sid) = timer_stop.borrow_mut().take() {
                remove_source_if_registered(sid);
            }
            if let Some(rec) = recorder_stop.borrow_mut().take() {
                obj.finalize_and_send_video_note(rec, &dialog);
            }
        }));

        let recorder_close = recorder.clone();
        let timer_close = timer_src.clone();
        let cancelled_close = cancelled.clone();
        dialog.connect_close_request(move |_| {
            // Also covers a camera that is still starting: it is dropped once it is up.
            cancelled_close.set(true);
            if let Some(sid) = timer_close.borrow_mut().take() {
                remove_source_if_registered(sid);
            }
            if let Some(rec) = recorder_close.borrow_mut().take() {
                utils::spawn(async move {
                    let _ = gio::spawn_blocking(move || rec.cancel()).await;
                });
            }
            glib::Propagation::Proceed
        });

        dialog.present();
    }

    pub(super) fn finalize_and_send_video_note(
        &self,
        recorder: crate::media_probe::VideoNoteRecorder,
        dialog: &adw::Window,
    ) {
        let dialog_weak = dialog.clone();
        let target = self.send_target();
        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            let finalized = gio::spawn_blocking(move || recorder.stop_and_finalize()).await;
            dialog_weak.close();
            match finalized {
                Ok(Ok((path_str, meta))) => {
                    let thumb = meta.thumbnail_path.clone().map(|tp| {
                        tdlib::types::InputThumbnail {
                            thumbnail: tdlib::enums::InputFile::Local(
                                tdlib::types::InputFileLocal { path: tp },
                            ),
                            width: meta.thumbnail_width,
                            height: meta.thumbnail_height,
                        }
                    });
                    let content = tdlib::enums::InputMessageContent::InputMessageVideoNote(
                        tdlib::types::InputMessageVideoNote {
                            video_note: tdlib::types::InputVideoNote {
                                video_note: tdlib::enums::InputFile::Local(
                                    tdlib::types::InputFileLocal { path: path_str },
                                ),
                                thumbnail: thumb,
                                duration: meta.duration.max(1),
                                length: 384,
                            },
                            self_destruct_type: None,
                        },
                    );
                    if let Some(target) = target {
                        obj.send_input_content_to(target, content, None).await;
                    }
                }
                Ok(Err(e)) => {
                    utils::show_toast(
                        &obj,
                        gettext_f("Video note failed: {error}", &[("error", &e)]),
                    );
                }
                Err(_) => {
                    utils::show_toast(&obj, gettext("Video note failed"));
                }
            }
        }));
    }


}
