use std::cell::Cell;
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::sync::OnceLock;

use adw::prelude::*;
use gettextrs::gettext;
use glib::clone;
use gtk::gio;
use gtk::glib;
use gtk::pango;
use gtk::subclass::prelude::*;
use gtk::CompositeTemplate;

use crate::i18n::gettext_f;
use crate::i18n::ngettext_f;
use crate::model;
use crate::strings;
use crate::ui;
use crate::ui::MessageBaseExt;
use crate::utils;

mod imp {
    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/norvitech/apsis-messenger/ui/session/content/message_row/poll.ui")]
    pub(crate) struct MessagePoll {
        pub(super) handler_id: RefCell<Option<glib::SignalHandlerId>>,
        pub(super) message: glib::WeakRef<model::Message>,
        pub(super) selected_options: RefCell<BTreeSet<i32>>,
        pub(super) submitting: Cell<bool>,
        pub(super) submit_seq: Cell<u64>,
        pub(super) stop_button: RefCell<Option<gtk::Button>>,
        pub(super) voters_button: RefCell<Option<gtk::Button>>,
        #[template_child]
        pub(super) message_bubble: TemplateChild<ui::MessageBubble>,
        #[template_child]
        pub(super) question_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub(super) subtitle_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub(super) options_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub(super) vote_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) explanation_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub(super) total_votes_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub(super) retract_button: TemplateChild<gtk::Button>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for MessagePoll {
        const NAME: &'static str = "ApsisMessagePoll";
        type Type = super::MessagePoll;
        type ParentType = ui::MessageBase;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for MessagePoll {
        fn properties() -> &'static [glib::ParamSpec] {
            static PROPERTIES: OnceLock<Vec<glib::ParamSpec>> = OnceLock::new();
            PROPERTIES.get_or_init(|| {
                vec![glib::ParamSpecObject::builder::<model::Message>("message")
                    .explicit_notify()
                    .build()]
            })
        }

        fn set_property(&self, _id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
            let obj = self.obj();
            match pspec.name() {
                "message" => obj.set_message(value.get().unwrap()),
                _ => unimplemented!(),
            }
        }

        fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            match pspec.name() {
                "message" => self.message.upgrade().to_value(),
                _ => unimplemented!(),
            }
        }

        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();

            // The explanation is the poll author's formatted text: its links go through the
            // app's checks, never GTK's default handler.
            self.explanation_label.connect_activate_link(clone!(#[weak] obj, #[upgrade_or] glib::Propagation::Stop, move |_, uri| {
                utils::open_external_uri(&obj, uri);
                glib::Propagation::Stop
            }));

            self.vote_button
                .connect_clicked(clone!(#[weak] obj, move |_| {
                    let chosen: Vec<i32> =
                        obj.imp().selected_options.borrow().iter().copied().collect();
                    if !chosen.is_empty() {
                        obj.submit_vote(chosen);
                    }
                }));

            self.retract_button
                .connect_clicked(clone!(#[weak] obj, move |_| {
                    obj.submit_vote(Vec::new());
                }));

            let stop_button = gtk::Button::with_label(&gettext("_Stop Poll"));
            stop_button.set_use_underline(true);
            stop_button.add_css_class("destructive-action");
            stop_button.set_halign(gtk::Align::Start);
            stop_button.set_visible(false);
            stop_button.set_tooltip_text(Some(&gettext(
                "Close this poll so no more votes can be cast",
            )));
            stop_button.connect_clicked(clone!(#[weak] obj, move |_| {
                obj.show_stop_poll_dialog();
            }));
            if let Some(prefix_box) = self
                .options_box
                .parent()
                .and_downcast::<gtk::Box>()
            {
                prefix_box.append(&stop_button);
            }
            self.stop_button.replace(Some(stop_button));

            let voters_content = adw::ButtonContent::builder()
                .icon_name("system-users-symbolic")
                .label(gettext("View Voters…"))
                .build();
            let voters_button = gtk::Button::builder().child(&voters_content).build();
            voters_button.add_css_class("flat");
            voters_button.add_css_class("pill");
            voters_button.set_halign(gtk::Align::Start);
            voters_button.set_visible(false);
            voters_button.set_tooltip_text(Some(&gettext(
                "See who voted for each option",
            )));
            voters_button.connect_clicked(clone!(#[weak] obj, move |_| {
                obj.show_poll_voters_window();
            }));
            if let Some(prefix_box) = self
                .options_box
                .parent()
                .and_downcast::<gtk::Box>()
            {
                prefix_box.append(&voters_button);
            }
            self.voters_button.replace(Some(voters_button));
        }

        fn dispose(&self) {
            self.submit_seq.set(self.submit_seq.get().wrapping_add(1));
            if let Some(old_message) = self.message.upgrade() {
                if let Some(handler_id) = self.handler_id.take() {
                    old_message.disconnect(handler_id);
                }
            }
        }
    }

    impl WidgetImpl for MessagePoll {}
    impl ui::MessageBaseImpl for MessagePoll {}
}

glib::wrapper! {
    pub(crate) struct MessagePoll(ObjectSubclass<imp::MessagePoll>)
        @extends gtk::Widget, ui::MessageBase;
}

impl ui::MessageBaseExt for MessagePoll {
    type Message = model::Message;

    fn set_message(&self, message: &Self::Message) {
        let imp = self.imp();

        let old_message = imp.message.upgrade();
        if old_message.as_ref() == Some(message) {
            return;
        }

        imp.submit_seq.set(imp.submit_seq.get().wrapping_add(1));
        imp.submitting.set(false);
        imp.selected_options.borrow_mut().clear();

        if let Some(old_message) = old_message {
            if let Some(handler_id) = imp.handler_id.take() {
                old_message.disconnect(handler_id);
            }
        }

        imp.message.set(Some(message));
        imp.message_bubble.update_from_message(message, false);
        imp.message_bubble.set_label(String::new());

        let handler_id =
            message.connect_content_notify(clone!(#[weak(rename_to = obj)] self, move |message| {
                obj.imp().submitting.set(false);
                obj.update_poll(message);
            }));
        imp.handler_id.replace(Some(handler_id));

        self.update_poll(message);
        self.notify("message");
    }
}

impl MessagePoll {
    fn clear_options(&self) {
        let box_ = &*self.imp().options_box;
        while let Some(child) = box_.first_child() {
            box_.remove(&child);
        }
    }

    fn update_poll(&self, message: &model::Message) {
        let tdlib::enums::MessageContent::MessagePoll(data) = message.content().0 else {
            return;
        };
        let poll = data.poll;
        let imp = self.imp();

        self.clear_options();

        imp.question_label.set_label(&poll.question.text);

        // A quiz may have several correct options (and then allow several answers) now.
        let is_multiple = poll.allows_multiple_answers;
        let (is_quiz, correct_option_ids, explanation) = match &poll.r#type {
            tdlib::enums::PollType::Regular => (false, Vec::new(), None),
            tdlib::enums::PollType::Quiz(quiz) => (
                true,
                quiz.correct_option_ids.clone(),
                (!quiz.explanation.text.trim().is_empty()).then(|| quiz.explanation.clone()),
            ),
        };
        let is_correct = |idx: usize| correct_option_ids.contains(&(idx as i32));

        let mut kind = match (poll.is_anonymous, is_quiz) {
            (true, false) => gettext("Anonymous Poll"),
            (false, false) => gettext("Poll"),
            (true, true) => gettext("Anonymous Quiz"),
            (false, true) => gettext("Quiz"),
        };
        if poll.is_closed {
            kind.push_str(&format!(" · {}", gettext("Closed")));
        }
        if let Some(timer) = poll_timer_text(poll.open_period, poll.close_date, poll.is_closed) {
            kind.push_str(&format!(" · {timer}"));
        }
        imp.subtitle_label.set_label(&kind);

        let has_voted = poll
            .options
            .iter()
            .any(|opt| opt.is_chosen || opt.is_being_chosen);
        let show_results = poll.is_closed || has_voted;
        let busy = imp.submitting.get();

        if show_results {
            imp.selected_options.borrow_mut().clear();
            imp.vote_button.set_visible(false);

            for (idx, opt) in poll.options.iter().enumerate() {
                let row = gtk::Box::new(gtk::Orientation::Vertical, 4);
                row.add_css_class("poll-result-row");

                let header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                let mark = if is_quiz && is_correct(idx) {
                    "✓ "
                } else if is_quiz && opt.is_chosen && !correct_option_ids.is_empty() {
                    "✗ "
                } else if opt.is_chosen {
                    "✓ "
                } else {
                    ""
                };

                let text_lbl = gtk::Label::new(Some(&format!("{mark}{}", opt.text.text)));
                text_lbl.set_hexpand(true);
                text_lbl.set_xalign(0.0);
                text_lbl.set_wrap(true);
                text_lbl.set_wrap_mode(pango::WrapMode::WordChar);
                if opt.is_chosen {
                    text_lbl.add_css_class("heading");
                }

                let pct_lbl =
                    gtk::Label::new(Some(&format!("{}% ({})", opt.vote_percentage, opt.voter_count)));
                pct_lbl.set_valign(gtk::Align::Start);
                pct_lbl.add_css_class("caption");
                pct_lbl.add_css_class("dim-label");
                pct_lbl.add_css_class("numeric");

                header.append(&text_lbl);
                header.append(&pct_lbl);

                let bar = gtk::ProgressBar::new();
                bar.set_fraction((opt.vote_percentage.clamp(0, 100) as f64) / 100.0);
                if is_quiz && !correct_option_ids.is_empty() {
                    if is_correct(idx) {
                        bar.add_css_class("poll-correct");
                    } else if opt.is_chosen {
                        bar.add_css_class("poll-wrong");
                    }
                } else if opt.is_chosen {
                    bar.add_css_class("poll-chosen");
                }

                row.append(&header);
                row.append(&bar);
                imp.options_box.append(&row);
            }

            if let Some(expl) = explanation {
                imp.explanation_label.set_label(&format!(
                    "💡 {}",
                    utils::parse_formatted_text(expl)
                ));
                imp.explanation_label.set_visible(true);
            } else {
                imp.explanation_label.set_label("");
                imp.explanation_label.set_visible(false);
            }
        } else {
            imp.explanation_label.set_label("");
            imp.explanation_label.set_visible(false);

            let option_count = poll.options.len() as i32;
            imp.selected_options
                .borrow_mut()
                .retain(|&idx| idx >= 0 && idx < option_count);

            if is_multiple {
                for (idx, opt) in poll.options.iter().enumerate() {
                    let option_idx = idx as i32;
                    let check = gtk::CheckButton::new();
                    check.set_sensitive(!busy);
                    check.set_active(imp.selected_options.borrow().contains(&option_idx));
                    check.add_css_class("poll-option-check");

                    let lbl = gtk::Label::new(Some(&opt.text.text));
                    lbl.set_wrap(true);
                    lbl.set_wrap_mode(pango::WrapMode::WordChar);
                    lbl.set_xalign(0.0);
                    check.set_child(Some(&lbl));

                    check.connect_toggled(clone!(#[weak(rename_to = obj)] self, move |btn| {
                        let imp = obj.imp();
                        {
                            let mut set = imp.selected_options.borrow_mut();
                            if btn.is_active() {
                                set.insert(option_idx);
                            } else {
                                set.remove(&option_idx);
                            }
                        }
                        imp.vote_button
                            .set_sensitive(!imp.submitting.get() && !imp.selected_options.borrow().is_empty());
                    }));

                    imp.options_box.append(&check);
                }
                imp.vote_button.set_visible(true);
                imp.vote_button
                    .set_sensitive(!busy && !imp.selected_options.borrow().is_empty());
            } else {
                imp.vote_button.set_visible(false);
                for (idx, opt) in poll.options.iter().enumerate() {
                    let option_idx = idx as i32;
                    let btn = gtk::Button::new();
                    btn.set_sensitive(!busy);
                    btn.add_css_class("poll-option-button");

                    let lbl = gtk::Label::new(Some(&opt.text.text));
                    lbl.set_wrap(true);
                    lbl.set_wrap_mode(pango::WrapMode::WordChar);
                    lbl.set_xalign(0.0);
                    lbl.set_hexpand(true);
                    btn.set_child(Some(&lbl));

                    btn.connect_clicked(clone!(#[weak(rename_to = obj)] self, move |_| {
                        obj.submit_vote(vec![option_idx]);
                    }));

                    imp.options_box.append(&btn);
                }
            }
        }

        let voter_count = poll.total_voter_count.max(0);
        imp.total_votes_label.set_label(&ngettext_f(
            "{n} vote",
            "{n} votes",
            voter_count as u32,
            &[("n", &voter_count.to_string())],
        ));

        let can_retract = has_voted && !poll.is_closed && !is_quiz && poll.allows_revoting;
        imp.retract_button.set_visible(can_retract);
        imp.retract_button.set_sensitive(can_retract && !busy);

        let can_stop = !poll.is_closed && message.is_outgoing();
        if let Some(stop_button) = imp.stop_button.borrow().as_ref() {
            stop_button.set_visible(can_stop);
            stop_button.set_sensitive(can_stop && !busy);
        }

        let can_view_voters = !poll.is_anonymous && voter_count > 0 && show_results;
        if let Some(voters_button) = imp.voters_button.borrow().as_ref() {
            voters_button.set_visible(can_view_voters);
            voters_button.set_sensitive(can_view_voters && !busy);
        }
    }

    fn submit_vote(&self, option_ids: Vec<i32>) {
        let imp = self.imp();
        if imp.submitting.get() {
            return;
        }
        let Some(message) = imp.message.upgrade() else {
            return;
        };

        imp.submitting.set(true);
        let seq = imp.submit_seq.get().wrapping_add(1);
        imp.submit_seq.set(seq);
        self.update_poll(&message);

        let chat = message.chat_();
        let chat_id = chat.id();
        let message_id = message.id();
        let client_id = chat.session_().client_().id();

        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            let res = tdlib::functions::set_poll_answer(chat_id, message_id, option_ids, client_id).await;
            if obj.imp().submit_seq.get() != seq {
                return;
            }
            obj.imp().submitting.set(false);
            if let Err(e) = res {
                utils::show_toast(
                    &obj,
                    gettext_f("Failed to vote: {error}", &[("error", &e.message)]),
                );
            }
            if let Some(msg) = obj.imp().message.upgrade() {
                obj.update_poll(&msg);
            }
        }));
    }

    fn show_stop_poll_dialog(&self) {
        let Some(message) = self.imp().message.upgrade() else {
            return;
        };
        let Some(window) = self.root().and_downcast::<gtk::Window>() else {
            return;
        };
        let chat = message.chat_();
        let chat_id = chat.id();
        let message_id = message.id();
        let client_id = chat.session_().client_().id();

        let dialog = adw::MessageDialog::builder()
            .heading(gettext("Stop Poll?"))
            .body(gettext(
                "The poll will be closed and no one will be able to vote in it anymore.",
            ))
            .transient_for(&window)
            .build();
        dialog.add_responses(&[
            ("cancel", &gettext("_Cancel")),
            ("stop", &gettext("_Stop Poll")),
        ]);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        dialog.set_response_appearance("stop", adw::ResponseAppearance::Destructive);

        dialog.choose(
            gio::Cancellable::NONE,
            clone!(#[weak(rename_to = obj)] self, move |response| {
                if response != "stop" {
                    return;
                }
                utils::spawn(clone!(#[weak] obj, async move {
                    match tdlib::functions::stop_poll(chat_id, message_id, client_id).await {
                        Ok(()) => {
                            utils::show_toast(&obj, gettext("Poll stopped"));
                        }
                        Err(e) => {
                            utils::show_toast(
                                &obj,
                                gettext_f(
                                    "Failed to stop poll: {error}",
                                    &[("error", &e.message)],
                                ),
                            );
                        }
                    }
                }));
            }),
        );
    }

    fn show_poll_voters_window(&self) {
        let Some(message) = self.imp().message.upgrade() else {
            return;
        };
        let Some(parent_window) = self.root().and_downcast::<gtk::Window>() else {
            return;
        };
        let tdlib::enums::MessageContent::MessagePoll(data) = message.content().0 else {
            return;
        };
        let poll = data.poll;
        if poll.is_anonymous {
            return;
        }

        let chat = message.chat_();
        let session = chat.session_();
        let chat_id = chat.id();
        let message_id = message.id();
        let client_id = session.client_().id();
        let question = poll.question.text.clone();
        let option_texts: Vec<String> = poll.options.iter().map(|o| o.text.text.clone()).collect();
        let option_counts: Vec<i32> = poll.options.iter().map(|o| o.voter_count).collect();

        let dialog = adw::Window::builder()
            .title(gettext("Poll Voters"))
            .modal(true)
            .transient_for(&parent_window)
            .default_width(420)
            .default_height(480)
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

        let question_label = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(pango::WrapMode::WordChar)
            .use_markup(true)
            .label(format!("<b>{}</b>", utils::escape(&question)))
            .build();
        content.append(&question_label);

        let loading_label = gtk::Label::builder()
            .xalign(0.0)
            .label(gettext("Loading voters…"))
            .build();
        loading_label.add_css_class("dim-label");
        content.append(&loading_label);

        let scrolled = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&content)
            .build();
        toolbar_view.set_content(Some(&scrolled));
        toast_overlay.set_child(Some(&toolbar_view));
        dialog.set_content(Some(&toast_overlay));

        let key_controller = gtk::EventControllerKey::new();
        key_controller.connect_key_pressed(clone!(#[weak] dialog, #[upgrade_or] glib::Propagation::Proceed,
            move |_, key, _, _| {
                if key == gtk::gdk::Key::Escape {
                    dialog.close();
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            }
        ));
        dialog.add_controller(key_controller);
        dialog.present();

        utils::spawn(clone!(#[weak] dialog, #[weak] content, #[weak] loading_label, #[weak] session, async move {
                for (idx, option_text) in option_texts.iter().enumerate() {
                    let option_idx = idx as i32;
                    let group = adw::PreferencesGroup::builder()
                        .title(utils::escape(&format!(
                            "{} · {}",
                            option_text,
                            ngettext_f(
                                "{n} vote",
                                "{n} votes",
                                option_counts.get(idx).copied().unwrap_or(0).max(0) as u32,
                                &[("n", &option_counts.get(idx).copied().unwrap_or(0).to_string())],
                            )
                        )))
                        .build();
                    let list = gtk::ListBox::builder()
                        .selection_mode(gtk::SelectionMode::None)
                        .build();
                    list.add_css_class("boxed-list");
                    group.add(&list);
                    content.append(&group);

                    match tdlib::functions::get_poll_voters(
                        chat_id,
                        message_id,
                        option_idx,
                        0,
                        50,
                        client_id,
                    )
                    .await
                    {
                        Ok(tdlib::enums::PollVoters::PollVoters(found)) => {
                            let senders: Vec<_> =
                                found.voters.into_iter().map(|voter| voter.voter_id).collect();
                            append_voter_rows(
                                &list,
                                &session,
                                &senders,
                                client_id,
                                &dialog,
                            );
                        }
                        Err(e) => {
                            log::warn!("Failed to get poll voters: {e:?}");
                            let row = adw::ActionRow::builder()
                                .title(utils::escape(&gettext("Could not load voters")))
                                .subtitle(utils::escape(&e.message))
                                .sensitive(false)
                                .build();
                            list.append(&row);
                        }
                    }
                }
                loading_label.set_visible(false);
            }
        ));
    }
}

fn poll_timer_text(open_period: i32, close_date: i32, is_closed: bool) -> Option<String> {
    if open_period <= 0 {
        return None;
    }
    if !is_closed && close_date > 0 {
        let now = glib::DateTime::now_utc().map(|t| t.to_unix()).unwrap_or(0);
        let remaining = i64::from(close_date) - now;
        if (0..=60).contains(&remaining) {
            return Some(gettext("Closes soon"));
        }
    }
    let span = if open_period >= 3600 && open_period % 3600 == 0 {
        format!("{}h", open_period / 3600)
    } else if open_period >= 60 {
        format!("{}m", open_period / 60)
    } else {
        format!("{}s", open_period)
    };
    Some(format!("{span} {}", gettext("timer")))
}

fn voter_display(
    session: &model::ClientStateSession,
    sender: &tdlib::enums::MessageSender,
) -> (String, String, Option<i64>, bool) {
    match sender {
        tdlib::enums::MessageSender::User(user_sender) => {
            let user_id = user_sender.user_id;
            if let Some(user) = session.try_user(user_id) {
                let name = strings::user_display_name(&user, true);
                let subtitle = if user.username().is_empty() {
                    gettext("Telegram user")
                } else {
                    format!("@{}", user.username())
                };
                (name, subtitle, Some(user_id), true)
            } else {
                (
                    format!("User #{user_id}"),
                    gettext("Telegram user"),
                    Some(user_id),
                    true,
                )
            }
        }
        tdlib::enums::MessageSender::Chat(chat_sender) => {
            let sender_chat_id = chat_sender.chat_id;
            if let Some(chat) = session.try_chat(sender_chat_id) {
                (
                    chat.title(),
                    gettext("Chat"),
                    Some(sender_chat_id),
                    false,
                )
            } else {
                (
                    format!("Chat #{sender_chat_id}"),
                    gettext("Chat"),
                    Some(sender_chat_id),
                    false,
                )
            }
        }
    }
}

fn append_voter_rows(
    list: &gtk::ListBox,
    session: &model::ClientStateSession,
    senders: &[tdlib::enums::MessageSender],
    client_id: i32,
    dialog: &adw::Window,
) {
    if senders.is_empty() {
        let row = adw::ActionRow::builder()
            .title(utils::escape(&gettext("No voters")))
            .sensitive(false)
            .build();
        list.append(&row);
        return;
    }

    for sender in senders {
        let (name, subtitle, target_id, is_user) = voter_display(session, sender);
        let row = adw::ActionRow::builder()
            .title(utils::escape(&name))
            .subtitle(utils::escape(&subtitle))
            .activatable(true)
            .build();
        row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));

        row.connect_activated(clone!(#[weak] dialog, move |_| {
            let Some(target_id) = target_id else {
                return;
            };
            let parent_win = dialog.transient_for();
            dialog.close();
            if let Some(win) = parent_win.and_downcast::<ui::Window>() {
                if is_user {
                    utils::spawn(clone!(#[weak] win, async move {
                        let _ = tdlib::functions::create_private_chat(target_id, false, client_id).await;
                        win.select_chat(client_id, target_id);
                    }));
                } else {
                    win.select_chat(client_id, target_id);
                }
            }
        }));
        list.append(&row);
    }
}

fn sandbox_result_row(label: &str, percentage: i32, voter_count: i32, mark: &str) -> gtk::Box {
    let row = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(4)
        .margin_top(4)
        .margin_bottom(4)
        .margin_start(6)
        .margin_end(6)
        .build();

    let header = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let text_label = gtk::Label::builder()
        .xalign(0.0)
        .hexpand(true)
        .wrap(true)
        .wrap_mode(pango::WrapMode::WordChar)
        .label(format!("{mark}{label}"))
        .build();
    let pct_label = gtk::Label::builder()
        .label(format!("{percentage}% ({voter_count})"))
        .valign(gtk::Align::Start)
        .build();
    pct_label.add_css_class("caption");
    pct_label.add_css_class("dim-label");
    pct_label.add_css_class("numeric");
    header.append(&text_label);
    header.append(&pct_label);
    row.append(&header);

    let bar = gtk::ProgressBar::builder()
        .fraction((percentage.clamp(0, 100) as f64) / 100.0)
        .build();
    row.append(&bar);
    row
}

fn show_demo_poll_voters_window(parent: &gtk::Window) {
    let dialog = adw::Window::builder()
        .title(gettext("Poll Voters"))
        .modal(true)
        .transient_for(parent)
        .default_width(420)
        .default_height(480)
        .build();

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

    let question_label = gtk::Label::builder()
        .xalign(0.0)
        .wrap(true)
        .wrap_mode(pango::WrapMode::WordChar)
        .use_markup(true)
        .label(format!("<b>{}</b>", utils::escape(&gettext("Which editor ships first?"))))
        .build();
    content.append(&question_label);

    let demo: &[(&str, &[(&str, &str)])] = &[
        (
            "Photos & Videos · 31 votes",
            &[
                ("Ada Lovelace", "@ada"),
                ("Grace Hopper", "@grace"),
                ("Alan Turing", "@alan"),
            ],
        ),
        (
            "Voice Notes · 12 votes",
            &[("Katherine Johnson", "@katherine"), ("Edsger Dijkstra", "@edsger")],
        ),
        ("Documents · 7 votes", &[("Margaret Hamilton", "@margaret")]),
    ];

    for (group_title, voters) in demo {
        let group = adw::PreferencesGroup::builder()
            .title(utils::escape(group_title))
            .build();
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .build();
        list.add_css_class("boxed-list");
        for (name, username) in *voters {
            let row = adw::ActionRow::builder()
                .title(utils::escape(name))
                .subtitle(utils::escape(username))
                .activatable(true)
                .build();
            row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
            list.append(&row);
        }
        group.add(&list);
        content.append(&group);
    }

    let scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&content)
        .build();
    toolbar_view.set_content(Some(&scrolled));
    dialog.set_content(Some(&toolbar_view));

    let key_controller = gtk::EventControllerKey::new();
    key_controller.connect_key_pressed(clone!(#[weak] dialog, #[upgrade_or] glib::Propagation::Proceed,
        move |_, key, _, _| {
            if key == gtk::gdk::Key::Escape {
                dialog.close();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        }
    ));
    dialog.add_controller(key_controller);
    dialog.present();
}

/// Builds a QA sandbox window showcasing a rendered poll, quiz results,
/// and the non-anonymous voters inspector.
#[allow(dead_code)]
pub(crate) fn build_poll_voters_sandbox_window(parent: Option<&gtk::Window>) -> adw::Window {
    let window = adw::Window::builder()
        .title(gettext("Polls — QA Sandbox"))
        .default_width(520)
        .default_height(680)
        .build();
    if let Some(parent) = parent {
        window.set_transient_for(Some(parent));
    }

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

    // Poll with results + voters inspector entry point
    let poll_group = adw::PreferencesGroup::builder()
        .title(utils::escape(&gettext("Which editor ships first?")))
        .description(gettext("Poll · 5m timer · 50 votes · Results visible to everyone"))
        .build();
    let poll_list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .build();
    poll_list.add_css_class("boxed-list");
    for (label, pct, count) in [
        ("Photos & Videos", 62, 31),
        ("Voice Notes", 24, 12),
        ("Documents", 14, 7),
    ] {
        poll_list.append(&sandbox_result_row(label, pct, count, ""));
    }
    poll_group.add(&poll_list);
    content.append(&poll_group);

    let voters_content = adw::ButtonContent::builder()
        .icon_name("system-users-symbolic")
        .label(gettext("View Voters…"))
        .build();
    let voters_button = gtk::Button::builder().child(&voters_content).build();
    voters_button.add_css_class("flat");
    voters_button.add_css_class("pill");
    voters_button.set_halign(gtk::Align::Start);
    voters_button.connect_clicked(clone!(#[weak] window, move |_| {
        show_demo_poll_voters_window(window.upcast_ref());
    }));
    content.append(&voters_button);

    // Quiz results
    let quiz_group = adw::PreferencesGroup::builder()
        .title(utils::escape(&gettext("Quiz: What is 2 + 2?")))
        .description(gettext("Quiz · Closed · 18 votes"))
        .build();
    let quiz_list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .build();
    quiz_list.add_css_class("boxed-list");
    quiz_list.append(&sandbox_result_row("3", 11, 2, "✗ "));
    quiz_list.append(&sandbox_result_row("4", 83, 15, "✓ "));
    quiz_list.append(&sandbox_result_row("5", 6, 1, ""));
    quiz_group.add(&quiz_list);
    content.append(&quiz_group);

    let explanation = gtk::Label::builder()
        .xalign(0.0)
        .wrap(true)
        .wrap_mode(pango::WrapMode::WordChar)
        .label(gettext("💡 Explanation: 2 + 2 = 4."))
        .build();
    explanation.add_css_class("caption");
    explanation.add_css_class("dim-label");
    content.append(&explanation);

    // Inline voters inspector preview
    let inspector_group = adw::PreferencesGroup::builder()
        .title(utils::escape(&gettext("Non-Anonymous Voters Inspector")))
        .description(gettext("Tap “View Voters…” above for the full per-option window"))
        .build();
    let inspector_list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .build();
    inspector_list.add_css_class("boxed-list");
    for (name, choice) in [
        ("Ada Lovelace", "Photos & Videos"),
        ("Grace Hopper", "Photos & Videos"),
        ("Katherine Johnson", "Voice Notes"),
    ] {
        let row = adw::ActionRow::builder()
            .title(utils::escape(name))
            .subtitle(utils::escape(choice))
            .activatable(true)
            .build();
        row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
        inspector_list.append(&row);
    }
    inspector_group.add(&inspector_list);
    content.append(&inspector_group);

    let scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&content)
        .build();
    toolbar_view.set_content(Some(&scrolled));
    window.set_content(Some(&toolbar_view));

    let key_controller = gtk::EventControllerKey::new();
    key_controller.connect_key_pressed(clone!(#[weak] window, #[upgrade_or] glib::Propagation::Proceed,
        move |_, key, _, _| {
            if key == gtk::gdk::Key::Escape {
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

impl MessagePoll {
    #[cfg(feature = "qa")]
    pub(crate) fn build_poll_voters_sandbox_window(parent: Option<&gtk::Window>) -> adw::Window {
        build_poll_voters_sandbox_window(parent)
    }
}
