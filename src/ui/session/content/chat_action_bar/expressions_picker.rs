use super::*;

impl ChatActionBar {
    /// Opens the emoji panel as its button does (for the QA sandbox).
    #[cfg(feature = "qa")]
    pub(crate) fn qa_open_expressions(&self) -> Option<gtk::Popover> {
        self.show_emoji_chooser(&self.imp().message_entry.get());
        self.imp().expressions_popover.borrow().clone()
    }

    pub(super) fn show_emoji_chooser(&self, parent: &impl IsA<gtk::Widget>) {
        if let Some(old) = self.imp().expressions_popover.take() {
            old.popdown();
            old.unparent();
        }

        let popover = gtk::Popover::builder()
            .has_arrow(true)
            .autohide(true)
            .width_request(360)
            .height_request(400)
            .build();
        popover.add_css_class("expressions-popover");

        let root_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
        root_box.set_margin_top(6);
        root_box.set_margin_bottom(6);
        root_box.set_margin_start(6);
        root_box.set_margin_end(6);

        let stack = adw::ViewStack::new();
        stack.set_vexpand(true);
        stack.set_hexpand(true);

        let switcher = adw::ViewSwitcher::builder()
            .stack(&stack)
            .policy(adw::ViewSwitcherPolicy::Wide)
            .halign(gtk::Align::Center)
            .build();
        root_box.append(&switcher);
        root_box.append(&stack);

        let emoji_tab = self.build_emoji_tab(&popover);
        stack.add_titled_with_icon(&emoji_tab, Some("emoji"), &gettext("Emoji"), "face-smile-symbolic");
        // Filled when first shown: both ask Telegram for lists and load dozens of pictures.
        for (name, title, icon) in [
            ("stickers", gettext("Stickers"), "starred-symbolic"),
            ("gifs", gettext("GIFs"), "media-playback-start-symbolic"),
        ] {
            stack.add_titled_with_icon(&adw::Bin::new(), Some(name), &title, icon);
        }
        stack.connect_visible_child_notify(
            clone!(#[weak(rename_to = obj)] self, #[weak] popover, move |stack| {
                let Some(page) = stack.visible_child().and_downcast::<adw::Bin>() else {
                    return;
                };
                if page.child().is_none() {
                    let tab = if stack.visible_child_name().as_deref() == Some("gifs") {
                        obj.build_gifs_tab(&popover)
                    } else {
                        obj.build_stickers_tab(&popover)
                    };
                    page.set_child(Some(&tab));
                }
            }),
        );

        popover.set_child(Some(&root_box));
        popover.set_parent(parent);
        popover.connect_closed(clone!(#[weak(rename_to = obj)] self, move |pop| {
            let matches_curr = obj
                .imp()
                .expressions_popover
                .borrow()
                .as_ref()
                .is_some_and(|c| c == pop);
            if matches_curr {
                if let Some(taken) = obj.imp().expressions_popover.take() {
                    taken.unparent();
                }
            }
            obj.imp().message_entry.grab_focus();
        }));

        self.imp().expressions_popover.replace(Some(popover.clone()));
        popover.popup();
    }

    pub(super) fn build_emoji_tab(&self, popover: &gtk::Popover) -> gtk::Widget {
        const EMOJI_PALETTE: &[(&str, &str, &str)] = &[
            // Animated favorites (first 24 — hydrated with live Telegram Lottie stickers)
            ("❤️", "heart love red favorite", "animated"),
            ("🔥", "fire hot lit flame", "animated"),
            ("👍", "thumbs up like ok yes", "animated"),
            ("😂", "joy laugh lol tears", "animated"),
            ("🎉", "party tada celebrate confetti", "animated"),
            ("🥰", "hearts smiling love adore", "animated"),
            ("😎", "cool sunglasses chill", "animated"),
            ("🤔", "thinking hmm wonder", "animated"),
            ("😭", "sob cry sad tears", "animated"),
            ("😡", "angry mad rage", "animated"),
            ("👏", "clap bravo applause", "animated"),
            ("🤯", "mind blown exploding head", "animated"),
            ("🥳", "party hat birthday celebrate", "animated"),
            ("🤩", "starstruck amazed wow", "animated"),
            ("🙏", "pray thanks please folded hands", "animated"),
            ("🚀", "rocket ship launch moon", "animated"),
            ("😁", "grin smile happy beam", "animated"),
            ("😮", "wow surprised gasp", "animated"),
            ("😢", "sad tear cry", "animated"),
            ("💯", "100 perfect score", "animated"),
            ("👀", "eyes look watching", "animated"),
            ("🤝", "handshake deal agree", "animated"),
            ("💪", "muscle strong flex", "animated"),
            ("🫡", "salute aye respect", "animated"),
            // Smileys & Emotion
            ("😀", "grinning smile happy", "smileys"),
            ("😊", "blush smile warm happy", "smileys"),
            ("😅", "sweat grin nervous laugh", "smileys"),
            ("🤣", "rofl rolling laugh floor", "smileys"),
            ("😉", "wink flirt playful", "smileys"),
            ("😇", "angel halo innocent", "smileys"),
            ("🙃", "upside down silly sarcasm", "smileys"),
            ("🤗", "hug warm embrace", "smileys"),
            ("😴", "sleep zzz tired", "smileys"),
            ("🤤", "drool yum hungry", "smileys"),
            ("🤪", "zany crazy goofy", "smileys"),
            ("🤨", "raised eyebrow skeptic", "smileys"),
            ("🧐", "monocle inspect classy", "smileys"),
            ("🤓", "nerd glasses geek", "smileys"),
            ("😏", "smirk sly smug", "smileys"),
            ("😒", "unamused meh bored", "smileys"),
            ("🙄", "eye roll whatever", "smileys"),
            ("😬", "grimace awkward yikes", "smileys"),
            ("😌", "relieved calm peaceful", "smileys"),
            ("😔", "pensive down sigh", "smileys"),
            ("🤒", "sick thermometer ill", "smileys"),
            ("🤮", "vomit gross sick", "smileys"),
            ("🥶", "cold freezing ice", "smileys"),
            ("🥵", "hot sweating spicy", "smileys"),
            ("😱", "scream shock scared", "smileys"),
            ("😤", "triumph huff steam", "smileys"),
            ("🤬", "cursing swear furious", "smileys"),
            ("😈", "smiling imp devil", "smileys"),
            ("💀", "skull dead hilarious", "smileys"),
            ("🤡", "clown silly", "smileys"),
            ("👻", "ghost boo spooky", "smileys"),
            ("👽", "alien space ufo", "smileys"),
            ("🤖", "robot bot ai", "smileys"),
            ("💩", "poop pile", "smileys"),
            // Gestures & People
            ("👎", "thumbs down dislike no", "gestures"),
            ("🙌", "raised hands hooray", "gestures"),
            ("🫶", "heart hands love", "gestures"),
            ("✌️", "peace victory two", "gestures"),
            ("👌", "ok hand nice", "gestures"),
            ("🤌", "pinched fingers italian", "gestures"),
            ("🤞", "crossed fingers luck", "gestures"),
            ("🤟", "love you rock", "gestures"),
            ("🤘", "metal rock on", "gestures"),
            ("👋", "wave hello bye", "gestures"),
            ("🤙", "call me shaka", "gestures"),
            ("👊", "fist bump punch", "gestures"),
            ("✊", "raised fist power", "gestures"),
            ("🫵", "pointing you", "gestures"),
            ("👆", "point up", "gestures"),
            ("👇", "point down", "gestures"),
            ("🧠", "brain smart ai think", "gestures"),
            ("🫂", "hugging people", "gestures"),
            // Hearts & Symbols
            ("🧡", "orange heart love", "hearts"),
            ("💛", "yellow heart love", "hearts"),
            ("💚", "green heart love", "hearts"),
            ("💙", "blue heart love", "hearts"),
            ("💜", "purple heart love", "hearts"),
            ("🖤", "black heart dark", "hearts"),
            ("🤍", "white heart pure", "hearts"),
            ("❤️‍🔥", "heart on fire passion", "hearts"),
            ("💔", "broken heart sad", "hearts"),
            ("💖", "sparkling heart", "hearts"),
            ("✨", "sparkles magic shine", "hearts"),
            ("🌟", "glowing star shine", "hearts"),
            ("⚡", "zap fast bolt lightning", "hearts"),
            ("💥", "boom explosion bang", "hearts"),
            ("✅", "check done yes ok", "hearts"),
            ("❌", "cross no fail cancel", "hearts"),
            ("⚠️", "warning alert caution", "hearts"),
            ("❓", "question mark", "hearts"),
            ("❗", "exclamation mark", "hearts"),
            ("💬", "speech bubble chat", "hearts"),
            // Objects, Work & Fun
            ("💡", "idea bulb bright", "objects"),
            ("📌", "pin tack", "objects"),
            ("🔒", "lock secure private", "objects"),
            ("🔑", "key secret unlock", "objects"),
            ("🛠️", "tools fix build wrench", "objects"),
            ("💻", "laptop computer code", "objects"),
            ("📱", "phone mobile", "objects"),
            ("📈", "chart up stocks bull", "objects"),
            ("📉", "chart down bear", "objects"),
            ("💰", "money bag cash rich", "objects"),
            ("💸", "money wings flying", "objects"),
            ("🏆", "trophy winner champion", "objects"),
            ("🥇", "first place gold medal", "objects"),
            ("🎁", "gift present wrap", "objects"),
            ("🎈", "balloon party", "objects"),
            ("🎵", "music note song", "objects"),
            ("📸", "camera photo flash", "objects"),
            ("☕", "coffee espresso morning", "objects"),
            ("🍕", "pizza slice food", "objects"),
            ("🍔", "burger food", "objects"),
            ("🌮", "taco food", "objects"),
            ("🍻", "cheers beer drinks", "objects"),
            ("🥂", "champagne toast cheers", "objects"),
            ("🥃", "whiskey glass drink", "objects"),
            ("☀️", "sun sunny bright", "objects"),
            ("🌙", "moon night crescent", "objects"),
            ("🌈", "rainbow color", "objects"),
            ("❄️", "snowflake cold winter", "objects"),
            // Interactive Telegram Dice (send alone to trigger animated roll)
            ("🎲", "dice roll random game", "dice"),
            ("🎯", "dart bullseye target", "dice"),
            ("🏀", "basketball hoop shot", "dice"),
            ("⚽", "soccer football goal", "dice"),
            ("🎳", "bowling strike pins", "dice"),
            ("🎰", "slot machine casino jackpot", "dice"),
        ];

        let vbox = gtk::Box::new(gtk::Orientation::Vertical, 6);

        let search_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let search = gtk::SearchEntry::builder()
            .placeholder_text(gettext("Search emoji…"))
            .hexpand(true)
            .build();
        let system_emoji_btn = gtk::Button::from_icon_name("view-grid-symbolic");
        system_emoji_btn.add_css_class("flat");
        system_emoji_btn.set_tooltip_text(Some(&gettext("All Unicode Emojis…")));
        search_row.append(&search);
        search_row.append(&system_emoji_btn);
        vbox.append(&search_row);

        system_emoji_btn.connect_clicked(clone!(#[weak(rename_to = obj)] self, #[weak] popover, move |btn| {
            let chooser = gtk::EmojiChooser::new();
            chooser.set_parent(btn);
            chooser.connect_emoji_picked(clone!(#[weak] obj, move |_, emoji| {
                obj.imp().message_entry.insert_at_cursor(emoji);
            }));
            chooser.connect_closed(move |c| {
                c.unparent();
            });
            chooser.popup();
            let _ = &popover;
        }));

        // Category pills + dynamic Custom Emoji pack pills
        let cats_bar = gtk::Box::new(gtk::Orientation::Horizontal, 3);
        let cats_scroll = gtk::ScrolledWindow::builder()
            .vscrollbar_policy(gtk::PolicyType::Never)
            .hscrollbar_policy(gtk::PolicyType::Automatic)
            .min_content_height(30)
            .child(&cats_bar)
            .build();
        vbox.append(&cats_scroll);

        let flow = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .max_children_per_line(8)
            .min_children_per_line(6)
            .column_spacing(3)
            .row_spacing(3)
            .valign(gtk::Align::Start)
            .build();

        let session_opt = self.chat().map(|c| c.session_());
        let active_category: std::rc::Rc<RefCell<String>> =
            std::rc::Rc::new(RefCell::new("all".to_string()));
        let render_seq: std::rc::Rc<Cell<u64>> = std::rc::Rc::new(Cell::new(0));

        let populate: std::rc::Rc<dyn Fn(String)> = std::rc::Rc::new(
            clone!(#[weak(rename_to = obj)] self, #[weak] popover, #[weak] flow, #[strong] session_opt, #[strong] active_category, #[strong] render_seq, move |q: String| {
                let seq = render_seq.get().wrapping_add(1);
                render_seq.set(seq);
                while let Some(c) = flow.first_child() {
                    flow.remove(&c);
                }
                let ql = q.trim().to_ascii_lowercase();
                let cat = active_category.borrow().clone();
                let animate_ok = ui::motion::motion_allowed();
                let mut animated_hydrated = 0usize;

                for &(em, kw, item_cat) in EMOJI_PALETTE {
                    if !ql.is_empty() {
                        if !kw.contains(&ql) && !em.contains(&ql) {
                            continue;
                        }
                    } else if cat != "all" && item_cat != cat {
                        continue;
                    }

                    let btn = gtk::Button::with_label(em);
                    btn.add_css_class("flat");
                    btn.add_css_class("reaction-picker-btn");
                    if item_cat == "dice" {
                        btn.set_tooltip_text(Some(&gettext("Send alone to roll animated Telegram dice")));
                    }

                    // Replay Telegram Lottie animation on hover when hydrated
                    let motion = gtk::EventControllerMotion::new();
                    motion.connect_enter(clone!(#[weak] btn, move |_, _, _| {
                        if let Some(st) = btn.child().and_downcast::<ui::Sticker>() {
                            st.play_animation();
                        }
                    }));
                    btn.add_controller(motion);

                    // Hydrate popular animated emojis with live Telegram TGS Lottie stickers
                    let should_hydrate = animate_ok
                        && (item_cat == "animated" || cat == "animated" || !ql.is_empty())
                        && animated_hydrated < 24;
                    if should_hydrate {
                        if let Some(ref session) = session_opt {
                            animated_hydrated += 1;
                            let client_id = session.client_().id();
                            let em_owned = em.to_string();
                            let sess = session.clone();
                            let seq_ref = render_seq.clone();
                            utils::spawn(clone!(#[weak] btn, async move {
                                let Some(sticker_data) = crate::emoji_reactions::fetch_animated_emoji_sticker(client_id, &em_owned).await else {
                                    return;
                                };
                                if seq_ref.get() != seq {
                                    return;
                                }
                                let st = ui::Sticker::new();
                                st.set_inline();
                                st.set_longer_side_size(26);
                                st.set_size_request(26, 26);
                                st.set_halign(gtk::Align::Center);
                                st.set_valign(gtk::Align::Center);
                                let fallback = gtk::Label::new(Some(&em_owned));
                                st.update_sticker_with_fallback(
                                    sticker_data,
                                    false,
                                    sess,
                                    Some(fallback.upcast()),
                                );
                                btn.set_child(Some(&st));
                            }));
                        }
                    }

                    let em_s = em.to_string();
                    btn.connect_clicked(clone!(#[weak] obj, #[weak] popover, move |clicked| {
                        ui::motion::pulse_css_class(clicked, "anim-emoji-tap", 220);
                        if let Some(st) = clicked.child().and_downcast::<ui::Sticker>() {
                            st.play_animation();
                        }
                        obj.imp().message_entry.insert_at_cursor(&em_s);
                        let _ = &popover;
                    }));
                    flow.insert(&btn, -1);
                }
            }),
        );

        let categories: &[(&str, &str)] = &[
            ("all", "All"),
            ("animated", "✨ Top"),
            ("smileys", "😀"),
            ("gestures", "👍"),
            ("hearts", "❤️"),
            ("objects", "🚀"),
            ("dice", "🎲"),
        ];
        for &(key, label) in categories {
            let pill = gtk::Button::with_label(label);
            pill.add_css_class("flat");
            pill.add_css_class("emoji-cat-pill");
            let cat_key = key.to_string();
            let active_cat = active_category.clone();
            let pop = populate.clone();
            let search_ref = search.clone();
            pill.connect_clicked(move |_| {
                *active_cat.borrow_mut() = cat_key.clone();
                search_ref.set_text("");
                pop(String::new());
            });
            cats_bar.append(&pill);
        }

        // Also append user's installed Telegram Custom Emoji packs as live animated tabs
        if let Some(ref session) = session_opt {
            let client_id = session.client_().id();
            let sess = session.clone();
            let seq_ref = render_seq.clone();
            utils::spawn(clone!(#[weak(rename_to = obj)] self, #[weak] cats_bar, #[weak] flow, #[weak] popover, async move {
                if let Ok(tdlib::enums::StickerSets::StickerSets(sets)) =
                    tdlib::functions::get_installed_sticker_sets(
                        tdlib::enums::StickerType::CustomEmoji,
                        client_id,
                    )
                    .await
                {
                    for set_info in sets.sets.into_iter().take(10) {
                        let set_id = set_info.id;
                        let short_title: String = set_info.title.chars().take(10).collect();
                        let pbtn = gtk::Button::with_label(&short_title);
                        pbtn.add_css_class("flat");
                        pbtn.add_css_class("emoji-cat-pill");
                        pbtn.set_tooltip_text(Some(&set_info.title));
                        let sess_click = sess.clone();
                        let seq_click = seq_ref.clone();
                        pbtn.connect_clicked(clone!(#[weak] obj, #[weak] flow, #[weak] popover, move |_| {
                            let my_seq = seq_click.get().wrapping_add(1);
                            seq_click.set(my_seq);
                            let sess_inner = sess_click.clone();
                            let seq_inner = seq_click.clone();
                            utils::spawn(clone!(#[weak] obj, #[weak] flow, #[weak] popover, async move {
                                let Ok(tdlib::enums::StickerSet::StickerSet(full)) =
                                    tdlib::functions::get_sticker_set(set_id, client_id).await
                                else {
                                    return;
                                };
                                if seq_inner.get() != my_seq {
                                    return;
                                }
                                while let Some(c) = flow.first_child() {
                                    flow.remove(&c);
                                }
                                for st_data in full.stickers.into_iter().take(48) {
                                    let em = if st_data.emoji.is_empty() {
                                        "✦".to_string()
                                    } else {
                                        st_data.emoji.clone()
                                    };
                                    let btn = gtk::Button::new();
                                    btn.add_css_class("flat");
                                    btn.add_css_class("reaction-picker-btn");
                                    btn.set_tooltip_text(Some(&em));
                                    let st = ui::Sticker::new();
                                    st.set_inline();
                                    st.set_longer_side_size(28);
                                    st.set_size_request(28, 28);
                                    st.set_halign(gtk::Align::Center);
                                    st.set_valign(gtk::Align::Center);
                                    let fallback = gtk::Label::new(Some(&em));
                                    st.update_sticker_with_fallback(
                                        st_data,
                                        true,
                                        sess_inner.clone(),
                                        Some(fallback.upcast()),
                                    );
                                    btn.set_child(Some(&st));
                                    btn.connect_clicked(clone!(#[weak] obj, #[weak] popover, move |_| {
                                        obj.imp().message_entry.insert_at_cursor(&em);
                                        let _ = &popover;
                                    }));
                                    flow.insert(&btn, -1);
                                }
                            }));
                        }));
                        cats_bar.append(&pbtn);
                    }
                }
            }));
        }

        populate(String::new());
        let pop_search = populate.clone();
        search.connect_search_changed(move |entry| {
            pop_search(entry.text().to_string());
        });

        let sc = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&flow)
            .build();
        vbox.append(&sc);
        vbox.upcast()
    }

    pub(super) fn build_stickers_tab(&self, popover: &gtk::Popover) -> gtk::Widget {
        let vbox = gtk::Box::new(gtk::Orientation::Vertical, 6);
        let packs_bar = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let packs_scroll = gtk::ScrolledWindow::builder()
            .vscrollbar_policy(gtk::PolicyType::Never)
            .hscrollbar_policy(gtk::PolicyType::Automatic)
            .min_content_height(34)
            .child(&packs_bar)
            .build();
        vbox.append(&packs_scroll);

        let flow = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .max_children_per_line(4)
            .min_children_per_line(4)
            .column_spacing(6)
            .row_spacing(6)
            .valign(gtk::Align::Start)
            .build();
        let sc = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&flow)
            .build();
        vbox.append(&sc);

        let Some(chat) = self.chat() else {
            return vbox.upcast();
        };
        let session = chat.session_();
        let client_id = session.client_().id();

        let render_stickers = clone!(#[weak(rename_to = obj)] self, #[weak] popover, #[weak] flow, #[weak] session, move |stickers: Vec<tdlib::types::Sticker>| {
            while let Some(c) = flow.first_child() {
                flow.remove(&c);
            }
            for st in stickers.into_iter().take(48) {
                let file_id = st.sticker.id;
                let w = st.width.max(128);
                let h = st.height.max(128);
                let emoji = st.emoji.clone();
                let btn = gtk::Button::new();
                btn.add_css_class("flat");
                btn.set_size_request(72, 72);
                btn.set_tooltip_text(Some(&emoji));

                // Render live animated TGS/WebM stickers right inside the picker,
                // showing the static thumbnail (or emoji) as immediate fallback.
                let fallback: gtk::Widget = {
                    let pic = gtk::Picture::new();
                    pic.set_size_request(64, 64);
                    pic.set_can_shrink(true);
                    let thumb_file = st.thumbnail.as_ref().map(|t| t.file.clone());
                    let main_webp = matches!(st.format, tdlib::enums::StickerFormat::Webp)
                        .then(|| st.sticker.clone());
                    if let Some(tf) = thumb_file.or(main_webp) {
                        if tf.local.is_downloading_completed && !tf.local.path.is_empty() {
                            let p = tf.local.path;
                            utils::spawn(clone!(#[weak] pic, async move {
                                if let Ok(Ok(tex)) = gio::spawn_blocking(move || utils::decode_image_shared(&p)).await {
                                    pic.set_paintable(Some(&tex));
                                }
                            }));
                        } else {
                            let fid = tf.id;
                            utils::spawn(clone!(#[weak] pic, #[weak] session, async move {
                                if let Ok(dl) = session.download_file(fid).await {
                                    let p = dl.local.path;
                                    if !p.is_empty() {
                                        if let Ok(Ok(tex)) = gio::spawn_blocking(move || utils::decode_image_shared(&p)).await {
                                            pic.set_paintable(Some(&tex));
                                        }
                                    }
                                }
                            }));
                        }
                        pic.upcast()
                    } else {
                        gtk::Label::new(Some(if emoji.is_empty() { "🎭" } else { &emoji })).upcast()
                    }
                };

                let live_sticker = ui::Sticker::new();
                live_sticker.set_inline();
                live_sticker.set_longer_side_size(64);
                live_sticker.set_size_request(64, 64);
                live_sticker.set_halign(gtk::Align::Center);
                live_sticker.set_valign(gtk::Align::Center);
                live_sticker.update_sticker_with_fallback(
                    st,
                    true,
                    session.clone(),
                    Some(fallback),
                );
                btn.set_child(Some(&live_sticker));

                btn.connect_clicked(clone!(#[weak] obj, #[weak] popover, move |_| {
                    popover.popdown();
                    let content = tdlib::enums::InputMessageContent::InputMessageSticker(
                        tdlib::types::InputMessageSticker {
                            sticker: tdlib::types::InputSticker {
                                sticker: tdlib::enums::InputFile::Id(tdlib::types::InputFileId { id: file_id }),
                                thumbnail: None,
                                width: w,
                                height: h,
                            },
                            emoji: emoji.clone(),
                        },
                    );
                    utils::spawn(clone!(#[weak] obj, async move {
                        obj.send_input_content(content, None).await;
                    }));
                }));
                flow.insert(&btn, -1);
            }
        });

        // Counts the clicks: a pack that loads slowly must not replace the one clicked after it.
        let clicks = std::rc::Rc::new(Cell::new(0u32));

        let render_recent = render_stickers.clone();
        let recent_pill = gtk::Button::with_label(&gettext("Recent"));
        recent_pill.add_css_class("flat");
        recent_pill.connect_clicked(clone!(#[strong] clicks, move |_| {
            let render_cb = render_recent.clone();
            clicks.set(clicks.get() + 1);
            let click = clicks.get();
            utils::spawn(clone!(#[strong] clicks, async move {
                if let Ok(tdlib::enums::Stickers::Stickers(s)) =
                    tdlib::functions::get_recent_stickers(false, client_id).await
                {
                    if clicks.get() == click {
                        render_cb(s.stickers);
                    }
                }
            }));
        }));
        packs_bar.append(&recent_pill);

        let render_init = render_stickers.clone();
        utils::spawn(clone!(#[weak] packs_bar, async move {
            if let Ok(tdlib::enums::Stickers::Stickers(s)) =
                tdlib::functions::get_recent_stickers(false, client_id).await
            {
                if !s.stickers.is_empty() && clicks.get() == 0 {
                    render_init(s.stickers);
                }
            }
            if let Ok(tdlib::enums::StickerSets::StickerSets(sets)) =
                tdlib::functions::get_installed_sticker_sets(
                    tdlib::enums::StickerType::Regular,
                    client_id,
                )
                .await
            {
                for set_info in sets.sets.into_iter().take(16) {
                    let set_id = set_info.id;
                    let short_title: String = set_info.title.chars().take(12).collect();
                    let pbtn = gtk::Button::with_label(&short_title);
                    pbtn.add_css_class("flat");
                    pbtn.set_tooltip_text(Some(&set_info.title));
                    let render_pack = render_stickers.clone();
                    pbtn.connect_clicked(clone!(#[strong] clicks, move |_| {
                        let cb = render_pack.clone();
                        clicks.set(clicks.get() + 1);
                        let click = clicks.get();
                        utils::spawn(clone!(#[strong] clicks, async move {
                            if let Ok(tdlib::enums::StickerSet::StickerSet(full)) =
                                tdlib::functions::get_sticker_set(set_id, client_id).await
                            {
                                if clicks.get() == click {
                                    cb(full.stickers);
                                }
                            }
                        }));
                    }));
                    packs_bar.append(&pbtn);
                }
            }
        }));

        vbox.upcast()
    }

    pub(super) fn build_gifs_tab(&self, popover: &gtk::Popover) -> gtk::Widget {
        let vbox = gtk::Box::new(gtk::Orientation::Vertical, 6);
        let Some(chat) = self.chat() else {
            let lbl = gtk::Label::new(Some(&gettext("Open a chat to browse GIFs")));
            lbl.add_css_class("dim-label");
            lbl.set_wrap(true);
            vbox.append(&lbl);
            return vbox.upcast();
        };
        let session = chat.session_();
        let client_id = session.client_().id();

        let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let source_dropdown = gtk::DropDown::builder().hexpand(true).build();
        let manage_btn = gtk::Button::from_icon_name("emblem-system-symbolic");
        manage_btn.add_css_class("flat");
        manage_btn.add_css_class("circular");
        manage_btn.set_tooltip_text(Some(&gettext("Manage Custom GIF Repositories…")));
        toolbar.append(&source_dropdown);
        toolbar.append(&manage_btn);
        vbox.append(&toolbar);

        let search = gtk::SearchEntry::builder()
            .placeholder_text(gettext("Search GIFs…"))
            .build();
        vbox.append(&search);

        let status = gtk::Label::new(None);
        status.set_xalign(0.0);
        status.set_wrap(true);
        status.add_css_class("dim-label");
        vbox.append(&status);

        let flow = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .max_children_per_line(3)
            .min_children_per_line(3)
            .column_spacing(6)
            .row_spacing(6)
            .valign(gtk::Align::Start)
            .build();
        let sc = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&flow)
            .build();
        vbox.append(&sc);

        // A `None` slot is the built-in Telegram Saved GIFs source.
        let sources: std::rc::Rc<RefCell<Vec<Option<crate::gif_repos::GifRepoConfig>>>> =
            std::rc::Rc::new(RefCell::new(vec![None]));
        let load_seq: std::rc::Rc<Cell<u64>> = std::rc::Rc::new(Cell::new(0));

        // Weak: handlers of these widgets own `load`, and a circle would keep the picker forever.
        let load: std::rc::Rc<dyn Fn()> = std::rc::Rc::new(
            clone!(#[weak(rename_to = obj)] self, #[weak] popover, #[weak] session, #[weak(rename_to = dropdown)] source_dropdown, #[weak(rename_to = search_entry)] search, #[weak(rename_to = flow_box)] flow, #[weak(rename_to = status_label)] status, #[strong] sources, #[strong(rename_to = seq)] load_seq, move || {
                let my_seq = seq.get().wrapping_add(1);
                seq.set(my_seq);
                while let Some(child) = flow_box.first_child() {
                    flow_box.remove(&child);
                }
                let query = search_entry.text().to_string();
                let selected = dropdown.selected() as usize;
                let source = sources.borrow().get(selected).cloned().unwrap_or(None);
                match source {
                    Some(repo) => {
                        status_label.set_label(&gettext("Searching…"));
                        utils::spawn(clone!(#[weak] obj, #[weak] popover, #[weak] flow_box, #[weak] status_label, #[strong] seq, async move {
                            let result = gio::spawn_blocking(move || {
                                crate::gif_repos::search_repo(&repo, &query, 24)
                            })
                            .await;
                            if seq.get() != my_seq {
                                return;
                            }
                            match result {
                                Ok(Ok(items)) => {
                                    let msg = if items.is_empty() {
                                        gettext("No GIFs found")
                                    } else {
                                        String::new()
                                    };
                                    status_label.set_label(&msg);
                                    for item in items {
                                        let tile = build_repo_gif_tile(&obj, &popover, item, client_id);
                                        flow_box.insert(&tile, -1);
                                    }
                                }
                                Ok(Err(e)) => status_label.set_label(&e),
                                Err(_) => {
                                    status_label.set_label(&gettext("GIF search failed"));
                                }
                            }
                        }));
                    }
                    None => {
                        status_label.set_label("");
                        let query_lower = query.trim().to_ascii_lowercase();
                        utils::spawn(clone!(#[weak] obj, #[weak] popover, #[weak] flow_box, #[weak] status_label, #[weak] session, #[strong] seq, async move {
                            let Ok(tdlib::enums::Animations::Animations(anims)) =
                                tdlib::functions::get_saved_animations(client_id).await
                            else {
                                status_label.set_label(&gettext("Could not load saved GIFs"));
                                return;
                            };
                            if seq.get() != my_seq {
                                return;
                            }
                            let mut added = 0usize;
                            for anim in anims.animations.into_iter() {
                                if added >= 36 {
                                    break;
                                }
                                if !query_lower.is_empty()
                                    && !anim
                                        .file_name
                                        .to_ascii_lowercase()
                                        .contains(&query_lower)
                                {
                                    continue;
                                }
                                let tile = build_saved_gif_tile(
                                    &obj, &popover, &flow_box, &session, anim, client_id,
                                );
                                flow_box.insert(&tile, -1);
                                added += 1;
                            }
                            if added == 0 {
                                status_label.set_label(&gettext(
                                    "No saved GIFs yet — try typing @gif <search> in the composer!",
                                ));
                            }
                        }));
                    }
                }
            }),
        );

        let refresh_sources: std::rc::Rc<dyn Fn()> = std::rc::Rc::new(
            clone!(#[weak(rename_to = dropdown)] source_dropdown, #[strong] load, move || {
                let enabled: Vec<crate::gif_repos::GifRepoConfig> =
                    crate::gif_repos::list_repos()
                        .into_iter()
                        .filter(|r| r.enabled)
                        .collect();
                let mut labels: Vec<String> = vec![gettext("Saved GIFs")];
                let mut slots: Vec<Option<crate::gif_repos::GifRepoConfig>> = vec![None];
                for repo in enabled {
                    labels.push(repo.name.clone());
                    slots.push(Some(repo));
                }
                let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
                dropdown.set_model(Some(&gtk::StringList::new(&label_refs)));
                dropdown.set_selected(0);
                *sources.borrow_mut() = slots;
                load();
            }),
        );

        source_dropdown.connect_selected_notify(clone!(#[strong] load, move |_| {
            load();
        }));
        search.connect_search_changed(clone!(#[strong] load, move |_| {
            load();
        }));
        manage_btn.connect_clicked(
            clone!(#[weak(rename_to = obj)] self, #[strong] refresh_sources, move |_| {
                let parent = obj.root().and_downcast::<gtk::Window>();
                let refresh = refresh_sources.clone();
                crate::gif_repos::show_manage_gif_repos_dialog(parent.as_ref(), move || refresh());
            }),
        );

        refresh_sources();
        vbox.upcast()
    }

    /// The chat, topic and reply the composer points at right now. Senders that await something
    /// (a download, a dialog) before sending capture it at the click, not after: a click on a
    /// notification opens another chat behind a dialog.
    pub(super) fn send_target(&self) -> Option<SendTarget> {
        let chat = self.chat()?;
        Some(SendTarget {
            client_id: chat.session()?.client()?.id(),
            chat,
            thread_id: self.imp().active_thread_id.get(),
            reply_id: self.imp().state.get().replying(),
        })
    }

    pub(super) async fn send_input_content(
        &self,
        content: tdlib::enums::InputMessageContent,
        options: Option<tdlib::types::MessageSendOptions>,
    ) {
        if let Some(target) = self.send_target() {
            self.send_input_content_to(target, content, options).await;
        }
    }

    /// False when it was refused; the user has then been told.
    pub(super) async fn send_input_content_to(
        &self,
        target: SendTarget,
        content: tdlib::enums::InputMessageContent,
        options: Option<tdlib::types::MessageSendOptions>,
    ) -> bool {
        let chat_id = target.chat.id();
        let reply_to = utils::reply_to_message(target.reply_id);

        match tdlib::functions::send_message(
            chat_id,
            utils::send_topic(target.thread_id, &reply_to),
            reply_to,
            options,
            content,
            target.client_id,
        )
        .await
        {
            Ok(_) => {
                // Only the composer of the chat it was sent to has a reply to clear.
                if self.chat().as_ref() == Some(&target.chat)
                    && target.reply_id != 0
                    && self.imp().state.get() == ChatActionBarState::Replying(target.reply_id)
                {
                    self.set_state(ChatActionBarState::Composing);
                }
                true
            }
            Err(e) => {
                utils::show_toast(
                    self,
                    gettext_f("Failed to send: {error}", &[("error", &e.message)]),
                );
                false
            }
        }
    }
}

/// Where a message goes, captured when the user asked for it.
#[derive(Clone)]
pub(super) struct SendTarget {
    pub(super) chat: model::Chat,
    /// Kept here because a dialog can stay open for longer than its account, and the chat of an
    /// account that ended no longer knows it.
    pub(super) client_id: i32,
    pub(super) thread_id: i64,
    pub(super) reply_id: i64,
}

pub(super) fn build_saved_gif_tile(
    obj: &ChatActionBar,
    popover: &gtk::Popover,
    flow: &gtk::FlowBox,
    session: &model::ClientStateSession,
    anim: tdlib::types::Animation,
    client_id: i32,
) -> gtk::Overlay {
    let file_id = anim.animation.id;
    let w = anim.width.max(160);
    let h = anim.height.max(120);
    let dur = anim.duration;

    let btn = gtk::Button::new();
    btn.add_css_class("flat");
    btn.set_size_request(98, 78);
    btn.set_tooltip_text(Some(&if anim.file_name.is_empty() {
        gettext("Send GIF")
    } else {
        crate::utils::sanitize_file_name_for_display(&anim.file_name)
    }));

    let pic = gtk::Picture::new();
    pic.set_content_fit(gtk::ContentFit::Cover);
    pic.set_can_shrink(true);
    pic.set_size_request(92, 72);
    btn.set_child(Some(&pic));

    if let Some(mini) = anim.minithumbnail {
        if let Ok(tex) = gtk::gdk::Texture::from_bytes(&glib::Bytes::from_owned(
            glib::base64_decode(&mini.data),
        )) {
            pic.set_paintable(Some(&tex));
        }
    }
    if let Some(thumb) = anim.thumbnail {
        if matches!(thumb.format, tdlib::enums::ThumbnailFormat::Jpeg | tdlib::enums::ThumbnailFormat::Png | tdlib::enums::ThumbnailFormat::Webp) {
            let session = session.clone();
            let tf = thumb.file;
            if tf.local.is_downloading_completed && !tf.local.path.is_empty() {
                let p = tf.local.path;
                utils::spawn(clone!(#[weak] pic, async move {
                    if let Ok(Ok(tex)) = gio::spawn_blocking(move || utils::decode_image_shared(&p)).await {
                        pic.set_paintable(Some(&tex));
                    }
                }));
            } else {
                let fid = tf.id;
                utils::spawn(clone!(#[weak] pic, #[weak] session, async move {
                    if let Ok(dl) = session.download_file(fid).await {
                        let p = dl.local.path;
                        if !p.is_empty() {
                            if let Ok(Ok(tex)) = gio::spawn_blocking(move || utils::decode_image_shared(&p)).await {
                                pic.set_paintable(Some(&tex));
                            }
                        }
                    }
                }));
            }
        }
    }

    btn.connect_clicked(clone!(#[weak] obj, #[weak] popover, move |_| {
        popover.popdown();
        let content = tdlib::enums::InputMessageContent::InputMessageAnimation(
            tdlib::types::InputMessageAnimation {
                animation: tdlib::types::InputAnimation {
                    animation: tdlib::enums::InputFile::Id(tdlib::types::InputFileId { id: file_id }),
                    thumbnail: None,
                    added_sticker_file_ids: vec![],
                    duration: dur,
                    width: w,
                    height: h,
                },
                caption: None,
                show_caption_above_media: false,
                has_spoiler: false,
            },
        );
        utils::spawn(clone!(#[weak] obj, async move {
            obj.send_input_content(content, None).await;
        }));
    }));

    let tile = gtk::Overlay::new();
    tile.set_child(Some(&btn));

    let remove_btn = gtk::Button::with_label("×");
    remove_btn.add_css_class("flat");
    remove_btn.add_css_class("circular");
    remove_btn.set_halign(gtk::Align::End);
    remove_btn.set_valign(gtk::Align::Start);
    remove_btn.set_tooltip_text(Some(&gettext("Remove from Saved GIFs")));
    remove_btn.connect_clicked(clone!(#[weak] obj, #[weak] flow, #[weak] tile, move |_| {
        utils::spawn(clone!(#[weak] obj, #[weak] flow, #[weak] tile, async move {
            match tdlib::functions::remove_saved_animation(
                tdlib::enums::InputFile::Id(tdlib::types::InputFileId { id: file_id }),
                client_id,
            )
            .await
            {
                Ok(()) => match tile.parent() {
                    Some(parent) => flow.remove(&parent),
                    None => flow.remove(&tile),
                },
                Err(e) => utils::show_toast(
                    &obj,
                    gettext_f("Could not remove GIF: {error}", &[("error", &e.message)]),
                ),
            }
        }));
    }));
    tile.add_overlay(&remove_btn);
    tile
}

pub(super) fn build_repo_gif_tile(
    obj: &ChatActionBar,
    popover: &gtk::Popover,
    item: crate::gif_repos::GifItem,
    client_id: i32,
) -> gtk::Overlay {
    let btn = gtk::Button::new();
    btn.add_css_class("flat");
    btn.set_size_request(98, 78);
    let tooltip = if item.repo_name.is_empty() {
        item.title.clone()
    } else {
        format!("{} · {}", item.title, item.repo_name)
    };
    btn.set_tooltip_text(Some(&tooltip));

    let pic = gtk::Picture::new();
    pic.set_content_fit(gtk::ContentFit::Cover);
    pic.set_can_shrink(true);
    pic.set_size_request(92, 72);
    crate::gif_repos::load_gif_preview_into_picture(&pic, &item);
    btn.set_child(Some(&pic));

    let item_for_send = item.clone();
    btn.connect_clicked(clone!(#[weak] obj, #[weak] popover, move |_| {
        popover.popdown();
        let item = item_for_send.clone();
        let Some(target) = obj.send_target() else {
            return;
        };
        utils::spawn(clone!(#[weak] obj, async move {
            let downloaded = gio::spawn_blocking(move || {
                let (path, w, h, dur, thumb_path) =
                    crate::gif_repos::download_gif_to_temp(&item)?;
                let thumb = thumb_path.map(|tp| {
                    let (tw, th) = image::image_dimensions(&tp)
                        .map(|(x, y)| (x as i32, y as i32))
                        .unwrap_or((0, 0));
                    (tp, tw, th)
                });
                Ok::<_, String>((path, w, h, dur, thumb))
            })
            .await;
            match downloaded {
                Ok(Ok((path, w, h, dur, thumb))) => {
                    let content = tdlib::enums::InputMessageContent::InputMessageAnimation(
                        tdlib::types::InputMessageAnimation {
                            animation: tdlib::types::InputAnimation {
                                animation: tdlib::enums::InputFile::Local(
                                    tdlib::types::InputFileLocal {
                                        path: path.to_string_lossy().into_owned(),
                                    },
                                ),
                                thumbnail: thumb.map(|(tp, tw, th)| tdlib::types::InputThumbnail {
                                    thumbnail: tdlib::enums::InputFile::Local(
                                        tdlib::types::InputFileLocal { path: tp },
                                    ),
                                    width: tw,
                                    height: th,
                                }),
                                added_sticker_file_ids: vec![],
                                duration: dur,
                                width: w,
                                height: h,
                            },
                            caption: None,
                            show_caption_above_media: false,
                            has_spoiler: false,
                        },
                    );
                    obj.send_input_content_to(target, content, None).await;
                }
                Ok(Err(e)) => utils::show_toast(&obj, e),
                Err(_) => utils::show_toast(&obj, gettext("GIF download failed")),
            }
        }));
    }));

    let tile = gtk::Overlay::new();
    tile.set_child(Some(&btn));

    let star_btn = gtk::Button::with_label("★");
    star_btn.add_css_class("flat");
    star_btn.add_css_class("circular");
    star_btn.set_halign(gtk::Align::End);
    star_btn.set_valign(gtk::Align::Start);
    star_btn.set_tooltip_text(Some(&gettext("Save to Saved GIFs")));
    star_btn.connect_clicked(clone!(#[weak] obj, move |_| {
        let item = item.clone();
        utils::spawn(clone!(#[weak] obj, async move {
            let downloaded = gio::spawn_blocking(move || {
                crate::gif_repos::download_gif_to_temp(&item)
            })
            .await;
            match downloaded {
                Ok(Ok((path, ..))) => {
                    let file = tdlib::enums::InputFile::Local(tdlib::types::InputFileLocal {
                        path: path.to_string_lossy().into_owned(),
                    });
                    match tdlib::functions::add_saved_animation(file, client_id).await {
                        Ok(()) => utils::show_toast(&obj, gettext("Saved to Saved GIFs")),
                        Err(e) => utils::show_toast(
                            &obj,
                            gettext_f("Could not save GIF: {error}", &[("error", &e.message)]),
                        ),
                    }
                }
                Ok(Err(e)) => utils::show_toast(&obj, e),
                Err(_) => utils::show_toast(&obj, gettext("GIF download failed")),
            }
        }));
    }));
    tile.add_overlay(&star_btn);
    tile
}

