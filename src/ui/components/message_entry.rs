use std::cell::RefCell;
use std::sync::OnceLock;

use glib::clone;
use glib::subclass::Signal;
use glib::translate::IntoGlib;
use gtk::gdk;
use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::CompositeTemplate;

use crate::model;
use crate::utils;

mod imp {
    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/norvitech/apsis-messenger/ui/components/message_entry.ui")]
    pub(crate) struct MessageEntry {
        pub(super) chat: glib::WeakRef<model::Chat>,
        pub(super) formatted_text: RefCell<Option<model::BoxedFormattedText>>,
        /// The `@` query at the cursor last announced by `mention-query-changed`.
        pub(super) mention_query: RefCell<Option<String>>,
        /// Set while a newly applied mention mark clears the others under it.
        pub(super) resolving_marks: std::cell::Cell<bool>,
        /// Set while undo or redo replays text; `replay_touched` gets the char spans it changed.
        pub(super) replaying: std::cell::Cell<bool>,
        pub(super) replay_touched: RefCell<Vec<(i32, i32)>>,
        #[template_child]
        pub(super) overlay: TemplateChild<gtk::Overlay>,
        #[template_child]
        pub(super) placeholder: TemplateChild<gtk::Inscription>,
        #[template_child]
        pub(super) emoji_button: TemplateChild<gtk::Image>,
        #[template_child]
        pub(super) text_view: TemplateChild<gtk::TextView>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for MessageEntry {
        const NAME: &'static str = "ApsisMessageEntry";
        type Type = super::MessageEntry;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
            klass.bind_template_callbacks();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for MessageEntry {
        fn signals() -> &'static [Signal] {
            static SIGNALS: OnceLock<Vec<Signal>> = OnceLock::new();
            SIGNALS.get_or_init(|| {
                vec![
                    Signal::builder("activate").build(),
                    Signal::builder("activate-silent").build(),
                    Signal::builder("cancel").build(),
                    Signal::builder("edit-last-message").build(),
                    Signal::builder("paste-clipboard").build(),
                    Signal::builder("emoji-button-press")
                        .param_types([gtk::Image::static_type()])
                        .build(),
                    // (active, query): an `@` word at the cursor began, changed or ended.
                    Signal::builder("mention-query-changed")
                        .param_types([bool::static_type(), String::static_type()])
                        .build(),
                    // A navigation key (keyval) while suggestions may be shown; true if used.
                    Signal::builder("completion-key")
                        .param_types([u32::static_type()])
                        .return_type::<bool>()
                        .build(),
                ]
            })
        }

        fn properties() -> &'static [glib::ParamSpec] {
            static PROPERTIES: OnceLock<Vec<glib::ParamSpec>> = OnceLock::new();
            PROPERTIES.get_or_init(|| {
                vec![
                    glib::ParamSpecBoxed::builder::<model::BoxedFormattedText>("formatted-text")
                        .explicit_notify()
                        .build(),
                    glib::ParamSpecString::builder("placeholder-text")
                        .explicit_notify()
                        .build(),
                    glib::ParamSpecObject::builder::<model::Chat>("chat")
                        .explicit_notify()
                        .build(),
                ]
            })
        }

        fn set_property(&self, _id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
            let obj = self.obj();

            match pspec.name() {
                "formatted-text" => obj.set_formatted_text(value.get().unwrap()),
                "placeholder-text" => obj.set_placeholder_text(value.get().unwrap()),
                "chat" => obj.set_chat(value.get().unwrap()),
                _ => unimplemented!(),
            }
        }

        fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            let obj = self.obj();

            match pspec.name() {
                "formatted-text" => obj.formatted_text().to_value(),
                "placeholder-text" => obj.placeholder_text().to_value(),
                "chat" => obj.chat().to_value(),
                _ => unimplemented!(),
            }
        }

        fn constructed(&self) {
            self.parent_constructed();

            let obj = self.obj();

            self.placeholder
                .connect_text_notify(clone!(#[weak] obj, move |_| obj.notify("placeholder-text")));

            // Handle Enter, Escape, Up-arrow edit, and Markdown formatting shortcuts.
            let key_events = gtk::EventControllerKey::new();
            key_events.connect_key_pressed(
                clone!(#[weak] obj, #[upgrade_or] glib::Propagation::Proceed, move |_, key, _, modifier| {
                    let mods = modifier & gtk::accelerator_get_default_mod_mask();

                    // Open mention suggestions take the keys that pick from them.
                    if mods.is_empty()
                        && matches!(
                            key,
                            gdk::Key::Up
                                | gdk::Key::Down
                                | gdk::Key::Return
                                | gdk::Key::KP_Enter
                                | gdk::Key::Tab
                                | gdk::Key::Escape
                        )
                        && obj.emit_by_name::<bool>("completion-key", &[&key.into_glib()])
                    {
                        return glib::Propagation::Stop;
                    }

                    let ctrl_enter_send = utils::setting_bool("send-with-ctrl-enter", false);
                    let is_enter = key == gdk::Key::Return || key == gdk::Key::KP_Enter;
                    if is_enter {
                        let ctrl_shift =
                            gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK;
                        if ctrl_enter_send {
                            // Ctrl+Enter sends, Ctrl+Shift+Enter sends silently,
                            // plain Enter / Shift+Enter insert a newline.
                            if mods == ctrl_shift {
                                obj.emit_by_name::<()>("activate-silent", &[]);
                                return glib::Propagation::Stop;
                            }
                            if mods == gdk::ModifierType::CONTROL_MASK {
                                obj.emit_by_name::<()>("activate", &[]);
                                return glib::Propagation::Stop;
                            }
                            // Fall through: default TextView inserts the newline.
                        } else {
                            // Enter sends, Shift+Enter inserts a newline,
                            // Ctrl+Enter / Ctrl+Shift+Enter send silently.
                            if mods == ctrl_shift
                                || mods == gdk::ModifierType::CONTROL_MASK
                            {
                                obj.emit_by_name::<()>("activate-silent", &[]);
                                return glib::Propagation::Stop;
                            }
                            if !mods.intersects(ctrl_shift) {
                                obj.emit_by_name::<()>("activate", &[]);
                                return glib::Propagation::Stop;
                            }
                        }
                    }

                    if mods.is_empty() && key == gdk::Key::Escape {
                        obj.emit_by_name::<()>("cancel", &[]);
                        return glib::Propagation::Stop;
                    }

                    if mods.is_empty() && key == gdk::Key::Up {
                        if obj.imp().text_view.buffer().char_count() == 0 {
                            obj.emit_by_name::<()>("edit-last-message", &[]);
                            return glib::Propagation::Stop;
                        }
                    }

                    if mods == gdk::ModifierType::CONTROL_MASK {
                        match key {
                            gdk::Key::b | gdk::Key::B => {
                                obj.wrap_selection("**");
                                return glib::Propagation::Stop;
                            }
                            gdk::Key::i | gdk::Key::I => {
                                obj.wrap_selection("__");
                                return glib::Propagation::Stop;
                            }
                            gdk::Key::m | gdk::Key::M => {
                                obj.wrap_selection("`");
                                return glib::Propagation::Stop;
                            }
                            gdk::Key::k | gdk::Key::K => {
                                obj.insert_markdown_link();
                                return glib::Propagation::Stop;
                            }
                            _ => {}
                        }
                    } else if mods == (gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK)
                        && (key == gdk::Key::x || key == gdk::Key::X)
                    {
                        obj.wrap_selection("~~");
                        return glib::Propagation::Stop;
                    }

                    glib::Propagation::Proceed
                }),
            );
            self.text_view.add_controller(key_events);

            let press = gtk::GestureClick::new();
            press.connect_pressed(clone!(#[weak] obj, move |_, _, _, _| {
                obj.emit_by_name::<()>("emoji-button-press", &[&*obj.imp().emoji_button]);
            }));
            self.emoji_button.add_controller(press);

            self.text_view
                .buffer()
                .connect_changed(clone!(#[weak] obj, move |_| {
                    obj.text_buffer_changed();
                    obj.update_mention_query();
                }));
            self.text_view
                .buffer()
                .connect_cursor_position_notify(clone!(#[weak] obj, move |_| {
                    obj.update_mention_query();
                }));
            // Undo and redo bring text back without its marks: text replayed inside or next to a
            // marked name would take that account's mark. Which account the user meant cannot be
            // told from the text, so every mention the replay touched is sent as plain text.
            let buffer = self.text_view.buffer();
            for signal in ["undo", "redo"] {
                buffer.connect_closure(
                    signal,
                    false,
                    glib::closure_local!(#[watch] obj, move |_: gtk::TextBuffer| {
                        obj.imp().replaying.set(true);
                        obj.imp().replay_touched.borrow_mut().clear();
                    }),
                );
                buffer.connect_closure(
                    signal,
                    true,
                    glib::closure_local!(#[watch] obj, move |_: gtk::TextBuffer| {
                        obj.imp().replaying.set(false);
                        obj.unmark_replayed_mentions();
                    }),
                );
            }
            buffer.connect_closure(
                "insert-text",
                true,
                glib::closure_local!(#[watch] obj, move |_: gtk::TextBuffer, end: gtk::TextIter, text: String, _: i32| {
                    if obj.imp().replaying.get() {
                        let end = end.offset();
                        let start = end - text.chars().count() as i32;
                        obj.imp().replay_touched.borrow_mut().push((start, end));
                    }
                }),
            );
            buffer.connect_closure(
                "delete-range",
                true,
                glib::closure_local!(#[watch] obj, move |_: gtk::TextBuffer, start: gtk::TextIter, _: gtk::TextIter| {
                    if obj.imp().replaying.get() {
                        let at = start.offset();
                        obj.imp().replay_touched.borrow_mut().push((at, at));
                    }
                }),
            );
            // Marks are applied after their text is inserted (a paste of a mention, a restored
            // draft) and emit no `changed`: the formatted text is taken again once they are.
            for signal in ["apply-tag", "remove-tag"] {
                self.text_view.buffer().connect_closure(
                    signal,
                    true,
                    glib::closure_local!(#[watch] obj, move |buffer: gtk::TextBuffer, tag: gtk::TextTag, start: gtk::TextIter, end: gtk::TextIter| {
                        if !tag.name().is_some_and(|n| n.starts_with(MENTION_TAG_PREFIX)) {
                            return;
                        }
                        // One account per char: a mention pasted inside another is that account
                        // alone, the newest mark wins under itself.
                        if signal == "apply-tag" && !obj.imp().resolving_marks.replace(true) {
                            let mut others = Vec::new();
                            buffer.tag_table().foreach(|other| {
                                if other != &tag
                                    && other.name().is_some_and(|n| n.starts_with(MENTION_TAG_PREFIX))
                                {
                                    others.push(other.clone());
                                }
                            });
                            for other in &others {
                                buffer.remove_tag(other, &start, &end);
                            }
                            obj.imp().resolving_marks.set(false);
                        }
                        obj.text_buffer_changed();
                    }),
                );
            }

            self.text_view
                .connect_paste_clipboard(clone!(#[weak] obj, move |_| {
                    obj.emit_by_name::<()>("paste-clipboard", &[]);
                }));
        }

        fn dispose(&self) {
            self.overlay.unparent();
        }
    }

    impl WidgetImpl for MessageEntry {
        fn grab_focus(&self) -> bool {
            self.text_view.grab_focus()
        }
    }

    #[gtk::template_callbacks]
    impl MessageEntry {
        #[template_callback]
        fn on_gesture_click_pressed(gesture_click: &gtk::GestureClick) {
            gesture_click.set_state(gtk::EventSequenceState::Claimed);
        }
    }
}

glib::wrapper! {
    pub(crate) struct MessageEntry(ObjectSubclass<imp::MessageEntry>)
        @extends gtk::Widget;
}

impl MessageEntry {
    pub(crate) fn new() -> Self {
        glib::Object::new()
    }

    fn text_buffer_changed(&self) {
        let imp = self.imp();
        let buffer = imp.text_view.buffer();
        let text: String = buffer
            .text(&buffer.start_iter(), &buffer.end_iter(), true)
            .into();

        if text.is_empty() {
            imp.formatted_text.replace(None);
            imp.placeholder.set_visible(true);
        } else {
            // Mentions travel as MentionName entities, so that drafts and chat switches keep them.
            let entities = mention_entities(&text, &self.mention_ranges());
            let formatted_text = tdlib::types::FormattedText { text, entities };
            imp.formatted_text
                .replace(Some(model::BoxedFormattedText(formatted_text)));

            imp.placeholder.set_visible(false);
        }

        self.notify("formatted-text");
    }

    /// Insert text inside the message entry at the cursor position,
    /// deleting eventual selected text
    pub(crate) fn insert_at_cursor(&self, text: &str) {
        let buffer = self.imp().text_view.buffer();
        buffer.begin_user_action();
        buffer.delete_selection(true, true);
        buffer.insert_at_cursor(text);
        buffer.end_user_action();
    }

    pub(crate) fn wrap_selection(&self, marker: &str) {
        let buffer = self.imp().text_view.buffer();
        let marker_len = marker.chars().count() as i32;

        buffer.begin_user_action();
        if let Some((mut start, mut end)) = buffer.selection_bounds() {
            if start != end {
                let selected = buffer.text(&start, &end, true);
                let selected_len = selected.chars().count() as i32;
                let start_offset = start.offset();
                buffer.delete(&mut start, &mut end);
                let replacement = format!("{marker}{selected}{marker}");
                buffer.insert(&mut start, &replacement);
                let sel_start = buffer.iter_at_offset(start_offset + marker_len);
                let sel_end = buffer.iter_at_offset(start_offset + marker_len + selected_len);
                buffer.select_range(&sel_start, &sel_end);
                buffer.end_user_action();
                return;
            }
        }

        let pair = format!("{marker}{marker}");
        buffer.insert_at_cursor(&pair);
        let insert_mark = buffer.get_insert();
        let mut iter = buffer.iter_at_mark(&insert_mark);
        iter.backward_chars(marker_len);
        buffer.place_cursor(&iter);
        buffer.end_user_action();
    }

    pub(crate) fn insert_markdown_link(&self) {
        let buffer = self.imp().text_view.buffer();
        buffer.begin_user_action();
        if let Some((mut start, mut end)) = buffer.selection_bounds() {
            if start != end {
                let selected = buffer.text(&start, &end, true);
                let selected_chars = selected.chars().count() as i32;
                let start_offset = start.offset();
                buffer.delete(&mut start, &mut end);
                let replacement = format!("[{selected}](https://)");
                buffer.insert(&mut start, &replacement);
                let url_start = buffer.iter_at_offset(start_offset + 1 + selected_chars + 2);
                let url_end = buffer.iter_at_offset(start_offset + 1 + selected_chars + 10);
                buffer.select_range(&url_start, &url_end);
                buffer.end_user_action();
                return;
            }
        }
        let template = "[link](https://)";
        let cursor_offset = buffer.iter_at_mark(&buffer.get_insert()).offset();
        buffer.insert_at_cursor(template);
        let url_start = buffer.iter_at_offset(cursor_offset + 7);
        let url_end = buffer.iter_at_offset(cursor_offset + 15);
        buffer.select_range(&url_start, &url_end);
        buffer.end_user_action();
    }

    pub(crate) fn connect_activate_silent<F: Fn(&Self) + 'static>(&self, f: F) -> glib::SignalHandlerId {
        self.connect_local("activate-silent", true, move |values| {
            let obj = values[0].get::<Self>().unwrap();
            f(&obj);
            None
        })
    }

    pub(crate) fn move_cursor_to_end(&self) {
        let buffer = self.imp().text_view.buffer();
        let end = buffer.end_iter();
        buffer.place_cursor(&end);
    }

    pub(crate) fn formatted_text(&self) -> Option<model::BoxedFormattedText> {
        self.imp().formatted_text.borrow().clone()
    }

    pub(crate) fn set_formatted_text(&self, formatted_text: Option<model::BoxedFormattedText>) {
        if self.formatted_text() == formatted_text {
            return;
        }

        let (text, entities) = formatted_text
            .map(|f| (f.0.text, f.0.entities))
            .unwrap_or_default();
        let buffer = self.imp().text_view.buffer();
        buffer.set_text(&text);
        // Mentions of accounts come back as marked names.
        let mut tagged = false;
        for (start, end, user_id) in mention_ranges_from_entities(&text, &entities) {
            let tag = self.mention_tag(user_id);
            buffer.apply_tag(&tag, &buffer.iter_at_offset(start as i32), &buffer.iter_at_offset(end as i32));
            tagged = true;
        }
        if tagged {
            self.text_buffer_changed();
        }
    }

    fn mention_tag(&self, user_id: i64) -> gtk::TextTag {
        let buffer = self.imp().text_view.buffer();
        let tag_name = format!("{MENTION_TAG_PREFIX}{user_id}");
        buffer.tag_table().lookup(&tag_name).unwrap_or_else(|| {
            let tag = gtk::TextTag::builder()
                .name(tag_name.as_str())
                .weight(600)
                .underline(gtk::pango::Underline::Single)
                .build();
            buffer.tag_table().add(&tag);
            tag
        })
    }

    /// Announces the `@` word at the cursor when it begins, changes or ends.
    fn update_mention_query(&self) {
        let buffer = self.imp().text_view.buffer();
        let text: String = buffer
            .text(&buffer.start_iter(), &buffer.end_iter(), true)
            .into();
        let cursor = buffer.iter_at_mark(&buffer.get_insert()).offset().max(0) as usize;
        let query = mention_token(&text, cursor).map(|(_, query)| query);
        if *self.imp().mention_query.borrow() == query {
            return;
        }
        self.imp().mention_query.replace(query.clone());
        let active = query.is_some();
        self.emit_by_name::<()>(
            "mention-query-changed",
            &[&active, &query.unwrap_or_default()],
        );
    }

    /// Replaces the `@` word at the cursor with a mention of a user: `@username` when they
    /// have one (Telegram links it), else their name, marked so that it is sent as a
    /// MentionName entity of their account.
    pub(crate) fn complete_mention(&self, user_id: i64, username: &str, name: &str) {
        let buffer = self.imp().text_view.buffer();
        let text: String = buffer
            .text(&buffer.start_iter(), &buffer.end_iter(), true)
            .into();
        let cursor = buffer.iter_at_mark(&buffer.get_insert()).offset().max(0) as usize;
        let Some((start, _)) = mention_token(&text, cursor) else {
            return;
        };
        buffer.begin_user_action();
        let mut from = buffer.iter_at_offset(start as i32);
        let mut to = buffer.iter_at_offset(cursor as i32);
        buffer.delete(&mut from, &mut to);
        let inserted = if username.is_empty() {
            let name = match name.trim() {
                "" => "user",
                name => name,
            };
            buffer.insert(&mut from, &format!("{name} "));
            Some((name.chars().count(), self.mention_tag(user_id)))
        } else {
            buffer.insert(&mut from, &format!("@{username} "));
            None
        };
        // Text typed inside a marked name takes its mark: the replacement drops every mark
        // and the chosen account's is put on the name alone, so two accounts never overlap.
        let end = from.offset();
        let (range_start, range_end) = (buffer.iter_at_offset(start as i32), buffer.iter_at_offset(end));
        let mut marks = Vec::new();
        buffer.tag_table().foreach(|tag| {
            if tag.name().is_some_and(|n| n.starts_with(MENTION_TAG_PREFIX)) {
                marks.push(tag.clone());
            }
        });
        for mark in &marks {
            buffer.remove_tag(mark, &range_start, &range_end);
        }
        if let Some((name_len, tag)) = inserted {
            buffer.apply_tag(
                &tag,
                &buffer.iter_at_offset(start as i32),
                &buffer.iter_at_offset((start + name_len) as i32),
            );
        }
        buffer.place_cursor(&buffer.iter_at_offset(end));
        buffer.end_user_action();
        // Marks change no text, so the formatted text is taken again.
        self.text_buffer_changed();
    }

    /// Removes the mark of every mention that an undo or redo changed or bordered.
    fn unmark_replayed_mentions(&self) {
        let touched = self.imp().replay_touched.take();
        if touched.is_empty() {
            return;
        }
        let buffer = self.imp().text_view.buffer();
        let mut dropped = false;
        for (start, end, user_id) in self.mention_ranges() {
            let (start, end) = (start as i32, end as i32);
            if touched.iter().any(|&(a, b)| a <= end && b >= start) {
                buffer.remove_tag(
                    &self.mention_tag(user_id),
                    &buffer.iter_at_offset(start),
                    &buffer.iter_at_offset(end),
                );
                dropped = true;
            }
        }
        if dropped {
            self.text_buffer_changed();
        }
    }

    /// Undoes or redoes the last change, for the QA sandbox.
    #[cfg(feature = "qa")]
    pub(crate) fn qa_undo_redo(&self, redo: bool) {
        let buffer = self.imp().text_view.buffer();
        if redo {
            buffer.redo();
        } else {
            buffer.undo();
        }
    }

    /// The marked names as `(start, end, user_id)` char ranges.
    fn mention_ranges(&self) -> Vec<(usize, usize, i64)> {
        let buffer = self.imp().text_view.buffer();
        let mut ranges = Vec::new();
        buffer.tag_table().foreach(|tag| {
            let Some(user_id) = tag
                .name()
                .and_then(|n| n.strip_prefix(MENTION_TAG_PREFIX).and_then(|id| id.parse::<i64>().ok()))
            else {
                return;
            };
            let mut iter = buffer.start_iter();
            loop {
                if !iter.starts_tag(Some(tag)) && !iter.forward_to_tag_toggle(Some(tag)) {
                    break;
                }
                if !iter.starts_tag(Some(tag)) {
                    continue;
                }
                let start = iter.offset() as usize;
                iter.forward_to_tag_toggle(Some(tag));
                ranges.push((start, iter.offset() as usize, user_id));
                if iter.is_end() {
                    break;
                }
            }
        });
        ranges.sort_unstable();
        ranges
    }

    /// Copies chars `start..end`, marks included, to char `at` or the end (as a paste does),
    /// for the QA sandbox.
    #[cfg(feature = "qa")]
    pub(crate) fn qa_copy(&self, start: i32, end: i32, at: Option<i32>) {
        let buffer = self.imp().text_view.buffer();
        let mut to = at.map_or_else(|| buffer.end_iter(), |at| buffer.iter_at_offset(at));
        buffer.insert_range(&mut to, &buffer.iter_at_offset(start), &buffer.iter_at_offset(end));
    }

    /// Puts the cursor at char `offset`, for the QA sandbox.
    #[cfg(feature = "qa")]
    pub(crate) fn qa_place_cursor(&self, offset: i32) {
        let buffer = self.imp().text_view.buffer();
        buffer.place_cursor(&buffer.iter_at_offset(offset));
    }

    /// The `@` query at the cursor, as last announced.
    pub(crate) fn current_mention_query(&self) -> Option<String> {
        self.imp().mention_query.borrow().clone()
    }

    pub(crate) async fn as_markdown(&self) -> Option<tdlib::types::FormattedText> {
        let text = self.imp().formatted_text.borrow().clone().map(|f| f.0)?;
        Some(self.markdown_for(text).await)
    }

    /// Runs `text` through TDLib's Markdown parser for this entry's chat. Taking the text as an
    /// argument lets a sender snapshot the entry, clear it, and only then await the parser.
    pub(crate) async fn markdown_for(&self, text: tdlib::types::FormattedText) -> tdlib::types::FormattedText {
        // The text keeps its MentionName entities: TDLib's Markdown parser carries them over
        // (with their labels exactly as written) and adjusts their offsets.
        let Some(chat) = self.chat() else {
            return text;
        };
        let client_id = chat.session_().client_().id();

        match tdlib::functions::parse_markdown(text.clone(), client_id).await {
            Ok(tdlib::enums::FormattedText::FormattedText(parsed)) => parsed,
            Err(_) => text,
        }
    }

    pub(crate) fn chat(&self) -> Option<model::Chat> {
        self.imp().chat.upgrade()
    }

    pub(crate) fn set_chat(&self, chat: Option<model::Chat>) {
        if self.chat() == chat {
            return;
        }

        self.imp().chat.set(chat.as_ref());
        self.notify("chat");
    }

    pub(crate) fn connect_formatted_text_notify<F: Fn(&Self, &glib::ParamSpec) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_notify_local(Some("formatted-text"), f)
    }

    pub(crate) fn placeholder_text(&self) -> Option<glib::GString> {
        self.imp().placeholder.text()
    }

    pub(crate) fn set_placeholder_text(&self, placeholder_text: Option<&str>) {
        self.imp().placeholder.set_text(placeholder_text);
    }

    pub(crate) fn connect_activate<F: Fn(&Self) + 'static>(&self, f: F) -> glib::SignalHandlerId {
        self.connect_local("activate", true, move |values| {
            let obj = values[0].get::<Self>().unwrap();
            f(&obj);

            None
        })
    }

    pub(crate) fn connect_cancel<F: Fn(&Self) + 'static>(&self, f: F) -> glib::SignalHandlerId {
        self.connect_local("cancel", true, move |values| {
            let obj = values[0].get::<Self>().unwrap();
            f(&obj);

            None
        })
    }

    pub(crate) fn connect_edit_last_message<F: Fn(&Self) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("edit-last-message", true, move |values| {
            let obj = values[0].get::<Self>().unwrap();
            f(&obj);

            None
        })
    }

    pub(crate) fn connect_paste_clipboard<F: Fn(&Self) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("paste-clipboard", true, move |values| {
            let obj = values[0].get::<Self>().unwrap();
            f(&obj);

            None
        })
    }

    pub(crate) fn connect_emoji_button_press<F: Fn(&Self, gtk::Image) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("emoji-button-press", true, move |values| {
            let obj = values[0].get::<Self>().unwrap();
            let button = values[1].get::<gtk::Image>().unwrap();
            f(&obj, button);

            None
        })
    }
}

impl Default for MessageEntry {
    fn default() -> Self {
        Self::new()
    }
}

/// Text tags named `mention-<user id>` mark names inserted by `complete_mention`.
const MENTION_TAG_PREFIX: &str = "mention-";

/// The `@` word that ends at `cursor` (a char offset): where it starts, and what follows the
/// `@`. Only a word that starts the text or follows white space counts (not `a@b`), and only
/// while the cursor is at its end and it holds name characters.
pub(crate) fn mention_token(text: &str, cursor: usize) -> Option<(usize, String)> {
    let chars: Vec<char> = text.chars().collect();
    if cursor > chars.len() || chars.get(cursor).is_some_and(|c| !c.is_whitespace()) {
        return None;
    }
    let mut start = cursor;
    while start > 0 && !chars[start - 1].is_whitespace() {
        start -= 1;
    }
    let word = &chars[start..cursor];
    let (&at, query) = word.split_first()?;
    if at != '@' || query.len() > 32 || !query.iter().all(|c| c.is_alphanumeric() || *c == '_') {
        return None;
    }
    Some((start, query.iter().collect()))
}

/// UTF-16 offset of each char boundary of `text` (TDLib entity offsets count UTF-16 units).
fn utf16_offsets(text: &str) -> Vec<i32> {
    let mut offsets = Vec::with_capacity(text.len() + 1);
    let mut at = 0;
    offsets.push(0);
    for c in text.chars() {
        at += c.len_utf16() as i32;
        offsets.push(at);
    }
    offsets
}

/// MentionName entities for the `(start, end, user_id)` char ranges of `text`.
fn mention_entities(text: &str, ranges: &[(usize, usize, i64)]) -> Vec<tdlib::types::TextEntity> {
    if ranges.is_empty() {
        return Vec::new();
    }
    let utf16 = utf16_offsets(text);
    let chars: Vec<char> = text.chars().collect();
    ranges
        .iter()
        .filter(|(start, end, _)| start < end && *end <= chars.len())
        // A span split by an edit can end in white space: the mention is the name only.
        .map(|&(mut start, mut end, user_id)| {
            while start < end && chars[start].is_whitespace() {
                start += 1;
            }
            while end > start && chars[end - 1].is_whitespace() {
                end -= 1;
            }
            (start, end, user_id)
        })
        .filter(|(start, end, _)| start < end)
        .map(|(start, end, user_id)| tdlib::types::TextEntity {
            offset: utf16[start],
            length: utf16[end] - utf16[start],
            r#type: tdlib::enums::TextEntityType::MentionName(tdlib::types::TextEntityTypeMentionName {
                user_id,
            }),
        })
        .collect()
}

/// The `(start, end, user_id)` char ranges of the MentionName entities of `text`.
fn mention_ranges_from_entities(text: &str, entities: &[tdlib::types::TextEntity]) -> Vec<(usize, usize, i64)> {
    let utf16 = utf16_offsets(text);
    let char_at = |unit: i32| utf16.binary_search(&unit).ok();
    entities
        .iter()
        .filter_map(|entity| match &entity.r#type {
            tdlib::enums::TextEntityType::MentionName(m) => {
                let start = char_at(entity.offset)?;
                let end = char_at(entity.offset + entity.length)?;
                (start < end).then_some((start, end, m.user_id))
            }
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_mention_word_at_the_cursor() {
        assert_eq!(mention_token("@", 1), Some((0, String::new())));
        assert_eq!(mention_token("hi @spe", 7), Some((3, "spe".into())));
        assert_eq!(mention_token("hi @Спенсер", 11), Some((3, "Спенсер".into())));
        assert_eq!(mention_token("hi @spe there", 7), Some((3, "spe".into())));
        assert_eq!(mention_token("line\n@a_b", 9), Some((5, "a_b".into())));
        // Not a mention: inside a word, an e-mail, after the word, or with other characters.
        assert_eq!(mention_token("hi @riley", 5), None);
        assert_eq!(mention_token("mail a@b.c", 10), None);
        assert_eq!(mention_token("hi @spe ", 8), None);
        assert_eq!(mention_token("@a.b", 4), None);
        assert_eq!(mention_token("plain", 5), None);
        assert_eq!(mention_token("", 0), None);
    }

    #[test]
    fn mention_entities_cover_the_name_only() {
        // "Hi Ana @sunil  Lima": a name split by an edit keeps two marked spans with spaces.
        let text = "Hi Ana @sunil  Lima";
        let entities = mention_entities(text, &[(3, 7, 202), (14, 19, 202)]);
        let spans: Vec<(i32, i32)> = entities.iter().map(|e| (e.offset, e.length)).collect();
        assert_eq!(spans, vec![(3, 3), (15, 4)]);
        // Only white space, or out of range: no entity.
        assert!(mention_entities("a   b", &[(1, 4, 1)]).is_empty());
        assert!(mention_entities("abc", &[(1, 9, 1)]).is_empty());
    }

    #[test]
    fn mention_entities_round_trip_in_utf16() {
        // "😀" is two UTF-16 units: the entity after it starts at unit 6 for char 5.
        let text = "😀 hi Ana Lima!";
        let ranges = vec![(5, 13, 202)];
        let entities = mention_entities(text, &ranges);
        assert_eq!(entities.len(), 1);
        assert_eq!((entities[0].offset, entities[0].length), (6, 8));
        assert_eq!(mention_ranges_from_entities(text, &entities), ranges);
        // Other entities and offsets inside a surrogate pair are ignored.
        let bold = tdlib::types::TextEntity {
            offset: 0,
            length: 2,
            r#type: tdlib::enums::TextEntityType::Bold,
        };
        let split = tdlib::types::TextEntity {
            offset: 1,
            length: 3,
            r#type: tdlib::enums::TextEntityType::MentionName(tdlib::types::TextEntityTypeMentionName { user_id: 9 }),
        };
        assert!(mention_ranges_from_entities(text, &[bold, split]).is_empty());
        assert!(mention_entities("abc", &[]).is_empty());
    }
}
