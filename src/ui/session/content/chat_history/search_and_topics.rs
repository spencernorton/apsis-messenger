use super::*;

/// Where the forum topic list sits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TopicsPlacement {
    Side,
    Top,
    Hidden,
}

/// The forum-topics-layout setting, with the side list giving way to the top bar when narrow.
fn forum_topics_placement(mode: &str, narrow: bool) -> TopicsPlacement {
    match mode {
        "off" => TopicsPlacement::Hidden,
        "top" => TopicsPlacement::Top,
        _ if narrow => TopicsPlacement::Top,
        _ => TopicsPlacement::Side,
    }
}

/// Official clients do not list a General topic that an admin hid; closed topics stay listed.
fn topic_listed(topic: &tdlib::types::ForumTopic) -> bool {
    !topic.info.is_hidden
}

fn set_topic_badge(badge: &gtk::Label, count: i32) {
    badge.set_label(&count.to_string());
    badge.set_visible(count > 0);
}

/// Waits before asking again for a forum's topics that could not be fetched.
const TOPICS_RETRY_DELAYS: [std::time::Duration; 3] = [
    std::time::Duration::from_secs(2),
    std::time::Duration::from_secs(5),
    std::time::Duration::from_secs(15),
];

impl ChatHistory {
    pub(super) fn refresh_forum_topics(&self, chat: &model::Chat) {
        self.fetch_forum_topics(chat, 0);
    }

    /// `attempt` counts the fetches of this chat's topics that failed in a row.
    fn fetch_forum_topics(&self, chat: &model::Chat, attempt: usize) {
        let imp = self.imp();
        let seq = imp.topics_seq.get().wrapping_add(1);
        imp.topics_seq.set(seq);

        if !is_forum(chat) {
            self.clear_forum_topics();
            self.apply_forum_topics_layout();
            return;
        }

        // getForumTopics always asks the server; offline the cached chat shows until the list arrives.
        if imp.model.borrow().as_ref().is_some_and(|m| m.thread_filter() == model::PENDING_TOPIC) {
            glib::timeout_add_local_once(
                std::time::Duration::from_secs(3),
                clone!(#[weak(rename_to = obj)] self, move || {
                    let imp = obj.imp();
                    let pending = imp.model.borrow().as_ref().is_some_and(|m| m.thread_filter() == model::PENDING_TOPIC);
                    if imp.topics_seq.get() == seq && pending {
                        obj.set_active_topic(0, String::new(), false, false);
                        // No list yet: the previous forum's pane goes until this one's arrives.
                        obj.apply_forum_topics_layout();
                    }
                }),
            );
        }

        let chat_id = chat.id();
        let session = chat.session_();
        let client_id = session.client_().id();

        utils::spawn(clone!(#[weak(rename_to = obj)] self, #[weak] session, #[weak] chat, async move {
            // All pages; 500 topics is a guard against a reply that never ends.
            let mut topics = Vec::new();
            let mut failed = false;
            let (mut date, mut message_id, mut topic_id) = (0, 0, 0);
            while topics.len() < 500 {
                let data = match tdlib::functions::get_forum_topics(chat_id, String::new(), 0, false, false, date, message_id, topic_id, 100, client_id).await {
                    Ok(tdlib::enums::ForumTopics::ForumTopics(data)) => data,
                    Err(e) => {
                        log::warn!(
                            "getForumTopics failed for chat {chat_id} after {} topics (attempt {}): {} {}",
                            topics.len(),
                            attempt + 1,
                            e.code,
                            e.message
                        );
                        failed = true;
                        break;
                    }
                };
                if obj.imp().topics_seq.get() != seq {
                    return;
                }
                let next = (data.next_offset_date, data.next_offset_message_id, data.next_offset_forum_topic_id);
                let done = data.topics.is_empty() || next == (0, 0, 0);
                topics.extend(data.topics);
                if done {
                    break;
                }
                (date, message_id, topic_id) = next;
            }
            if obj.imp().topics_seq.get() != seq {
                return;
            }
            // Ask again while this chat stays open and nothing newer asked: a dropped request or
            // a session the server briefly refuses must not leave the forum without its topics.
            if failed {
                if let Some(delay) = TOPICS_RETRY_DELAYS.get(attempt) {
                    glib::timeout_add_local_once(
                        *delay,
                        clone!(#[weak] obj, #[weak] chat, move || {
                            if obj.imp().topics_seq.get() == seq && obj.chat().as_ref() == Some(&chat) {
                                obj.fetch_forum_topics(&chat, attempt + 1);
                            }
                        }),
                    );
                }
            }
            // A refresh of the open forum keeps its list and its topic; only a first load falls back.
            if failed && !obj.imp().topic_buttons.borrow().is_empty() {
                return;
            }
            // Load a waiting jump target so that its topic can be selected first.
            let jump = obj.imp().pending_jump_message_id.get();
            if jump != 0 {
                let _ = chat.fetch_message(jump).await;
                if obj.imp().topics_seq.get() != seq {
                    return;
                }
            }

            let emoji_slots = obj.show_forum_topics(topics);
            let mut unique_emoji_ids: Vec<i64> = Vec::new();
            for (custom_emoji_id, ..) in &emoji_slots {
                if !unique_emoji_ids.contains(custom_emoji_id) {
                    unique_emoji_ids.push(*custom_emoji_id);
                }
            }

            // Hydrate animated / custom emoji icons for forum topics (chunked <= 100 per Telegram limit)
            if !unique_emoji_ids.is_empty() {
                let mut by_id: std::collections::HashMap<i64, tdlib::types::Sticker> =
                    std::collections::HashMap::new();
                for chunk in unique_emoji_ids.chunks(100) {
                    match tdlib::functions::get_custom_emoji_stickers(chunk.to_vec(), client_id).await {
                        Ok(tdlib::enums::Stickers::Stickers(stickers_data)) => {
                            if obj.imp().topics_seq.get() != seq {
                                return;
                            }
                            for (idx, sticker) in stickers_data.stickers.into_iter().enumerate() {
                                if let tdlib::enums::StickerFullType::CustomEmoji(ref ce) = sticker.full_type {
                                    by_id.insert(ce.custom_emoji_id, sticker);
                                } else if let Some(&eid) = chunk.get(idx) {
                                    by_id.insert(eid, sticker);
                                }
                            }
                        }
                        Err(e) => {
                            log::warn!("get_custom_emoji_stickers failed for forum topics: {e:?}");
                        }
                    }
                }
                if obj.imp().topics_seq.get() != seq {
                    return;
                }
                for (eid, icon_bin, is_general, icon_color, topic_name) in emoji_slots {
                    if let Some(sticker) = by_id.get(&eid).cloned() {
                        let needs_repainting = matches!(
                            sticker.full_type,
                            tdlib::enums::StickerFullType::CustomEmoji(ref d) if d.needs_repainting
                        );
                        let fallback: gtk::Widget = if is_general {
                            let hash_lbl = gtk::Label::new(Some("#"));
                            hash_lbl.add_css_class("topic-general-icon");
                            hash_lbl.upcast()
                        } else {
                            build_topic_color_badge(icon_color, &topic_name).upcast()
                        };
                        let widget = ui::Sticker::new();
                        widget.set_longer_side_size(20);
                        widget.set_valign(gtk::Align::Center);
                        widget.set_halign(gtk::Align::Center);
                        if needs_repainting {
                            widget.add_css_class("needs-repainting");
                        }
                        widget.update_sticker_with_fallback(
                            sticker,
                            true,
                            session.clone(),
                            Some(fallback),
                        );
                        icon_bin.set_child(Some(&widget));
                    }
                }
            }
        }));
    }

    /// Renders the topic list from a get_forum_topics reply and selects a topic.
    /// Returns the icon slots that wait for a custom emoji.
    pub(crate) fn show_forum_topics(
        &self,
        topics: Vec<tdlib::types::ForumTopic>,
    ) -> Vec<(i64, adw::Bin, bool, i32, String)> {
        let imp = self.imp();
        self.clear_forum_topics();

        let mut topic_buttons: Vec<(i64, gtk::ToggleButton, gtk::Label)> = Vec::new();
        let mut emoji_slots: Vec<(i64, adw::Bin, bool, i32, String)> = Vec::new();

        for topic in topics.into_iter().filter(topic_listed) {
            let tid = topic.info.forum_topic_id as i64;
            let topic_name = topic.info.name.clone();
            let topic_closed = topic.info.is_closed;
            let topic_pinned = topic.is_pinned;
            let is_general = topic.info.is_general;
            let icon_color = topic.info.icon.color;
            let custom_emoji_id = topic.info.icon.custom_emoji_id;

            let pill_box = gtk::Box::builder()
                .orientation(gtk::Orientation::Horizontal)
                .spacing(6)
                .valign(gtk::Align::Center)
                .build();

            let icon_bin = adw::Bin::builder()
                .width_request(20)
                .height_request(20)
                .valign(gtk::Align::Center)
                .halign(gtk::Align::Center)
                .build();

            if is_general && custom_emoji_id == 0 {
                let hash_lbl = gtk::Label::new(Some("#"));
                hash_lbl.add_css_class("topic-general-icon");
                icon_bin.set_child(Some(&hash_lbl));
            } else {
                let fallback = build_topic_color_badge(icon_color, &topic_name);
                icon_bin.set_child(Some(&fallback));
            }

            if custom_emoji_id != 0 {
                emoji_slots.push((
                    custom_emoji_id,
                    icon_bin.clone(),
                    is_general,
                    icon_color,
                    topic_name.clone(),
                ));
            }

            pill_box.append(&icon_bin);

            let name_lbl = gtk::Label::builder()
                .label(topic_name.as_str())
                .single_line_mode(true)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .xalign(0.0)
                .hexpand(true)
                .build();
            name_lbl.add_css_class("topic-name");
            pill_box.append(&name_lbl);

            if topic_closed {
                let lock = gtk::Image::from_icon_name("changes-prevent-symbolic");
                lock.add_css_class("dim-label");
                lock.add_css_class("topic-lock");
                lock.set_tooltip_text(Some(&gettext("Closed topic")));
                pill_box.append(&lock);
            }

            let badge = gtk::Label::new(None);
            badge.add_css_class("unread-count");
            badge.add_css_class("topic-unread-badge");
            badge.set_valign(gtk::Align::Center);
            set_topic_badge(&badge, topic.unread_count);
            pill_box.append(&badge);

            let tbtn = gtk::ToggleButton::builder()
                .child(&pill_box)
                .build();
            tbtn.add_css_class("flat");
            tbtn.add_css_class("forum-topic-pill");
            if let Some((_, first, _)) = topic_buttons.first() {
                tbtn.set_group(Some(first));
            }
            let rclick_name = topic_name.clone();
            tbtn.connect_toggled(clone!(#[weak(rename_to = obj)] self, move |btn| {
                if btn.is_active() {
                    obj.set_active_topic(
                        tid,
                        topic_name.clone(),
                        topic_closed,
                        topic_pinned,
                    );
                }
            }));
            // Right-clicking any topic pill opens a cursor-anchored context menu directly
            // on that topic (New Topic, Rename, Pin/Unpin, Close/Reopen, Delete).
            let right_click = gtk::GestureClick::builder().button(3).build();
            right_click.connect_released(clone!(#[weak(rename_to = obj)] self, #[weak] tbtn, move |gesture, _, x, y| {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                obj.show_topic_context_menu(
                    &tbtn,
                    x,
                    y,
                    Some((tid, rclick_name.clone(), topic_closed, topic_pinned, is_general)),
                );
            }));
            tbtn.add_controller(right_click);
            imp.forum_topics_box.append(&tbtn);
            topic_buttons.push((tid, tbtn, badge));
        }
        imp.topic_buttons.replace(topic_buttons);

        if utils::setting_string("forum-topics-layout", "side") != "off" {
            self.select_default_topic();
        }
        self.apply_forum_topics_layout();
        emoji_slots
    }

    pub(super) fn clear_forum_topics(&self) {
        let imp = self.imp();
        while let Some(c) = imp.forum_topics_box.first_child() {
            imp.forum_topics_box.remove(&c);
        }
        imp.topic_buttons.borrow_mut().clear();
    }

    /// Selects the topic last shown in this chat, else the topic of a waiting jump target,
    /// else the topic of the last message, else the first listed one. With no topic listed
    /// the whole chat is shown, so a forum is never left blank.
    fn select_default_topic(&self) {
        let imp = self.imp();
        let chat = self.chat();
        let remembered = chat
            .as_ref()
            .and_then(|c| imp.last_topics.borrow().get(&c.id()).copied());
        let pick = imp
            .topic_buttons
            .borrow()
            .iter()
            .find(|(tid, ..)| Some(*tid) == remembered)
            .cloned()
            .or_else(|| {
                chat.as_ref()
                    .and_then(|c| c.message(imp.pending_jump_message_id.get()))
                    .and_then(|m| self.listed_topic(&m))
            })
            .or_else(|| {
                chat.as_ref()
                    .and_then(model::Chat::last_message)
                    .and_then(|m| self.listed_topic(&m))
            })
            .or_else(|| imp.topic_buttons.borrow().first().cloned());
        match pick {
            Some((_, button, _)) => button.set_active(true),
            None => self.set_active_topic(0, String::new(), false, false),
        }
    }

    /// The listed topic a message belongs to.
    pub(super) fn listed_topic(
        &self,
        message: &model::Message,
    ) -> Option<(i64, gtk::ToggleButton, gtk::Label)> {
        self.imp()
            .topic_buttons
            .borrow()
            .iter()
            .find(|(tid, ..)| model::message_in_thread(*tid, message))
            .cloned()
    }

    /// Topic badges come from when the chat was opened; count new messages of other topics.
    pub(super) fn count_unread_in_other_topic(&self, message: &model::Message) {
        // No topic selected (the whole-chat view or loading): nothing counts as unread elsewhere.
        if self.imp().active_thread_id.get() == 0 {
            return;
        }
        if let Some((tid, _, badge)) = self.listed_topic(message) {
            if tid != self.imp().active_thread_id.get() {
                set_topic_badge(&badge, badge.label().parse::<i32>().unwrap_or(0) + 1);
            }
        }
    }

    /// Puts the one topic list where the forum-topics-layout setting and the width say.
    pub(super) fn apply_forum_topics_layout(&self) {
        let imp = self.imp();
        let mode = utils::setting_string("forum-topics-layout", "side");
        let placement = forum_topics_placement(&mode, imp.topics_narrow.get());
        let side = placement == TopicsPlacement::Side;

        let panel = imp.forum_topics_panel.get();
        let frost = imp.forum_topics_frost.get();
        let in_side =
            imp.topics_split.sidebar().as_ref() == Some(frost.upcast_ref::<gtk::Widget>());
        // Reparenting drops the keyboard focus; it is given back at the end.
        let focus = self
            .root()
            .and_then(|r| r.focus())
            .filter(|w| w.is_ancestor(&panel));
        if side != in_side {
            // `frost` (and the panel in it) holds the widgets while they have no parent.
            if side {
                imp.forum_topics_revealer.set_child(gtk::Widget::NONE);
                imp.topics_split.set_sidebar(Some(&frost));
                panel.add_css_class("side");
            } else {
                imp.topics_split.set_sidebar(gtk::Widget::NONE);
                imp.forum_topics_revealer.set_child(Some(&frost));
                panel.remove_css_class("side");
            }
        }
        let (orientation, hpolicy, vpolicy, align, spacing) = if side {
            (gtk::Orientation::Vertical, gtk::PolicyType::Never, gtk::PolicyType::Automatic, gtk::Align::Fill, 2)
        } else {
            (gtk::Orientation::Horizontal, gtk::PolicyType::Automatic, gtk::PolicyType::Never, gtk::Align::Start, 6)
        };
        panel.set_orientation(orientation);
        imp.forum_topics_box.set_orientation(orientation);
        imp.forum_topics_box.set_halign(align);
        imp.forum_topics_box.set_spacing(spacing);
        imp.forum_topics_scroller.set_policy(hpolicy, vpolicy);
        imp.forum_topics_scroller.set_vexpand(side);
        // Pills keep their whole title in the bar; rows ellipsise in the side list.
        if let Some(viewport) = imp.forum_topics_scroller.child().and_downcast::<gtk::Viewport>() {
            viewport.set_hscroll_policy(if side {
                gtk::ScrollablePolicy::Minimum
            } else {
                gtk::ScrollablePolicy::Natural
            });
        }

        let has_topics = !imp.topic_buttons.borrow().is_empty();
        let show_panel = has_topics || self.chat().is_some_and(|c| is_forum(&c));
        imp.topics_split.set_show_sidebar(show_panel && side);
        imp.forum_topics_revealer
            .set_reveal_child(show_panel && placement == TopicsPlacement::Top);
        self.sync_toolbar_insets();

        // "off" shows the whole group as one conversation; leaving "off" selects a topic again.
        let pending = imp
            .model
            .borrow()
            .as_ref()
            .is_some_and(|m| m.thread_filter() == model::PENDING_TOPIC);
        if mode == "off" {
            if imp.active_thread_id.get() != 0 || pending {
                let buttons = imp.topic_buttons.borrow().clone();
                for (_, button, _) in buttons {
                    button.set_active(false);
                }
                self.set_active_topic(0, String::new(), false, false);
            }
        } else if imp.active_thread_id.get() == 0 && has_topics {
            self.select_default_topic();
        }
        // Only to a list that is shown; otherwise GTK moves the focus on. Through no focus, so
        // that GTK rebuilds the focus chain along the new parents (Tab goes on from the row).
        if let Some(focus) =
            focus.filter(|w| w.is_visible() && has_topics && placement != TopicsPlacement::Hidden)
        {
            if let Some(root) = self.root() {
                root.set_focus(gtk::Widget::NONE);
            }
            focus.grab_focus();
        }
    }

    pub(super) fn set_active_topic(&self, thread_id: i64, name: String, is_closed: bool, is_pinned: bool) {
        let imp = self.imp();
        // A rebuilt list selects the open topic (or, empty, the whole chat) again: its name and
        // state may change, its rows and the reading position stay.
        let shown = imp.active_thread_id.get() == thread_id
            && imp.model.borrow().as_ref().is_some_and(|m| m.thread_filter() == thread_id);
        imp.active_thread_id.set(thread_id);
        imp.active_topic_name.replace(name);
        imp.active_topic_is_closed.set(is_closed);
        imp.active_topic_is_pinned.set(is_pinned);
        if thread_id != 0 {
            if let Some(chat) = self.chat() {
                imp.last_topics.borrow_mut().insert(chat.id(), thread_id);
            }
        }
        if !shown {
            self.select_forum_topic(thread_id);
        } else if let Some((_, _, badge)) = imp.topic_buttons.borrow().iter().find(|(tid, ..)| *tid == thread_id) {
            set_topic_badge(badge, 0);
        }
    }

    pub(super) fn select_forum_topic(&self, thread_id: i64) {
        let imp = self.imp();
        // What is selected would stay so out of sight, and Delete would remove it.
        self.exit_selection_mode();
        imp.is_auto_scrolling.set(false);
        imp.last_scroll_value.set(0.0);
        // A message without a topic goes to General.
        imp.chat_action_bar.set_active_thread_id(if thread_id == model::GENERAL_FORUM_TOPIC_ID {
            0
        } else {
            thread_id
        });
        if let Some((_, _, badge)) = imp.topic_buttons.borrow().iter().find(|(tid, ..)| *tid == thread_id) {
            set_topic_badge(badge, 0);
        }
        if let Some(model) = imp.model.borrow().clone() {
            model.set_thread_filter(thread_id);
            imp.is_loading_messages.set(true);
            let gate = self.close_view_gate();
            utils::spawn(clone!(#[weak(rename_to = obj)] self, #[weak] model, async move {
                let _gate = gate;
                if thread_id == 0 {
                    // The whole chat must be one unbroken stretch, but the cache holds topic pages.
                    let _ = model.reset_to_latest().await;
                }
                let imp = obj.imp();
                // The scroll handler cannot ask for more while the rows are shorter than the view, and
                // TDLib may return fewer messages than asked, so read on until they are sure to fill it.
                let rows_to_fill = (imp.scrolled_window.height() / 36) as u32;
                for _ in 0..4 {
                    if !matches!(model.load_older_messages(30).await, Ok(true))
                        || model.thread_filter() != thread_id
                        || model.n_items() > rows_to_fill
                    {
                        break;
                    }
                }
                // A newer chat or topic owns the loading state now.
                if imp.model.borrow().as_ref() != Some(&model) || model.thread_filter() != thread_id {
                    return;
                }
                imp.is_loading_messages.set(false);
                // While the whole chat only stands in for a topic list still on its way, a jump
                // target stays for the topic that list selects.
                let stand_in = thread_id == 0
                    && imp.topic_buttons.borrow().is_empty()
                    && utils::setting_string("forum-topics-layout", "side") != "off";
                let jump = if stand_in {
                    imp.pending_jump_message_id.get()
                } else {
                    imp.pending_jump_message_id.replace(0)
                };
                match jump {
                    0 => obj.scroll_down(),
                    message_id => obj.scroll_to_message(message_id),
                }
                obj.view_messages();
            }));
        }
    }

    /// The composer, for the QA sandbox.
    #[cfg(feature = "qa")]
    pub(crate) fn qa_chat_action_bar(&self) -> ui::ChatActionBar {
        self.imp().chat_action_bar.get()
    }

    /// Shows the pinned-message bar with `text`, as a chat with a pinned message has it.
    #[cfg(feature = "qa")]
    pub(crate) fn qa_show_pinned_banner(&self, text: &str) {
        let imp = self.imp();
        imp.pinned_message_label.set_label(text);
        imp.pinned_banner_revealer.set_reveal_child(true);
    }

    /// The topic list as the QA sandbox sees it.
    #[cfg(feature = "qa")]
    pub(crate) fn qa_forum_topics_state(&self) -> serde_json::Value {
        let imp = self.imp();
        let mut listed = Vec::new();
        let mut selected = Vec::new();
        let mut locked = Vec::new();
        let mut badges = serde_json::Map::new();
        let mut icon_slots_ok = true;
        // Read the widgets the user sees, so an entry added to the box outside topic_buttons shows up too.
        let mut row = imp.forum_topics_box.first_child();
        while let Some(button) = row {
            row = button.next_sibling();
            let pill = button.downcast_ref::<gtk::ToggleButton>().and_then(|b| b.child());
            let mut badge = None;
            // A button with a plain label (as v0.10.1's "All Topics" was) is listed under that text.
            let mut title = pill
                .as_ref()
                .and_then(|p| p.downcast_ref::<gtk::Label>())
                .map_or_else(String::new, |l| l.label().to_string());
            let mut child = pill.as_ref().and_then(gtk::Widget::first_child);
            icon_slots_ok &= child.as_ref().is_some_and(|icon| icon.width() >= 20 && icon.height() >= 20);
            while let Some(widget) = child {
                if let Some(label) = widget.downcast_ref::<gtk::Label>().filter(|l| l.has_css_class("topic-name")) {
                    title = label.label().to_string();
                }
                if widget.has_css_class("topic-lock") {
                    locked.push(title.clone());
                }
                if let Some(label) = widget.downcast_ref::<gtk::Label>().filter(|l| l.has_css_class("topic-unread-badge")) {
                    badge = Some(label.clone());
                }
                child = widget.next_sibling();
            }
            if button.downcast_ref::<gtk::ToggleButton>().is_some_and(|b| b.is_active()) {
                selected.push(title.clone());
            }
            if let Some(badge) = badge.filter(|b| b.is_visible()) {
                badges.insert(title.clone(), badge.label().to_string().into());
            }
            listed.push(title);
        }
        let mode = utils::setting_string("forum-topics-layout", "side");
        let panel = imp.forum_topics_panel.get();
        // Where the composer and the topic list sit in this widget, to see that they do not overlap.
        let bounds = |w: &gtk::Widget| {
            w.compute_bounds(self)
                .map(|b| (b.x().round() as i64, (b.x() + b.width()).round() as i64))
        };
        let (composer_left, composer_right) =
            bounds(imp.composer_clamp.upcast_ref()).unwrap_or((-1, -1));
        let (_, panel_right) = bounds(imp.forum_topics_frost.upcast_ref()).unwrap_or((-1, -1));
        let (pinned_left, _) = bounds(imp.pinned_banner_revealer.upcast_ref()).unwrap_or((-1, -1));
        let topic_rows_top = imp
            .forum_topics_scroller
            .compute_bounds(self)
            .map_or(-1, |b| b.y().round() as i64);
        serde_json::json!({
            "placement": format!("{:?}", forum_topics_placement(&mode, imp.topics_narrow.get())).to_lowercase(),
            "panel_in_side_pane": imp.topics_split.sidebar().as_ref() == Some(imp.forum_topics_frost.upcast_ref::<gtk::Widget>()),
            "side_shown": imp.topics_split.shows_sidebar(),
            "top_shown": imp.forum_topics_revealer.reveals_child(),
            "panel_mapped": panel.is_mapped(),
            "panel_width": panel.width(),
            "panel_height": panel.height(),
            "history_width": imp.scrolled_window.width(),
            "bubble_max_width": self.bubble_max_width(),
            "listed": listed,
            "selected": selected,
            "locked": locked,
            "badges": badges,
            "icon_slots_ok": icon_slots_ok,
            "composer_thread_id": imp.chat_action_bar.active_thread_id(),
            "composer_left": composer_left,
            "composer_right": composer_right,
            "panel_right": panel_right,
            "pinned_shown": imp.pinned_banner_revealer.reveals_child(),
            "pinned_left": pinned_left,
            "topic_rows_top": topic_rows_top,
            "header_height": imp.chat_toolbar_view.top_bar_height(),
            // Beside the side list the conversation column must fit, or the window cannot narrow
            // to where the list moves to the top bar.
            "min_widths": {
                "composer": imp.composer_clamp.measure(gtk::Orientation::Horizontal, -1).0,
                "column": imp.chat_column_view.measure(gtk::Orientation::Horizontal, -1).0,
                "whole": self.measure(gtk::Orientation::Horizontal, -1).0,
            },
            "topics_bottom_inset": imp.forum_topics_scroller.margin_bottom(),
            "width": self.width(),
        })
    }
}

fn build_topic_color_badge(color: i32, topic_name: &str) -> gtk::DrawingArea {
    let initial = topic_name
        .chars()
        .find(|c| !c.is_whitespace())
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "#".to_string());
    let rgb = if color == 0 { 0x6FB9F0 } else { color };
    let area = gtk::DrawingArea::builder()
        .content_width(18)
        .content_height(18)
        .valign(gtk::Align::Center)
        .halign(gtk::Align::Center)
        .build();
    area.set_draw_func(move |_, cr, width, height| {
        let r = ((rgb >> 16) & 0xFF) as f64 / 255.0;
        let g = ((rgb >> 8) & 0xFF) as f64 / 255.0;
        let b = (rgb & 0xFF) as f64 / 255.0;
        let w = width as f64;
        let h = height as f64;
        let radius = (w.min(h) / 2.0 - 0.5).max(3.0);
        use std::{f64 as fp};
        cr.set_source_rgb(r, g, b);
        cr.arc(w / 2.0, h / 2.0, radius, 0.0, fp::consts::TAU);
        let _ = cr.fill();

        cr.set_source_rgb(1.0, 1.0, 1.0);
        cr.select_font_face("Sans", gtk::cairo::FontSlant::Normal, gtk::cairo::FontWeight::Bold);
        cr.set_font_size((h * 0.56).max(9.0));
        if let Ok(ext) = cr.text_extents(&initial) {
            let x = (w - ext.width()) / 2.0 - ext.x_bearing();
            let y = (h - ext.height()) / 2.0 - ext.y_bearing();
            cr.move_to(x, y);
            let _ = cr.show_text(&initial);
        }
    });
    area
}

impl ChatHistory {
    pub(super) fn toggle_search(&self) {
        let imp = self.imp();
        let enable = !imp.search_bar.is_search_mode();
        imp.search_bar.set_search_mode(enable);
        if enable {
            imp.search_entry.grab_focus();
        }
    }

    pub(super) fn clear_search_state(&self) {
        let imp = self.imp();
        imp.search_seq.set(imp.search_seq.get().wrapping_add(1));
        imp.search_query.replace(String::new());
        imp.search_results.borrow_mut().clear();
        imp.search_index.set(0);
        imp.search_total_count.set(0);
        imp.search_next_from_id.set(0);
        imp.search_loading_more.set(false);
        imp.search_status_label.set_visible(false);
        imp.search_status_label.set_label("");
        imp.search_prev_button.set_sensitive(false);
        imp.search_next_button.set_sensitive(false);
        if !imp.search_entry.text().is_empty() && !imp.search_bar.is_search_mode() {
            imp.search_entry.set_text("");
        }
    }

    pub(super) fn perform_in_chat_search(&self, query: String) {
        let imp = self.imp();
        let seq = imp.search_seq.get().wrapping_add(1);
        imp.search_seq.set(seq);
        imp.search_loading_more.set(false);

        let trimmed = query.trim().to_string();
        let filter = self.selected_in_chat_search_filter();
        if trimmed.is_empty() && filter.is_none() {
            imp.search_query.replace(String::new());
            imp.search_results.borrow_mut().clear();
            imp.search_index.set(0);
            imp.search_total_count.set(0);
            imp.search_next_from_id.set(0);
            imp.search_status_label.set_visible(false);
            imp.search_prev_button.set_sensitive(false);
            imp.search_next_button.set_sensitive(false);
            return;
        }

        let Some(chat) = self.chat() else {
            return;
        };
        imp.search_query.replace(trimmed.clone());
        let chat_id = chat.id();
        let client_id = chat.session_().client_().id();

        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            let res = tdlib::functions::search_chat_messages(
                chat_id,
                None,
                trimmed,
                None,
                0,
                0,
                50,
                filter,
                client_id,
            )
            .await;

            if obj.imp().search_seq.get() != seq {
                return;
            }

            let imp = obj.imp();
            match res {
                Ok(tdlib::enums::FoundChatMessages::FoundChatMessages(found)) => {
                    let ids: Vec<i64> = found.messages.into_iter().map(|m| m.id).collect();
                    let count = ids.len();
                    imp.search_total_count.set(found.total_count);
                    imp.search_next_from_id.set(found.next_from_message_id);
                    imp.search_results.replace(ids);
                    imp.search_index.set(0);

                    if count == 0 {
                        imp.search_status_label.set_label(&gettext("No results"));
                        imp.search_status_label.set_visible(true);
                        imp.search_prev_button.set_sensitive(false);
                        imp.search_next_button.set_sensitive(false);
                    } else {
                        obj.update_search_navigation();
                        if let Some(&first_id) = imp.search_results.borrow().first() {
                            obj.scroll_to_message(first_id);
                        }
                    }
                }
                Err(e) => {
                    log::warn!("Failed to search chat messages: {e:?}");
                }
            }
        }));
    }

    pub(super) fn step_search_match(&self, older: bool) {
        let imp = self.imp();
        let len = imp.search_results.borrow().len();
        if len == 0 || imp.search_loading_more.get() {
            return;
        }
        let cur = imp.search_index.get();
        if older && cur + 1 >= len {
            let next_from = imp.search_next_from_id.get();
            if next_from != 0 {
                let Some(chat) = self.chat() else {
                    return;
                };
                let query = imp.search_query.borrow().clone();
                let filter = self.selected_in_chat_search_filter();
                if query.is_empty() && filter.is_none() {
                    return;
                }
                imp.search_loading_more.set(true);
                let seq = imp.search_seq.get();
                let chat_id = chat.id();
                let client_id = chat.session_().client_().id();

                utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
                    let res = tdlib::functions::search_chat_messages(
                        chat_id,
                        None,
                        query,
                        None,
                        next_from,
                        0,
                        50,
                        filter,
                        client_id,
                    )
                    .await;

                    if obj.imp().search_seq.get() != seq {
                        return;
                    }
                    let imp = obj.imp();
                    imp.search_loading_more.set(false);

                    if let Ok(tdlib::enums::FoundChatMessages::FoundChatMessages(found)) = res {
                        imp.search_next_from_id.set(found.next_from_message_id);
                        if found.total_count > 0 {
                            imp.search_total_count.set(found.total_count);
                        }
                        let new_ids: Vec<i64> = found.messages.into_iter().map(|m| m.id).collect();
                        if !new_ids.is_empty() {
                            imp.search_results.borrow_mut().extend(new_ids);
                            let next_idx = cur + 1;
                            imp.search_index.set(next_idx);
                            obj.update_search_navigation();
                            if let Some(id) = imp.search_results.borrow().get(next_idx).copied() {
                                obj.scroll_to_message(id);
                            }
                        } else {
                            obj.update_search_navigation();
                        }
                    }
                }));
            }
            return;
        }

        let next = if older {
            (cur + 1).min(len - 1)
        } else {
            cur.saturating_sub(1)
        };
        if next == cur {
            return;
        }
        imp.search_index.set(next);
        self.update_search_navigation();
        let target_id = imp.search_results.borrow().get(next).copied();
        if let Some(id) = target_id {
            self.scroll_to_message(id);
        }
    }

    pub(super) fn update_search_navigation(&self) {
        let imp = self.imp();
        let len = imp.search_results.borrow().len();
        let idx = imp.search_index.get();
        if len == 0 {
            imp.search_status_label.set_visible(false);
            imp.search_prev_button.set_sensitive(false);
            imp.search_next_button.set_sensitive(false);
        } else {
            let total = usize::try_from(imp.search_total_count.get()).unwrap_or(0).max(len);
            imp.search_status_label
                .set_label(&format!("{} / {}", idx + 1, total));
            imp.search_status_label.set_visible(true);
            imp.search_prev_button
                .set_sensitive(idx + 1 < len || imp.search_next_from_id.get() != 0);
            imp.search_next_button.set_sensitive(idx > 0);
        }
    }


    /// Opens a cursor-anchored right-click context menu for either a specific topic row
    /// (`Some((tid, name, is_closed, is_pinned, is_general))`) or empty topics sidebar space (`None`).
    pub(super) fn show_topic_context_menu(
        &self,
        anchor: &impl IsA<gtk::Widget>,
        x: f64,
        y: f64,
        target: Option<(i64, String, bool, bool, bool)>,
    ) {
        let imp = self.imp();
        if let Some(prev) = imp.topic_context_popover.take() {
            prev.popdown();
            prev.unparent();
        }

        let popover = gtk::Popover::new();
        popover.add_css_class("menu");
        popover.set_has_arrow(false);
        popover.set_autohide(true);
        popover.set_halign(gtk::Align::Start);
        popover.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));

        let menu_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(6)
            .margin_end(6)
            .build();
        menu_box.add_css_class("topic-context-menu");

        let make_item = |icon_name: &str, label: &str, destructive: bool| -> gtk::Button {
            let row = gtk::Box::builder()
                .orientation(gtk::Orientation::Horizontal)
                .spacing(9)
                .build();
            let icon = gtk::Image::from_icon_name(icon_name);
            icon.set_pixel_size(14);
            let lbl = gtk::Label::builder()
                .label(label)
                .xalign(0.0)
                .hexpand(true)
                .build();
            row.append(&icon);
            row.append(&lbl);
            let btn = gtk::Button::builder().child(&row).build();
            btn.add_css_class("flat");
            btn.add_css_class("topic-context-item");
            btn.set_halign(gtk::Align::Fill);
            if destructive {
                btn.add_css_class("error");
            }
            btn
        };

        let new_btn = make_item("list-add-symbolic", &gettext("New Topic…"), false);
        new_btn.connect_clicked(clone!(#[weak(rename_to = obj)] self, #[weak] popover, move |_| {
            popover.popdown();
            obj.show_new_topic_dialog();
        }));
        menu_box.append(&new_btn);

        if let Some((tid, name, is_closed, is_pinned, is_general)) = target {
            menu_box.append(&gtk::Separator::new(gtk::Orientation::Horizontal));

            let rename_btn = make_item("document-edit-symbolic", &gettext("Rename Topic…"), false);
            let rename_name = name.clone();
            rename_btn.connect_clicked(clone!(#[weak(rename_to = obj)] self, #[weak] popover, move |_| {
                popover.popdown();
                obj.show_rename_topic_dialog_for(tid, rename_name.clone());
            }));
            menu_box.append(&rename_btn);

            if !is_general {
                let pin_btn = make_item(
                    "view-pin-symbolic",
                    &if is_pinned {
                        gettext("Unpin Topic")
                    } else {
                        gettext("Pin Topic")
                    },
                    false,
                );
                pin_btn.connect_clicked(clone!(#[weak(rename_to = obj)] self, #[weak] popover, move |_| {
                    popover.popdown();
                    obj.toggle_topic_pinned_for(tid, is_pinned);
                }));
                menu_box.append(&pin_btn);
            }

            let close_btn = make_item(
                if is_closed {
                    "changes-allow-symbolic"
                } else {
                    "changes-prevent-symbolic"
                },
                &if is_closed {
                    gettext("Reopen Topic")
                } else {
                    gettext("Close Topic")
                },
                false,
            );
            close_btn.connect_clicked(clone!(#[weak(rename_to = obj)] self, #[weak] popover, move |_| {
                popover.popdown();
                obj.toggle_topic_closed_for(tid, is_closed);
            }));
            menu_box.append(&close_btn);

            if !is_general {
                menu_box.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
                let del_btn = make_item("user-trash-symbolic", &gettext("Delete Topic…"), true);
                let del_name = name.clone();
                del_btn.connect_clicked(clone!(#[weak(rename_to = obj)] self, #[weak] popover, move |_| {
                    popover.popdown();
                    obj.show_delete_topic_dialog_for(tid, del_name.clone());
                }));
                menu_box.append(&del_btn);
            }
        } else {
            menu_box.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
            let mode = utils::setting_string("forum-topics-layout", "side");
            let switch_label = if mode == "top" {
                gettext("Topics on Side")
            } else {
                gettext("Topics on Top Bar")
            };
            let next_mode = if mode == "top" { "side" } else { "top" };
            let layout_btn = make_item("view-list-symbolic", &switch_label, false);
            layout_btn.connect_clicked(clone!(#[weak(rename_to = obj)] self, #[weak] popover, move |_| {
                popover.popdown();
                let settings = utils::ApsisSettings::default();
                if utils::has_setting_key(&settings, "forum-topics-layout") {
                    let _ = settings.set_string("forum-topics-layout", next_mode);
                }
                obj.apply_forum_topics_layout();
            }));
            menu_box.append(&layout_btn);

            let hide_btn = make_item("window-close-symbolic", &gettext("Hide Topics Panel"), false);
            hide_btn.connect_clicked(clone!(#[weak(rename_to = obj)] self, #[weak] popover, move |_| {
                popover.popdown();
                obj.toggle_forum_topics_panel();
            }));
            menu_box.append(&hide_btn);
        }

        popover.set_child(Some(&menu_box));
        popover.set_parent(anchor);
        popover.connect_closed(clone!(#[weak(rename_to = obj)] self, move |pop| {
            let mut slot = obj.imp().topic_context_popover.borrow_mut();
            if slot.as_ref() == Some(pop) {
                *slot = None;
            }
            pop.unparent();
        }));
        imp.topic_context_popover.replace(Some(popover.clone()));
        popover.popup();
    }

    pub(super) fn refresh_topics_for_current_chat(&self) {
        if let Some(chat) = self.chat() {
            self.refresh_forum_topics(&chat);
        }
    }

    pub(super) fn refresh_topic_actions(&self) {
        let chat = self.chat();
        let forum = chat.as_ref().is_some_and(is_forum);
        let can_enable = chat.as_ref().is_some_and(|c| match c.chat_type() {
            model::ChatType::BasicGroup(bg) => matches!(
                bg.status().0,
                tdlib::enums::ChatMemberStatus::Creator(_)
                    | tdlib::enums::ChatMemberStatus::Administrator(_)
            ),
            model::ChatType::Supergroup(sg) if !sg.is_channel() && !sg.is_forum() => matches!(
                sg.status().0,
                tdlib::enums::ChatMemberStatus::Creator(_)
                    | tdlib::enums::ChatMemberStatus::Administrator(_)
            ),
            _ => false,
        });
        self.action_set_enabled("chat-history.new-topic", forum);
        self.action_set_enabled("chat-history.toggle-topics-panel", forum);
        self.action_set_enabled("chat-history.enable-topics", can_enable);
        self.imp().topics_toggle_button.set_visible(forum && !self.imp().compact.get());
    }

    pub(super) fn toggle_forum_topics_panel(&self) {
        if !self.chat().is_some_and(|c| is_forum(&c)) {
            return;
        }
        let settings = utils::ApsisSettings::default();
        if utils::has_setting_key(&settings, "forum-topics-layout") {
            let current = settings.string("forum-topics-layout");
            let next = if current == "off" { "side" } else { "off" };
            let _ = settings.set_string("forum-topics-layout", next);
        }
        self.apply_forum_topics_layout();
    }

    pub(super) fn confirm_enable_group_topics(&self) {
        let Some(chat) = self.chat() else {
            return;
        };
        let chat_id = chat.id();
        let client_id = chat.session_().client_().id();
        let supergroup_id_opt = match chat.chat_type() {
            model::ChatType::Supergroup(sg) if !sg.is_channel() && !sg.is_forum() => {
                Some(sg.id())
            }
            model::ChatType::BasicGroup(_) => None,
            _ => return,
        };
        let parent = self.parent_window();
        let weak_self = self.downgrade();
        let body = if supergroup_id_opt.is_some() {
            gettext(
                "Enable Topics (Forum mode) so members can organize conversations into separate topic threads.",
            )
        } else {
            gettext(
                "This upgrades the group to a supergroup and enables Topics so members can create and open separate topic threads.",
            )
        };
        ui::helpers::show_confirm_dialog(
            parent.as_ref(),
            &gettext("Enable Topics in Group?"),
            &body,
            &gettext("Enable Topics"),
            false,
            move || {
                let Some(obj) = weak_self.upgrade() else {
                    return;
                };
                utils::spawn(clone!(#[weak] obj, async move {
                    if let Some(sg_id) = supergroup_id_opt {
                        match tdlib::functions::toggle_supergroup_is_forum(
                            sg_id, true, false, false, client_id,
                        )
                        .await
                        {
                            Ok(()) => {
                                let settings = utils::ApsisSettings::default();
                                if utils::has_setting_key(&settings, "forum-topics-layout")
                                    && settings.string("forum-topics-layout") == "off"
                                {
                                    let _ = settings.set_string("forum-topics-layout", "side");
                                }
                                utils::show_toast(&obj, gettext("Topics enabled for this group"));
                                obj.refresh_header_subtitle();
                                obj.refresh_topic_actions();
                                obj.refresh_topics_for_current_chat();
                            }
                            Err(e) => {
                                utils::show_toast(
                                    &obj,
                                    gettext_f(
                                        "Could not enable Topics: {error}",
                                        &[("error", &e.message)],
                                    ),
                                );
                            }
                        }
                    } else {
                        match tdlib::functions::upgrade_basic_group_chat_to_supergroup_chat(
                            chat_id, client_id,
                        )
                        .await
                        {
                            Ok(tdlib::enums::Chat::Chat(upgraded)) => {
                                let new_chat_id = upgraded.id;
                                let sg_id = match upgraded.r#type {
                                    tdlib::enums::ChatType::Supergroup(sg) => {
                                        Some(sg.supergroup_id)
                                    }
                                    _ => None,
                                };
                                if let Some(sg_id) = sg_id {
                                    match tdlib::functions::toggle_supergroup_is_forum(
                                        sg_id, true, false, false, client_id,
                                    )
                                    .await
                                    {
                                        Ok(()) => {
                                            let settings = utils::ApsisSettings::default();
                                            if utils::has_setting_key(
                                                &settings,
                                                "forum-topics-layout",
                                            ) && settings.string("forum-topics-layout") == "off"
                                            {
                                                let _ = settings
                                                    .set_string("forum-topics-layout", "side");
                                            }
                                            utils::show_toast(
                                                &obj,
                                                gettext("Topics enabled for this group"),
                                            );
                                            if let Some(win) = obj
                                                .parent_window()
                                                .and_downcast::<ui::Window>()
                                            {
                                                win.select_chat(client_id, new_chat_id);
                                            }
                                        }
                                        Err(e) => {
                                            utils::show_toast(
                                                &obj,
                                                gettext_f(
                                                    "Group upgraded, but could not enable Topics: {error}",
                                                    &[("error", &e.message)],
                                                ),
                                            );
                                        }
                                    }
                                }
                            }
                            Err(e) => {
                                utils::show_toast(
                                    &obj,
                                    gettext_f(
                                        "Could not enable Topics: {error}",
                                        &[("error", &e.message)],
                                    ),
                                );
                            }
                        }
                    }
                }));
            },
        );
    }

    pub(super) fn show_new_topic_dialog(&self) {
        let Some(window) = self.parent_window() else {
            return;
        };
        let Some(chat) = self.chat() else {
            return;
        };
        let chat_id = chat.id();
        let client_id = chat.session_().client_().id();

        let dialog = adw::Window::builder()
            .title(gettext("New Topic"))
            .modal(true)
            .transient_for(&window)
            .default_width(400)
            .build();
        crate::theme::mark_reading_surface(&dialog);

        let toolbar_view = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();
        let create_button = gtk::Button::builder()
            .label(gettext("_Create"))
            .use_underline(true)
            .build();
        create_button.add_css_class("suggested-action");
        header.pack_end(&create_button);
        toolbar_view.add_top_bar(&header);

        let form = gtk::Box::builder()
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
        let name_row = adw::EntryRow::builder()
            .title(gettext("Topic Name"))
            .build();
        list.append(&name_row);
        form.append(&list);

        let color_label = gtk::Label::builder()
            .label(gettext("Icon Color"))
            .xalign(0.0)
            .build();
        color_label.add_css_class("caption-heading");
        form.append(&color_label);

        const TOPIC_COLORS: [i32; 6] = [0x6FB9F0, 0xFFD67E, 0xCB86DB, 0x8EEE98, 0xFF93B2, 0xFB6F5F];
        let selected_color = std::rc::Rc::new(Cell::new(TOPIC_COLORS[0]));
        let swatches = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(6)
            .build();
        let mut leader: Option<gtk::ToggleButton> = None;
        for (index, color) in TOPIC_COLORS.iter().copied().enumerate() {
            let area = gtk::DrawingArea::builder()
                .content_width(20)
                .content_height(20)
                .build();
            area.set_draw_func(move |_, cr, width, height| {
                let r = ((color >> 16) & 0xFF) as f64 / 255.0;
                let g = ((color >> 8) & 0xFF) as f64 / 255.0;
                let b = (color & 0xFF) as f64 / 255.0;
                cr.set_source_rgb(r, g, b);
                let radius = (width.min(height) as f64) / 2.0 - 1.0;
                use std::{f64 as fp};
                cr.arc(
                    width as f64 / 2.0,
                    height as f64 / 2.0,
                    radius.max(2.0),
                    0.0,
                    fp::consts::TAU,
                );
                let _ = cr.fill();
            });
            let button = gtk::ToggleButton::builder()
                .child(&area)
                .tooltip_text(format!("#{color:06X}"))
                .build();
            button.add_css_class("flat");
            button.add_css_class("circular");
            if index == 0 {
                button.set_active(true);
                leader = Some(button.clone());
            } else if let Some(first) = leader.as_ref() {
                button.set_group(Some(first));
            }
            let selected = selected_color.clone();
            button.connect_toggled(move |btn| {
                if btn.is_active() {
                    selected.set(color);
                }
            });
            swatches.append(&button);
        }
        form.append(&swatches);
        toolbar_view.set_content(Some(&form));
        dialog.set_content(Some(&toolbar_view));

        let submit_create = clone!(#[weak(rename_to = obj)] self, #[weak] dialog, #[weak] name_row, #[strong] selected_color, move || {
                let name = name_row.text().trim().to_string();
                if name.is_empty() {
                    utils::show_toast(&obj, gettext("Enter a topic name first"));
                    return;
                }
                let icon = tdlib::types::ForumTopicIcon {
                    color: selected_color.get(),
                    custom_emoji_id: 0,
                };
                dialog.close();
                utils::spawn(clone!(#[weak] obj, async move {
                    match tdlib::functions::create_forum_topic(chat_id, name, false, icon, client_id)
                        .await
                    {
                        Ok(tdlib::enums::ForumTopicInfo::ForumTopicInfo(info)) => {
                            let new_tid = i64::from(info.forum_topic_id);
                            obj.imp().last_topics.borrow_mut().insert(chat_id, new_tid);
                            let settings = utils::ApsisSettings::default();
                            if utils::has_setting_key(&settings, "forum-topics-layout")
                                && settings.string("forum-topics-layout") == "off"
                            {
                                let _ = settings.set_string("forum-topics-layout", "side");
                            }
                            utils::show_toast(&obj, gettext("Topic created"));
                            obj.refresh_topics_for_current_chat();
                        }
                        Err(e) => {
                            utils::show_toast(
                                &obj,
                                gettext_f(
                                    "Could not create topic: {error}",
                                    &[("error", &e.message)],
                                ),
                            );
                        }
                    }
                }));
            }
        );
        let submit_create_entry = submit_create.clone();
        create_button.connect_clicked(move |_| submit_create());
        name_row.connect_entry_activated(move |_| submit_create_entry());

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
        name_row.grab_focus();
    }

    pub(super) fn show_rename_topic_dialog_for(&self, thread_id: i64, current_name: String) {
        let Some(window) = self.parent_window() else {
            return;
        };
        let Some(chat) = self.chat() else {
            return;
        };
        if thread_id == 0 {
            return;
        }
        let chat_id = chat.id();
        let client_id = chat.session_().client_().id();

        let dialog = adw::Window::builder()
            .title(gettext("Rename Topic"))
            .modal(true)
            .transient_for(&window)
            .default_width(380)
            .build();
        crate::theme::mark_reading_surface(&dialog);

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
        let name_row = adw::EntryRow::builder()
            .title(gettext("Topic Name"))
            .text(current_name)
            .build();
        list.append(&name_row);
        form.append(&list);
        toolbar_view.set_content(Some(&form));
        dialog.set_content(Some(&toolbar_view));

        let submit_rename = clone!(#[weak(rename_to = obj)] self, #[weak] dialog, #[weak] name_row, move || {
                let name = name_row.text().trim().to_string();
                if name.is_empty() {
                    utils::show_toast(&obj, gettext("Enter a topic name first"));
                    return;
                }
                dialog.close();
                utils::spawn(clone!(#[weak] obj, async move {
                    match tdlib::functions::edit_forum_topic(
                        chat_id,
                        thread_id as i32,
                        name.clone(),
                        false,
                        0,
                        client_id,
                    )
                    .await
                    {
                        Ok(()) => {
                            if obj.imp().active_thread_id.get() == thread_id {
                                obj.imp().active_topic_name.replace(name);
                            }
                            utils::show_toast(&obj, gettext("Topic renamed"));
                            obj.refresh_topics_for_current_chat();
                        }
                        Err(e) => {
                            utils::show_toast(
                                &obj,
                                gettext_f(
                                    "Could not rename topic: {error}",
                                    &[("error", &e.message)],
                                ),
                            );
                        }
                    }
                }));
            }
        );
        let submit_rename_entry = submit_rename.clone();
        save_button.connect_clicked(move |_| submit_rename());
        name_row.connect_entry_activated(move |_| submit_rename_entry());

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
        name_row.grab_focus();
    }

    pub(super) fn toggle_topic_closed_for(&self, thread_id: i64, currently_closed: bool) {
        let Some(chat) = self.chat() else {
            return;
        };
        if thread_id == 0 {
            return;
        }
        let next_closed = !currently_closed;
        let chat_id = chat.id();
        let client_id = chat.session_().client_().id();

        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            match tdlib::functions::toggle_forum_topic_is_closed(
                chat_id,
                thread_id as i32,
                next_closed,
                client_id,
            )
            .await
            {
                Ok(()) => {
                    if obj.imp().active_thread_id.get() == thread_id {
                        obj.imp().active_topic_is_closed.set(next_closed);
                    }
                    utils::show_toast(
                        &obj,
                        if next_closed {
                            gettext("Topic closed")
                        } else {
                            gettext("Topic reopened")
                        },
                    );
                    obj.refresh_topics_for_current_chat();
                }
                Err(e) => {
                    utils::show_toast(
                        &obj,
                        gettext_f(
                            "Could not update topic: {error}",
                            &[("error", &e.message)],
                        ),
                    );
                }
            }
        }));
    }

    pub(super) fn toggle_topic_pinned_for(&self, thread_id: i64, currently_pinned: bool) {
        let Some(chat) = self.chat() else {
            return;
        };
        if thread_id == 0 {
            return;
        }
        let next_pinned = !currently_pinned;
        let chat_id = chat.id();
        let client_id = chat.session_().client_().id();

        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            match tdlib::functions::toggle_forum_topic_is_pinned(
                chat_id,
                thread_id as i32,
                next_pinned,
                client_id,
            )
            .await
            {
                Ok(()) => {
                    if obj.imp().active_thread_id.get() == thread_id {
                        obj.imp().active_topic_is_pinned.set(next_pinned);
                    }
                    utils::show_toast(
                        &obj,
                        if next_pinned {
                            gettext("Topic pinned")
                        } else {
                            gettext("Topic unpinned")
                        },
                    );
                    obj.refresh_topics_for_current_chat();
                }
                Err(e) => {
                    utils::show_toast(
                        &obj,
                        gettext_f(
                            "Could not update topic: {error}",
                            &[("error", &e.message)],
                        ),
                    );
                }
            }
        }));
    }

    pub(super) fn show_delete_topic_dialog_for(&self, thread_id: i64, topic_name: String) {
        let Some(window) = self.parent_window() else {
            return;
        };
        let Some(chat) = self.chat() else {
            return;
        };
        if thread_id == 0 {
            return;
        }
        let chat_id = chat.id();
        let client_id = chat.session_().client_().id();

        let dialog = adw::MessageDialog::builder()
            .heading(gettext_f(
                "Delete “{name}”?",
                &[("name", &topic_name)],
            ))
            .body(gettext(
                "The topic and all of its messages will be deleted for everyone. This cannot be undone.",
            ))
            .transient_for(&window)
            .build();
        dialog.add_responses(&[
            ("cancel", &gettext("_Cancel")),
            ("delete", &gettext("_Delete Topic")),
        ]);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);

        dialog.choose(
            gio::Cancellable::NONE,
            clone!(#[weak(rename_to = obj)] self, move |response| {
                if response != "delete" {
                    return;
                }
                utils::spawn(clone!(#[weak] obj, async move {
                    match tdlib::functions::delete_forum_topic(chat_id, thread_id as i32, client_id)
                        .await
                    {
                        Ok(()) => {
                            utils::show_toast(&obj, gettext("Topic deleted"));
                            obj.refresh_topics_for_current_chat();
                        }
                        Err(e) => {
                            utils::show_toast(
                                &obj,
                                gettext_f(
                                    "Could not delete topic: {error}",
                                    &[("error", &e.message)],
                                ),
                            );
                        }
                    }
                }));
            }),
        );
    }

    pub(crate) fn is_thread_expanded(&self, message_id: i64) -> bool {
        message_id != 0 && self.imp().expanded_threads.borrow().contains(&message_id)
    }

    pub(crate) fn bump_thread_state_rev(&self) {
        let imp = self.imp();
        imp.thread_state_rev
            .set(imp.thread_state_rev.get().wrapping_add(1));
        self.notify("thread-state-rev");
    }

    pub(crate) fn set_thread_expanded(&self, message_id: i64, expanded: bool) {
        if message_id == 0 {
            return;
        }
        let changed = {
            let mut set = self.imp().expanded_threads.borrow_mut();
            if expanded {
                set.insert(message_id)
            } else {
                set.remove(&message_id)
            }
        };
        if changed {
            self.bump_thread_state_rev();
        }
    }

    pub(crate) fn local_reply_chain_for(&self, root_message_id: i64) -> Vec<model::Message> {
        self.imp()
            .model
            .borrow()
            .as_ref()
            .map(|m| m.reply_chain_for(root_message_id))
            .unwrap_or_default()
    }

    pub(crate) fn local_reply_summary_for(
        &self,
        root_message_id: i64,
    ) -> Option<model::LocalReplySummary> {
        self.imp()
            .model
            .borrow()
            .as_ref()
            .and_then(|m| m.reply_summary_for(root_message_id))
    }

    pub(crate) fn open_message_thread(&self, message_id: i64) {
        if message_id == 0 {
            return;
        }
        self.set_thread_expanded(message_id, true);
    }

}

#[cfg(test)]
mod tests {
    use super::*;

    fn topic(is_general: bool, is_closed: bool, is_hidden: bool) -> tdlib::types::ForumTopic {
        tdlib::types::ForumTopic {
            info: tdlib::types::ForumTopicInfo {
                chat_id: 1,
                forum_topic_id: if is_general { model::GENERAL_FORUM_TOPIC_ID as i32 } else { 2 },
                name: "Topic".into(),
                icon: tdlib::types::ForumTopicIcon::default(),
                creation_date: 0,
                creator_id: tdlib::enums::MessageSender::User(tdlib::types::MessageSenderUser {
                    user_id: 1,
                }),
                is_general,
                is_outgoing: false,
                is_closed,
                is_hidden,
                is_name_implicit: false,
            },
            last_message: None,
            order: 0,
            is_pinned: false,
            unread_count: 0,
            last_read_inbox_message_id: 0,
            last_read_outbox_message_id: 0,
            unread_mention_count: 0,
            unread_reaction_count: 0,
            unread_poll_vote_count: 0,
            notification_settings: tdlib::types::ChatNotificationSettings::default(),
            draft_message: None,
        }
    }

    #[test]
    fn hidden_general_is_not_listed_but_closed_topics_are() {
        assert!(topic_listed(&topic(false, false, false)));
        assert!(topic_listed(&topic(false, true, false)));
        assert!(topic_listed(&topic(true, false, false)));
        assert!(topic_listed(&topic(true, true, false)));
        assert!(!topic_listed(&topic(true, true, true)));
    }

    #[test]
    fn forum_topics_placement_falls_back_to_top_when_narrow() {
        assert_eq!(forum_topics_placement("side", false), TopicsPlacement::Side);
        assert_eq!(forum_topics_placement("side", true), TopicsPlacement::Top);
        assert_eq!(forum_topics_placement("top", false), TopicsPlacement::Top);
        assert_eq!(forum_topics_placement("top", true), TopicsPlacement::Top);
        assert_eq!(forum_topics_placement("off", false), TopicsPlacement::Hidden);
        assert_eq!(forum_topics_placement("off", true), TopicsPlacement::Hidden);
        assert_eq!(forum_topics_placement("anything", false), TopicsPlacement::Side);
    }
}
