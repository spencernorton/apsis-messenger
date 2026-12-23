//! QA chat fixture: a fabricated Telegram account (people with photos, a group, a
//! private chat and their messages) fed through the same `handle_update` path TDLib's
//! updates take, and shown in a real `ui::Session` (chat list and chat view).
//!
//! It exercises what a live account would without one: message rows and sender photos,
//! bubble entrances (row height and bubble motion sampled frame by frame), the swap when
//! the server confirms a sent message, the chat list's management menu, the compose
//! menu, and the window at sizes from wide to phone-narrow.

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;
use std::time::Instant;

use adw::prelude::*;
use gtk::glib;
use serde_json::json;
use serde_json::Value;
use tdlib::enums;
use tdlib::enums::Update;
use tdlib::types;

use crate::model;
use crate::qa_sandbox::capture_window_png;
use crate::qa_sandbox::settle_ui;
use crate::qa_sandbox::ReducedMotion;
use crate::ui;

const ME: i64 = 7_000_001;
const MAYA: i64 = 7_000_002;
const DEVON: i64 = 7_000_003;
const PRIYA: i64 = 7_000_004;
const GROUP_SG: i64 = 8_100_001;
const GROUP_CHAT: i64 = -1_000_008_100_001;
const BASE_DATE: i32 = 1_764_680_000;

fn td_user(id: i64, first: &str, last: &str) -> types::User {
    types::User {
        id,
        first_name: first.into(),
        last_name: last.into(),
        usernames: None,
        phone_number: String::new(),
        status: enums::UserStatus::Recently(types::UserStatusRecently::default()),
        profile_photo: None,
        accent_color_id: (id % 7) as i32,
        background_custom_emoji_id: 0,
        upgraded_gift_colors: None,
        profile_accent_color_id: -1,
        profile_background_custom_emoji_id: 0,
        emoji_status: None,
        is_contact: true,
        is_mutual_contact: true,
        is_close_friend: false,
        verification_status: None,
        is_premium: false,
        is_support: false,
        restriction_info: None,
        active_story_state: None,
        restricts_new_chats: false,
        paid_message_star_count: 0,
        have_access: true,
        r#type: enums::UserType::Regular,
        language_code: String::new(),
        added_to_attachment_menu: false,
    }
}

fn td_supergroup(id: i64) -> types::Supergroup {
    types::Supergroup {
        id,
        usernames: None,
        date: BASE_DATE - 86_400,
        status: enums::ChatMemberStatus::Member(types::ChatMemberStatusMember::default()),
        member_count: 4,
        boost_level: 0,
        has_automatic_translation: false,
        has_linked_chat: false,
        has_location: false,
        sign_messages: false,
        show_message_sender: false,
        join_to_send_messages: false,
        join_by_request: false,
        is_slow_mode_enabled: false,
        is_channel: false,
        is_broadcast_group: false,
        is_forum: false,
        is_direct_messages_group: false,
        is_administered_direct_messages_group: false,
        verification_status: None,
        has_direct_messages_group: false,
        has_forum_tabs: false,
        has_forum_sidebar: false,
        restriction_info: None,
        paid_message_star_count: 0,
        active_story_state: None,
    }
}

fn td_chat(id: i64, title: &str, r#type: enums::ChatType) -> types::Chat {
    let permissions = types::ChatPermissions {
        can_send_basic_messages: true,
        can_send_photos: true,
        can_add_link_previews: true,
        can_react_to_messages: true,
        ..Default::default()
    };
    types::Chat {
        id,
        r#type,
        title: title.into(),
        photo: None,
        accent_color_id: (id.unsigned_abs() % 7) as i32,
        background_custom_emoji_id: 0,
        upgraded_gift_colors: None,
        profile_accent_color_id: -1,
        profile_background_custom_emoji_id: 0,
        permissions,
        last_message: None,
        positions: vec![],
        chat_lists: vec![],
        message_sender_id: None,
        block_list: None,
        has_protected_content: false,
        is_translatable: false,
        is_marked_as_unread: false,
        view_as_topics: false,
        has_scheduled_messages: false,
        has_welcome_messages: false,
        can_be_deleted_only_for_self: true,
        can_be_deleted_for_all_users: id > 0,
        can_be_reported: false,
        default_disable_notification: false,
        unread_count: 0,
        last_read_inbox_message_id: 0,
        last_read_outbox_message_id: 0,
        unread_mention_count: 0,
        unread_reaction_count: 0,
        unread_poll_vote_count: 0,
        notification_settings: types::ChatNotificationSettings {
            use_default_mute_for: true,
            use_default_sound: true,
            use_default_show_preview: true,
            ..Default::default()
        },
        available_reactions: enums::ChatAvailableReactions::All(
            types::ChatAvailableReactionsAll { max_reaction_count: 11 },
        ),
        message_auto_delete_time: 0,
        emoji_status: None,
        background: None,
        theme: None,
        action_bar: None,
        business_bot_manage_bar: None,
        video_chat: types::VideoChat::default(),
        pending_join_requests: None,
        reply_markup_message_id: 0,
        draft_message: None,
        text_composition_parameters: None,
        client_data: String::new(),
    }
}

pub(crate) fn td_text_message(
    id: i64,
    chat_id: i64,
    sender: i64,
    date: i32,
    text: &str,
    reply_to: Option<i64>,
    pending: bool,
) -> types::Message {
    types::Message {
        id,
        sender_id: enums::MessageSender::User(types::MessageSenderUser { user_id: sender }),
        receiver_id: None,
        chat_id,
        sending_state: pending.then(|| {
            enums::MessageSendingState::Pending(types::MessageSendingStatePending {
                sending_id: 1,
            })
        }),
        scheduling_state: None,
        is_outgoing: sender == ME,
        is_pinned: false,
        is_from_offline: false,
        can_be_saved: true,
        has_timestamped_media: false,
        is_channel_post: false,
        is_paid_star_suggested_post: false,
        is_paid_gram_suggested_post: false,
        contains_unread_mention: false,
        contains_unread_poll_votes: false,
        date,
        edit_date: 0,
        forward_info: None,
        import_info: None,
        interaction_info: None,
        unread_reactions: vec![],
        fact_check: None,
        suggested_post_info: None,
        reply_to: reply_to.map(|message_id| {
            enums::MessageReplyTo::Message(types::MessageReplyToMessage {
                chat_id,
                message_id,
                ..Default::default()
            })
        }),
        topic_id: None,
        self_destruct_type: None,
        self_destruct_in: 0.0,
        auto_delete_in: 0.0,
        via_bot_user_id: 0,
        guest_bot_caller_id: None,
        sender_business_bot_user_id: 0,
        sender_boost_count: 0,
        sender_tag: String::new(),
        paid_message_star_count: 0,
        author_signature: String::new(),
        media_album_id: 0,
        effect_id: 0,
        restriction_info: None,
        summary_language_code: String::new(),
        content: enums::MessageContent::MessageText(types::MessageText {
            text: types::FormattedText { text: text.into(), entities: vec![] },
            link_preview: None,
            link_preview_options: None,
        }),
        ephemeral_content: None,
        reply_markup: None,
    }
}

fn server_id(n: i64) -> i64 {
    n << 20
}

/// The fabricated account, its window and chat view.
struct Fixture {
    /// The session refers to its client weakly; the fixture keeps it alive.
    _client: model::Client,
    session: model::ClientStateSession,
    window: adw::Window,
    ui_session: ui::Session,
    next_id: RefCell<i64>,
    next_date: RefCell<i32>,
}

impl Fixture {
    fn post(&self, chat_id: i64, sender: i64, text: &str, reply_to: Option<i64>) -> i64 {
        let id = server_id({
            let mut n = self.next_id.borrow_mut();
            *n += 1;
            *n
        });
        let date = {
            let mut d = self.next_date.borrow_mut();
            *d += 47;
            *d
        };
        self.session.handle_update(Update::NewMessage(types::UpdateNewMessage {
            message: td_text_message(id, chat_id, sender, date, text, reply_to, false),
        }));
        id
    }

    fn history(&self) -> Option<ui::ChatHistory> {
        find_descendant::<ui::ChatHistory>(self.ui_session.upcast_ref())
    }
}

fn find_descendant<T: IsA<gtk::Widget>>(root: &gtk::Widget) -> Option<T> {
    let mut stack = vec![root.clone()];
    while let Some(w) = stack.pop() {
        if let Ok(found) = w.clone().downcast::<T>() {
            return Some(found);
        }
        let mut child = w.first_child();
        while let Some(c) = child {
            stack.push(c.clone());
            child = c.next_sibling();
        }
    }
    None
}

fn find_all<T: IsA<gtk::Widget>>(root: &gtk::Widget) -> Vec<T> {
    let mut out = vec![];
    let mut stack = vec![root.clone()];
    while let Some(w) = stack.pop() {
        if let Ok(found) = w.clone().downcast::<T>() {
            out.push(found);
        }
        let mut child = w.first_child();
        while let Some(c) = child {
            stack.push(c.clone());
            child = c.next_sibling();
        }
    }
    out
}

fn history_row_for(history: &ui::ChatHistory, message_id: i64) -> Option<ui::ChatHistoryRow> {
    find_all::<ui::ChatHistoryRow>(history.upcast_ref())
        .into_iter()
        .find(|r| r.is_mapped() && r.matches_message_id(message_id))
}

fn capture(
    captures: &mut Vec<Value>,
    failures: &mut Vec<String>,
    out_dir: &Path,
    file: &str,
    widget: &impl IsA<gtk::Widget>,
) {
    match capture_window_png(widget, &out_dir.join(file)) {
        Ok((w, h)) => captures.push(json!({"name": file, "ok": true, "width": w, "height": h})),
        Err(e) => {
            failures.push(format!("capture {file} failed: {e}"));
            captures.push(json!({"name": file, "ok": false, "error": e}));
        }
    }
}

fn build_fixture(main_window: &ui::Window) -> Fixture {
    let cm = main_window.client_manager_view().client_manager();
    let client = model::Client::new(
        &cm,
        false,
        tdlib::create_client(),
        model::DatabaseInfo {
            directory_base_name: "qa-chat-fixture".into(),
            use_test_dc: true,
        },
    );
    let session = model::ClientStateSession::new(&client, td_user(ME, "Quinn", "Tester"));
    for (id, first, last) in [
        (MAYA, "Maya", "Chen"),
        (DEVON, "Devon", "Park"),
        (PRIYA, "Priya", "Nair"),
    ] {
        session.handle_update(Update::User(types::UpdateUser { user: td_user(id, first, last) }));
    }
    session.handle_update(Update::Supergroup(types::UpdateSupergroup {
        supergroup: td_supergroup(GROUP_SG),
    }));
    let chats = [
        (
            GROUP_CHAT,
            "Apsis Design Lab",
            enums::ChatType::Supergroup(types::ChatTypeSupergroup {
                supergroup_id: GROUP_SG,
                is_channel: false,
            }),
        ),
        (MAYA, "Maya Chen", enums::ChatType::Private(types::ChatTypePrivate { user_id: MAYA })),
        (DEVON, "Devon Park", enums::ChatType::Private(types::ChatTypePrivate { user_id: DEVON })),
    ];
    for (i, (id, title, kind)) in chats.into_iter().enumerate() {
        session.handle_update(Update::NewChat(types::UpdateNewChat {
            chat: td_chat(id, title, kind),
        }));
        session.handle_update(Update::ChatPosition(types::UpdateChatPosition {
            chat_id: id,
            position: types::ChatPosition {
                list: enums::ChatList::Main,
                order: 9_000 - i as i64,
                is_pinned: false,
                source: None,
            },
        }));
    }

    let ui_session = ui::Session::from(&session);
    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&ui_session));
    let window = adw::Window::builder()
        .title("Chat Fixture")
        .transient_for(main_window)
        .default_width(1100)
        .default_height(720)
        .content(&toasts)
        .build();
    Fixture {
        _client: client,
        session,
        window,
        ui_session,
        next_id: RefCell::new(100),
        next_date: RefCell::new(BASE_DATE),
    }
}

const GROUP_SCRIPT: &[(i64, &str)] = &[
    (MAYA, "Morning! The new bubble shading landed on the review build."),
    (MAYA, "It reads much better on the dark wallpaper."),
    (DEVON, "Agreed. The sender photos are easier to spot too."),
    (ME, "Great — I'm checking the resize behaviour next."),
    (PRIYA, "Can someone try it on the narrow layout?"),
    (PRIYA, "Under 560 px the chat list should fold away."),
    (PRIYA, "And the composer should keep its full width."),
    (DEVON, "On it."),
    (ME, "Sending a few messages so we can watch them come in."),
    (MAYA, "Looks smooth from here 👀"),
];

/// Samples a row and an older row over `frames` ticks while a message arrives.
async fn sample_entrance(history: &ui::ChatHistory, message_id: i64, older_id: i64, ms: u64) -> Value {
    let started = Instant::now();
    let samples: Rc<RefCell<Vec<Value>>> = Rc::new(RefCell::new(vec![]));
    while started.elapsed() < Duration::from_millis(ms) {
        let t = started.elapsed().as_millis() as u64;
        let row = history_row_for(history, message_id);
        let older = history_row_for(history, older_id);
        let row_h = row.as_ref().map_or(-1, |r| r.height());
        let older_y = older
            .as_ref()
            .and_then(|o| o.compute_bounds(history))
            .map_or(-1.0, |b| b.y());
        let adj = find_all::<gtk::ListView>(history.upcast_ref())
            .into_iter()
            .find(|l| l.has_css_class("chat-history"))
            .and_then(|l| l.vadjustment());
        let (value, upper, page) = adj.map_or((-1.0, -1.0, -1.0), |a| (a.value(), a.upper(), a.page_size()));
        samples.borrow_mut().push(json!({
            "t": t, "row_h": row_h, "older_y": older_y,
            "value": value.round(), "upper": upper.round(), "page": page.round(),
            "sticky": history.sticky(),
        }));
        settle_ui(16).await;
    }
    let s = samples.borrow().clone();
    Value::Array(s)
}

fn entrance_ok(samples: &Value) -> (bool, String) {
    let Some(list) = samples.as_array() else {
        return (false, "no samples".into());
    };
    let heights: Vec<i64> = list.iter().filter_map(|v| v["row_h"].as_i64()).filter(|h| *h >= 0).collect();
    let ys: Vec<f64> = list.iter().filter_map(|v| v["older_y"].as_f64()).filter(|y| *y >= 0.0).collect();
    if heights.len() < 4 || ys.len() < 4 {
        return (false, format!("too few samples (rows {} older {})", heights.len(), ys.len()));
    }
    let grows = heights.windows(2).all(|w| w[1] >= w[0]);
    let intermediate = heights.iter().any(|h| *h > 0 && *h < *heights.last().unwrap());
    let max_jump = ys.windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f64::max);
    let travel = (ys.first().unwrap() - ys.last().unwrap()).abs();
    // The older message glides up over several frames instead of jumping in one.
    let smooth = travel < 4.0 || max_jump < travel * 0.75;
    (
        grows && intermediate && smooth,
        format!("grows={grows} intermediate={intermediate} travel={travel:.0} max_step={max_jump:.0} heights={heights:?}"),
    )
}

pub(crate) async fn qa_chat_fixture(
    main_window: &ui::Window,
    out_dir: &Path,
    captures: &mut Vec<Value>,
    failures: &mut Vec<String>,
    checks: &mut serde_json::Map<String, Value>,
) {
    let style_manager = adw::StyleManager::default();
    let prev_scheme = style_manager.color_scheme();
    style_manager.set_color_scheme(adw::ColorScheme::ForceDark);

    let fx = build_fixture(main_window);
    fx.window.present();
    settle_ui(500).await;
    fx.ui_session.select_chat(GROUP_CHAT);
    settle_ui(500).await;
    let Some(history) = fx.history() else {
        failures.push("chat fixture: no ChatHistory in the session".into());
        fx.window.close();
        style_manager.set_color_scheme(prev_scheme);
        return;
    };
    let mut first = 0;
    let mut last = 0;
    for (i, (sender, text)) in GROUP_SCRIPT.iter().enumerate() {
        let reply = (i == 7).then_some(first + server_id(5));
        let id = fx.post(GROUP_CHAT, *sender, text, reply);
        if i == 0 {
            first = id - server_id(1);
        }
        last = id;
    }
    settle_ui(1200).await;

    // Sender photos beside group messages and in the chat list.
    let message_avatars: Vec<i32> = find_all::<ui::Avatar>(history.upcast_ref())
        .iter()
        .filter(|a| a.is_mapped() && a.opacity() > 0.0 && a.width() > 24)
        .map(|a| a.width())
        .collect();
    let sidebar_avatars: Vec<i32> = find_all::<ui::Avatar>(fx.ui_session.upcast_ref())
        .iter()
        .filter(|a| a.is_mapped() && !a.is_ancestor(&history) && a.width() > 24)
        .map(|a| a.width())
        .collect();
    let avatars_ok = !message_avatars.is_empty()
        && message_avatars.iter().all(|w| *w == 42)
        && sidebar_avatars.iter().all(|w| *w == 54)
        && sidebar_avatars.len() == 3;
    if !avatars_ok {
        failures.push(format!(
            "chat fixture: sender photos {message_avatars:?} (want 42) / chat list {sidebar_avatars:?} (want 54)"
        ));
    }
    checks.insert(
        "chat_fixture_avatars".into(),
        json!({"message": message_avatars, "chat_list": sidebar_avatars, "passed": avatars_ok}),
    );
    capture(captures, failures, out_dir, "chat_fixture_group_dark.png", &fx.window);
    style_manager.set_color_scheme(adw::ColorScheme::ForceLight);
    settle_ui(400).await;
    capture(captures, failures, out_dir, "chat_fixture_group_light.png", &fx.window);
    style_manager.set_color_scheme(adw::ColorScheme::ForceDark);
    settle_ui(300).await;

    // Cluster look: only the newest bubble of a run keeps the photo; a message arriving
    // later from the same sender takes it over from the older one.
    let shown_photos = |history: &ui::ChatHistory| {
        find_all::<ui::Avatar>(history.upcast_ref())
            .iter()
            .filter(|a| a.is_mapped() && a.width() > 24 && a.opacity() > 0.0)
            .count()
    };
    let photos_before = shown_photos(&history);

    // Open at the latest message, as a chat does.
    let _ = history.activate_action("chat-history.scroll-down", None);
    settle_ui(500).await;

    // An incoming message: its row opens and the newest older message glides up.
    let incoming = fx.post(GROUP_CHAT, MAYA, "Here it comes — watch the bubble rise.", None);
    let incoming_samples = sample_entrance(&history, incoming, last, 520).await;
    let (incoming_ok, incoming_detail) = entrance_ok(&incoming_samples);
    // Maya's run before it ended with her own message: her older photo must hand over.
    let maya_photos = find_all::<ui::MessageRow>(history.upcast_ref())
        .iter()
        .filter(|r| r.is_mapped() && r.grouped_with_newer())
        .flat_map(|r| find_all::<ui::Avatar>(r.upcast_ref()))
        .filter(|a| a.width() > 24 && a.opacity() > 0.0)
        .count();
    if maya_photos != 0 {
        failures.push(format!(
            "chat fixture: {maya_photos} sender photos still shown above a newer message of the same run"
        ));
    }
    checks.insert(
        "chat_fixture_clusters".into(),
        json!({"photos_before": photos_before, "photos_on_older_rows": maya_photos, "passed": maya_photos == 0}),
    );
    if !incoming_ok {
        failures.push(format!("chat fixture: incoming entrance not smooth: {incoming_detail}"));
    }

    // A sent message: pending first, then confirmed by the server mid-entrance. The swap
    // must not restart the motion or drop the row back to zero height.
    let pending_id = server_id(900) + 1;
    let date = *fx.next_date.borrow() + 30;
    fx.session.handle_update(Update::NewMessage(types::UpdateNewMessage {
        message: td_text_message(pending_id, GROUP_CHAT, ME, date, "And one from me ✨", None, true),
    }));
    settle_ui(16).await;
    capture(captures, failures, out_dir, "chat_fixture_sending_frame.png", &fx.window);
    settle_ui(90).await;
    let before_swap_h = history_row_for(&history, pending_id).map_or(-1, |r| r.height());
    let confirmed_id = server_id(901);
    fx.session.handle_update(Update::MessageSendSucceeded(types::UpdateMessageSendSucceeded {
        message: td_text_message(confirmed_id, GROUP_CHAT, ME, date, "And one from me ✨", None, false),
        old_message_id: pending_id,
    }));
    settle_ui(16).await;
    let after_swap_h = history_row_for(&history, confirmed_id).map_or(-1, |r| r.height());
    let still_entering = ui::motion::entrance_started((
        fx.session.client_().id(),
        GROUP_CHAT,
        confirmed_id,
    ))
    .is_some();
    settle_ui(600).await;
    let settled_h = history_row_for(&history, confirmed_id).map_or(-1, |r| r.height());
    let swap_ok = after_swap_h >= before_swap_h && settled_h >= after_swap_h && settled_h > 0;
    if !swap_ok {
        failures.push(format!(
            "chat fixture: send confirmation restarted the entrance ({before_swap_h} -> {after_swap_h} -> {settled_h})"
        ));
    }
    checks.insert(
        "chat_fixture_entrance".into(),
        json!({
            "incoming": {"passed": incoming_ok, "detail": incoming_detail, "samples": incoming_samples},
            "send_swap": {
                "passed": swap_ok,
                "height_before_swap": before_swap_h,
                "height_after_swap": after_swap_h,
                "settled": settled_h,
                "entrance_carried": still_entering,
            },
        }),
    );
    capture(captures, failures, out_dir, "chat_fixture_after_send.png", &fx.window);

    // A message that Telegram refuses: its row says so instead of "sending" for ever.
    let (sending_id, failed_id) = (server_id(901) + 1, server_id(901) + 2);
    fx.session.handle_update(Update::NewMessage(types::UpdateNewMessage {
        message: td_text_message(sending_id, GROUP_CHAT, ME, date, "Too fast", None, true),
    }));
    settle_ui(100).await;
    let error = types::Error { code: 400, message: "SLOWMODE_WAIT_10".into() };
    let mut message = td_text_message(failed_id, GROUP_CHAT, ME, date, "Too fast", None, false);
    message.sending_state = Some(enums::MessageSendingState::Failed(types::MessageSendingStateFailed {
        error: error.clone(),
        ..Default::default()
    }));
    fx.session.handle_update(Update::MessageSendFailed(types::UpdateMessageSendFailed {
        message,
        old_message_id: sending_id,
        error,
    }));
    settle_ui(100).await;
    let failed_ok = history_row_for(&history, sending_id).is_none()
        && history_row_for(&history, failed_id).is_some();
    if !failed_ok {
        failures.push("chat fixture: a refused message is still shown as sending".into());
    }
    checks.insert("chat_fixture_refused_message".into(), json!({"passed": failed_ok}));
    capture(captures, failures, out_dir, "chat_fixture_refused_message.png", &fx.window);
    fx.session.handle_update(Update::DeleteMessages(types::UpdateDeleteMessages {
        chat_id: GROUP_CHAT,
        message_ids: vec![failed_id],
        is_permanent: true,
        from_cache: false,
    }));
    settle_ui(600).await;

    // Swipe to reply on Maya's message, through the history's gesture arbitration: a
    // mostly vertical touchpad gesture passes on to scrolling and pulls nothing; a
    // sideways one pulls the message aside with the badge, and letting go past the
    // threshold opens the reply bar while the message springs back.
    let mut swipe = json!({"passed": false});
    if let Some(row) = history_row_for(&history, incoming) {
        let overlay = history.qa_chat_overlay();
        let centre = row
            .compute_point(&overlay, &gtk::graphene::Point::new(row.width() as f32 / 2.0, row.height() as f32 / 2.0))
            .map(|p| (f64::from(p.x()), f64::from(p.y())))
            .unwrap_or((0.0, 0.0));
        let vertical = history.qa_touchpad_gesture(centre.0, centre.1, 3.0, 60.0, 6, true);
        let vertical_passed_on = vertical.iter().all(|stopped| !stopped);
        // A diagonal drag (outside the sideways cone) scrolls too: nothing is held.
        let diagonal = history.qa_touchpad_gesture(centre.0, centre.1, 50.0, 40.0, 10, true);
        let diagonal_passed_on = diagonal.iter().all(|stopped| !stopped);
        let diagonal_pull = row.qa_swipe_offset();
        let vertical_pull = row.qa_swipe_offset();
        let vertical_reply = history.qa_chat_action_bar().replying_to();

        let sideways = history.qa_touchpad_gesture(centre.0, centre.1, -70.0, 4.0, 7, false);
        settle_ui(60).await;
        let pulled = row.qa_swipe_offset();
        capture(captures, failures, out_dir, "chat_fixture_swipe_reply.png", &fx.window);
        history.qa_touchpad_release();
        settle_ui(500).await;
        let back = row.qa_swipe_offset();
        let replying = history.qa_chat_action_bar().replying_to();
        capture(captures, failures, out_dir, "chat_fixture_reply_bar.png", &fx.window);
        let ok = vertical_passed_on
            && diagonal_passed_on
            && diagonal_pull == 0.0
            && vertical_pull == 0.0
            && vertical_reply == 0
            && sideways.iter().skip(1).all(|stopped| *stopped)
            && pulled >= 64.0
            && back == 0.0
            && replying == incoming;
        swipe = json!({
            "passed": ok,
            "vertical": {"passed_on": vertical_passed_on, "pull": vertical_pull, "reply": vertical_reply},
            "diagonal_passed_on": diagonal_passed_on,
            "sideways_taken": sideways.iter().skip(1).all(|stopped| *stopped),
            "pulled": pulled,
            "after_release": back,
            "replying_to": replying,
            "message": incoming,
        });
        let _ = history.qa_chat_action_bar().activate_action("chat-action-bar.cancel-action", None);
        settle_ui(300).await;
    }
    if swipe["passed"] != true {
        failures.push(format!("chat fixture: swipe to reply failed: {swipe}"));
    }
    checks.insert("chat_fixture_swipe_reply".into(), swipe);

    // Chat management: what each chat offers.
    let group = fx.session.chat(GROUP_CHAT);
    let dm = fx.session.chat(MAYA);
    let removal_ok = ui::chat_actions::removal_for(&group) == ui::chat_actions::Removal::LeaveGroup
        && ui::chat_actions::removal_for(&dm) == ui::chat_actions::Removal::DeleteChat;
    if !removal_ok {
        failures.push("chat fixture: group should offer Leave, private chat Delete".into());
    }
    // The chat list's menu, opened on Maya's row, and the Delete Chat dialog.
    let rows = find_all::<gtk::Widget>(fx.ui_session.upcast_ref())
        .into_iter()
        .filter(|w| w.type_().name() == "ApsisSidebarRow" && w.is_mapped())
        .collect::<Vec<_>>();
    let maya_row = rows.iter().find(|r| {
        r.property::<Option<model::ChatListItem>>("item")
            .is_some_and(|i| i.chat_().id() == MAYA)
    });
    let mut dialog_ok = false;
    if let Some(row) = maya_row {
        let _ = row.activate_action("sidebar-row.delete-chat", None);
        settle_ui(700).await;
        if let Some(dialog) = fx.window.visible_dialog() {
            dialog_ok = dialog.downcast_ref::<adw::AlertDialog>().is_some_and(|d| {
                d.has_response("remove") && d.extra_child().is_some()
            });
            capture(captures, failures, out_dir, "chat_fixture_delete_dialog.png", &fx.window);
            dialog.force_close();
            settle_ui(300).await;
        }
    }
    if !dialog_ok {
        failures.push("chat fixture: Delete Chat on Maya's row showed no dialog with 'also delete for'".into());
    }
    checks.insert(
        "chat_fixture_management".into(),
        json!({"removal_rules": removal_ok, "delete_dialog": dialog_ok, "rows": rows.len()}),
    );

    // Opening another chat slides its messages in.
    fx.post(MAYA, MAYA, "Did the new build land?", None);
    fx.post(MAYA, ME, "Yes — installing it now.", None);
    fx.ui_session.select_chat(MAYA);
    settle_ui(60).await;
    let sliding = fx
        .history()
        .and_then(|h| find_all::<gtk::ScrolledWindow>(h.upcast_ref()).into_iter().find(|w| w.has_css_class("chat-open-enter")))
        .is_some();
    capture(captures, failures, out_dir, "chat_fixture_chat_open_frame.png", &fx.window);
    settle_ui(500).await;
    capture(captures, failures, out_dir, "chat_fixture_private_chat.png", &fx.window);
    if !sliding {
        failures.push("chat fixture: opening a chat did not play its slide-in".into());
    }
    checks.insert("chat_fixture_chat_open".into(), json!({"slide_in": sliding}));
    fx.ui_session.select_chat(GROUP_CHAT);
    settle_ui(400).await;

    // Compose: New Secret Chat opens the contact picker under that title.
    let _ = fx.ui_session.activate_action("session.new-secret-chat", None);
    settle_ui(500).await;
    let picker = fx
        .window
        .visible_dialog()
        .and_then(|d| d.downcast::<ui::ContactsWindow>().ok());
    let picker_ok = picker
        .as_ref()
        .is_some_and(|p| p.title() == gettextrs::gettext("New Secret Chat"));
    if let Some(p) = picker {
        capture(captures, failures, out_dir, "chat_fixture_new_secret_chat.png", &fx.window);
        p.force_close();
        settle_ui(300).await;
    }
    if !picker_ok {
        failures.push("chat fixture: New Secret Chat did not open the contact picker".into());
    }
    checks.insert("chat_fixture_compose".into(), json!({"secret_picker": picker_ok}));

    // Reaction avatars: 1..=3 known reactors render circular profile pictures instead of a bare
    // count; 4+ reactors render up to 3 overlapping avatars alongside the total count; live
    // updates add avatars in place.
    let react_msg_id = fx.post(
        GROUP_CHAT,
        MAYA,
        "Reactions should show profile pictures right next to each emoji.",
        None,
    );
    let make_rx = |emoji: &str, total_count: i32, is_chosen: bool, senders: &[i64]| {
        types::MessageReaction {
            r#type: enums::ReactionType::Emoji(types::ReactionTypeEmoji {
                emoji: emoji.into(),
            }),
            total_count,
            is_chosen,
            used_sender_id: None,
            recent_sender_ids: senders
                .iter()
                .map(|&uid| enums::MessageSender::User(types::MessageSenderUser { user_id: uid }))
                .collect(),
        }
    };
    let send_reactions = |reactions: Vec<types::MessageReaction>| {
        fx.session.handle_update(Update::MessageInteractionInfo(
            types::UpdateMessageInteractionInfo {
                chat_id: GROUP_CHAT,
                message_id: react_msg_id,
                interaction_info: Some(types::MessageInteractionInfo {
                    view_count: 0,
                    forward_count: 0,
                    reply_info: None,
                    reactions: Some(types::MessageReactions {
                        reactions,
                        are_tags: false,
                        paid_reactors: vec![],
                        can_get_added_reactions: true,
                    }),
                }),
            },
        ));
    };
    send_reactions(vec![
        make_rx("🔥", 1, false, &[MAYA]),
        make_rx("👍", 2, true, &[PRIYA, DEVON]),
        make_rx("🎉", 5, false, &[MAYA, PRIYA, DEVON]),
    ]);
    settle_ui(500).await;
    let _ = history.activate_action("chat-history.scroll-down", None);
    settle_ui(350).await;
    let pill_summary = || -> Vec<(usize, bool, String, bool)> {
        let mut pills: Vec<_> = find_all::<gtk::Button>(history.upcast_ref())
            .into_iter()
            .filter(|b| b.has_css_class("reaction-pill") && b.is_mapped())
            .map(|b| {
                let avatars = find_all::<ui::Avatar>(b.upcast_ref())
                    .into_iter()
                    .filter(|a| a.has_css_class("reaction-avatar") && a.is_visible())
                    .count();
                let count_lbl = find_all::<gtk::Label>(b.upcast_ref())
                    .into_iter()
                    .find(|l| l.has_css_class("reaction-count"));
                let count_vis = count_lbl.as_ref().is_some_and(|l| l.is_visible());
                let count_txt = count_lbl.map(|l| l.label().to_string()).unwrap_or_default();
                (avatars, count_vis, count_txt, b.has_css_class("avatars-only"))
            })
            .collect();
        // `find_all` uses a LIFO stack so sibling pills come out right-to-left.
        pills.reverse();
        pills
    };
    let before_pills = pill_summary();
    // Live update: ME also reacts with 🔥 so 1 avatar -> 2 overlapping avatars in place.
    send_reactions(vec![
        make_rx("🔥", 2, true, &[MAYA, ME]),
        make_rx("👍", 2, true, &[PRIYA, DEVON]),
        make_rx("🎉", 5, false, &[MAYA, PRIYA, DEVON]),
    ]);
    settle_ui(400).await;
    let after_pills = pill_summary();
    capture(captures, failures, out_dir, "chat_fixture_reaction_avatars.png", &fx.window);
    let reaction_avatars_ok = before_pills
        == vec![
            (1, false, String::new(), true),
            (2, false, String::new(), true),
            (3, true, "5".into(), false),
        ]
        && after_pills
            == vec![
                (2, false, String::new(), true),
                (2, false, String::new(), true),
                (3, true, "5".into(), false),
            ];
    if !reaction_avatars_ok {
        failures.push(format!(
            "chat fixture: reaction avatars mismatch before={before_pills:?} after={after_pills:?}"
        ));
    }
    checks.insert(
        "chat_fixture_reaction_avatars".into(),
        json!({
            "before": format!("{before_pills:?}"),
            "after": format!("{after_pills:?}"),
            "passed": reaction_avatars_ok,
        }),
    );

    motion_and_memory(&fx, &history, out_dir, captures, failures, checks).await;
    history_contents(&fx, &history, failures, checks).await;
    composer_dialogs(main_window, &fx, &history, failures, checks).await;

    // What sets the chat pane's minimum width: the widest-minimum pieces inside it.
    let mut mins: Vec<(i32, String)> = find_all::<gtk::Widget>(history.upcast_ref())
        .iter()
        .filter(|w| w.is_visible())
        .map(|w| {
            let (min, _, _, _) = w.measure(gtk::Orientation::Horizontal, -1);
            let classes = w.css_classes().iter().map(|c| c.to_string()).collect::<Vec<_>>().join(".");
            let name = w.buildable_id().map(|s| s.to_string()).unwrap_or_default();
            (min, format!("{} #{} .{}", w.type_().name(), name, classes))
        })
        .collect();
    mins.sort_by(|a, b| b.0.cmp(&a.0));
    mins.dedup_by(|a, b| a.1 == b.1);
    let (history_min, _, _, _) = history.measure(gtk::Orientation::Horizontal, -1);
    checks.insert(
        "chat_fixture_min_widths".into(),
        json!({"history": history_min, "widest": mins.iter().take(40).map(|(m, n)| format!("{m} {n}")).collect::<Vec<_>>()}),
    );

    // Window sizes: wide, default, medium, folded and phone-narrow.
    let mut sizes = vec![];
    for (w, h, name) in [
        (1480, 900, "wide"),
        (900, 600, "default"),
        (700, 640, "medium"),
        (540, 720, "folded"),
        (380, 720, "narrow"),
    ] {
        fx.window.set_default_size(w, h);
        settle_ui(700).await;
        let split = find_descendant::<adw::NavigationSplitView>(fx.ui_session.upcast_ref());
        let collapsed = split.as_ref().is_some_and(|s| s.is_collapsed());
        let bubbles = find_all::<ui::MessageBubble>(history.upcast_ref())
            .iter()
            .filter(|b| b.is_mapped())
            .map(|b| b.width())
            .max()
            .unwrap_or(0);
        sizes.push(json!({
            "name": name,
            "requested": [w, h],
            "actual": [fx.window.width(), fx.window.height()],
            "collapsed": collapsed,
            "history_width": history.width(),
            "compact": history.qa_compact(),
            "widest_bubble": bubbles,
        }));
        capture(captures, failures, out_dir, &format!("chat_fixture_size_{name}.png"), &fx.window);
    }
    let fits_narrow = sizes
        .last()
        .and_then(|s| s["actual"][0].as_i64())
        .is_some_and(|w| w <= 400);
    if !fits_narrow {
        failures.push(format!("chat fixture: the window cannot shrink to 380 px wide: {sizes:?}"));
    }
    checks.insert("chat_fixture_sizes".into(), json!({"sizes": sizes, "fits_narrow": fits_narrow}));

    fx.window.close();
    style_manager.set_color_scheme(prev_scheme);
    settle_ui(200).await;
}


/// Which messages belong in a history, and what a new reply redraws.
async fn history_contents(
    fx: &Fixture,
    history: &ui::ChatHistory,
    failures: &mut Vec<String>,
    checks: &mut serde_json::Map<String, Value>,
) {
    let mut problems = Vec::<String>::new();
    let date = *fx.next_date.borrow() + 30;
    let arrive = |message| {
        fx.session
            .handle_update(Update::NewMessage(types::UpdateNewMessage { message }));
    };
    let confirm = |old_message_id, message| {
        fx.session.handle_update(Update::MessageSendSucceeded(
            types::UpdateMessageSendSucceeded { message, old_message_id },
        ));
    };
    let message = |id, topic: Option<i32>, pending| types::Message {
        topic_id: topic.map(|forum_topic_id| {
            enums::MessageTopic::Forum(types::MessageTopicForum { forum_topic_id })
        }),
        ..td_text_message(id, GROUP_CHAT, ME, date, "A note.", None, pending)
    };
    let scheduled = |id, pending| types::Message {
        date: 0,
        scheduling_state: Some(enums::MessageSchedulingState::SendWhenOnline),
        ..message(id, None, pending)
    };

    // Scheduled messages have no date yet: one that was scheduled, and one the server scheduled
    // although it was sent as usual.
    let list = model::ChatHistoryModel::new(&fx.session.chat(GROUP_CHAT));
    let [planned, sent, sent_id] = [server_id(5000) + 1, server_id(5000) + 2, server_id(5001)];
    arrive(scheduled(planned, true));
    let after_planned = list.loaded_message_count();
    arrive(message(sent, None, true));
    confirm(sent, scheduled(sent_id, false));
    let after_sent = list.loaded_message_count();
    if after_planned != 0 || after_sent != 0 {
        problems.push(format!("scheduled messages in the history: {after_planned}, {after_sent}"));
    }

    // The window of an open topic holds that topic only.
    list.set_thread_filter(7);
    let [own_topic, other_topic] = [server_id(5002), server_id(5003)];
    arrive(message(own_topic, Some(7), false));
    arrive(message(other_topic, Some(8), false));
    if list.loaded_message_count() != 1 {
        problems.push(format!("{} messages in the window of a topic with 1", list.loaded_message_count()));
    }
    fx.session.handle_update(Update::DeleteMessages(types::UpdateDeleteMessages {
        chat_id: GROUP_CHAT,
        message_ids: vec![own_topic, other_topic],
        is_permanent: true,
        from_cache: false,
    }));

    // A reply redraws the open thread it belongs to and no other, and is in it once.
    let other = fx.post(GROUP_CHAT, DEVON, "Lunch at noon?", None);
    let root = fx.post(GROUP_CHAT, MAYA, "Who can take the notes today?", None);
    let first = fx.post(GROUP_CHAT, DEVON, "I can.", Some(root));
    let second = fx.post(GROUP_CHAT, PRIYA, "Me too.", Some(root));
    settle_ui(300).await;
    history.open_message_thread(root);
    settle_ui(500).await;
    let replies = || -> Vec<gtk::Box> {
        find_all::<gtk::Box>(history.upcast_ref())
            .into_iter()
            .filter(|b| b.has_css_class("inline-sub-bubble") && b.is_mapped())
            .collect()
    };
    let before = replies();
    fx.post(GROUP_CHAT, PRIYA, "Fine with me.", Some(other));
    settle_ui(300).await;
    if before.len() != 2 || replies() != before {
        problems.push(format!("a reply elsewhere redrew an open thread of {}", before.len()));
    }
    let reply = |id, pending| {
        td_text_message(id, GROUP_CHAT, ME, date + 300, "I'll help.", Some(root), pending)
    };
    arrive(reply(server_id(5010) + 1, true));
    settle_ui(200).await;
    let pending = replies().len();
    confirm(server_id(5010) + 1, reply(server_id(5011), false));
    settle_ui(200).await;
    if pending != 3 || replies().len() != 3 {
        problems.push(format!("an own reply shows as {pending}, then {} of 3", replies().len()));
    }
    // A deleted reply leaves the open thread, the last one too.
    let mut left = vec![];
    for ids in [vec![first], vec![second, server_id(5011)]] {
        fx.session.handle_update(Update::DeleteMessages(types::UpdateDeleteMessages {
            chat_id: GROUP_CHAT,
            message_ids: ids,
            is_permanent: true,
            from_cache: false,
        }));
        settle_ui(200).await;
        left.push(replies().len());
    }
    if left != [2, 0] {
        problems.push(format!("an open thread shows {left:?} replies after deletions, not [2, 0]"));
    }
    history.set_thread_expanded(root, false);
    settle_ui(300).await;

    // A reply chosen while a message is edited goes with what was written before the edit.
    let bar = history.qa_chat_action_bar();
    let (entry, _) = bar.qa_mention_widgets();
    entry.insert_at_cursor("See you there");
    bar.edit_message_id(server_id(5011));
    entry.set_formatted_text(Some(model::BoxedFormattedText(types::FormattedText {
        text: "The message being edited".into(),
        entities: vec![],
    })));
    bar.reply_to_message_id(other);
    let written = entry.formatted_text().map(|text| text.0.text);
    if written.as_deref() != Some("See you there") || bar.replying_to() != other {
        problems.push(format!("a reply chosen while editing holds {written:?}"));
    }
    let _ = bar.activate_action("chat-action-bar.cancel-action", None);
    entry.set_formatted_text(None);
    settle_ui(200).await;

    checks.insert(
        "chat_fixture_history_contents".into(),
        json!({"passed": problems.is_empty(), "problems": problems}),
    );
    failures.extend(problems.into_iter().map(|p| format!("chat fixture: {p}")));
}

/// Another account can take the chat's place while a dialog of the composer is open. What the
/// dialog was opened for must still happen, so it holds the composer until it closes; and a message
/// for a view that is gone shows in the main window, unless it was a page of the sign-in.
async fn composer_dialogs(
    main_window: &ui::Window,
    fx: &Fixture,
    history: &ui::ChatHistory,
    failures: &mut Vec<String>,
    checks: &mut serde_json::Map<String, Value>,
) {
    let mut problems = Vec::<String>::new();
    let bar = history.qa_chat_action_bar();
    let (entry, _) = bar.qa_mention_widgets();
    // Only a written message can be scheduled.
    entry.insert_at_cursor("See you there");
    settle_ui(200).await;
    for name in ["create-poll", "share-location", "share-contact", "schedule-message"] {
        let (open, holders) = (gtk::Window::list_toplevels(), bar.ref_count());
        let _ = bar.activate_action(&format!("chat-action-bar.{name}"), None);
        let held = bar.ref_count() > holders;
        let dialog = gtk::Window::list_toplevels()
            .into_iter()
            .find(|window| !open.contains(window))
            .and_downcast::<gtk::Window>();
        let Some(dialog) = dialog else {
            problems.push(format!("{name} opens no dialog"));
            continue;
        };
        settle_ui(200).await;
        dialog.close();
        drop(dialog);
        settle_ui(200).await;
        if !held || bar.ref_count() > holders {
            problems.push(format!("{name}: holds the composer={held}, lets it go={}", bar.ref_count() <= holders));
        }
    }
    entry.set_formatted_text(None);

    let chats = main_window.client_manager_view().ancestor(adw::ToastOverlay::static_type());
    for (from, shows) in [
        (fx.window.clone().upcast::<gtk::Widget>(), true),
        (glib::Object::new::<ui::LoginOtherDevice>().upcast(), false),
    ] {
        let note = format!("A message from {}", from.type_().name());
        crate::utils::show_toast(&from, &note);
        settle_ui(200).await;
        let shown = chats.as_ref().is_some_and(|chats| {
            find_all::<gtk::Label>(chats).iter().any(|label| label.label() == note)
        });
        if shown != shows {
            problems.push(format!("{note}: shown={shown}"));
        }
    }

    checks.insert(
        "chat_fixture_composer_dialogs".into(),
        json!({"passed": problems.is_empty(), "problems": problems}),
    );
    failures.extend(problems.into_iter().map(|p| format!("chat fixture: {p}")));
}

/// How a jump marks its message, what Reduced Motion stops, the chat's own backgrounds, and that
/// closed panels and windows are freed.
async fn motion_and_memory(
    fx: &Fixture,
    history: &ui::ChatHistory,
    out_dir: &Path,
    captures: &mut Vec<Value>,
    failures: &mut Vec<String>,
    checks: &mut serde_json::Map<String, Value>,
) {
    let mut problems: Vec<String> = vec![];

    // A second jump to the same message starts its mark over: the first timer must not end it.
    let marked = find_all::<ui::ChatHistoryRow>(history.upcast_ref())
        .into_iter()
        .filter(|row| row.is_mapped())
        .find_map(|row| {
            let bubble = find_descendant::<ui::MessageBubble>(row.upcast_ref())?;
            Some((row, bubble))
        });
    if let Some((row, bubble)) = marked {
        row.trigger_jump_highlight();
        settle_ui(600).await;
        row.trigger_jump_highlight();
        settle_ui(600).await;
        if !bubble.has_css_class("jump-highlight") {
            problems.push("the second jump's mark ended with the first".into());
        }
        settle_ui(700).await;
        if bubble.has_css_class("jump-highlight") {
            problems.push("the mark of a jump never ends".into());
        }
    } else {
        problems.push("no message to jump to".into());
    }

    let settings = gtk::Settings::default().unwrap();
    if let Some(_reduced) = ReducedMotion::on() {
        if ui::motion::motion_allowed() || !settings.is_gtk_enable_animations() {
            problems.push("Reduced Motion is not followed".into());
        }
    }
    if !ui::motion::motion_allowed() {
        problems.push("motion stays off".into());
    }

    // Nothing ends a transition that never ran, so the old child has to go at once.
    settings.set_gtk_enable_animations(false);
    let bin: ui::AnimatedBin = glib::Object::new();
    bin.set_child(&gtk::Label::new(Some("old")));
    bin.set_child(&gtk::Label::new(Some("new")));
    let children = bin.first_child().map(|stack| stack.observe_children().n_items());
    if children != Some(1) {
        problems.push(format!("a replaced view stays in memory: {children:?} children"));
    }
    let map_window = ui::MapWindow::new(Some(fx.window.upcast_ref()));
    map_window.animate_center_marker();
    map_window.map().viewport().set_zoom_level(5.0);
    if !map_window.map().interactive() {
        problems.push("the map is locked after centring without animations".into());
    }
    map_window.destroy();
    settings.reset_property("gtk-enable-animations");

    // The chat's own gradients, in dark and light.
    let app_settings = crate::utils::ApsisSettings::default();
    if let Some(background) = find_descendant::<ui::Background>(history.upcast_ref()) {
        for mode in ["custom-gradient", "telegram-gradient"] {
            let _ = app_settings.set_string("chat-background-mode", mode);
            settle_ui(300).await;
            if !background.has_art() || background.has_css_class("fallback") {
                problems.push(format!("the background {mode} is not drawn"));
            }
        }
        let style_manager = adw::StyleManager::default();
        capture(captures, failures, out_dir, "chat_fixture_gradient_dark.png", &fx.window);
        style_manager.set_color_scheme(adw::ColorScheme::ForceLight);
        settle_ui(400).await;
        capture(captures, failures, out_dir, "chat_fixture_gradient_light.png", &fx.window);
        style_manager.set_color_scheme(adw::ColorScheme::ForceDark);
        app_settings.reset("chat-background-mode");
        settle_ui(300).await;
    }

    // Whatever was in a closed panel or window must be gone from memory.
    let mut closed: Vec<(String, glib::WeakRef<gtk::Widget>)> = vec![];
    // GTK keeps its one tooltip for the next widget that needs it.
    let tooltip = glib::Type::from_name("GtkTooltipWindow");
    let mut watch = |what: &str, root: &gtk::Widget| {
        for widget in find_all::<gtk::Widget>(root) {
            if tooltip.is_none_or(|tooltip| widget.ancestor(tooltip).is_none()) {
                closed.push((format!("{what}: {}", widget.type_()), widget.downgrade()));
            }
        }
    };
    if let Some(popover) = history.qa_chat_action_bar().qa_open_expressions() {
        settle_ui(200).await;
        let stack = find_descendant::<adw::ViewStack>(popover.upcast_ref()).unwrap();
        for tab in ["stickers", "gifs"] {
            let page = stack.child_by_name(tab).and_downcast::<adw::Bin>().unwrap();
            if page.child().is_some() {
                problems.push(format!("the {tab} tab is built before it is shown"));
            }
            stack.set_visible_child_name(tab);
            settle_ui(200).await;
            if page.child().is_none() {
                problems.push(format!("the {tab} tab stays empty"));
            }
        }
        watch("emoji panel", popover.upcast_ref());
        popover.popdown();
    }
    let parent = fx.window.upcast_ref::<gtk::Window>();
    ui::stories_window::present_stories_viewer(Some(parent), &fx.session, None);
    let gif_sources = crate::gif_repos::show_manage_gif_repos_dialog(Some(parent), || {});
    settle_ui(600).await;
    watch("GIF sources", gif_sources.upcast_ref());
    gif_sources.close();
    drop(gif_sources);
    for window in gtk::Window::list_toplevels() {
        if let Ok(window) = window.downcast::<adw::Window>() {
            if window.transient_for().as_ref() == Some(parent) {
                watch("stories", window.upcast_ref());
                window.close();
            }
        }
    }
    settle_ui(1000).await;
    let mut left: Vec<&str> =
        closed.iter().filter(|(_, w)| w.upgrade().is_some()).map(|(what, _)| what.as_str()).collect();
    left.dedup();
    if !left.is_empty() {
        problems.push(format!("still in memory after closing: {left:?}"));
    }
    if closed.len() < 100 {
        problems.push(format!("only {} widgets were watched", closed.len()));
    }

    let passed = problems.is_empty();
    checks.insert(
        "chat_fixture_motion_and_memory".into(),
        json!({"passed": passed, "problems": problems, "watched": closed.len()}),
    );
    failures.extend(problems.into_iter().map(|p| format!("chat fixture: {p}")));
}

/// The centre of `widget` in the coordinates of `window`'s surface (a full-screen window's
/// surface starts at the monitor's origin, so these are screen coordinates).
fn surface_point(widget: &impl IsA<gtk::Widget>, window: &adw::Window) -> (f64, f64) {
    let w = widget.as_ref();
    let (sx, sy) = window.surface_transform();
    w.compute_point(window, &gtk::graphene::Point::new(w.width() as f32 / 2.0, w.height() as f32 / 2.0))
        .map_or((-1.0, -1.0), |p| (f64::from(p.x()) + sx, f64::from(p.y()) + sy))
}

async fn wait_for_file(path: &Path, secs: u64) -> bool {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(secs) {
        if path.exists() {
            return true;
        }
        settle_ui(100).await;
    }
    false
}

fn mapped_popover_labels(root: &gtk::Widget) -> Vec<String> {
    find_all::<gtk::Label>(root)
        .iter()
        .filter(|l| l.is_mapped())
        .map(|l| l.text().to_string())
        .collect()
}

/// Real input, not handler calls: shows the fixture full screen in the sandbox's GNOME
/// Shell and writes an input script that `rd.py` plays through Mutter's RemoteDesktop
/// (touchpad axis events from a finger source, pointer buttons). Each phase ends with
/// the injector touching `<phase>.done`; the app checks the outcome and touches
/// `<phase>.ack`. APSIS_QA_ONLY=chat-live.
pub(crate) async fn qa_chat_live_input(
    main_window: &ui::Window,
    out_dir: &Path,
    captures: &mut Vec<Value>,
    failures: &mut Vec<String>,
    checks: &mut serde_json::Map<String, Value>,
) {
    let style_manager = adw::StyleManager::default();
    style_manager.set_color_scheme(adw::ColorScheme::ForceDark);
    let fx = build_fixture(main_window);
    fx.window.fullscreen();
    fx.window.present();
    settle_ui(800).await;
    fx.ui_session.select_chat(GROUP_CHAT);
    settle_ui(500).await;
    let Some(history) = fx.history() else {
        failures.push("live input: no ChatHistory".into());
        return;
    };
    for (sender, text) in GROUP_SCRIPT.iter() {
        fx.post(GROUP_CHAT, *sender, text, None);
    }
    settle_ui(800).await;
    let _ = history.activate_action("chat-history.scroll-down", None);
    settle_ui(500).await;
    let incoming = fx.post(GROUP_CHAT, MAYA, "Swipe me sideways to reply.", None);
    settle_ui(1200).await;

    let Some(row) = history_row_for(&history, incoming) else {
        failures.push("live input: the incoming row is not on screen".into());
        return;
    };
    let (rx, ry) = surface_point(&row, &fx.window);
    let maya_row = find_all::<gtk::Widget>(fx.ui_session.upcast_ref())
        .into_iter()
        .filter(|w| w.type_().name() == "ApsisSidebarRow" && w.is_mapped())
        .find(|r| {
            r.property::<Option<model::ChatListItem>>("item")
                .is_some_and(|i| i.chat_().id() == MAYA)
        });
    let compose = find_all::<gtk::MenuButton>(fx.ui_session.upcast_ref())
        .into_iter()
        .find(|b| b.icon_name().is_some_and(|n| n == "document-edit-symbolic"));
    let (mx, my) = maya_row.as_ref().map_or((-1.0, -1.0), |r| surface_point(r, &fx.window));
    let (cx, cy) = compose.as_ref().map_or((-1.0, -1.0), |b| surface_point(b, &fx.window));
    let window_size = (fx.window.width(), fx.window.height());

    let d = out_dir.display();
    let mut script = String::new();
    let home = |s: &mut String| s.push_str("move -6000 -6000\nsleep 80\n");
    // A: a sideways two-finger swipe on Maya's message.
    script.push_str("say phase A swipe\n");
    home(&mut script);
    script.push_str(&format!("move {rx:.0} {ry:.0}\nsleep 300\n"));
    for _ in 0..12 {
        script.push_str("axis -8 0 4\nsleep 16\n");
    }
    script.push_str(&format!("axis 0 0 5\nsleep 700\ntouch {d}/A.done\nwaitfile {d}/A.ack\n"));
    // B: a vertical two-finger scroll over the same message scrolls the history.
    script.push_str("say phase B vertical\n");
    for _ in 0..10 {
        script.push_str("axis 0 -14 4\nsleep 16\n");
    }
    script.push_str(&format!("axis 0 0 5\nsleep 900\ntouch {d}/B.done\nwaitfile {d}/B.ack\n"));
    // C: right-click Maya's chat in the list.
    script.push_str("say phase C right-click\n");
    home(&mut script);
    script.push_str(&format!(
        "move {mx:.0} {my:.0}\nsleep 250\nbutton 273 1\nsleep 60\nbutton 273 0\nsleep 800\ntouch {d}/C.done\nwaitfile {d}/C.ack\n"
    ));
    // D: click the compose button.
    script.push_str("say phase D compose\n");
    home(&mut script);
    script.push_str(&format!(
        "move {cx:.0} {cy:.0}\nsleep 250\nbutton 272 1\nsleep 60\nbutton 272 0\nsleep 800\ntouch {d}/D.done\nwaitfile {d}/D.ack\nsay done\n"
    ));
    let _ = std::fs::write(out_dir.join("live_script.txt"), &script);

    let mut result = serde_json::Map::new();
    result.insert(
        "targets".into(),
        json!({"incoming_row": [rx, ry], "maya_row": [mx, my], "compose": [cx, cy], "window": [window_size.0, window_size.1], "surface_transform": fx.window.surface_transform()}),
    );

    // A
    let a_done = wait_for_file(&out_dir.join("A.done"), 60).await;
    let replying = history.qa_chat_action_bar().replying_to();
    let pointer = history.qa_swipe_pointer();
    capture(captures, failures, out_dir, "live_A_after_swipe.png", &fx.window);
    let a_ok = a_done && replying == incoming && row.qa_swipe_offset() == 0.0;
    result.insert("A_swipe".into(), json!({"passed": a_ok, "done": a_done, "replying_to": replying, "message": incoming, "pointer_in_overlay": pointer}));
    let _ = history.qa_chat_action_bar().activate_action("chat-action-bar.cancel-action", None);
    settle_ui(300).await;
    let adj = find_all::<gtk::ListView>(history.upcast_ref())
        .into_iter()
        .find(|l| l.has_css_class("chat-history"))
        .and_then(|l| l.vadjustment());
    let before = adj.as_ref().map_or(-1.0, |a| a.value());
    let _ = std::fs::write(out_dir.join("A.ack"), "");

    // B
    let b_done = wait_for_file(&out_dir.join("B.done"), 60).await;
    let after = adj.as_ref().map_or(-1.0, |a| a.value());
    let b_reply = history.qa_chat_action_bar().replying_to();
    let b_ok = b_done && (after - before).abs() > 20.0 && b_reply == 0;
    result.insert("B_vertical".into(), json!({"passed": b_ok, "done": b_done, "value_before": before, "value_after": after, "replying_to": b_reply}));
    capture(captures, failures, out_dir, "live_B_after_scroll.png", &fx.window);
    let _ = std::fs::write(out_dir.join("B.ack"), "");

    // C
    let c_done = wait_for_file(&out_dir.join("C.done"), 60).await;
    let menu = fx
        .ui_session
        .upcast_ref::<gtk::Widget>()
        .clone();
    let popovers: Vec<gtk::PopoverMenu> = find_all::<gtk::PopoverMenu>(&menu).into_iter().filter(|p| p.is_mapped()).collect();
    let c_labels: Vec<String> = popovers.iter().flat_map(|p| mapped_popover_labels(p.upcast_ref())).collect();
    let c_ok = c_done
        && c_labels.iter().any(|l| l.contains("Delete Chat"))
        && c_labels.iter().any(|l| l.contains("Clear History"))
        && !c_labels.iter().any(|l| l.contains("Leave Group"));
    if let Some(p) = popovers.first() {
        capture(captures, failures, out_dir, "live_C_chat_menu.png", p);
        p.popdown();
    }
    result.insert("C_right_click".into(), json!({"passed": c_ok, "done": c_done, "menu_labels": c_labels}));
    settle_ui(300).await;
    let _ = std::fs::write(out_dir.join("C.ack"), "");

    // D
    let d_done = wait_for_file(&out_dir.join("D.done"), 60).await;
    let d_pop = compose.as_ref().and_then(|b| b.popover()).filter(|p| p.is_mapped());
    let d_labels = d_pop.as_ref().map(|p| mapped_popover_labels(p.upcast_ref())).unwrap_or_default();
    let d_ok = d_done && d_labels.iter().any(|l| l.contains("New Secret Chat")) && d_labels.iter().any(|l| l.contains("New Message"));
    if let Some(p) = d_pop.as_ref() {
        capture(captures, failures, out_dir, "live_D_compose_menu.png", p);
        p.popdown();
    }
    result.insert("D_compose".into(), json!({"passed": d_ok, "done": d_done, "menu_labels": d_labels}));
    let _ = std::fs::write(out_dir.join("D.ack"), "");

    for (phase, ok) in [("A swipe to reply", a_ok), ("B vertical scroll", b_ok), ("C right-click menu", c_ok), ("D compose menu", d_ok)] {
        if !ok {
            failures.push(format!("live input: {phase} failed"));
        }
    }
    checks.insert("chat_live_input".into(), Value::Object(result));
    settle_ui(300).await;
    fx.window.close();
}


/// Rows of the visible history that overlap one another (by more than 1 px).
fn overlapping_rows(history: &ui::ChatHistory) -> usize {
    let mut spans: Vec<(f32, f32)> = find_all::<ui::ChatHistoryRow>(history.upcast_ref())
        .iter()
        .filter(|r| r.is_mapped() && r.height() > 0)
        .filter_map(|r| r.compute_bounds(history))
        .map(|b| (b.y(), b.y() + b.height()))
        .collect();
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    spans.windows(2).filter(|w| w[1].0 < w[0].1 - 1.0).count()
}

/// Real data, offline: the account restored from a copied TDLib database in a sandbox
/// without network (TDLib cannot reach Telegram, so the copied key is never used
/// twice). Opens the most recent chats and measures, without screenshots of their
/// content: row overlaps, sender photo sizes and whether the chat fits at each window
/// size. APSIS_QA_ONLY=offline-probe.
pub(crate) async fn qa_offline_real_data(
    main_window: &ui::Window,
    failures: &mut Vec<String>,
    checks: &mut serde_json::Map<String, Value>,
) {
    main_window.set_default_size(1280, 820);
    main_window.present();
    let started = Instant::now();
    let mut session_ui: Option<ui::Session> = None;
    while started.elapsed() < Duration::from_secs(90) {
        session_ui = find_descendant::<ui::Session>(main_window.upcast_ref())
            .filter(|s| s.model().is_some());
        if session_ui.is_some() {
            break;
        }
        settle_ui(250).await;
    }
    let Some(session_ui) = session_ui else {
        failures.push("offline probe: the restored account never reached its chat list".into());
        return;
    };
    let session = session_ui.model().unwrap();
    settle_ui(3000).await;
    let list = session.main_chat_list();
    let n = list.n_items().min(15);
    let mut chats: Vec<model::Chat> = (0..n)
        .filter_map(|i| list.item(i).and_downcast::<model::ChatListItem>().map(|i| i.chat_()))
        .collect();
    chats.dedup_by_key(|c| c.id());
    let requests = || model::HISTORY_PAGE_REQUESTS.load(std::sync::atomic::Ordering::Relaxed);
    // A chat opened while the window is hidden must not page through its history.
    let mut hidden = json!({});
    if let Some(chat) = chats.get(chats.len().saturating_sub(1)) {
        main_window.set_visible(false);
        settle_ui(400).await;
        let r0 = requests();
        session_ui.select_chat(chat.id());
        settle_ui(4000).await;
        let r1 = requests();
        main_window.present();
        settle_ui(1500).await;
        let r2 = requests();
        hidden = json!({"requests_while_hidden": r1 - r0, "requests_after_shown": r2 - r1});
        if r1 - r0 > 2 {
            failures.push(format!("offline probe: {} history requests for a chat opened while hidden", r1 - r0));
        }
    }
    let mut per_chat = vec![];
    let mut total_overlaps = 0;
    let mut bad_photos = 0;
    for chat in &chats {
        let t0 = Instant::now();
        let r0 = requests();
        session_ui.select_chat(chat.id());
        settle_ui(1800).await;
        let r_open = requests() - r0;
        settle_ui(2000).await;
        let r_idle = requests() - r0 - r_open;
        if r_idle > 1 {
            failures.push(format!("offline probe: history kept loading while idle ({r_idle} requests)"));
        }
        let Some(history) = find_descendant::<ui::ChatHistory>(session_ui.upcast_ref()) else {
            continue;
        };
        let rows = find_all::<ui::ChatHistoryRow>(history.upcast_ref()).iter().filter(|r| r.is_mapped()).count();
        let overlaps = overlapping_rows(&history);
        let photos: Vec<i32> = find_all::<ui::Avatar>(history.upcast_ref())
            .iter()
            .filter(|a| a.is_mapped() && a.width() > 24 && a.ancestor(ui::MessageRow::static_type()).is_some())
            .map(|a| a.width())
            .collect();
        let off = photos.iter().filter(|w| **w != 42).count();
        total_overlaps += overlaps;
        bad_photos += off;
        let kind = ui::chat_actions::chat_kind(chat);
        // What sets this chat's minimum width (widget types and style classes only).
        let (history_min, _, _, _) = history.measure(gtk::Orientation::Horizontal, -1);
        let mut widest: Vec<(i32, String)> = vec![];
        if history_min > 300 {
            widest = find_all::<gtk::Widget>(history.upcast_ref())
                .iter()
                .filter(|w| w.is_visible())
                .map(|w| {
                    let (min, _, _, _) = w.measure(gtk::Orientation::Horizontal, -1);
                    let classes = w.css_classes().iter().map(|c| c.to_string()).collect::<Vec<_>>().join(".");
                    let id = w.buildable_id().map(|s| s.to_string()).unwrap_or_default();
                    (min, format!("{} #{} .{}", w.type_().name(), id, classes))
                })
                .filter(|(min, _)| *min > 280)
                .collect();
            widest.sort_by(|a, b| a.0.cmp(&b.0));
            widest.dedup_by(|a, b| a.1 == b.1);
        }
        let header_parts: Vec<String> = find_descendant::<adw::HeaderBar>(history.upcast_ref())
            .map(|hb| {
                find_all::<gtk::Widget>(hb.upcast_ref())
                    .iter()
                    .filter(|w| w.is_visible())
                    .map(|w| {
                        let (min, nat, _, _) = w.measure(gtk::Orientation::Horizontal, -1);
                        let classes = w.css_classes().iter().map(|c| c.to_string()).collect::<Vec<_>>().join(".");
                        let id = w.buildable_id().map(|s| s.to_string()).unwrap_or_default();
                        let chars = w.downcast_ref::<gtk::Label>().map(|l| l.text().chars().count()).unwrap_or(0);
                        format!("{min}/{nat} {} #{} .{} chars={chars}", w.type_().name(), id, classes)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let composer_parts: Vec<String> = find_descendant::<ui::ChatActionBar>(history.upcast_ref())
            .map(|bar| {
                find_all::<gtk::Button>(bar.upcast_ref())
                    .iter()
                    .filter(|w| w.is_mapped())
                    .map(|w| {
                        let (min, _, _, _) = w.measure(gtk::Orientation::Horizontal, -1);
                        format!("{min} {} #{}", w.type_().name(), w.buildable_id().map(|s| s.to_string()).unwrap_or_default())
                    })
                    .collect()
            })
            .unwrap_or_default();
        per_chat.push(json!({
            "composer_parts": composer_parts,
            "header_parts": header_parts,
            "history_min_width": history_min,
            "widest": widest.iter().take(25).map(|(m, n)| format!("{m} {n}")).collect::<Vec<_>>(),
            "kind": format!("{kind:?}"),
            "removal": format!("{:?}", ui::chat_actions::removal_for(chat)),
            "can_clear": ui::chat_actions::can_clear_history(chat),
            "rows": rows,
            "overlaps": overlaps,
            "sender_photos": photos.len(),
            "photos_not_42": off,
            "open_ms": t0.elapsed().as_millis() as u64,
            "history_requests_open": r_open,
            "history_requests_idle": r_idle,
        }));
    }
    // Window sizes on the last few chats: rows must re-measure, the chat must fit.
    let mut sizes = vec![];
    for (w, h) in [(1480, 900), (900, 600), (700, 640), (540, 720), (380, 720), (1100, 760)] {
        main_window.set_default_size(w, h);
        settle_ui(900).await;
        let mut size_overlaps = 0;
        for chat in chats.iter().take(4) {
            session_ui.select_chat(chat.id());
            settle_ui(900).await;
            if let Some(history) = find_descendant::<ui::ChatHistory>(session_ui.upcast_ref()) {
                size_overlaps += overlapping_rows(&history);
            }
        }
        total_overlaps += size_overlaps;
        let history = find_descendant::<ui::ChatHistory>(session_ui.upcast_ref());
        let history_w = history.as_ref().map_or(0, |h| h.width());
        let history_min = history.as_ref().map_or(0, |h| h.measure(gtk::Orientation::Horizontal, -1).0);
        let compact = history.as_ref().is_some_and(|h| h.qa_compact());
        if history_w > 0 && history_min > history_w {
            failures.push(format!("offline probe: the chat needs {history_min} px but has {history_w} px at {w}x{h}"));
        }
        sizes.push(json!({"requested": [w, h], "actual": [main_window.width(), main_window.height()], "history_width": history_w, "history_min": history_min, "compact": compact, "overlaps": size_overlaps}));
    }
    if total_overlaps > 0 {
        failures.push(format!("offline probe: {total_overlaps} overlapping message rows"));
    }
    if bad_photos > 0 {
        failures.push(format!("offline probe: {bad_photos} sender photos not 42 px"));
    }
    checks.insert(
        "offline_real_data".into(),
        json!({"chats": per_chat, "sizes": sizes, "total_overlaps": total_overlaps, "photos_not_42": bad_photos, "chat_count": chats.len(), "hidden_open": hidden}),
    );
}

/// Real data, offline: New Secret Chat from the compose menu, end to end. The picker's
/// `getContacts` makes TDLib describe each contact it has not described yet
/// (`updateUser`) just before its answer; 0.24.1 handled that answer before those
/// updates and aborted in `ClientStateSession::user`. Then the first ordinary contact
/// gets a secret chat: TDLib creates it locally (the key exchange never leaves the
/// sandbox), the chat opens and stays open for a while. Counts only: no names, ids or
/// screenshots. APSIS_QA_ONLY=offline-secret-chat.
pub(crate) async fn qa_offline_secret_chat(
    main_window: &ui::Window,
    failures: &mut Vec<String>,
    checks: &mut serde_json::Map<String, Value>,
) {
    main_window.set_default_size(1280, 820);
    main_window.present();
    let started = Instant::now();
    let mut session_ui: Option<ui::Session> = None;
    while started.elapsed() < Duration::from_secs(90) {
        session_ui = find_descendant::<ui::Session>(main_window.upcast_ref())
            .filter(|s| s.model().is_some());
        if session_ui.is_some() {
            break;
        }
        settle_ui(250).await;
    }
    let Some(session_ui) = session_ui else {
        failures.push("offline secret chat: the restored account never reached its chat list".into());
        return;
    };
    let session = session_ui.model().unwrap();
    settle_ui(3000).await;
    let users_before = session.known_user_count();

    let _ = session_ui.activate_action("session.new-secret-chat", None);
    let opened_at = Instant::now();
    let mut picker: Option<ui::ContactsWindow> = None;
    let mut contacts: Option<gtk::gio::ListStore> = None;
    while opened_at.elapsed() < Duration::from_secs(30) {
        picker = main_window
            .visible_dialog()
            .and_then(|d| d.downcast::<ui::ContactsWindow>().ok());
        contacts = picker.as_ref().and_then(|p| p.loaded_contacts());
        if contacts.is_some() {
            break;
        }
        settle_ui(100).await;
    }
    let picker_ms = opened_at.elapsed().as_millis() as u64;
    let users_after = session.known_user_count();
    let Some(picker) = picker else {
        failures.push("offline secret chat: New Secret Chat did not open the contact picker".into());
        return;
    };
    let Some(contacts) = contacts else {
        failures.push("offline secret chat: the picker never loaded the contacts".into());
        return;
    };
    let me = session.me_().id();
    let users: Vec<model::User> = (0..contacts.n_items())
        .filter_map(|i| contacts.item(i).and_downcast::<model::User>())
        .collect();
    let target = users
        .iter()
        .find(|u| u.id() != me && matches!(u.user_type().0, enums::UserType::Regular))
        .cloned();
    let Some(target) = target else {
        failures.push("offline secret chat: no ordinary contact to start a secret chat with".into());
        picker.force_close();
        return;
    };

    // What a click on the contact does (the row's activate handler closes the picker too).
    picker.emit_by_name::<()>("contact-activated", &[&target.id()]);
    picker.force_close();
    let started = Instant::now();
    let open_secret = || {
        find_descendant::<ui::ChatHistory>(session_ui.upcast_ref())
            .and_then(|h| h.chat())
            .filter(|c| matches!(c.chat_type(), model::ChatType::Secret(_)))
    };
    let mut opened = None;
    while started.elapsed() < Duration::from_secs(20) {
        opened = open_secret();
        if opened.is_some() {
            break;
        }
        settle_ui(100).await;
    }
    let open_ms = started.elapsed().as_millis() as u64;
    // Keep it open: state updates, the history fill and the chat list settle meanwhile.
    settle_ui(8000).await;
    let still_open = open_secret().is_some();
    let state = opened.as_ref().and_then(|c| match c.chat_type() {
        model::ChatType::Secret(s) => Some(match s.state() {
            model::SecretChatState::Pending => "pending",
            model::SecretChatState::Ready => "ready",
            model::SecretChatState::Closed => "closed",
        }),
        _ => None,
    });
    let in_list = opened.as_ref().is_some_and(|c| {
        let list = session.main_chat_list();
        (0..list.n_items())
            .filter_map(|i| list.item(i).and_downcast::<model::ChatListItem>())
            .any(|item| item.chat_().id() == c.id())
    });
    if opened.is_none() {
        failures.push("offline secret chat: the new secret chat did not open".into());
    } else if !still_open {
        failures.push("offline secret chat: the secret chat closed by itself".into());
    }
    checks.insert(
        "offline_secret_chat".into(),
        json!({
            "users_known_before_picker": users_before,
            "users_known_after_picker": users_after,
            "contacts": users.len(),
            "picker_load_ms": picker_ms,
            "secret_chat_opened": opened.is_some(),
            "open_ms": open_ms,
            "still_open_after_8s": still_open,
            "state": state,
            "in_main_list": in_list,
        }),
    );
}
