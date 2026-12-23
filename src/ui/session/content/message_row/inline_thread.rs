use std::cell::Cell;
use std::cell::RefCell;
#[cfg(feature = "qa")]
use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::collections::HashSet;
#[cfg(feature = "qa")]
use std::hash::Hash;
#[cfg(feature = "qa")]
use std::hash::Hasher;

use adw::prelude::*;
use gettextrs::gettext;
use glib::clone;
use gtk::gdk;
use gtk::glib;
use gtk::pango;
use gtk::subclass::prelude::*;

use crate::i18n::gettext_f;
use crate::i18n::ngettext_f;
use crate::model;
use crate::strings;
use crate::ui;
use crate::utils;

const MINI_AVATAR_SIZE: i32 = 20;
const SENDER_COLOR_CLASSES: &[&str] = &[
    "sender-text-red",
    "sender-text-orange",
    "sender-text-violet",
    "sender-text-green",
    "sender-text-cyan",
    "sender-text-blue",
    "sender-text-pink",
];

fn sender_color_class(key: u64) -> &'static str {
    SENDER_COLOR_CLASSES[(key as usize) % SENDER_COLOR_CLASSES.len()]
}

#[cfg(feature = "qa")]
fn hash_str(text: &str) -> u64 {
    let mut h = DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

/// Formats the collapsed/header thread counter cleanly in sentence case.
pub(crate) fn format_thread_count_label(count: u32, is_channel: bool) -> String {
    if count == 0 {
        return if is_channel {
            gettext("Leave a comment")
        } else {
            gettext("Reply in thread")
        };
    }
    if is_channel {
        ngettext_f(
            "{num} comment",
            "{num} comments",
            count,
            &[("num", &count.to_string())],
        )
    } else {
        ngettext_f(
            "{num} reply",
            "{num} replies",
            count,
            &[("num", &count.to_string())],
        )
    }
}

/// Single-line quoted snippet for the collapsed inline thread strip.
pub(crate) fn format_reply_snippet(raw: &str) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return String::new();
    }
    format!("“{}”", utils::truncate_with_ellipsis(&collapsed, 72, "…"))
}

fn format_short_time(unix_secs: i32) -> String {
    if unix_secs <= 0 {
        return String::new();
    }
    glib::DateTime::from_unix_utc(i64::from(unix_secs))
        .and_then(|t| t.to_local())
        .and_then(|t| t.format("%H:%M"))
        .map(|s| s.to_string())
        .unwrap_or_default()
}

pub(crate) fn format_sub_bubble_time(unix_secs: i32, is_outgoing: bool) -> String {
    let base = format_short_time(unix_secs);
    if is_outgoing {
        if base.is_empty() {
            "✓".to_string()
        } else {
            format!("{base} ✓")
        }
    } else {
        base
    }
}

#[derive(Clone, Debug)]
struct ThreadTarget {
    has_server_thread: bool,
    thread_chat_id: i64,
    thread_id: i64,
    root_message_id: i64,
}

/// Where a reply written in the thread goes. `None` while the comments of a channel's post are not
/// loaded: sent to the channel, a comment would be a post for everyone.
fn reply_target(
    loaded: Option<ThreadTarget>,
    is_channel: bool,
    chat_id: i64,
    root_message_id: i64,
) -> Option<ThreadTarget> {
    if is_channel {
        return loaded.filter(|target| target.has_server_thread);
    }
    Some(loaded.unwrap_or(ThreadTarget {
        has_server_thread: false,
        thread_chat_id: chat_id,
        thread_id: root_message_id,
        root_message_id,
    }))
}

/// What the strip and the thread were last drawn from.
#[derive(Debug, PartialEq)]
struct Drawn {
    expanded: bool,
    /// Telegram's number of replies and the id of the newest one.
    server: (u32, i64),
    loaded_ids: Vec<i64>,
    newest: Option<(String, i32)>,
    repliers: Vec<glib::Object>,
}

#[derive(Clone, Debug)]
#[cfg(feature = "qa")]
pub(crate) struct QaThreadReply {
    pub(crate) sender_name: String,
    pub(crate) body: String,
    pub(crate) time_text: String,
    pub(crate) is_outgoing: bool,
}

mod imp {
    use super::*;

    #[derive(Debug, Default)]
    pub(crate) struct InlineThread {
        pub(super) message: glib::WeakRef<model::Message>,
        pub(super) interaction_handler:
            RefCell<Option<(glib::WeakRef<model::MessageInteractionInfo>, glib::SignalHandlerId)>>,
        pub(super) history_handler:
            RefCell<Option<(glib::WeakRef<ui::ChatHistory>, glib::SignalHandlerId)>>,
        pub(super) load_seq: Cell<u64>,
        pub(super) expanded: Cell<bool>,
        pub(super) drawn: RefCell<Option<Drawn>>,
        /// The replies in `replies_box`.
        pub(super) shown: RefCell<Vec<model::Message>>,
        pub(super) is_channel: Cell<bool>,
        pub(super) displayed_count: Cell<u32>,
        pub(super) active_target: RefCell<Option<ThreadTarget>>,
        pub(super) empty_placeholder: RefCell<Option<gtk::Label>>,

        // Widgets (owned as children of `root_box`)
        pub(super) root_box: RefCell<Option<gtk::Box>>,
        pub(super) collapsed_btn: RefCell<Option<gtk::Button>>,
        pub(super) collapsed_avatars: RefCell<Option<gtk::Box>>,
        pub(super) collapsed_count: RefCell<Option<gtk::Label>>,
        pub(super) collapsed_preview: RefCell<Option<gtk::Label>>,
        pub(super) revealer: RefCell<Option<gtk::Revealer>>,
        pub(super) spine_avatars: RefCell<Option<gtk::Box>>,
        pub(super) spine_count: RefCell<Option<gtk::Label>>,
        pub(super) spine_last_time: RefCell<Option<gtk::Label>>,
        pub(super) replies_box: RefCell<Option<gtk::Box>>,
        pub(super) reply_entry: RefCell<Option<gtk::Entry>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for InlineThread {
        const NAME: &'static str = "ApsisInlineThread";
        type Type = super::InlineThread;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for InlineThread {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_layout_manager(Some(gtk::BinLayout::new()));
            obj.add_css_class("inline-thread");
            obj.set_visible(false);
            // The strip and its expanded thread are built the first time there is
            // something to show (`ensure_ui`): most messages never have a thread, and a
            // history keeps a couple of hundred rows alive.
        }

        fn dispose(&self) {
            self.load_seq.set(self.load_seq.get().wrapping_add(1));
            self.obj().disconnect_handlers();
            utils::unparent_children(&*self.obj());
        }
    }

    impl WidgetImpl for InlineThread {
        fn root(&self) {
            self.parent_root();
            self.obj().connect_history_listener();
            if self.message.upgrade().is_some() {
                self.obj().sync_from_message();
            }
        }

        fn unroot(&self) {
            self.obj().disconnect_history_listener();
            self.parent_unroot();
        }
    }
}

glib::wrapper! {
    pub(crate) struct InlineThread(ObjectSubclass<imp::InlineThread>)
        @extends gtk::Widget;
}

impl Default for InlineThread {
    fn default() -> Self {
        Self::new()
    }
}

impl InlineThread {
    pub(crate) fn new() -> Self {
        glib::Object::new()
    }

    /// Builds the strip and the expanded thread on first need.
    fn ensure_ui(&self) {
        if self.imp().root_box.borrow().is_none() {
            self.build_ui();
        }
    }

    /// Builds a self-contained QA preview widget (collapsed or expanded) without a live TDLib session.
    #[cfg(feature = "qa")]
    pub(crate) fn new_qa_preview(
        replier_initials: &[&str],
        replies: &[QaThreadReply],
        expanded: bool,
    ) -> Self {
        let obj = Self::new();
        obj.ensure_ui();
        let imp = obj.imp();
        let count = replies.len() as u32;
        imp.displayed_count.set(count);
        imp.expanded.set(expanded);

        if let Some(box_) = imp.collapsed_avatars.borrow().as_ref() {
            populate_qa_avatars(box_, replier_initials);
        }
        if let Some(box_) = imp.spine_avatars.borrow().as_ref() {
            populate_qa_avatars(box_, replier_initials);
        }

        let count_text = format_thread_count_label(count, false);
        if let Some(lbl) = imp.collapsed_count.borrow().as_ref() {
            lbl.set_label(&count_text);
        }
        if let Some(lbl) = imp.spine_count.borrow().as_ref() {
            lbl.set_label(&format!("{count_text} · {}", gettext("Hide thread")));
        }
        if let Some(last) = replies.last() {
            if let Some(lbl) = imp.collapsed_preview.borrow().as_ref() {
                let snippet = format_reply_snippet(&last.body);
                lbl.set_label(&snippet);
                lbl.set_visible(!snippet.is_empty());
            }
            if let Some(lbl) = imp.spine_last_time.borrow().as_ref() {
                if !last.time_text.is_empty() {
                    lbl.set_label(&gettext_f(
                        "Last reply {time}",
                        &[("time", &last.time_text)],
                    ));
                    lbl.set_visible(true);
                }
            }
        }
        if let Some(replies_box) = imp.replies_box.borrow().as_ref() {
            clear_box(replies_box);
            for r in replies {
                let bubble = build_sub_bubble_widget(
                    &r.sender_name,
                    hash_str(&r.sender_name),
                    &r.body,
                    &r.time_text,
                    r.is_outgoing,
                    None,
                );
                replies_box.append(&bubble);
            }
        }
        if let Some(btn) = imp.collapsed_btn.borrow().as_ref() {
            btn.set_visible(!expanded);
        }
        if let Some(rev) = imp.revealer.borrow().as_ref() {
            rev.set_transition_duration(0);
            rev.set_reveal_child(expanded);
        }
        obj.set_visible(true);
        obj
    }

    fn build_ui(&self) {
        let imp = self.imp();

        let root_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(4)
            .build();
        root_box.set_parent(self);

        // --- Collapsed inline reply strip ---
        let collapsed_inner = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .valign(gtk::Align::Center)
            .build();

        let collapsed_avatars = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(0)
            .valign(gtk::Align::Center)
            .visible(false)
            .build();
        collapsed_avatars.add_css_class("inline-thread-avatars");
        collapsed_inner.append(&collapsed_avatars);

        let collapsed_count = gtk::Label::builder()
            .xalign(0.0)
            .single_line_mode(true)
            .build();
        collapsed_count.add_css_class("inline-thread-count");
        collapsed_inner.append(&collapsed_count);

        let collapsed_preview = gtk::Label::builder()
            .xalign(0.0)
            .single_line_mode(true)
            .ellipsize(pango::EllipsizeMode::End)
            .max_width_chars(38)
            .visible(false)
            .build();
        collapsed_preview.add_css_class("inline-thread-preview");
        collapsed_inner.append(&collapsed_preview);

        let chevron_down = gtk::Image::from_icon_name("pan-down-symbolic");
        chevron_down.set_pixel_size(12);
        chevron_down.add_css_class("inline-thread-chevron");
        collapsed_inner.append(&chevron_down);

        let collapsed_btn = gtk::Button::builder()
            .child(&collapsed_inner)
            .halign(gtk::Align::Start)
            .build();
        collapsed_btn.add_css_class("flat");
        collapsed_btn.add_css_class("inline-thread-collapsed");
        collapsed_btn.connect_clicked(clone!(#[weak(rename_to = obj)] self, move |_| {
            obj.toggle_expanded(true);
        }));
        root_box.append(&collapsed_btn);

        // --- Expanded inline thread spine (inside GtkRevealer) ---
        let spine_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .build();
        spine_box.add_css_class("inline-thread-spine");

        // Spine header bar
        let header_row = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(10)
            .valign(gtk::Align::Center)
            .build();
        header_row.add_css_class("inline-spine-header");

        let toggle_inner = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(6)
            .valign(gtk::Align::Center)
            .build();
        let spine_avatars = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(0)
            .valign(gtk::Align::Center)
            .visible(false)
            .build();
        spine_avatars.add_css_class("inline-thread-avatars");
        toggle_inner.append(&spine_avatars);

        let spine_count = gtk::Label::builder()
            .xalign(0.0)
            .single_line_mode(true)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        spine_count.add_css_class("inline-thread-count");
        toggle_inner.append(&spine_count);

        let chevron_up = gtk::Image::from_icon_name("pan-up-symbolic");
        chevron_up.set_pixel_size(12);
        chevron_up.add_css_class("inline-thread-chevron");
        toggle_inner.append(&chevron_up);

        let collapse_btn = gtk::Button::builder()
            .child(&toggle_inner)
            .halign(gtk::Align::Start)
            .build();
        collapse_btn.add_css_class("flat");
        collapse_btn.add_css_class("inline-spine-toggle");
        collapse_btn.connect_clicked(clone!(#[weak(rename_to = obj)] self, move |_| {
            obj.toggle_expanded(false);
        }));
        header_row.append(&collapse_btn);

        let spine_last_time = gtk::Label::builder()
            .xalign(1.0)
            .hexpand(true)
            .single_line_mode(true)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .visible(false)
            .build();
        spine_last_time.add_css_class("inline-spine-last-time");
        header_row.append(&spine_last_time);
        spine_box.append(&header_row);

        // Replies container
        let replies_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .build();
        replies_box.add_css_class("inline-replies-list");
        spine_box.append(&replies_box);

        // Slim inline quick-reply pill
        let quick_reply_bar = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(6)
            .valign(gtk::Align::Center)
            .build();
        quick_reply_bar.add_css_class("inline-quick-reply");

        // A small minimum: the default (about 150 px) widened every message row
        // with a thread, and so the narrowest the window could go.
        let reply_entry = gtk::Entry::builder()
            .hexpand(true)
            .width_chars(4)
            .placeholder_text(gettext("Reply in this thread…"))
            .has_frame(false)
            .build();
        reply_entry.add_css_class("inline-quick-entry");

        let esc_ctrl = gtk::EventControllerKey::new();
        esc_ctrl.connect_key_pressed(clone!(#[weak(rename_to = obj)] self, #[upgrade_or] glib::Propagation::Proceed,
            move |_, key, _, _| {
                if key == gdk::Key::Escape {
                    obj.set_expanded_state(false, false);
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            }
        ));
        reply_entry.add_controller(esc_ctrl);

        let send_btn = gtk::Button::builder()
            .icon_name("mail-send-symbolic")
            .tooltip_text(gettext("Send Reply"))
            .valign(gtk::Align::Center)
            .build();
        send_btn.add_css_class("inline-quick-send");
        send_btn.add_css_class("circular");

        reply_entry.connect_activate(clone!(#[weak(rename_to = obj)] self, move |_| {
            obj.submit_inline_reply();
        }));
        send_btn.connect_clicked(clone!(#[weak(rename_to = obj)] self, move |_| {
            obj.submit_inline_reply();
        }));

        quick_reply_bar.append(&reply_entry);
        quick_reply_bar.append(&send_btn);
        spine_box.append(&quick_reply_bar);

        let revealer = gtk::Revealer::builder()
            .transition_type(gtk::RevealerTransitionType::SlideDown)
            .transition_duration(200)
            .reveal_child(false)
            .child(&spine_box)
            .build();
        root_box.append(&revealer);

        imp.root_box.replace(Some(root_box));
        imp.collapsed_btn.replace(Some(collapsed_btn));
        imp.collapsed_avatars.replace(Some(collapsed_avatars));
        imp.collapsed_count.replace(Some(collapsed_count));
        imp.collapsed_preview.replace(Some(collapsed_preview));
        imp.revealer.replace(Some(revealer));
        imp.spine_avatars.replace(Some(spine_avatars));
        imp.spine_count.replace(Some(spine_count));
        imp.spine_last_time.replace(Some(spine_last_time));
        imp.replies_box.replace(Some(replies_box));
        imp.reply_entry.replace(Some(reply_entry));
    }

    fn disconnect_handlers(&self) {
        self.disconnect_interaction_handler();
        self.disconnect_history_listener();
    }

    fn disconnect_interaction_handler(&self) {
        if let Some((weak_info, handler_id)) = self.imp().interaction_handler.take() {
            if let Some(info) = weak_info.upgrade() {
                info.disconnect(handler_id);
            }
        }
    }

    fn disconnect_history_listener(&self) {
        if let Some((weak_history, handler_id)) = self.imp().history_handler.take() {
            if let Some(history) = weak_history.upgrade() {
                history.disconnect(handler_id);
            }
        }
    }

    fn connect_history_listener(&self) {
        self.disconnect_history_listener();
        let Some(history) = self
            .ancestor(ui::ChatHistory::static_type())
            .and_downcast::<ui::ChatHistory>()
        else {
            return;
        };
        let handler_id = history.connect_notify_local(
            Some("thread-state-rev"),
            clone!(#[weak(rename_to = obj)] self, move |_, _| {
                obj.sync_from_message();
            }),
        );
        self.imp()
            .history_handler
            .replace(Some((history.downgrade(), handler_id)));
    }

    fn chat_history(&self) -> Option<ui::ChatHistory> {
        self.ancestor(ui::ChatHistory::static_type())
            .and_downcast::<ui::ChatHistory>()
    }

    pub(crate) fn set_message(&self, message: Option<&model::Message>, indent_start: i32, is_outgoing: bool) {
        let imp = self.imp();
        let same_msg = match (imp.message.upgrade(), message) {
            (Some(a), Some(b)) => a.id() == b.id(),
            (None, None) => true,
            _ => false,
        };

        self.set_margin_start(if is_outgoing { 0 } else { indent_start });
        self.set_halign(if is_outgoing {
            gtk::Align::End
        } else {
            gtk::Align::Start
        });

        if !same_msg {
            imp.load_seq.set(imp.load_seq.get().wrapping_add(1));
            self.disconnect_interaction_handler();
            imp.message.set(message);
            imp.active_target.replace(None);
            imp.empty_placeholder.replace(None);
            imp.expanded.set(false);
            imp.drawn.take();
            imp.shown.take();
            if let Some(rev) = imp.revealer.borrow().as_ref() {
                rev.set_reveal_child(false);
            }
            if let Some(replies_box) = imp.replies_box.borrow().as_ref() {
                clear_box(replies_box);
            }
            if let Some(entry) = imp.reply_entry.borrow().as_ref() {
                entry.set_text("");
            }

            if let Some(msg) = message {
                let info = msg.interaction_info();
                let handler_id = info.connect_notify_local(
                    Some("reply-count"),
                    clone!(#[weak(rename_to = obj)] self, move |_, _| {
                        obj.sync_from_message();
                    }),
                );
                imp.interaction_handler
                    .replace(Some((info.downgrade(), handler_id)));
            }
        }

        self.sync_from_message();
    }

    pub(crate) fn expand_and_focus(&self) {
        self.set_expanded_state(true, true);
    }

    fn toggle_expanded(&self, focus_entry: bool) {
        let next = !self.imp().expanded.get();
        self.set_expanded_state(next, focus_entry);
    }

    fn set_expanded_state(&self, expanded: bool, focus_entry: bool) {
        let imp = self.imp();
        let Some(msg) = imp.message.upgrade() else {
            return;
        };
        if expanded {
            self.ensure_ui();
        }
        // Comes back as `sync_from_message`, which loads the replies.
        if let Some(history) = self.chat_history() {
            history.set_thread_expanded(msg.id(), expanded);
        }
        imp.expanded.set(expanded);
        if let Some(btn) = imp.collapsed_btn.borrow().as_ref() {
            btn.set_visible(!expanded);
        }
        if let Some(rev) = imp.revealer.borrow().as_ref() {
            rev.set_reveal_child(expanded);
        }
        if expanded {
            self.set_visible(true);
            if focus_entry {
                if let Some(entry) = imp.reply_entry.borrow().clone() {
                    glib::idle_add_local_once(move || {
                        entry.grab_focus();
                    });
                }
            }
        } else {
            self.sync_from_message();
        }
    }

    fn sync_from_message(&self) {
        let imp = self.imp();
        let Some(msg) = imp.message.upgrade() else {
            self.set_visible(false);
            return;
        };
        if msg.sending_state().is_some() {
            self.set_visible(false);
            return;
        }

        let chat = msg.chat_();
        let is_channel = matches!(
            chat.chat_type(),
            model::ChatType::Supergroup(ref sg) if sg.is_channel()
        );
        imp.is_channel.set(is_channel);

        let info = msg.interaction_info();
        let server_count = info.reply_count();
        let history = self.chat_history();
        let local_summary = history
            .as_ref()
            .and_then(|h| h.local_reply_summary_for(msg.id()));
        let local_count = local_summary.as_ref().map_or(0, |s| s.ids.len() as u32);
        let count = server_count.max(local_count);

        let should_be_expanded = history
            .as_ref()
            .is_some_and(|h| h.is_thread_expanded(msg.id()));

        // Who replied and the newest reply: Telegram's answer is better for the first, a loaded
        // message for the second.
        let session = chat.session_();
        let mut repliers: Vec<model::MessageSender> = info
            .recent_replier_ids()
            .iter()
            .take(3)
            .map(|sender| model::MessageSender::new(&session, sender))
            .collect();
        if repliers.is_empty() {
            repliers = local_summary.as_ref().map(|s| s.repliers.clone()).unwrap_or_default();
        }
        let repliers: Vec<glib::Object> = repliers
            .into_iter()
            .map(|sender| match sender {
                model::MessageSender::User(user) => user.upcast(),
                model::MessageSender::Chat(chat) => chat.upcast(),
            })
            .collect();
        let last_reply_id = info.last_reply_message_id();
        let newest = match &local_summary {
            Some(s) => Some((s.latest_preview.clone(), s.latest_date)),
            None => chat
                .message(last_reply_id)
                .map(|m| (strings::message_content(&m), m.date())),
        };

        // Every reply anywhere in the chat gets here. Only a change to this thread has work to do.
        let drawn = Some(Drawn {
            expanded: should_be_expanded,
            server: (server_count, last_reply_id),
            loaded_ids: local_summary.map(|s| s.ids).unwrap_or_default(),
            newest: newest.clone(),
            repliers: repliers.clone(),
        });
        if *imp.drawn.borrow() == drawn {
            return;
        }
        imp.drawn.replace(drawn);

        let show = should_be_expanded
            || count > 0
            || (is_channel && msg.can_get_message_thread());
        if show {
            self.ensure_ui();
        }
        self.set_visible(show);
        if !show {
            return;
        }

        if let Some(entry) = imp.reply_entry.borrow().as_ref() {
            entry.set_placeholder_text(Some(&if is_channel {
                gettext("Leave a comment…")
            } else {
                gettext("Reply in this thread…")
            }));
        }

        imp.displayed_count.set(count);
        let count_text = format_thread_count_label(count, is_channel);
        if let Some(lbl) = imp.collapsed_count.borrow().as_ref() {
            lbl.set_label(&count_text);
        }
        if let Some(lbl) = imp.spine_count.borrow().as_ref() {
            lbl.set_label(&format!("{count_text} · {}", gettext("Hide thread")));
        }

        for avatars in [&imp.collapsed_avatars, &imp.spine_avatars] {
            if let Some(b) = avatars.borrow().as_ref() {
                populate_model_avatars(b, &repliers);
            }
        }

        if let Some((text, date)) = newest {
            self.show_newest_reply(&text, date);
        } else if let Some(lbl) = imp.collapsed_preview.borrow().as_ref() {
            lbl.set_visible(false);
        }

        imp.expanded.set(should_be_expanded);
        if let Some(btn) = imp.collapsed_btn.borrow().as_ref() {
            btn.set_visible(!should_be_expanded);
        }
        if let Some(rev) = imp.revealer.borrow().as_ref() {
            rev.set_reveal_child(should_be_expanded);
        }
        if should_be_expanded {
            self.load_thread_replies(&msg);
        }
    }

    fn show_newest_reply(&self, text: &str, date: i32) {
        let imp = self.imp();
        if let Some(lbl) = imp.collapsed_preview.borrow().as_ref() {
            let snippet = format_reply_snippet(text);
            lbl.set_label(&snippet);
            lbl.set_visible(!snippet.is_empty());
        }
        if let Some(lbl) = imp.spine_last_time.borrow().as_ref() {
            let time = format_short_time(date);
            lbl.set_label(&gettext_f("Last reply {time}", &[("time", &time)]));
            lbl.set_visible(!time.is_empty());
        }
    }

    /// The loaded messages that answer `root_message_id`, directly or through other replies.
    fn local_replies(&self, root_message_id: i64) -> Vec<model::Message> {
        self.chat_history()
            .map(|h| h.local_reply_chain_for(root_message_id))
            .unwrap_or_default()
    }

    fn load_thread_replies(&self, root_msg: &model::Message) {
        let imp = self.imp();
        let seq = imp.load_seq.get().wrapping_add(1);
        imp.load_seq.set(seq);

        let chat = root_msg.chat_();
        let chat_id = chat.id();
        let root_message_id = root_msg.id();
        let session = chat.session_();
        let client_id = session.client_().id();
        let is_channel = imp.is_channel.get();

        // Draw at once what is known here: the replies on show and the loaded ones. The comments
        // on a channel post are in another chat, and stay as they are until the answer comes.
        let comments_on_show = imp
            .active_target
            .borrow()
            .as_ref()
            .is_some_and(|target| target.thread_chat_id != chat_id);
        if !comments_on_show {
            let mut known = imp.shown.borrow().clone();
            // One of our own that was on its way may have been sent, under another id, and any
            // may have been deleted.
            known.retain(|m| m.sending_state().is_none() && chat.message(m.id()).is_some());
            add_missing(&mut known, self.local_replies(root_message_id));
            if !known.is_empty() || !imp.shown.borrow().is_empty() {
                self.render_replies(&known, chat_id, chat_id, root_message_id, is_channel);
            } else if let Some(replies_box) = imp.replies_box.borrow().as_ref() {
                if replies_box.first_child().is_none() {
                    let loading = gtk::Label::builder()
                        .label(gettext("Loading replies…"))
                        .xalign(0.0)
                        .build();
                    loading.add_css_class("inline-thread-empty");
                    replies_box.append(&loading);
                }
            }
        }

        utils::spawn(clone!(#[weak(rename_to = obj)] self, #[weak(rename_to = _chat)] chat, #[weak] session, async move {
            let (has_server_thread, thread_chat_id, thread_id) =
                match tdlib::functions::get_message_thread(chat_id, root_message_id, client_id)
                    .await
                {
                    Ok(tdlib::enums::MessageThreadInfo::MessageThreadInfo(info)) => {
                        (true, info.chat_id, info.message_thread_id)
                    }
                    // No answer this time: the thread stays what it is known to be.
                    Err(_) if obj.imp().active_target.borrow().is_some() => return,
                    Err(_) => (false, chat_id, root_message_id),
                };

            if obj.imp().load_seq.get() != seq {
                return;
            }

            obj.imp().active_target.replace(Some(ThreadTarget {
                has_server_thread,
                thread_chat_id,
                thread_id,
                root_message_id,
            }));

            let thread_chat = model::chat_or_placeholder(&session, thread_chat_id);
            let mut replies: Vec<model::Message> = if has_server_thread {
                match tdlib::functions::get_message_thread_history(
                    thread_chat_id,
                    thread_id,
                    0,
                    0,
                    30,
                    client_id,
                )
                .await
                {
                    Ok(tdlib::enums::Messages::Messages(data)) => data
                        .messages
                        .into_iter()
                        .flatten()
                        .map(|m| thread_chat.upsert_td_message(m))
                        .collect(),
                    // No answer: what is on show stays.
                    Err(_) => obj.imp().shown.borrow().clone(),
                }
            } else {
                vec![]
            };
            // Telegram does not know a reply that is still on its way out.
            add_missing(
                &mut replies,
                if thread_chat_id == chat_id {
                    obj.local_replies(root_message_id)
                } else {
                    vec![]
                },
            );

            // The server thread is this message's own only for a channel post (its
            // comments) or a message that starts the thread. A message inside a forum topic
            // or inside another message's thread belongs to that topic or thread, whose
            // history is everything posted there before and around it: show only the
            // messages that answer this one, directly or through other replies.
            if thread_chat_id == chat_id && thread_id != root_message_id {
                replies =
                    replies_to_resolving_ancestors(root_message_id, chat_id, client_id, replies)
                        .await;
            }

            if obj.imp().load_seq.get() != seq {
                return;
            }

            obj.render_replies(&replies, chat_id, thread_chat_id, root_message_id, is_channel);
        }));
    }

    fn render_replies(
        &self,
        messages: &[model::Message],
        chat_id: i64,
        thread_chat_id: i64,
        root_message_id: i64,
        is_channel: bool,
    ) {
        let imp = self.imp();
        let Some(replies_box) = imp.replies_box.borrow().clone() else {
            return;
        };
        clear_box(&replies_box);
        imp.empty_placeholder.replace(None);
        imp.shown.replace(messages.to_vec());

        let thread_id = imp
            .active_target
            .borrow()
            .as_ref()
            .map_or(root_message_id, |t| t.thread_id);

        let visible_replies: Vec<&model::Message> = messages
            .iter()
            .filter(|m| {
                m.id() != root_message_id
                    && !(m.id() == thread_id && thread_chat_id != chat_id)
            })
            .collect();

        if visible_replies.is_empty() {
            let empty = gtk::Label::builder()
                .label(if is_channel {
                    gettext("No comments yet — write the first one below")
                } else {
                    gettext("No replies yet — write one below")
                })
                .xalign(0.0)
                .build();
            empty.add_css_class("inline-thread-empty");
            replies_box.append(&empty);
            imp.empty_placeholder.replace(Some(empty));
            return;
        }

        let count = (visible_replies.len() as u32).max(imp.displayed_count.get());
        imp.displayed_count.set(count);
        let count_text = format_thread_count_label(count, is_channel);
        if let Some(lbl) = imp.collapsed_count.borrow().as_ref() {
            lbl.set_label(&count_text);
        }
        if let Some(lbl) = imp.spine_count.borrow().as_ref() {
            lbl.set_label(&format!("{count_text} · {}", gettext("Hide thread")));
        }

        if let Some(last) = visible_replies.last() {
            self.show_newest_reply(&strings::message_content(last), last.date());
        }

        for reply in visible_replies {
            let sender = reply.sender();
            let sender_name = if reply.is_outgoing() {
                gettext("You")
            } else {
                strings::message_sender(&sender, true)
            };
            let color_key = match &sender {
                model::MessageSender::User(u) => u.id() as u64,
                model::MessageSender::Chat(c) => c.id() as u64,
            };
            let body = strings::message_content(reply);
            let time_text = format_sub_bubble_time(reply.date(), reply.is_outgoing());
            let jump_id = (thread_chat_id == chat_id).then_some(reply.id());
            let sub = build_sub_bubble_widget(
                &sender_name,
                color_key,
                &body,
                &time_text,
                reply.is_outgoing(),
                jump_id.map(|id| {
                    let weak_self = self.downgrade();
                    Box::new(move || {
                        if let Some(obj) = weak_self.upgrade() {
                            if let Some(history) = obj.chat_history() {
                                history.scroll_to_message(id);
                            }
                        }
                    }) as Box<dyn Fn()>
                }),
            );
            replies_box.append(&sub);
        }
    }

    fn submit_inline_reply(&self) {
        let imp = self.imp();
        let Some(entry) = imp.reply_entry.borrow().clone() else {
            return;
        };
        let text = entry.text().trim().to_string();
        if text.is_empty() {
            return;
        }
        let Some(root_msg) = imp.message.upgrade() else {
            return;
        };
        let chat = root_msg.chat_();
        let client_id = chat.session_().client_().id();
        let loaded = imp.active_target.borrow().clone();
        let Some(target) = reply_target(loaded, imp.is_channel.get(), chat.id(), root_msg.id()) else {
            utils::show_toast(
                self,
                gettext("Nothing was sent: the comments of this post have not loaded"),
            );
            self.load_thread_replies(&root_msg);
            return;
        };

        entry.set_text("");

        let content = tdlib::enums::InputMessageContent::InputMessageText(
            tdlib::types::InputMessageText {
                text: tdlib::types::FormattedText {
                    text: text.clone(),
                    entities: vec![],
                },
                link_preview_options: crate::secret_chat::link_preview_options(&chat),
                clear_draft: false,
            },
        );
        let (topic_id, reply_target_id) = if target.has_server_thread {
            (
                utils::message_thread(target.thread_id),
                if target.thread_chat_id == chat.id() {
                    target.root_message_id
                } else {
                    target.thread_id
                },
            )
        } else {
            (None, target.root_message_id)
        };
        let reply_to = utils::reply_to_message(reply_target_id);
        let seq = imp.load_seq.get();

        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            match tdlib::functions::send_message(
                target.thread_chat_id,
                topic_id,
                reply_to,
                None,
                content,
                client_id,
            )
            .await
            {
                Ok(_) => {
                    if obj.imp().load_seq.get() != seq {
                        return;
                    }
                    let imp = obj.imp();
                    if let Some(empty) = imp.empty_placeholder.take() {
                        if let Some(box_) = imp.replies_box.borrow().as_ref() {
                            box_.remove(&empty);
                        }
                    }
                    if let Some(box_) = imp.replies_box.borrow().as_ref() {
                        let sub = build_sub_bubble_widget(
                            &gettext("You"),
                            0,
                            &text,
                            &gettext("just now ✓"),
                            true,
                            None,
                        );
                        box_.append(&sub);
                    }
                    let next_count = imp.displayed_count.get() + 1;
                    imp.displayed_count.set(next_count);
                    let count_text =
                        format_thread_count_label(next_count, imp.is_channel.get());
                    if let Some(lbl) = imp.collapsed_count.borrow().as_ref() {
                        lbl.set_label(&count_text);
                    }
                    if let Some(lbl) = imp.spine_count.borrow().as_ref() {
                        lbl.set_label(&format!("{count_text} · {}", gettext("Hide thread")));
                    }
                    if let Some(lbl) = imp.collapsed_preview.borrow().as_ref() {
                        let snippet = format_reply_snippet(&text);
                        lbl.set_label(&snippet);
                        lbl.set_visible(!snippet.is_empty());
                    }
                }
                Err(e) => {
                    log::warn!("Inline thread reply failed: {e:?}");
                    if let Some(entry) = obj.imp().reply_entry.borrow().as_ref() {
                        if entry.text().is_empty() {
                            entry.set_text(&text);
                            entry.set_position(-1);
                        }
                    }
                    utils::show_toast(
                        &obj,
                        gettext_f("Could not send reply: {error}", &[("error", &e.message)]),
                    );
                }
            }
        }));
    }
}

fn clear_box(box_: &gtk::Box) {
    while let Some(child) = box_.first_child() {
        box_.remove(&child);
    }
}

fn populate_model_avatars(box_: &gtk::Box, items: &[glib::Object]) {
    clear_box(box_);
    for (idx, item) in items.iter().take(3).enumerate() {
        let av = ui::Avatar::new();
        av.set_size(MINI_AVATAR_SIZE);
        av.set_item(Some(item.clone()));
        av.add_css_class("inline-thread-mini-avatar");
        if idx > 0 {
            av.add_css_class("stacked");
        }
        box_.append(&av);
    }
    box_.set_visible(!items.is_empty());
}

#[cfg(feature = "qa")]
fn populate_qa_avatars(box_: &gtk::Box, names: &[&str]) {
    clear_box(box_);
    for (idx, name) in names.iter().take(3).enumerate() {
        let av = ui::Avatar::new();
        av.set_size(MINI_AVATAR_SIZE);
        av.set_custom_text(Some(name));
        av.add_css_class("inline-thread-mini-avatar");
        if idx > 0 {
            av.add_css_class("stacked");
        }
        box_.append(&av);
    }
    box_.set_visible(!names.is_empty());
}

fn build_sub_bubble_widget(
    sender_name: &str,
    color_key: u64,
    body: &str,
    time_text: &str,
    is_outgoing: bool,
    on_click: Option<Box<dyn Fn()>>,
) -> gtk::Box {
    let bubble = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(2)
        .halign(gtk::Align::Start)
        .build();
    bubble.add_css_class("inline-sub-bubble");
    if is_outgoing {
        bubble.add_css_class("outgoing");
    }

    let head = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(12)
        .build();
    let sender_lbl = gtk::Label::builder()
        .label(sender_name)
        .xalign(0.0)
        .hexpand(true)
        .single_line_mode(true)
        .ellipsize(pango::EllipsizeMode::End)
        .build();
    sender_lbl.add_css_class("inline-sub-sender");
    if !is_outgoing {
        sender_lbl.add_css_class(sender_color_class(color_key));
    }
    head.append(&sender_lbl);

    if !time_text.is_empty() {
        let time_lbl = gtk::Label::builder()
            .label(time_text)
            .xalign(1.0)
            .single_line_mode(true)
            .build();
        time_lbl.add_css_class("inline-sub-time");
        time_lbl.add_css_class("numeric");
        head.append(&time_lbl);
    }
    bubble.append(&head);

    let body_lbl = gtk::Label::builder()
        .label(body)
        .xalign(0.0)
        .wrap(true)
        .wrap_mode(pango::WrapMode::WordChar)
        .max_width_chars(52)
        .build();
    body_lbl.add_css_class("inline-sub-body");
    bubble.append(&body_lbl);

    if let Some(cb) = on_click {
        bubble.add_css_class("clickable");
        let click = gtk::GestureClick::builder().button(1).build();
        click.connect_released(move |gesture, n_press, _, _| {
            if n_press == 1 {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                cb();
            }
        });
        bubble.add_controller(click);
    }

    bubble
}

/// Adds the ones of `loaded` that `replies` lacks, and sorts them all oldest first.
fn add_missing(replies: &mut Vec<model::Message>, loaded: Vec<model::Message>) {
    for reply in loaded {
        if !replies.iter().any(|m| m.id() == reply.id()) {
            replies.push(reply);
        }
    }
    replies.sort_unstable_by_key(model::Message::id);
}

/// The id of the message `message` replies to in the same chat, if any.
fn replied_message_id(message: &model::Message, chat_id: i64) -> Option<i64> {
    message.reply_to().and_then(|r| match r.0 {
        tdlib::enums::MessageReplyTo::Message(ref m) if m.chat_id == chat_id && m.message_id != 0 => {
            Some(m.message_id)
        }
        _ => None,
    })
}

/// At most this many ancestors are fetched to tell whether thread messages answer a message.
const MAX_ANCESTOR_FETCHES: usize = 40;

/// Splits `candidates` by whether their reply chain reaches `root`, using `parents` (a known
/// message's id → the id it replies to in the same chat). Returns the ids that answer `root`
/// and the unknown ancestors that must be fetched to decide the rest. A reply is always newer
/// (a larger id) than what it answers, so a chain that passes below `root` cannot reach it and
/// needs nothing fetched.
fn classify_replies(
    root: i64,
    candidates: &[i64],
    parents: &HashMap<i64, Option<i64>>,
) -> (HashSet<i64>, HashSet<i64>) {
    let mut accepted = HashSet::new();
    let mut missing = HashSet::new();
    for &id in candidates {
        let mut current = id;
        // Bounded walk: ids strictly decrease along a chain.
        for _ in 0..=candidates.len() + MAX_ANCESTOR_FETCHES {
            match parents.get(&current) {
                None => {
                    missing.insert(current);
                    break;
                }
                Some(None) => break,
                Some(Some(parent)) if *parent == root => {
                    accepted.insert(id);
                    break;
                }
                Some(Some(parent)) if *parent < root || *parent >= current => break,
                Some(Some(parent)) => current = *parent,
            }
        }
    }
    (accepted, missing)
}

/// The id a TDLib message replies to in the same chat, if any.
fn td_replied_message_id(message: &tdlib::types::Message, chat_id: i64) -> Option<i64> {
    match &message.reply_to {
        Some(tdlib::enums::MessageReplyTo::Message(m)) if m.chat_id == chat_id && m.message_id != 0 => {
            Some(m.message_id)
        }
        _ => None,
    }
}

/// The messages that answer `root`, oldest first. Intermediate replies that are not among
/// `messages` (older than the fetched page) are looked up, so a nested reply is never dropped
/// only because the reply it answers was not loaded.
async fn replies_to_resolving_ancestors(
    root: i64,
    chat_id: i64,
    client_id: i32,
    messages: Vec<model::Message>,
) -> Vec<model::Message> {
    let ids: Vec<i64> = messages.iter().map(model::Message::id).collect();
    let mut parents: HashMap<i64, Option<i64>> = messages
        .iter()
        .map(|m| (m.id(), replied_message_id(m, chat_id)))
        .collect();
    let mut fetched = 0;
    loop {
        let (_, missing) = classify_replies(root, &ids, &parents);
        if missing.is_empty() || fetched >= MAX_ANCESTOR_FETCHES {
            break;
        }
        for id in missing {
            if fetched >= MAX_ANCESTOR_FETCHES {
                break;
            }
            fetched += 1;
            // A message that cannot be read (deleted) ends its chain.
            let parent = match tdlib::functions::get_message(chat_id, id, client_id).await {
                Ok(tdlib::enums::Message::Message(m)) => td_replied_message_id(&m, chat_id),
                Err(_) => None,
            };
            parents.insert(id, parent);
        }
    }
    let (keep, _) = classify_replies(root, &ids, &parents);
    let mut replies: Vec<model::Message> =
        messages.into_iter().filter(|m| keep.contains(&m.id())).collect();
    replies.sort_unstable_by_key(model::Message::id);
    replies
}

#[cfg(test)]
mod tests {

    #[test]
    fn replies_to_a_message_inside_a_topic_are_only_its_answers() {
        // A topic: 10 is the expanded message; 11 answers it, 12 answers 11, 13 answers an
        // older message, 14 answers 13, 9 came before it all.
        let parents: HashMap<i64, Option<i64>> = [
            (9, None),
            (11, Some(10)),
            (12, Some(11)),
            (13, Some(5)),
            (14, Some(13)),
            (15, Some(12)),
        ]
        .into_iter()
        .collect();
        let ids = [9, 11, 12, 13, 14, 15];
        let (accepted, missing) = classify_replies(10, &ids, &parents);
        let mut accepted: Vec<i64> = accepted.into_iter().collect();
        accepted.sort_unstable();
        assert_eq!(accepted, vec![11, 12, 15]);
        // 13's chain passes below the root: nothing to fetch for it.
        assert!(missing.is_empty());
    }

    #[test]
    fn a_nested_reply_whose_parent_is_not_loaded_asks_for_that_parent() {
        // root 10 → 20 (not loaded) → 30 (fetched): 20 must be looked up, not 30 dropped.
        let mut parents: HashMap<i64, Option<i64>> = [(30, Some(20))].into_iter().collect();
        let (accepted, missing) = classify_replies(10, &[30], &parents);
        assert!(accepted.is_empty());
        assert_eq!(missing.into_iter().collect::<Vec<_>>(), vec![20]);
        parents.insert(20, Some(10));
        let (accepted, missing) = classify_replies(10, &[30], &parents);
        assert_eq!(accepted.into_iter().collect::<Vec<_>>(), vec![30]);
        assert!(missing.is_empty());
    }
    use super::*;

    #[test]
    fn a_comment_never_becomes_a_post_of_the_channel() {
        let (channel, comments, post) = (-1001, -1002, 77);
        let thread = |has_server_thread, thread_chat_id| ThreadTarget {
            has_server_thread,
            thread_chat_id,
            thread_id: 5,
            root_message_id: post,
        };
        let goes_to = |loaded, is_channel| {
            reply_target(loaded, is_channel, channel, post).map(|target| target.thread_chat_id)
        };
        assert_eq!(goes_to(None, true), None);
        assert_eq!(goes_to(Some(thread(false, channel)), true), None);
        assert_eq!(goes_to(Some(thread(true, comments)), true), Some(comments));
        // In a group the chat of the message is the place for a reply to it.
        assert_eq!(goes_to(None, false), Some(channel));
        assert_eq!(goes_to(Some(thread(false, channel)), false), Some(channel));
    }

    #[test]
    fn thread_count_labels_handle_singular_plural_and_empty() {
        assert_eq!(format_thread_count_label(0, false), "Reply in thread");
        assert_eq!(format_thread_count_label(0, true), "Leave a comment");
        assert_eq!(format_thread_count_label(1, false), "1 reply");
        assert_eq!(format_thread_count_label(3, false), "3 replies");
        assert_eq!(format_thread_count_label(1, true), "1 comment");
        assert_eq!(format_thread_count_label(5, true), "5 comments");
    }

    #[test]
    fn reply_snippet_normalizes_whitespace_and_truncates() {
        assert_eq!(format_reply_snippet("   \n\t "), "");
        assert_eq!(
            format_reply_snippet("Line 1\n  Line 2"),
            "“Line 1 Line 2”"
        );
        let long = "a".repeat(120);
        let formatted = format_reply_snippet(&long);
        assert!(formatted.starts_with('“') && formatted.ends_with('”'));
        assert!(formatted.chars().count() < 80);
    }
}
