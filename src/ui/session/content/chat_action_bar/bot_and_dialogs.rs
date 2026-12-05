use super::*;

impl ChatActionBar {
    pub(super) fn clear_inline_bot_results(&self) {
        let imp = self.imp();
        imp.inline_query_seq.set(imp.inline_query_seq.get().wrapping_add(1));
        while let Some(c) = imp.inline_bot_results_box.first_child() {
            imp.inline_bot_results_box.remove(&c);
        }
        imp.inline_bot_revealer.set_reveal_child(false);
    }

    pub(super) fn check_inline_bot_query(&self, raw_text: &str) {
        let trimmed = raw_text.trim_start();
        if !trimmed.starts_with('@') || trimmed.contains('\n') {
            self.clear_inline_bot_results();
            return;
        }
        let Some((mention, query_rest)) = trimmed.split_once(' ') else {
            self.clear_inline_bot_results();
            return;
        };
        let bot_username = mention.trim_start_matches('@').trim();
        let known_inline = matches!(
            bot_username.to_ascii_lowercase().as_str(),
            "gif" | "pic" | "vid" | "wiki" | "bing" | "youtube" | "sticker" | "imdb"
        ) || bot_username.to_ascii_lowercase().ends_with("bot");

        if bot_username.len() < 3 || !known_inline {
            self.clear_inline_bot_results();
            return;
        }

        let Some(chat) = self.chat() else {
            return;
        };
        // Inline queries send what is typed to the bot as it is typed; nothing typed in a
        // secret chat leaves it that way (Telegram refuses inline bots there anyway).
        if crate::secret_chat::is_secret_chat(&chat) {
            self.clear_inline_bot_results();
            return;
        }
        let seq = self.imp().inline_query_seq.get().wrapping_add(1);
        self.imp().inline_query_seq.set(seq);
        let bot_uname = bot_username.to_string();
        let q = query_rest.trim().to_string();
        let chat_id = chat.id();
        let session = chat.session_();
        let client_id = session.client_().id();

        glib::timeout_add_local_once(
            std::time::Duration::from_millis(320),
            clone!(#[weak(rename_to = obj)] self, #[weak] session, move || {
                if obj.imp().inline_query_seq.get() != seq {
                    return;
                }
                utils::spawn(clone!(#[weak] obj, #[weak] session, async move {
                    let Ok(tdlib::enums::Chat::Chat(bot_chat)) =
                        tdlib::functions::search_public_chat(bot_uname.clone(), client_id).await
                    else {
                        return;
                    };
                    let tdlib::enums::ChatType::Private(priv_info) = bot_chat.r#type else {
                        return;
                    };
                    let bot_user_id = priv_info.user_id;
                    let is_inline = session
                        .try_user(bot_user_id)
                        .is_some_and(|u| matches!(u.user_type().0, tdlib::enums::UserType::Bot(b) if b.is_inline));
                    if !is_inline {
                        return;
                    }
                    let Ok(tdlib::enums::InlineQueryResults::InlineQueryResults(results)) =
                        tdlib::functions::get_inline_query_results(
                            bot_user_id,
                            chat_id,
                            None,
                            q.clone(),
                            String::new(),
                            client_id,
                        )
                        .await
                    else {
                        return;
                    };
                    if obj.imp().inline_query_seq.get() != seq {
                        return;
                    }
                    let imp = obj.imp();
                    while let Some(c) = imp.inline_bot_results_box.first_child() {
                        imp.inline_bot_results_box.remove(&c);
                    }
                    if results.results.is_empty() {
                        imp.inline_bot_revealer.set_reveal_child(false);
                        return;
                    }
                    imp.inline_bot_header_label
                        .set_label(&format!("@{bot_uname} — {} results", results.results.len()));
                    let qid = results.inline_query_id;
                    for item in results.results.into_iter().take(20) {
                        let (res_id, label_txt) = match item {
                            tdlib::enums::InlineQueryResult::Article(a) => (a.id, a.title),
                            tdlib::enums::InlineQueryResult::Animation(a) => (a.id, if a.title.is_empty() { "GIF".to_string() } else { a.title }),
                            tdlib::enums::InlineQueryResult::Photo(p) => (p.id, if p.title.is_empty() { "Photo".to_string() } else { p.title }),
                            tdlib::enums::InlineQueryResult::Video(v) => (v.id, v.title),
                            tdlib::enums::InlineQueryResult::Sticker(s) => (s.id, if s.sticker.emoji.is_empty() { "Sticker".to_string() } else { s.sticker.emoji }),
                            tdlib::enums::InlineQueryResult::Audio(a) => (a.id, a.audio.title),
                            tdlib::enums::InlineQueryResult::Document(d) => (d.id, d.title),
                            tdlib::enums::InlineQueryResult::VoiceNote(v) => (v.id, v.title),
                            tdlib::enums::InlineQueryResult::Location(l) => (l.id, l.title),
                            tdlib::enums::InlineQueryResult::Venue(v) => (v.id, v.venue.title),
                            tdlib::enums::InlineQueryResult::Contact(c) => (c.id, c.contact.first_name),
                            tdlib::enums::InlineQueryResult::Game(g) => (g.id, g.game.title),
                        };
                        let short: String = label_txt.chars().take(28).collect();
                        let pill = gtk::Button::with_label(&short);
                        pill.add_css_class("pill");
                        pill.set_tooltip_text(Some(&label_txt));
                        pill.connect_clicked(clone!(#[weak] obj, move |pill| {
                            let rid = res_id.clone();
                            let thread_id = obj.imp().active_thread_id.get();
                            let reply_id = obj.imp().state.get().replying();
                            let reply_to = utils::reply_to_message(reply_id);
                            let composer_gen = obj.imp().composer_gen.get();
                            // One send per click; the composer stays as it is until it went out.
                            pill.set_sensitive(false);
                            utils::spawn(clone!(#[weak] obj, #[weak] pill, async move {
                                let result = tdlib::functions::send_inline_query_result_message(
                                    chat_id,
                                    utils::send_topic(thread_id, &reply_to),
                                    reply_to,
                                    None,
                                    qid,
                                    rid,
                                    false,
                                    client_id,
                                )
                                .await;
                                match result {
                                    Ok(_) => {
                                        // Clear only what was there at the click: text typed or a
                                        // reply chosen while the request ran belongs to the user.
                                        if obj.chat().map(|c| c.id()) == Some(chat_id)
                                            && obj.imp().composer_gen.get() == composer_gen
                                        {
                                            obj.clear_inline_bot_results();
                                            obj.reset();
                                        }
                                    }
                                    Err(e) => {
                                        log::warn!("Error sending an inline result: {:?}", e);
                                        pill.set_sensitive(true);
                                        utils::show_toast(
                                            &obj,
                                            gettext_f("Failed to send: {error}", &[("error", &e.message)]),
                                        );
                                    }
                                }
                            }));
                        }));
                        imp.inline_bot_results_box.append(&pill);
                    }
                    imp.inline_bot_revealer.set_reveal_child(true);
                }));
            }),
        );
    }

    pub(super) async fn select_file(&self) {
        let Some(parent) = self.root().and_downcast::<gtk::Window>() else {
            return;
        };
        if self.chat().is_none() {
            return;
        }

        let dialog = gtk::FileDialog::new();
        dialog.set_title(&gettext("Attach Photos, Videos or Files"));
        let filters = gio::ListStore::new::<gtk::FileFilter>();

        let media_filter = gtk::FileFilter::new();
        media_filter.set_name(Some(&gettext("All Supported Media")));
        for mime in PHOTO_MIME_TYPES
            .iter()
            .copied()
            .chain([
                "image/bmp",
                "image/tiff",
                "image/avif",
                "image/heic",
                "video/mp4",
                "video/quicktime",
                "video/webm",
                "video/x-matroska",
                "video/x-msvideo",
                "video/ogg",
                "video/3gpp",
            ])
        {
            media_filter.add_mime_type(mime);
        }
        for pat in [
            "*.jpg", "*.jpeg", "*.png", "*.webp", "*.bmp", "*.tif", "*.tiff",
            "*.avif", "*.heic", "*.mp4", "*.m4v", "*.mov", "*.mkv", "*.webm",
            "*.avi", "*.ogv", "*.3gp",
        ] {
            media_filter.add_pattern(pat);
        }
        filters.append(&media_filter);

        let pv_filter = gtk::FileFilter::new();
        pv_filter.set_name(Some(&gettext("Photos & Videos")));
        for mime in PHOTO_MIME_TYPES
            .iter()
            .copied()
            .chain(["video/mp4", "video/quicktime", "video/webm", "video/x-matroska"])
        {
            pv_filter.add_mime_type(mime);
        }
        filters.append(&pv_filter);

        let all_files = gtk::FileFilter::new();
        all_files.set_name(Some(&gettext("All Files")));
        all_files.add_pattern("*");
        filters.append(&all_files);

        dialog.set_filters(Some(&filters));
        dialog.set_default_filter(Some(&media_filter));

        if let Ok(files) = dialog.open_multiple_future(Some(&parent)).await {
            // The portal dialog outlives the lock screen; don't act on its result.
            if crate::ui::app_is_locked() {
                return;
            }
            let mut paths: Vec<String> = Vec::new();
            for i in 0..files.n_items() {
                if paths.len() >= 10 {
                    break;
                }
                if let Some(file) = files.item(i).and_downcast::<gio::File>() {
                    if let Some(p) =
                        file.path().and_then(|pb| pb.to_str().map(str::to_owned))
                    {
                        paths.push(p);
                    }
                }
            }
            if !paths.is_empty() {
                self.open_send_media_for_paths(paths);
            }
        }
    }


}

pub(super) fn build_create_poll_window(
    parent: Option<&gtk::Window>,
    demo_prefill: bool,
    on_create: std::rc::Rc<dyn Fn(tdlib::enums::InputMessageContent)>,
) -> adw::Window {
    let mut builder = adw::Window::builder()
        .title(gettext("Create Poll or Quiz"))
        .default_width(440)
        .default_height(520);
    if let Some(p) = parent {
        builder = builder.transient_for(p).modal(true);
    }
    let dialog = builder.build();

    let toast_overlay = adw::ToastOverlay::new();
    let tv = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    let create_btn = gtk::Button::with_label(&gettext("Send Poll"));
    create_btn.add_css_class("suggested-action");
    header.pack_end(&create_btn);
    tv.add_top_bar(&header);

    let body = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_top(12)
        .margin_bottom(16)
        .margin_start(16)
        .margin_end(16)
        .build();

    let q_group = adw::PreferencesGroup::builder()
        .title(gettext("Question"))
        .build();
    let q_entry = adw::EntryRow::builder()
        .title(gettext("Ask a question…"))
        .build();
    q_group.add(&q_entry);
    body.append(&q_group);

    let opt_group = adw::PreferencesGroup::builder()
        .title(gettext("Answer Options (2–10)"))
        .build();
    let opt_entries: std::rc::Rc<RefCell<Vec<adw::EntryRow>>> =
        std::rc::Rc::new(RefCell::new(Vec::new()));
    for i in 1..=3 {
        let er = adw::EntryRow::builder()
            .title(format!("Option {i}"))
            .build();
        opt_group.add(&er);
        opt_entries.borrow_mut().push(er);
    }
    let add_opt_btn = gtk::Button::with_label(&gettext("+ Add Option"));
    add_opt_btn.add_css_class("flat");
    body.append(&opt_group);
    body.append(&add_opt_btn);

    let settings_group = adw::PreferencesGroup::builder()
        .title(gettext("Poll Mode"))
        .build();
    let anon_switch = gtk::Switch::builder().active(true).valign(gtk::Align::Center).build();
    let anon_row = adw::ActionRow::builder()
        .title(gettext("Anonymous Voting"))
        .activatable_widget(&anon_switch)
        .build();
    anon_row.add_suffix(&anon_switch);
    settings_group.add(&anon_row);

    let multi_switch = gtk::Switch::builder().active(false).valign(gtk::Align::Center).build();
    let multi_row = adw::ActionRow::builder()
        .title(gettext("Allow Multiple Answers"))
        .activatable_widget(&multi_switch)
        .build();
    multi_row.add_suffix(&multi_switch);
    settings_group.add(&multi_row);

    let quiz_switch = gtk::Switch::builder().active(false).valign(gtk::Align::Center).build();
    let quiz_row = adw::ActionRow::builder()
        .title(gettext("Quiz Mode (1 Correct Answer)"))
        .activatable_widget(&quiz_switch)
        .build();
    quiz_row.add_suffix(&quiz_switch);
    settings_group.add(&quiz_row);

    // Starts at the initial option count and grows with "+ Add Option" so the
    // correct answer can never point past the last option.
    let correct_spin = gtk::SpinButton::with_range(1.0, 3.0, 1.0);
    correct_spin.set_valign(gtk::Align::Center);
    let correct_row = adw::ActionRow::builder()
        .title(gettext("Correct Option Number (1-based)"))
        .visible(false)
        .build();
    correct_row.add_suffix(&correct_spin);
    settings_group.add(&correct_row);

    let explain_entry = adw::EntryRow::builder()
        .title(gettext("Quiz Explanation (optional)"))
        .visible(false)
        .build();
    settings_group.add(&explain_entry);

    let entries_quiz = opt_entries.clone();
    quiz_switch.connect_active_notify(
        clone!(#[weak] correct_row, #[weak] explain_entry, #[weak] multi_row, #[weak] correct_spin, move |sw| {
            let on = sw.is_active();
            correct_row.set_visible(on);
            explain_entry.set_visible(on);
            multi_row.set_sensitive(!on);
            if on {
                let count = entries_quiz.borrow().len().max(1);
                correct_spin.set_range(1.0, count as f64);
            }
        }),
    );

    let entries_add = opt_entries.clone();
    add_opt_btn.connect_clicked(clone!(#[weak] opt_group, #[weak] correct_spin, move |btn| {
        let mut vec = entries_add.borrow_mut();
        if vec.len() >= 10 {
            btn.set_sensitive(false);
            return;
        }
        let idx = vec.len() + 1;
        let er = adw::EntryRow::builder()
            .title(format!("Option {idx}"))
            .build();
        opt_group.add(&er);
        vec.push(er);
        correct_spin.set_range(1.0, vec.len() as f64);
        if vec.len() >= 10 {
            btn.set_sensitive(false);
        }
    }));

    body.append(&settings_group);

    if demo_prefill {
        q_entry.set_text(&gettext("Which feature should ship first?"));
        let demos = [
            gettext("Custom GIF Repositories"),
            gettext("Bot Reply Keyboards"),
            gettext("Mini Apps"),
        ];
        for (entry, text) in opt_entries.borrow().iter().zip(demos.iter()) {
            entry.set_text(text);
        }
    }

    let sc = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&body)
        .build();
    tv.set_content(Some(&sc));
    toast_overlay.set_child(Some(&tv));
    dialog.set_content(Some(&toast_overlay));
    let entries_submit = opt_entries;
    create_btn.connect_clicked(clone!(#[weak] dialog, #[weak] toast_overlay, #[weak] q_entry, #[weak] anon_switch, #[weak] multi_switch, #[weak] quiz_switch, #[weak] correct_spin, #[weak] explain_entry, #[strong] on_create, move |_| {
        let question = q_entry.text().trim().to_string();
        let options: Vec<String> = entries_submit
            .borrow()
            .iter()
            .map(|e| e.text().trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if question.is_empty() || options.len() < 2 {
            toast_overlay.add_toast(adw::Toast::new(&gettext(
                "Enter a question and at least 2 options",
            )));
            return;
        }
        let is_quiz = quiz_switch.is_active();
        let r#type = if is_quiz {
            let raw: Vec<String> = entries_submit.borrow().iter().map(|e| e.text().to_string()).collect();
            let Some(idx) = quiz_correct_index(&raw, correct_spin.value_as_int()) else {
                toast_overlay.add_toast(adw::Toast::new(&gettext(
                    "The correct answer must be one of the filled-in options",
                )));
                return;
            };
            tdlib::enums::InputPollType::Quiz(tdlib::types::InputPollTypeQuiz {
                correct_option_ids: vec![idx],
                explanation: tdlib::types::FormattedText {
                    text: explain_entry.text().trim().to_string(),
                    entities: vec![],
                },
                explanation_media: None,
            })
        } else {
            tdlib::enums::InputPollType::Regular(tdlib::types::InputPollTypeRegular {
                allow_adding_options: false,
            })
        };
        let plain = |text: String| tdlib::types::FormattedText {
            text,
            entities: vec![],
        };
        // Same poll as before TDLib 1.8.66: one quiz answer, votes in regular polls can be retracted.
        let poll_content = tdlib::enums::InputMessageContent::InputMessagePoll(
            tdlib::types::InputMessagePoll {
                question: plain(question),
                options: options
                    .into_iter()
                    .map(|text| tdlib::types::InputPollOption {
                        text: plain(text),
                        media: None,
                    })
                    .collect(),
                description: None,
                media: None,
                is_anonymous: anon_switch.is_active(),
                allows_multiple_answers: !is_quiz && multi_switch.is_active(),
                allows_revoting: !is_quiz,
                members_only: false,
                country_codes: vec![],
                shuffle_options: false,
                hide_results_until_closes: false,
                r#type,
                open_period: 0,
                close_date: 0,
            },
        );
        dialog.close();
        on_create(poll_content);
    }));

    let key_ctrl = gtk::EventControllerKey::new();
    key_ctrl.connect_key_pressed(clone!(#[weak] dialog, #[upgrade_or] glib::Propagation::Proceed, move |_, key, _, _| {
        if key == gtk::gdk::Key::Escape {
            dialog.close();
            return glib::Propagation::Stop;
        }
        glib::Propagation::Proceed
    }));
    dialog.add_controller(key_ctrl);
    dialog
}

pub(crate) fn build_create_poll_sandbox_window(parent: Option<&gtk::Window>) -> adw::Window {
    build_create_poll_window(parent, true, std::rc::Rc::new(|_| {}))
}

pub(crate) fn build_bot_controls_sandbox_preview(parent: Option<&gtk::Window>) -> adw::Window {
    let mut builder = adw::Window::builder()
        .title(gettext("Bot Controls Preview"))
        .default_width(660)
        .default_height(460);
    if let Some(p) = parent {
        builder = builder.transient_for(p);
    }
    let window = builder.build();

    let toast_overlay = adw::ToastOverlay::new();
    let tv = adw::ToolbarView::new();
    tv.add_top_bar(&adw::HeaderBar::new());

    let vbox = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(10)
        .margin_top(16)
        .margin_bottom(16)
        .margin_start(16)
        .margin_end(16)
        .build();

    let heading = gtk::Label::new(Some(&gettext("Bot Chat Bar Preview")));
    heading.set_xalign(0.0);
    heading.add_css_class("title-3");
    vbox.append(&heading);

    let subtitle = gtk::Label::new(Some(&gettext(
        "The “/” button lists bot commands, the pill opens the bot Mini App, and the keyboard below mirrors a bot reply keyboard. Demo only — buttons show toasts instead of sending.",
    )));
    subtitle.set_xalign(0.0);
    subtitle.set_wrap(true);
    subtitle.add_css_class("dim-label");
    vbox.append(&subtitle);

    let bar = ChatActionBar::new();
    bar.apply_bot_info(
        vec![
            tdlib::types::BotCommand {
                command: "start".to_string(),
                description: "Start the bot".to_string(),
                is_ephemeral: false,
            },
            tdlib::types::BotCommand {
                command: "help".to_string(),
                description: "Show help".to_string(),
                is_ephemeral: false,
            },
            tdlib::types::BotCommand {
                command: "settings".to_string(),
                description: "Bot settings".to_string(),
                is_ephemeral: false,
            },
        ],
        None,
    );
    let demo_pill = gtk::Label::builder()
        .label("🎮 Play Game")
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .max_width_chars(14)
        .build();
    bar.imp().bot_webapp_button.set_child(Some(&demo_pill));
    bar.imp().bot_webapp_button.set_visible(true);

    let text_button = |label: &str| tdlib::types::KeyboardButton {
        text: label.to_string(),
        icon_custom_emoji_id: 0,
        style: tdlib::enums::ButtonStyle::Default,
        r#type: tdlib::enums::KeyboardButtonType::Text,
    };
    let kb = tdlib::types::ReplyMarkupShowKeyboard {
        force_reply: false,
        is_persistent: true,
        resize_keyboard: true,
        rows: vec![
            vec![text_button("✅ Confirm"), text_button("❌ Cancel")],
            vec![
                tdlib::types::KeyboardButton {
                    text: "🎮 Open Mini App".to_string(),
                    icon_custom_emoji_id: 0,
                    style: tdlib::enums::ButtonStyle::Default,
                    r#type: tdlib::enums::KeyboardButtonType::WebApp(
                        tdlib::types::KeyboardButtonTypeWebApp {
                            url: "https://example.org/mini-app".to_string(),
                        },
                    ),
                },
                tdlib::types::KeyboardButton {
                    text: "📍 Share Location".to_string(),
                    icon_custom_emoji_id: 0,
                    style: tdlib::enums::ButtonStyle::Default,
                    r#type: tdlib::enums::KeyboardButtonType::RequestLocation,
                },
            ],
            vec![
                tdlib::types::KeyboardButton {
                    text: "📱 Share Phone".to_string(),
                    icon_custom_emoji_id: 0,
                    style: tdlib::enums::ButtonStyle::Default,
                    r#type: tdlib::enums::KeyboardButtonType::RequestPhoneNumber,
                },
                tdlib::types::KeyboardButton {
                    text: "📊 Create Poll".to_string(),
                    icon_custom_emoji_id: 0,
                    style: tdlib::enums::ButtonStyle::Default,
                    r#type: tdlib::enums::KeyboardButtonType::RequestPoll(
                        tdlib::types::KeyboardButtonTypeRequestPoll {
                            force_regular: false,
                            force_quiz: false,
                        },
                    ),
                },
            ],
        ],
        one_time: false,
        is_personal: true,
        input_field_placeholder: String::new(),
    };
    bar.sync_bot_reply_markup(Some(&tdlib::enums::ReplyMarkup::ShowKeyboard(kb)));
    vbox.append(&bar);

    tv.set_content(Some(&vbox));
    toast_overlay.set_child(Some(&tv));
    window.set_content(Some(&toast_overlay));
    window
}


impl ChatActionBar {
    pub(super) fn show_share_location_dialog(&self) {
        let Some(chat) = self.chat() else {
            return;
        };
        let Some(parent) = self.root().and_downcast::<gtk::Window>() else {
            return;
        };
        let dialog = adw::Window::builder()
            .title(gettext("Share Location"))
            .modal(true)
            .transient_for(&parent)
            .default_width(420)
            .build();

        let tv = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();
        let send_btn = gtk::Button::with_label(&gettext("Send Location"));
        send_btn.add_css_class("suggested-action");
        header.pack_end(&send_btn);
        tv.add_top_bar(&header);

        let vbox = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .margin_top(14)
            .margin_bottom(14)
            .margin_start(16)
            .margin_end(16)
            .build();

        let group = adw::PreferencesGroup::builder()
            .title(gettext("Coordinates or Map Link"))
            .description(gettext("Paste a Google Maps / OpenStreetMap / geo: link, or enter latitude and longitude."))
            .build();

        let paste_row = adw::EntryRow::builder()
            .title(gettext("Paste Map URL or “lat, lon”"))
            .build();
        let lat_row = adw::EntryRow::builder()
            .title(gettext("Latitude (−90 to 90)"))
            .build();
        let lon_row = adw::EntryRow::builder()
            .title(gettext("Longitude (−180 to 180)"))
            .build();
        let live_row = adw::ComboRow::builder()
            .title(gettext("Live Location Duration"))
            .model(&gtk::StringList::new(&[
                &gettext("Static Pin"),
                &gettext("Live for 15 Minutes"),
                &gettext("Live for 1 Hour"),
                &gettext("Live for 8 Hours"),
            ]))
            .build();
        group.add(&paste_row);
        group.add(&lat_row);
        group.add(&lon_row);
        group.add(&live_row);
        vbox.append(&group);

        paste_row.connect_changed(clone!(#[weak] lat_row, #[weak] lon_row, move |entry| {
            if let Some((lat, lon)) = parse_coordinates_from_text(&entry.text()) {
                lat_row.set_text(&format!("{lat:.6}"));
                lon_row.set_text(&format!("{lon:.6}"));
            }
        }));

        let chat_id = chat.id();
        let client_id = chat.session_().client_().id();
        let thread_id = self.active_thread_id();
        let reply_to = self.current_reply_to();

        send_btn.connect_clicked(clone!(#[weak(rename_to = obj)] self, #[weak] dialog, #[weak] lat_row, #[weak] lon_row, #[weak] live_row, move |_| {
            let Ok(lat) = lat_row.text().trim().parse::<f64>() else {
                utils::show_toast(&obj, gettext("Enter a valid latitude (−90 to 90)"));
                return;
            };
            let Ok(lon) = lon_row.text().trim().parse::<f64>() else {
                utils::show_toast(&obj, gettext("Enter a valid longitude (−180 to 180)"));
                return;
            };
            if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
                utils::show_toast(&obj, gettext("Coordinates out of range"));
                return;
            }
            let live_period = match live_row.selected() {
                1 => 900,
                2 => 3600,
                3 => 28800,
                _ => 0,
            };
            let location = tdlib::types::Location {
                latitude: lat,
                longitude: lon,
                horizontal_accuracy: 10.0,
            };
            let content = if live_period == 0 {
                tdlib::enums::InputMessageContent::InputMessageLocation(
                    tdlib::types::InputMessageLocation { location },
                )
            } else {
                tdlib::enums::InputMessageContent::InputMessageLiveLocation(
                    tdlib::types::InputMessageLiveLocation {
                        location: tdlib::types::LiveLocation {
                            location,
                            live_period,
                            heading: 0,
                            proximity_alert_radius: 0,
                        },
                    },
                )
            };
            let reply_to = reply_to.clone();
            utils::spawn(clone!(#[weak] obj, #[weak] dialog, async move {
                match tdlib::functions::send_message(chat_id, utils::send_topic(thread_id, &reply_to), reply_to, None, content, client_id).await {
                    Ok(_) => {
                        obj.reset();
                        dialog.close();
                    }
                    Err(e) => utils::show_toast(&obj, format!("Location send failed: {}", e.message)),
                }
            }));
        }));

        tv.set_content(Some(&vbox));
        dialog.set_content(Some(&tv));
        dialog.present();
    }

    pub(super) fn show_share_contact_dialog(&self) {
        let Some(chat) = self.chat() else {
            return;
        };
        let Some(parent) = self.root().and_downcast::<gtk::Window>() else {
            return;
        };
        let chat_id = chat.id();
        let client_id = chat.session_().client_().id();
        let thread_id = self.active_thread_id();
        let reply_to = self.current_reply_to();
        let obj_weak = self.downgrade();
        let picker = crate::contacts::show_share_contact_picker_dialog(
            Some(&parent),
            Some(chat.session_()),
            move |contact| {
                let content = tdlib::enums::InputMessageContent::InputMessageContact(
                    tdlib::types::InputMessageContact { contact },
                );
                let reply_to = reply_to.clone();
                let obj_weak = obj_weak.clone();
                utils::spawn(async move {
                    match tdlib::functions::send_message(
                        chat_id,
                        utils::send_topic(thread_id, &reply_to),
                        reply_to,
                        None,
                        content,
                        client_id,
                    )
                    .await
                    {
                        Ok(_) => {
                            if let Some(obj) = obj_weak.upgrade() {
                                obj.reset();
                            }
                        }
                        Err(e) => {
                            if let Some(obj) = obj_weak.upgrade() {
                                utils::show_toast(
                                    &obj,
                                    format!("Contact send failed: {}", e.message),
                                );
                            }
                        }
                    }
                });
            },
        );
        picker.present();
    }

    pub(super) fn show_quick_snippets_dialog(&self) {
        let Some(parent) = self.root().and_downcast::<gtk::Window>() else {
            return;
        };
        let dialog = adw::Window::builder()
            .title(gettext("Quick Snippets (/)"))
            .modal(true)
            .transient_for(&parent)
            .default_width(480)
            .default_height(500)
            .build();

        let tv = adw::ToolbarView::new();
        tv.add_top_bar(&adw::HeaderBar::new());

        let vbox = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .margin_top(12)
            .margin_bottom(12)
            .margin_start(14)
            .margin_end(14)
            .build();

        let add_group = adw::PreferencesGroup::builder()
            .title(gettext("New or Update Snippet"))
            .description(gettext("Click a saved snippet to insert it, or type /trigger directly in any chat."))
            .build();
        let trigger_row = adw::EntryRow::builder().title(gettext("Slash Trigger (e.g. brb)")).build();
        let title_row = adw::EntryRow::builder().title(gettext("Label (Optional)")).build();
        let body_row = adw::EntryRow::builder().title(gettext("Message Text")).build();
        let save_btn = gtk::Button::with_label(&gettext("Save Snippet"));
        save_btn.add_css_class("suggested-action");
        save_btn.set_valign(gtk::Align::Center);
        body_row.add_suffix(&save_btn);
        add_group.add(&trigger_row);
        add_group.add(&title_row);
        add_group.add(&body_row);
        vbox.append(&add_group);

        let list_box = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .build();
        list_box.add_css_class("boxed-list");
        let sc = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&list_box)
            .build();
        vbox.append(&sc);

        let rebuild: std::rc::Rc<dyn Fn()> = {
            let list_weak = list_box.downgrade();
            let host_weak = self.downgrade();
            let dialog_weak = dialog.downgrade();
            std::rc::Rc::new(move || {
                let (Some(list), Some(host), Some(dlg)) =
                    (list_weak.upgrade(), host_weak.upgrade(), dialog_weak.upgrade())
                else {
                    return;
                };
                while let Some(c) = list.first_child() {
                    list.remove(&c);
                }
                let items = crate::snippets::load_snippets();
                if items.is_empty() {
                    let row = adw::ActionRow::builder()
                        .title(gettext("No snippets saved yet"))
                        .subtitle(gettext("Add a /trigger above to create reusable quick replies"))
                        .build();
                    list.append(&row);
                    return;
                }
                for snip in items {
                    let row = adw::ActionRow::builder()
                        .title(utils::escape(&format!("/{} — {}", snip.trigger, snip.title)))
                        .subtitle(utils::escape(&snip.body))
                        .activatable(true)
                        .build();
                    let body_clone = snip.body.clone();
                    row.connect_activated(clone!(#[weak] host, #[weak] dlg, move |_| {
                        host.prefill_text(&body_clone);
                        dlg.close();
                    }));
                    let del_btn = gtk::Button::from_icon_name("user-trash-symbolic");
                    del_btn.add_css_class("flat");
                    del_btn.set_valign(gtk::Align::Center);
                    let trig = snip.trigger.clone();
                    del_btn.connect_clicked(clone!(#[weak] list, #[weak] row, move |_| {
                        if crate::snippets::delete_snippet(&trig).is_ok() {
                            list.remove(&row);
                        }
                    }));
                    row.add_suffix(&del_btn);
                    list.append(&row);
                }
            })
        };
        rebuild();

        let rebuild_cb = rebuild.clone();
        save_btn.connect_clicked(clone!(#[weak(rename_to = obj)] self, #[weak] trigger_row, #[weak] title_row, #[weak] body_row, move |_| {
            match crate::snippets::upsert_snippet(&trigger_row.text(), &title_row.text(), &body_row.text()) {
                Ok(_) => {
                    trigger_row.set_text("");
                    title_row.set_text("");
                    body_row.set_text("");
                    rebuild_cb();
                }
                Err(e) => utils::show_toast(&obj, e),
            }
        }));

        tv.set_content(Some(&vbox));
        dialog.set_content(Some(&tv));
        dialog.present();
    }

    pub(super) fn show_send_as_dialog(&self) {
        let Some(chat) = self.chat() else {
            return;
        };
        let Some(parent) = self.root().and_downcast::<gtk::Window>() else {
            return;
        };
        let chat_id = chat.id();
        let session = chat.session_();
        let client_id = session.client_().id();

        utils::spawn(clone!(#[weak(rename_to = obj)] self, #[weak] parent, #[weak] session, async move {
            let senders = match tdlib::functions::get_chat_available_message_senders(chat_id, client_id).await {
                Ok(tdlib::enums::ChatMessageSenders::ChatMessageSenders(s)) => s.senders,
                Err(e) => {
                    utils::show_toast(&obj, format!("Send-as unavailable: {}", e.message));
                    return;
                }
            };
            if senders.is_empty() {
                utils::show_toast(&obj, gettext("Only your default account is available in this chat"));
                return;
            }

            let dialog = adw::Window::builder()
                .title(gettext("Send Message As"))
                .modal(true)
                .transient_for(&parent)
                .default_width(380)
                .default_height(320)
                .build();
            let tv = adw::ToolbarView::new();
            tv.add_top_bar(&adw::HeaderBar::new());
            let list = gtk::ListBox::builder()
                .selection_mode(gtk::SelectionMode::None)
                .margin_top(12)
                .margin_bottom(12)
                .margin_start(14)
                .margin_end(14)
                .build();
            list.add_css_class("boxed-list");

            for sender_item in senders {
                let sender = sender_item.sender;
                let (title, sub) = match &sender {
                    tdlib::enums::MessageSender::User(u) => {
                        let name = session
                            .try_user(u.user_id)
                            .map(|usr| crate::strings::user_display_name(&usr, true))
                            .unwrap_or_else(|| format!("User #{}", u.user_id));
                        (name, gettext("Personal Account"))
                    }
                    tdlib::enums::MessageSender::Chat(c) => {
                        let name = session
                            .try_chat(c.chat_id)
                            .map(|ch| ch.title())
                            .unwrap_or_else(|| format!("Channel #{}", c.chat_id));
                        (name, gettext("Channel / Group Identity"))
                    }
                };
                let row = adw::ActionRow::builder()
                    .title(utils::escape(&title))
                    .subtitle(utils::escape(&sub))
                    .activatable(true)
                    .build();
                row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
                let chosen = sender.clone();
                let chosen_title = title.clone();
                row.connect_activated(clone!(#[weak] obj, #[weak] dialog, move |_| {
                    let chosen = chosen.clone();
                    let chosen_title = chosen_title.clone();
                    utils::spawn(clone!(#[weak] obj, #[weak] dialog, async move {
                        match tdlib::functions::set_chat_message_sender(chat_id, chosen, client_id).await {
                            Ok(()) => {
                                utils::show_toast(&obj, format!("Now sending as {chosen_title}"));
                                dialog.close();
                            }
                            Err(e) => utils::show_toast(&obj, format!("Failed: {}", e.message)),
                        }
                    }));
                }));
                list.append(&row);
            }

            let sc = gtk::ScrolledWindow::builder()
                .hscrollbar_policy(gtk::PolicyType::Never)
                .vexpand(true)
                .child(&list)
                .build();
            tv.set_content(Some(&sc));
            dialog.set_content(Some(&tv));
            dialog.present();
        }));
    }

    pub(super) fn current_reply_to(&self) -> Option<tdlib::enums::InputMessageReplyTo> {
        utils::reply_to_message(self.imp().state.get().replying())
    }

    pub(super) fn show_create_poll_dialog(&self) {
        let Some(window) = self.root().and_downcast::<gtk::Window>() else {
            return;
        };
        let obj_weak = self.downgrade();
        let on_create: std::rc::Rc<dyn Fn(tdlib::enums::InputMessageContent)> =
            std::rc::Rc::new(move |content| {
                if let Some(obj) = obj_weak.upgrade() {
                    utils::spawn(clone!(#[weak] obj, async move {
                        obj.send_input_content(content, None).await;
                    }));
                }
            });
        build_create_poll_window(Some(&window), false, on_create).present();
    }


}

/// Index of the quiz's correct option among the non-empty options, for the 1-based number the
/// user picked among all option fields; `None` when that field is empty or out of range.
fn quiz_correct_index(entries: &[String], picked: i32) -> Option<i32> {
    let slot = usize::try_from(picked.checked_sub(1)?).ok()?;
    if entries.get(slot)?.trim().is_empty() {
        return None;
    }
    let before = entries[..slot].iter().filter(|e| !e.trim().is_empty()).count();
    i32::try_from(before).ok()
}

#[cfg(test)]
mod quiz_tests {
    use super::quiz_correct_index;

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn correct_index_skips_blank_fields() {
        let e = v(&["a", "", "b", " ", "c"]);
        assert_eq!(quiz_correct_index(&e, 1), Some(0));
        assert_eq!(quiz_correct_index(&e, 3), Some(1));
        assert_eq!(quiz_correct_index(&e, 5), Some(2));
        assert_eq!(quiz_correct_index(&e, 2), None);
        assert_eq!(quiz_correct_index(&e, 6), None);
        assert_eq!(quiz_correct_index(&e, 0), None);
    }
}
