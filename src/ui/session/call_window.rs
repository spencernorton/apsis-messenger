//! Native call window for 1-on-1 voice/video calls and group video chats.
//!
//! The window owns TDLib call control (`createCall`, `acceptCall`,
//! `discardCall`, `joinGroupCall`, ...), the encrypted `tgcalls` signaling
//! relay (`sendCallSignalingData` + [`crate::calls::crypto`]), and one
//! [`crate::calls::engine::CallEngine`] media pipeline. `Session` drives it
//! through `handle_call_update`, `handle_signaling_data`,
//! `handle_group_call_update` and `handle_group_participant_update`; the
//! window also subscribes to the same session signals itself so it stays in
//! sync no matter which path an update takes (encrypted packets are
//! idempotent thanks to the signaling anti-replay window).

use std::cell::Cell;
use std::cell::OnceCell;
use std::cell::RefCell;
use std::collections::HashMap;
use std::time::Duration;
use std::time::Instant;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::gettext;
use glib::clone;
use gtk::glib;

use crate::calls::crypto;
use crate::calls::engine;
use crate::calls::ringtone;
use crate::calls::route;
use crate::calls::screencast;
use crate::calls::engine::EngineEvent;
use crate::calls::signaling;
use crate::i18n::gettext_f;
use crate::model;
use crate::portal;
use crate::strings;
use crate::utils;

#[derive(Clone, Copy, PartialEq, Eq)]
enum CallKind {
    P2p,
    Group,
}

#[derive(Clone)]
struct WindowState {
    kind: CallKind,
    // 1-on-1 call state.
    call_id: i32,
    peer_user_id: i64,
    is_outgoing: bool,
    is_video: bool,
    want_video: bool,
    engine_started: bool,
    ended: bool,
    // Group call state.
    chat_id: i64,
    group_call_id: i32,
    group_offer_had_video: bool,
    hand_raised: bool,
    joining: bool,
    /// The audio source of the newest join; an answer to an older one is ignored.
    join_source: i32,
    /// Whether Telegram last said that this account is muted for the whole group.
    muted_for_group: bool,
    /// The group call's route was accepted (see `choose_route`); no group
    /// media starts before that.
    group_route_accepted: bool,
    // Shared live-control state.
    status_text: String,
    connected_at: Option<Instant>,
    mic_muted: bool,
    speaker_muted: bool,
    camera_on: bool,
    screen_on: bool,
    recording: bool,
    /// How this call's media may leave the machine, decided before the call
    /// was placed or answered.
    route: Option<route::CallRoute>,
    /// What the peer last said about its microphone and camera.
    peer_media: Option<signaling::MediaState>,
    /// The last call state written to the log, so repeated updates log once.
    logged_state: String,
    /// What the media delivered since the last health line (see `log_media_health`).
    health: MediaHealth,
}

/// Frames and audio peaks counted between two media health lines in the log.
#[derive(Clone, Copy, Default)]
struct MediaHealth {
    own_frames: u32,
    others_frames: u32,
    mic_peak: f64,
    speaker_peak: f64,
    mic_readings: u32,
    speaker_readings: u32,
}

impl Default for WindowState {
    fn default() -> Self {
        Self {
            kind: CallKind::P2p,
            call_id: 0,
            peer_user_id: 0,
            is_outgoing: false,
            is_video: false,
            want_video: false,
            engine_started: false,
            ended: false,
            chat_id: 0,
            group_call_id: 0,
            group_offer_had_video: false,
            hand_raised: false,
            joining: false,
            join_source: 0,
            muted_for_group: false,
            group_route_accepted: false,
            status_text: String::new(),
            connected_at: None,
            mic_muted: false,
            speaker_muted: false,
            camera_on: false,
            screen_on: false,
            recording: false,
            route: None,
            peer_media: None,
            logged_state: String::new(),
            health: MediaHealth::default(),
        }
    }
}

struct Widgets {
    toast_overlay: adw::ToastOverlay,
    title_label: gtk::Label,
    status_label: gtk::Label,
    fingerprint_label: gtk::Label,
    quality_label: gtk::Label,
    stats_detail_label: gtk::Label,
    #[cfg_attr(not(feature = "qa"), allow(dead_code))] // read by the QA sandbox only
    stats_popover: gtk::Popover,
    #[cfg_attr(not(feature = "qa"), allow(dead_code))] // read by the QA sandbox only
    devices_popover: gtk::Popover,
    remote_picture: gtk::Picture,
    local_picture: gtk::Picture,
    pip_box: gtk::Box,
    audio_card: gtk::Box,
    audio_initials_label: gtk::Label,
    audio_name_label: gtk::Label,
    audio_subtitle_label: gtk::Label,
    incoming_bar: gtk::Box,
    participants_sidebar: gtk::Box,
    participants_list: gtk::ListBox,
    participants_count_label: gtk::Label,
    mic_button: gtk::ToggleButton,
    camera_button: gtk::ToggleButton,
    screen_button: gtk::ToggleButton,
    record_button: gtk::ToggleButton,
    hand_button: gtk::ToggleButton,
    speaker_button: gtk::ToggleButton,
    participants_button: gtk::ToggleButton,
    end_button: gtk::Button,
    mic_dropdown: gtk::DropDown,
    speaker_dropdown: gtk::DropDown,
    camera_dropdown: gtk::DropDown,
    mic_vu_bar: gtk::LevelBar,
    remote_vu_bar: gtk::LevelBar,
    peer_state_label: gtk::Label,
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub(crate) struct CallWindow {
        pub(super) session: glib::WeakRef<model::ClientStateSession>,
        pub(super) widgets: OnceCell<Widgets>,
        pub(super) state: RefCell<WindowState>,
        pub(super) engine: RefCell<Option<engine::CallEngine>>,
        /// The camera alone, before the call's media runs (see `start_camera_preview`).
        pub(super) preview: RefCell<Option<engine::CameraPreview>>,
        /// Only windows of a real call open the camera (not the QA demo windows).
        pub(super) preview_allowed: Cell<bool>,
        /// Bumped when a preview starts or stops: events of an older preview are dropped.
        pub(super) preview_generation: Cell<u64>,
        pub(super) ringtone: RefCell<Option<ringtone::RingtonePlayer>>,
        pub(super) crypto: RefCell<Option<crypto::SignalingEncryption>>,
        pub(super) participants:
            RefCell<HashMap<i64, tdlib::types::GroupCallParticipant>>,
        pub(super) mic_device_ids: RefCell<Vec<String>>,
        pub(super) speaker_device_ids: RefCell<Vec<String>>,
        pub(super) camera_device_ids: RefCell<Vec<String>>,
        pub(super) timers: RefCell<Vec<glib::SourceId>>,
        pub(super) refreshing_devices: Cell<bool>,
        /// The portal screen capture while a Wayland screen share runs.
        pub(super) screencast: RefCell<Option<screencast::ScreenCastSession>>,
        /// Signaling packets that arrived before the call's key (kept, bounded, and replayed).
        pub(super) early_signaling: RefCell<Vec<String>>,
        /// A rebuild of the participant list is already scheduled.
        pub(super) participants_dirty: Cell<bool>,
        /// The portal's screen picker is open.
        pub(super) screencast_pending: Cell<bool>,
        /// The desktop's question about the camera is open.
        pub(super) camera_pending: Cell<bool>,
    }

    // The engine and crypto handles intentionally do not print their
    // contents (media state and key material stay out of logs).
    impl std::fmt::Debug for CallWindow {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.debug_struct("CallWindow").finish_non_exhaustive()
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for CallWindow {
        const NAME: &'static str = "MessengerCallWindow";
        type Type = super::CallWindow;
        type ParentType = adw::Window;
    }

    impl ObjectImpl for CallWindow {
        fn constructed(&self) {
            self.parent_constructed();
            crate::theme::mark_reading_surface(&*self.obj());
            self.obj().setup_ui();
        }
    }

    impl WidgetImpl for CallWindow {}
    impl WindowImpl for CallWindow {}
    impl AdwWindowImpl for CallWindow {}
}

glib::wrapper! {
    pub(crate) struct CallWindow(ObjectSubclass<imp::CallWindow>)
        @extends gtk::Widget, gtk::Window, adw::Window;
}

thread_local! {
    /// The window of the newest call. Kept here and not in the main window's widgets: those are
    /// rebuilt with every account switch, and a call can also start from a profile window.
    static NEWEST: glib::WeakRef<CallWindow> = glib::WeakRef::new();
}

impl CallWindow {
    /// The window of the call that runs now, whichever account or window started it.
    pub(crate) fn running() -> Option<Self> {
        NEWEST.with(glib::WeakRef::upgrade).filter(Self::is_in_use)
    }

    /// Hangs up the running call. The task ends once Telegram has been told. A call that still
    /// rings here is left alone: another device can answer it.
    pub(crate) fn hang_up_running() -> Option<glib::JoinHandle<()>> {
        Self::running()
            .filter(|window| !window.widgets().incoming_bar.get_visible())?
            .end_call()
    }

    /// Closes the running call of an account that was removed. Telegram dropped the call with
    /// the account; the microphone and the camera would stay on.
    pub(crate) fn close_for_removed(client: &model::Client) {
        if let Some(window) = Self::running() {
            if window.session().map_or(true, |session| session.client_() == *client) {
                window.finish_call(gettext("Call ended"));
            }
        }
    }

    /// Creates a window for an existing (incoming or already-ringing)
    /// 1-on-1 call.
    pub(crate) fn new_p2p(
        parent: Option<&gtk::Window>,
        session: &model::ClientStateSession,
        call: &tdlib::types::Call,
    ) -> Self {
        let obj: Self = glib::Object::builder()
            .property("transient-for", parent)
            .build();
        {
            let mut state = obj.imp().state.borrow_mut();
            state.kind = CallKind::P2p;
            state.call_id = call.id;
            state.peer_user_id = call.user_id;
            state.is_outgoing = call.is_outgoing;
            state.is_video = call.is_video;
            state.want_video = call.is_video;
        }
        obj.imp().preview_allowed.set(true);
        obj.set_call_kind_label(call.is_video);
        log::info!(
            "call {}: window for an {} {} call",
            call.id,
            if call.is_outgoing { "outgoing" } else { "incoming" },
            if call.is_video { "video" } else { "voice" }
        );
        obj.init_common(session);
        obj.handle_call_update(call);
        // Shown by the session (`attach_call_window`), which keeps it hidden while the app is
        // locked: presenting here would flash the caller's name over the lock.
        obj
    }

    /// Creates a window and starts an outgoing 1-on-1 call via TDLib. The
    /// call id is adopted from the first matching `Update::Call`. One call at
    /// a time: a running call's window is shown instead.
    pub(crate) fn start_outgoing(
        parent: Option<&gtk::Window>,
        session: &model::ClientStateSession,
        user_id: i64,
        is_video: bool,
    ) {
        if let Some(running) = Self::running() {
            running.present();
            return;
        }
        let obj: Self = glib::Object::builder()
            .property("transient-for", parent)
            .build();
        {
            let mut state = obj.imp().state.borrow_mut();
            state.kind = CallKind::P2p;
            state.peer_user_id = user_id;
            state.is_outgoing = true;
            state.is_video = is_video;
            state.want_video = is_video;
        }
        obj.imp().preview_allowed.set(true);
        obj.set_call_kind_label(is_video);
        obj.init_common(session);
        obj.set_status(gettext("Calling…"));
        obj.present();

        let client_id = session.client_().id();
        utils::spawn(clone!(#[weak] obj, async move {
            // Asked, where it has to be, before anybody's phone rings.
            if is_video && obj.may_use_camera().await {
                // You see yourself while it rings, as in Telegram's own apps.
                obj.widgets().camera_button.set_active(true);
            }
            // How the media may leave this machine is settled before anything is sent.
            let Some(call_route) = obj.choose_route(true).await else {
                obj.finish_call(gettext("Call cancelled"));
                return;
            };
            let protocol = signaling::call_protocol(call_route.offers_p2p());
            log::info!(
                "call: placing a {} call (tgcalls {:?}, layers {}-{}, p2p {}, reflector {}, {})",
                if is_video { "video" } else { "voice" },
                protocol.library_versions,
                protocol.min_layer,
                protocol.max_layer,
                protocol.udp_p2p,
                protocol.udp_reflector,
                call_route.describe()
            );
            obj.imp().state.borrow_mut().route = Some(call_route);
            if obj.imp().state.borrow().ended {
                // Closed while the route was being settled: nothing was placed.
                return;
            }
            match tdlib::functions::create_call(user_id, protocol, is_video, client_id).await {
                Ok(tdlib::enums::CallId::CallId(created)) => obj.adopt_created_call(created.id),
                Err(e) => {
                    log::warn!("call: createCall failed: {} {}", e.code, e.message);
                    obj.toast(gettext_f(
                        "Could not start the call: {error}",
                        &[("error", &e.message)],
                    ));
                    // No call exists to end it later: this frees the camera preview and closes.
                    obj.finish_call(gettext("Call failed"));
                }
            }
        }));
    }

    /// The id `createCall` returned: this window's call from now on. A window
    /// closed before the id arrived has nothing to end the call with, so the
    /// call is discarded here.
    fn adopt_created_call(&self, call_id: i32) {
        let (ended, is_video, client_id) = {
            let mut state = self.imp().state.borrow_mut();
            if !state.ended && state.call_id == 0 {
                state.call_id = call_id;
            }
            (state.ended, state.is_video, self.client_id())
        };
        if ended {
            if let Some(client_id) = client_id {
                utils::spawn(async move {
                    let _ = tdlib::functions::discard_call(
                        call_id,
                        false,
                        String::new(),
                        0,
                        is_video,
                        0,
                        client_id,
                    )
                    .await;
                });
            }
            return;
        }
        // An update that arrived first is not lost: the session still holds it.
        if let Some(call) = self.session().and_then(|session| session.call(call_id)) {
            self.handle_call_update(&call);
        }
    }

    /// Creates a window for a group voice/video chat and joins it.
    pub(crate) fn new_group_call(
        parent: Option<&gtk::Window>,
        session: &model::ClientStateSession,
        chat_id: i64,
        group_call_id: i32,
        chat_title: String,
    ) -> Self {
        let obj: Self = glib::Object::builder()
            .property("transient-for", parent)
            .build();
        {
            let mut state = obj.imp().state.borrow_mut();
            state.kind = CallKind::Group;
            state.chat_id = chat_id;
            state.group_call_id = group_call_id;
        }
        obj.init_common(session);
        let resolved_title = if chat_title.is_empty() {
            let chat_id = obj.imp().state.borrow().chat_id;
            session
                .try_chat(chat_id)
                .map(|chat| chat.title())
                .filter(|title| !title.is_empty())
                .unwrap_or_else(|| gettext("Video Chat"))
        } else {
            chat_title
        };
        obj.set_title_text(&resolved_title);
        if let Some(widgets) = obj.imp().widgets.get() {
            widgets.participants_sidebar.set_visible(true);
            widgets.hand_button.set_visible(true);
            widgets.participants_button.set_visible(true);
            widgets.participants_button.set_active(true);
            widgets.fingerprint_label.set_label(&gettext("Server-encrypted"));
            widgets.fingerprint_label.set_visible(true);
            widgets
                .fingerprint_label
                .set_tooltip_text(Some(&gettext(
                    "Group calls are encrypted between you and Telegram's servers, not end-to-end.",
                )));
            widgets.end_button.set_label(&gettext("Leave"));
            // Known gap: a screen needs a join of its own, which the media engine cannot make.
            widgets.screen_button.set_visible(false);
        }
        obj.set_status(gettext("Joining video chat…"));

        // Seed from any state the session already holds, then refresh.
        if let Some(group_call) = session.group_call(group_call_id) {
            obj.handle_group_call_update(&group_call);
        }
        for participant in session.group_call_participants(group_call_id) {
            obj.handle_group_participant_update(group_call_id, &participant);
        }
        let client_id = session.client_().id();
        utils::spawn(clone!(#[weak] obj, async move {
            if let Ok(tdlib::enums::GroupCall::GroupCall(group_call)) =
                tdlib::functions::get_group_call(group_call_id, client_id).await
            {
                obj.handle_group_call_update(&group_call);
            }
        }));

        // The group's media goes to Telegram's servers over UDP, which no proxy
        // carries: with a proxy or Never connect directly on, joining needs an
        // explicit choice (or is refused) rather than going direct unasked.
        utils::spawn(clone!(#[weak] obj, async move {
            if obj.choose_route(false).await.is_some() {
                if !obj.imp().state.borrow().ended {
                    obj.imp().state.borrow_mut().group_route_accepted = true;
                    obj.start_group_engine(false);
                }
            } else {
                obj.abort_call(gettext("Call cancelled"));
            }
        }));
        // Shown by the session (`attach_call_window`), which holds it while the app is locked.
        obj
    }

    fn widgets(&self) -> &Widgets {
        self.imp()
            .widgets
            .get()
            .expect("CallWindow widgets are built in constructed()")
    }

    fn session(&self) -> Option<model::ClientStateSession> {
        self.imp().session.upgrade()
    }

    fn client_id(&self) -> Option<i32> {
        self.session().map(|session| session.client_().id())
    }

    fn toast(&self, title: String) {
        if let Some(widgets) = self.imp().widgets.get() {
            widgets.toast_overlay.add_toast(utils::toast(&title));
        }
    }

    fn init_common(&self, session: &model::ClientStateSession) {
        NEWEST.with(|newest| newest.set(Some(self)));
        self.imp().session.set(Some(session));
        self.refresh_device_lists();
        self.subscribe_session(session);
        self.start_timers();

        // Auto-record if the user opted in; the engine may not exist yet,
        // so this is applied again when the engine starts.
        if utils::setting_bool("call-record-by-default", false) {
            if let Some(widgets) = self.imp().widgets.get() {
                widgets.record_button.set_active(true);
            }
        }
    }

    fn subscribe_session(&self, session: &model::ClientStateSession) {
        // By call id, so the update that ends the call (which clears the
        // session's active call) still reaches this window.
        session.connect_call_updated(clone!(#[weak(rename_to = obj)] self, move |session, call_id| {
            if let Some(call) = session.call(call_id) {
                obj.handle_call_update(&call);
            }
        }));
        session.connect_new_call_signaling_data(
            clone!(#[weak(rename_to = obj)] self, move |_, call_id, data| {
                obj.handle_signaling_data(call_id, &data);
            }),
        );
        session.connect_group_call_updated(clone!(#[weak(rename_to = obj)] self, move |_, json| {
            match serde_json::from_str::<tdlib::types::GroupCall>(&json) {
                Ok(group_call) => obj.handle_group_call_update(&group_call),
                Err(e) => log::debug!("call window: ignoring bad group call JSON: {e}"),
            }
        }));
        session.connect_group_call_participant_updated(
            clone!(#[weak(rename_to = obj)] self, move |_, group_call_id, json| {
                match serde_json::from_str::<tdlib::types::GroupCallParticipant>(&json) {
                    Ok(participant) => {
                        obj.handle_group_participant_update(group_call_id, &participant)
                    }
                    Err(e) => {
                        log::debug!("call window: ignoring bad participant JSON: {e}")
                    }
                }
            }),
        );
    }

    fn start_timers(&self) {
        let duration_timer = glib::timeout_add_local(
            Duration::from_secs(1),
            clone!(#[weak(rename_to = obj)] self, #[upgrade_or] glib::ControlFlow::Break, move || {
                obj.refresh_status_label();
                glib::ControlFlow::Continue
            }),
        );
        let stats_timer = glib::timeout_add_local(
            Duration::from_secs(2),
            clone!(#[weak(rename_to = obj)] self, #[upgrade_or] glib::ControlFlow::Break, move || {
                if let Some(engine) = obj.imp().engine.borrow().as_ref() {
                    engine.request_stats();
                }
                glib::ControlFlow::Continue
            }),
        );
        let health_timer = glib::timeout_add_local(
            MEDIA_HEALTH_INTERVAL,
            clone!(#[weak(rename_to = obj)] self, #[upgrade_or] glib::ControlFlow::Break, move || {
                obj.log_media_health();
                glib::ControlFlow::Continue
            }),
        );
        let mut timers = self.imp().timers.borrow_mut();
        timers.push(duration_timer);
        timers.push(stats_timer);
        timers.push(health_timer);
    }

    fn stop_ringtone(&self) {
        if let Some(mut rt) = self.imp().ringtone.borrow_mut().take() {
            rt.stop();
        }
    }

    fn stop_timers(&self) {
        self.stop_ringtone();
        for timer in self.imp().timers.borrow_mut().drain(..) {
            timer.remove();
        }
    }
}

fn make_icon_label_button(icon_name: &str, label: &str) -> gtk::Button {
    let content = adw::ButtonContent::builder()
        .icon_name(icon_name)
        .label(label)
        .build();
    gtk::Button::builder().child(&content).build()
}

fn make_toggle_button(icon_name: &str, tooltip: &str) -> gtk::ToggleButton {
    let button = gtk::ToggleButton::builder()
        .icon_name(icon_name)
        .tooltip_text(tooltip)
        .build();
    button.add_css_class("circular");
    button
}

/// How often a running call writes its media health line.
/// Signaling packets kept from before the call's key, and the largest of them (base64).
const MAX_EARLY_SIGNALING: usize = 32;
const MAX_EARLY_SIGNALING_BYTES: usize = 192 * 1024;

const MEDIA_HEALTH_INTERVAL: Duration = Duration::from_secs(15);

fn make_pill_label(text: &str) -> gtk::Label {
    let label = gtk::Label::builder().label(text).build();
    label.add_css_class("caption");
    label.add_css_class("dim-label");
    label
}

impl CallWindow {
    fn setup_ui(&self) {
        self.set_default_size(780, 600);
        self.set_title(Some(&gettext("Call")));

        let toast_overlay = adw::ToastOverlay::new();
        let toolbar_view = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();

        let title_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(0)
            .build();
        let title_label = gtk::Label::builder()
            .label(gettext("Call"))
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        title_label.add_css_class("heading");
        let status_label = make_pill_label("");
        status_label.set_xalign(0.5);
        title_box.append(&title_label);
        title_box.append(&status_label);
        header.set_title_widget(Some(&title_box));

        let fingerprint_label = make_pill_label("");
        fingerprint_label.set_visible(false);
        fingerprint_label.set_tooltip_text(Some(&gettext(
            "End-to-end encryption fingerprint. Compare these emoji with your contact on a trusted channel to verify nobody is intercepting this call.",
        )));
        header.pack_end(&fingerprint_label);

        let quality_label = make_pill_label(&gettext("Connecting…"));
        let stats_detail_label = gtk::Label::builder()
            .label(gettext("Waiting for WebRTC RTCP statistics…"))
            .xalign(0.0)
            .wrap(true)
            .selectable(true)
            .build();
        stats_detail_label.add_css_class("monospace");
        stats_detail_label.add_css_class("caption");
        let stats_popover = gtk::Popover::new();
        let stats_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(8)
            .margin_top(10)
            .margin_bottom(10)
            .margin_start(12)
            .margin_end(12)
            .width_request(280)
            .build();
        let stats_heading = gtk::Label::builder()
            .label(gettext("Live Call Diagnostics"))
            .xalign(0.0)
            .build();
        stats_heading.add_css_class("heading");
        let ice_restart_btn = make_icon_label_button("view-refresh-symbolic", &gettext("Restart ICE Connection"));
        ice_restart_btn.add_css_class("flat");
        stats_box.append(&stats_heading);
        stats_box.append(&stats_detail_label);
        stats_box.append(&ice_restart_btn);
        stats_popover.set_child(Some(&stats_box));
        let quality_button = gtk::MenuButton::builder()
            .child(&quality_label)
            .popover(&stats_popover)
            .tooltip_text(gettext("Call Quality & Live WebRTC Stats"))
            .build();
        quality_button.add_css_class("flat");
        header.pack_end(&quality_button);

        // Header menu with the /opt/Telegram fallback handoff.
        let menu_popover = gtk::Popover::new();
        let menu_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .margin_top(8)
            .margin_bottom(8)
            .margin_start(8)
            .margin_end(8)
            .build();
        let handoff_button = make_icon_label_button(
            "call-start-symbolic",
            &gettext("Open in Telegram Desktop"),
        );
        handoff_button.set_tooltip_text(Some(&gettext(
            "Hand this call off to Telegram Desktop if the other side cannot use native WebRTC calls",
        )));
        handoff_button.set_visible(std::path::Path::new("/opt/Telegram/Telegram").exists());
        handoff_button.add_css_class("flat");
        menu_box.append(&handoff_button);
        menu_popover.set_child(Some(&menu_box));
        let menu_button = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .tooltip_text(gettext("More options"))
            .popover(&menu_popover)
            .build();
        header.pack_end(&menu_button);
        toolbar_view.add_top_bar(&header);

        // Main canvas: remote video, audio fallback card, local PiP.
        let overlay = gtk::Overlay::builder()
            .hexpand(true)
            .vexpand(true)
            .build();
        let remote_picture = gtk::Picture::builder()
            .can_shrink(true)
            .hexpand(true)
            .vexpand(true)
            .build();
        remote_picture.set_content_fit(gtk::ContentFit::Cover);
        let remote_viewport = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_width(false)
            .propagate_natural_height(false)
            .hexpand(true)
            .vexpand(true)
            .child(&remote_picture)
            .build();
        overlay.set_child(Some(&remote_viewport));

        let audio_card = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .margin_top(24)
            .margin_bottom(24)
            .margin_start(24)
            .margin_end(24)
            .width_request(248)
            .build();
        audio_card.add_css_class("card");
        let audio_inner = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(8)
            .halign(gtk::Align::Center)
            .margin_top(20)
            .margin_bottom(20)
            .margin_start(24)
            .margin_end(24)
            .build();
        let audio_initials_label = gtk::Label::builder().label("?").build();
        audio_initials_label.add_css_class("title-1");
        let audio_name_label = gtk::Label::builder()
            .label("")
            .wrap(true)
            .justify(gtk::Justification::Center)
            .max_width_chars(24)
            .build();
        audio_name_label.add_css_class("title-3");
        let audio_subtitle_label = make_pill_label(&gettext("Voice call"));
        audio_inner.append(&audio_initials_label);
        audio_inner.append(&audio_name_label);
        audio_inner.append(&audio_subtitle_label);
        audio_card.append(&audio_inner);
        overlay.add_overlay(&audio_card);

        // What the other person's microphone and camera are doing.
        let peer_state_label = make_pill_label("");
        peer_state_label.set_halign(gtk::Align::Start);
        peer_state_label.set_valign(gtk::Align::Start);
        peer_state_label.set_margin_top(12);
        peer_state_label.set_margin_start(12);
        peer_state_label.add_css_class("osd");
        peer_state_label.set_visible(false);
        overlay.add_overlay(&peer_state_label);

        let local_picture = gtk::Picture::builder()
            .can_shrink(true)
            .hexpand(true)
            .vexpand(true)
            .build();
        local_picture.set_content_fit(gtk::ContentFit::Cover);
        // Non-propagating viewport guarantees PiP stays hard-clamped to
        // 196x140 px even when fed 1080p/4K webcam textures.
        let pip_viewport = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Never)
            .propagate_natural_width(false)
            .propagate_natural_height(false)
            .width_request(196)
            .height_request(140)
            .child(&local_picture)
            .build();
        let pip_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .halign(gtk::Align::End)
            .valign(gtk::Align::End)
            .margin_end(14)
            .margin_bottom(14)
            .width_request(196)
            .height_request(140)
            .visible(false)
            .build();
        pip_box.add_css_class("card");
        pip_box.set_overflow(gtk::Overflow::Hidden);
        pip_box.append(&pip_viewport);
        overlay.add_overlay(&pip_box);

        // Group participants sidebar.
        let participants_sidebar = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .width_request(260)
            .margin_top(8)
            .margin_bottom(8)
            .margin_start(8)
            .margin_end(8)
            .visible(false)
            .build();
        let participants_count_label = gtk::Label::builder()
            .label(gettext("Participants"))
            .xalign(0.0)
            .build();
        participants_count_label.add_css_class("heading");
        let participants_list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .build();
        participants_list.add_css_class("boxed-list");
        let participants_scroll = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&participants_list)
            .build();
        participants_sidebar.append(&participants_count_label);
        participants_sidebar.append(&participants_scroll);

        let stage_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .hexpand(true)
            .vexpand(true)
            .build();
        stage_box.append(&overlay);
        stage_box.append(&participants_sidebar);

        // Incoming-call ringing bar.
        let incoming_bar = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .halign(gtk::Align::Center)
            .margin_top(10)
            .visible(false)
            .build();
        let accept_voice_button = make_icon_label_button(
            "call-start-symbolic",
            &gettext("Accept Voice"),
        );
        accept_voice_button.add_css_class("suggested-action");
        accept_voice_button.add_css_class("pill");
        let accept_video_button = make_icon_label_button(
            "camera-video-symbolic",
            &gettext("Accept Video"),
        );
        accept_video_button.add_css_class("suggested-action");
        accept_video_button.add_css_class("pill");
        let decline_button = make_icon_label_button(
            "call-stop-symbolic",
            &gettext("Decline"),
        );
        decline_button.add_css_class("destructive-action");
        decline_button.add_css_class("pill");
        incoming_bar.append(&accept_voice_button);
        incoming_bar.append(&accept_video_button);
        incoming_bar.append(&decline_button);

        // Active-call control dock.
        let mic_button = make_toggle_button(
            "audio-input-microphone-symbolic",
            &gettext("Mute microphone"),
        );
        let camera_button =
            make_toggle_button("camera-video-symbolic", &gettext("Turn camera on or off"));
        let screen_button =
            make_toggle_button("display-projector-symbolic", &gettext("Share your screen"));
        let record_button = make_toggle_button(
            "media-record-symbolic",
            &gettext("Record the other person's audio to a private local file (your microphone is not included)"),
        );
        let hand_button = gtk::ToggleButton::builder()
            .label("✋")
            .tooltip_text(gettext("Raise hand"))
            .visible(false)
            .build();
        hand_button.add_css_class("circular");
        let speaker_button =
            make_toggle_button("audio-volume-high-symbolic", &gettext("Mute speaker"));
        let participants_button = make_toggle_button(
            "system-users-symbolic",
            &gettext("Show participants"),
        );
        participants_button.set_visible(false);

        // Devices popover (microphone / speaker / camera selection).
        let mic_dropdown = gtk::DropDown::builder().hexpand(true).build();
        let speaker_dropdown = gtk::DropDown::builder().hexpand(true).build();
        let camera_dropdown = gtk::DropDown::builder().hexpand(true).build();
        let devices_popover = gtk::Popover::new();
        let devices_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .margin_top(10)
            .margin_bottom(10)
            .margin_start(12)
            .margin_end(12)
            .width_request(300)
            .build();
        let devices_title = gtk::Label::builder()
            .label(gettext("Call devices"))
            .xalign(0.0)
            .build();
        devices_title.add_css_class("heading");
        let mic_title = make_pill_label(&gettext("Microphone"));
        mic_title.set_xalign(0.0);
        let speaker_title = make_pill_label(&gettext("Speaker"));
        speaker_title.set_xalign(0.0);
        let camera_title = make_pill_label(&gettext("Camera"));
        camera_title.set_xalign(0.0);
        let refresh_devices_button = make_icon_label_button(
            "view-refresh-symbolic",
            &gettext("Refresh device list"),
        );
        refresh_devices_button.add_css_class("flat");
        devices_box.append(&devices_title);
        devices_box.append(&mic_title);
        devices_box.append(&mic_dropdown);
        devices_box.append(&speaker_title);
        devices_box.append(&speaker_dropdown);
        devices_box.append(&camera_title);
        devices_box.append(&camera_dropdown);
        devices_box.append(&refresh_devices_button);
        devices_box.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        let dsp_title = gtk::Label::builder()
            .label(gettext("Voice Clarity (WebRTC DSP)"))
            .xalign(0.0)
            .build();
        dsp_title.add_css_class("heading");
        let aec_check = gtk::CheckButton::builder()
            .label(gettext("Echo Cancellation (AEC3)"))
            .active(utils::setting_bool("call-echo-cancel", true))
            .build();
        let ns_check = gtk::CheckButton::builder()
            .label(gettext("Noise Suppression"))
            .active(utils::setting_bool("call-noise-suppression", true))
            .build();
        let agc_check = gtk::CheckButton::builder()
            .label(gettext("Auto Gain Control (AGC)"))
            .active(utils::setting_bool("call-auto-gain", true))
            .build();
        devices_box.append(&dsp_title);
        devices_box.append(&aec_check);
        devices_box.append(&ns_check);
        devices_box.append(&agc_check);
        devices_popover.set_child(Some(&devices_box));
        let devices_button = gtk::MenuButton::builder()
            .icon_name("preferences-system-symbolic")
            .tooltip_text(gettext("Microphone, speaker and camera"))
            .popover(&devices_popover)
            .build();
        devices_button.add_css_class("circular");

        let end_button = make_icon_label_button(
            "call-stop-symbolic",
            &gettext("End Call"),
        );
        end_button.add_css_class("destructive-action");
        end_button.add_css_class("pill");

        let dock = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .halign(gtk::Align::Center)
            .margin_top(10)
            .margin_bottom(12)
            .margin_start(12)
            .margin_end(12)
            .build();
        dock.append(&mic_button);
        dock.append(&camera_button);
        dock.append(&screen_button);
        dock.append(&record_button);
        dock.append(&hand_button);
        dock.append(&devices_button);
        dock.append(&speaker_button);
        dock.append(&participants_button);
        dock.append(&end_button);

        let content_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .build();
        let mic_vu_bar = gtk::LevelBar::for_interval(0.0, 1.0);
        mic_vu_bar.set_width_request(90);
        mic_vu_bar.set_valign(gtk::Align::Center);
        let remote_vu_bar = gtk::LevelBar::for_interval(0.0, 1.0);
        remote_vu_bar.set_width_request(90);
        remote_vu_bar.set_valign(gtk::Align::Center);
        let vu_strip = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(8)
            .halign(gtk::Align::Center)
            .margin_top(4)
            .build();
        vu_strip.append(&make_pill_label(&gettext("Mic")));
        vu_strip.append(&mic_vu_bar);
        vu_strip.append(&make_pill_label(&gettext("Remote")));
        vu_strip.append(&remote_vu_bar);

        content_box.append(&stage_box);
        content_box.append(&incoming_bar);
        content_box.append(&vu_strip);
        content_box.append(&dock);

        toolbar_view.set_content(Some(&content_box));
        toast_overlay.set_child(Some(&toolbar_view));
        self.set_content(Some(&toast_overlay));

        let widgets = Widgets {
            toast_overlay,
            title_label,
            status_label,
            fingerprint_label,
            quality_label,
            stats_detail_label,
            stats_popover,
            devices_popover,
            remote_picture,
            local_picture,
            pip_box,
            audio_card,
            audio_initials_label,
            audio_name_label,
            audio_subtitle_label: audio_subtitle_label.clone(),
            incoming_bar,
            participants_sidebar,
            participants_list,
            participants_count_label,
            mic_button: mic_button.clone(),
            camera_button: camera_button.clone(),
            screen_button: screen_button.clone(),
            record_button: record_button.clone(),
            hand_button: hand_button.clone(),
            speaker_button: speaker_button.clone(),
            participants_button: participants_button.clone(),
            end_button: end_button.clone(),
            mic_dropdown: mic_dropdown.clone(),
            speaker_dropdown: speaker_dropdown.clone(),
            camera_dropdown: camera_dropdown.clone(),
            mic_vu_bar,
            remote_vu_bar,
            peer_state_label,
        };
        let _ = self.imp().widgets.set(widgets);

        // --- Wire controls -------------------------------------------------
        accept_voice_button.connect_clicked(clone!(#[weak(rename_to = obj)] self, move |_| {
            obj.accept_incoming(false);
        }));
        accept_video_button.connect_clicked(clone!(#[weak(rename_to = obj)] self, move |_| {
            obj.accept_incoming(true);
        }));
        decline_button.connect_clicked(clone!(#[weak(rename_to = obj)] self, move |_| {
            obj.end_call();
        }));
        end_button.connect_clicked(clone!(#[weak(rename_to = obj)] self, move |_| {
            obj.end_call();
        }));
        handoff_button.connect_clicked(clone!(#[weak(rename_to = obj)] self, move |_| {
            obj.handoff_to_telegram();
        }));
        mic_button.connect_toggled(clone!(#[weak(rename_to = obj)] self, move |button| {
            obj.on_mic_toggled(button.is_active());
        }));
        camera_button.connect_toggled(clone!(#[weak(rename_to = obj)] self, move |button| {
            obj.on_camera_toggled(button.is_active());
        }));
        screen_button.connect_toggled(clone!(#[weak(rename_to = obj)] self, move |button| {
            obj.on_screen_toggled(button.is_active());
        }));
        record_button.connect_toggled(clone!(#[weak(rename_to = obj)] self, move |button| {
            obj.on_record_toggled(button.is_active());
        }));
        speaker_button.connect_toggled(clone!(#[weak(rename_to = obj)] self, move |button| {
            obj.on_speaker_toggled(button.is_active());
        }));
        hand_button.connect_toggled(clone!(#[weak(rename_to = obj)] self, move |button| {
            obj.on_hand_toggled(button.is_active());
        }));
        participants_button.connect_toggled(clone!(#[weak(rename_to = obj)] self, move |button| {
            obj.widgets()
                .participants_sidebar
                .set_visible(button.is_active());
        }));
        refresh_devices_button.connect_clicked(clone!(#[weak(rename_to = obj)] self, move |_| {
            obj.refresh_device_lists();
        }));
        ice_restart_btn.connect_clicked(clone!(#[weak(rename_to = obj)] self, move |_| {
            if let Some(eng) = obj.imp().engine.borrow().as_ref() {
                eng.restart_ice();
                obj.toast(gettext("ICE restart requested"));
            };
        }));
        let apply_dsp = clone!(#[weak(rename_to = obj)] self, #[weak] aec_check, #[weak] ns_check, #[weak] agc_check, move || {
            let dsp = engine::AudioDspConfig {
                echo_cancel: aec_check.is_active(),
                noise_suppression: ns_check.is_active(),
                auto_gain: agc_check.is_active(),
            };
            let settings = utils::ApsisSettings::default();
            for (k, v) in [
                ("call-echo-cancel", dsp.echo_cancel),
                ("call-noise-suppression", dsp.noise_suppression),
                ("call-auto-gain", dsp.auto_gain),
            ] {
                if utils::has_setting_key(&settings, k) {
                    let _ = settings.set_boolean(k, v);
                }
            }
            if let Some(eng) = obj.imp().engine.borrow().as_ref() {
                eng.set_audio_dsp(dsp);
            };
        });
        {
            let f = apply_dsp.clone();
            aec_check.connect_toggled(move |_| f());
        }
        {
            let f = apply_dsp.clone();
            ns_check.connect_toggled(move |_| f());
        }
        {
            let f = apply_dsp;
            agc_check.connect_toggled(move |_| f());
        }
        mic_dropdown.connect_selected_notify(clone!(#[weak(rename_to = obj)] self, move |dropdown| {
            let selected = dropdown.selected();
            let device = obj
                .imp()
                .mic_device_ids
                .borrow()
                .get(selected as usize)
                .cloned()
                .unwrap_or_default();
            obj.on_device_selected("call-audio-input-device", &device);
        }));
        speaker_dropdown.connect_selected_notify(clone!(#[weak(rename_to = obj)] self, move |dropdown| {
            let selected = dropdown.selected();
            let device = obj
                .imp()
                .speaker_device_ids
                .borrow()
                .get(selected as usize)
                .cloned()
                .unwrap_or_default();
            obj.on_device_selected("call-audio-output-device", &device);
        }));
        camera_dropdown.connect_selected_notify(clone!(#[weak(rename_to = obj)] self, move |dropdown| {
            let selected = dropdown.selected();
            let device = obj
                .imp()
                .camera_device_ids
                .borrow()
                .get(selected as usize)
                .cloned()
                .unwrap_or_default();
            obj.on_device_selected("call-video-device", &device);
        }));

        self.connect_close_request(clone!(#[weak(rename_to = obj)] self, #[upgrade_or] glib::Propagation::Proceed, move |_| {
            obj.cleanup_for_close();
            glib::Propagation::Proceed
        }));
    }
}

impl CallWindow {
    fn set_title_text(&self, title: &str) {
        let widgets = self.widgets();
        widgets.title_label.set_label(title);
        widgets.audio_name_label.set_label(title);
        widgets.audio_initials_label.set_label(&initials_of(title));
        self.set_title(Some(title));
    }

    fn set_status(&self, text: String) {
        self.imp().state.borrow_mut().status_text = text;
        self.refresh_status_label();
    }

    fn refresh_status_label(&self) {
        let Some(widgets) = self.imp().widgets.get() else {
            return;
        };
        let state = self.imp().state.borrow();
        let label = match state.connected_at {
            Some(started) if !state.ended => {
                let elapsed = started.elapsed().as_secs();
                let duration = format!("{:02}:{:02}", elapsed / 60, elapsed % 60);
                if state.status_text.is_empty() {
                    format!("{} · {duration}", gettext("Connected"))
                } else {
                    format!("{} · {duration}", state.status_text)
                }
            }
            _ => state.status_text.clone(),
        };
        drop(state);
        widgets.status_label.set_label(&label);
    }

    fn peer_display_name(&self, user_id: i64) -> String {
        self.session()
            .and_then(|session| session.try_user(user_id))
            .map(|user| strings::user_display_name(&user, true))
            .unwrap_or_else(|| format!("User #{user_id}"))
    }

    /// Reads the sound and camera devices on a worker thread (the sound
    /// server is asked through helper programs) and fills the lists when done.
    fn refresh_device_lists(&self) {
        if self.imp().widgets.get().is_none() {
            return;
        }
        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            let lists = gtk::gio::spawn_blocking(|| {
                (
                    engine::CallEngine::enumerate_audio_inputs(),
                    engine::CallEngine::enumerate_audio_outputs(),
                    engine::CallEngine::enumerate_video_devices(),
                )
            })
            .await;
            let Ok((inputs, outputs, cameras)) = lists else {
                log::warn!("call window: listing the call devices failed");
                return;
            };
            obj.fill_device_lists(inputs, outputs, cameras);
        }));
    }

    fn fill_device_lists(
        &self,
        inputs: Vec<(String, String)>,
        outputs: Vec<(String, String)>,
        cameras: Vec<(String, String)>,
    ) {
        let Some(widgets) = self.imp().widgets.get() else {
            return;
        };
        // Rebuilding dropdown models fires selected-notify; those synthetic
        // changes must not be persisted as user device choices.
        self.imp().refreshing_devices.set(true);
        fill_dropdown(
            &widgets.mic_dropdown,
            &self.imp().mic_device_ids,
            inputs,
            &utils::setting_string("call-audio-input-device", ""),
        );
        fill_dropdown(
            &widgets.speaker_dropdown,
            &self.imp().speaker_device_ids,
            outputs,
            &utils::setting_string("call-audio-output-device", ""),
        );
        fill_dropdown(
            &widgets.camera_dropdown,
            &self.imp().camera_device_ids,
            cameras,
            &utils::setting_string("call-video-device", ""),
        );
        self.imp().refreshing_devices.set(false);
    }

    fn on_device_selected(&self, key: &str, device: &str) {
        if self.imp().refreshing_devices.get() {
            return;
        }
        let settings = utils::ApsisSettings::default();
        if utils::has_setting_key(&settings, key) {
            let _ = settings.set_string(key, device);
        }
        let mic = Some(utils::setting_string("call-audio-input-device", ""))
            .filter(|value| !value.is_empty());
        let speaker = Some(utils::setting_string("call-audio-output-device", ""))
            .filter(|value| !value.is_empty());
        let camera = Some(utils::setting_string("call-video-device", ""))
            .filter(|value| !value.is_empty());
        if let Some(engine) = self.imp().engine.borrow().as_ref() {
            engine.set_device_preferences(mic, speaker, camera.clone());
        }
        if key != "call-video-device" {
            // The microphone chain is built when the media engine starts;
            // the saved choice applies from the next connection.
            self.toast(gettext("Audio device switched live"));
        }
        if key == "call-video-device" && self.imp().preview.borrow().is_some() {
            self.stop_camera_preview();
            self.start_camera_preview();
        }
        // Apply a camera change immediately by rebuilding the sender chain.
        let camera_on = self.imp().state.borrow().camera_on;
        if key == "call-video-device" && camera_on {
            if self.imp().state.borrow().kind == CallKind::Group {
                // A group call agrees on its media when it joins: the others would not get the
                // picture of a camera added later.
                self.start_group_engine(true);
            } else if let Some(engine) = self.imp().engine.borrow().as_ref() {
                let _ = engine.set_camera_enabled(false);
                if let Err(error) = engine.set_camera_enabled(true) {
                    self.toast(gettext_f(
                        "Could not switch camera: {error}",
                        &[("error", &error)],
                    ));
                    self.widgets().camera_button.set_active(false);
                }
            }
        }
    }


    #[cfg(feature = "qa")]
    pub(crate) fn new_sandbox_demo(
        parent: Option<&gtk::Window>,
        group_mode: bool,
        remote_tex: Option<&gtk::gdk::Texture>,
        local_tex: Option<&gtk::gdk::Texture>,
    ) -> Self {
        let mut builder = glib::Object::builder::<Self>();
        if let Some(p) = parent {
            builder = builder.property("transient-for", p);
        }
        let obj: Self = builder.build();
        let widgets = obj.widgets();
        if group_mode {
            obj.set_title_text("NorviOS Engineering Sync");
            obj.set_status("Group Video Chat · 4 participants · 04:18".to_string());
            widgets.quality_label.add_css_class("call-quality-excellent");
            widgets.quality_label.set_label("Excellent · 14 ms");
            widgets.stats_detail_label.set_label("Quality:   Excellent\nICE State: Connected (host)\nAudio:     Opus FEC+DTX (AEC3/NS/AGC)\nVideo:     H.264 (VA-API) [HW]\nRTT:       14 ms\nJitter:    1.8 ms\nLoss:      0.0%\nBitrate:   1150 kbps");
            widgets.incoming_bar.set_visible(true);
            widgets.hand_button.set_visible(true);
            widgets.participants_button.set_visible(true);
            widgets.participants_button.set_active(true);
            widgets.participants_sidebar.set_visible(true);
            widgets.participants_count_label.set_label("Participants (4)");
            for (name, badges) in [
                ("Spencer Norton (You)", vec!["Speaking", "🎥 Video"]),
                ("Alex Rivera", vec!["🎥 Video", "🖥 Sharing"]),
                ("Jordan Chen", vec!["✋ Raised"]),
                ("Samira Patel", vec!["🔇 Muted"]),
            ] {
                let row = gtk::ListBoxRow::new();
                row.set_selectable(false);
                row.set_activatable(false);
                let row_box = gtk::Box::builder()
                    .orientation(gtk::Orientation::Horizontal)
                    .spacing(6)
                    .margin_top(6)
                    .margin_bottom(6)
                    .margin_start(8)
                    .margin_end(8)
                    .build();
                let name_lbl = gtk::Label::builder()
                    .label(name)
                    .hexpand(true)
                    .xalign(0.0)
                    .ellipsize(gtk::pango::EllipsizeMode::End)
                    .build();
                row_box.append(&name_lbl);
                for b in badges {
                    let pill = make_pill_label(b);
                    if b == "Speaking" {
                        pill.add_css_class("accent");
                    }
                    row_box.append(&pill);
                }
                row.set_child(Some(&row_box));
                widgets.participants_list.append(&row);
            }
            widgets.mic_vu_bar.set_value(0.55);
            widgets.remote_vu_bar.set_value(0.35);
        } else {
            obj.set_title_text("Alex Rivera");
            obj.set_status("Connected · 02:47".to_string());
            widgets.fingerprint_label.set_label("🔐 🦊 🌈 🎸 🚀");
            widgets.fingerprint_label.set_visible(true);
            widgets.quality_label.add_css_class("call-quality-excellent");
            widgets.quality_label.set_label("Excellent · 18 ms");
            widgets.stats_detail_label.set_label(
                "Quality:   Excellent\nICE State: Connected (srflx)\nAudio:     Opus FEC+DTX · 48 kbps (AEC3/NS/AGC)\nVideo:     H.264 (VA-API) [HW] · RTX+ULPFEC\nRTT:       18 ms\nJitter:    2.1 ms\nLoss:      0.0%\nBitrate:   1180 kbps",
            );
            widgets.incoming_bar.set_visible(false);
            widgets.camera_button.set_active(true);
            if let Some(tex) = remote_tex {
                widgets.remote_picture.set_paintable(Some(tex));
                widgets.audio_card.set_visible(false);
            }
            if let Some(tex) = local_tex {
                widgets.local_picture.set_paintable(Some(tex));
                widgets.pip_box.set_visible(true);
            }
            widgets.mic_vu_bar.set_value(0.72);
            widgets.remote_vu_bar.set_value(0.58);
        }
        obj
    }

    #[cfg(feature = "qa")]
    pub(crate) fn qa_exercise_popovers(&self) {
        let w = self.widgets();
        w.stats_popover.popup();
        w.stats_popover.popdown();
        w.devices_popover.popup();
        w.devices_popover.popdown();
    }

    #[cfg(feature = "qa")]
    pub(crate) fn build_diagnostics_dsp_sandbox_window(
        parent: Option<&gtk::Window>,
        degraded_summary: &str,
    ) -> adw::Window {
        let win = adw::Window::builder()
            .title("Call Quality Diagnostics & Audio DSP")
            .default_width(860)
            .default_height(460)
            .build();
        if let Some(p) = parent {
            win.set_transient_for(Some(p));
        }
        let tv = adw::ToolbarView::new();
        let hb = adw::HeaderBar::new();
        let pill = make_pill_label("Excellent · 18 ms");
        pill.add_css_class("call-quality-excellent");
        hb.pack_end(&pill);
        tv.add_top_bar(&hb);

        let columns = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(16)
            .homogeneous(true)
            .margin_top(16)
            .margin_bottom(16)
            .margin_start(16)
            .margin_end(16)
            .build();

        // Left card: Live WebRTC Diagnostics & ICE Recovery (outer .card + padded inner box)
        let left_card = gtk::Box::new(gtk::Orientation::Vertical, 0);
        left_card.add_css_class("card");
        let left = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .margin_top(16)
            .margin_bottom(16)
            .margin_start(16)
            .margin_end(16)
            .build();
        let l_head = gtk::Label::builder()
            .label("Live WebRTC & Codec Diagnostics")
            .xalign(0.0)
            .build();
        l_head.add_css_class("heading");
        left.append(&l_head);
        let stats_lbl = gtk::Label::builder()
            .label(
                "Quality:   Excellent (DTLS-SRTP)\nICE Route: srflx (UDP + TURN/TLS)\nAudio:     Opus 48kHz · FEC + DTX + PLC\nAudio DSP: webrtcdsp AEC3 / NS / AGC\nVideo:     H.264 VA-API [HW] · RTX/FEC\nRTCP-FB:   NACK + PLI + FIR + TCC\nRTT / Jit: 18 ms / 2.1 ms\nPkt Loss:  0.0% (Adaptive 16–48 kbps)\nBitrate:   1180 kbps",
            )
            .xalign(0.0)
            .wrap(true)
            .build();
        stats_lbl.add_css_class("monospace");
        stats_lbl.add_css_class("caption");
        left.append(&stats_lbl);

        let stress_lbl = gtk::Label::builder()
            .label(degraded_summary)
            .xalign(0.0)
            .wrap(true)
            .build();
        stress_lbl.add_css_class("caption");
        stress_lbl.add_css_class("dim-label");
        left.append(&stress_lbl);

        let ice_btn = gtk::Button::builder()
            .label("Restart ICE Connection")
            .halign(gtk::Align::Start)
            .vexpand(true)
            .valign(gtk::Align::End)
            .build();
        ice_btn.add_css_class("pill");
        left.append(&ice_btn);
        left_card.append(&left);
        columns.append(&left_card);

        // Right column: Native Adwaita Audio DSP Controls + Devices card
        let right_col = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .build();
        let dsp_group = adw::PreferencesGroup::builder()
            .title("Audio DSP &amp; Voice Clarity")
            .build();
        for (title, sub, active) in [
            ("Echo Cancellation (AEC3)", "webrtcdsp + webrtcechoprobe active", true),
            ("Noise Suppression", "High-level background suppression", true),
            ("Automatic Gain Control", "Adaptive digital AGC + high-pass filter", true),
        ] {
            let row = adw::SwitchRow::builder()
                .title(title)
                .subtitle(sub)
                .active(active)
                .build();
            dsp_group.add(&row);
        }
        right_col.append(&dsp_group);

        let dev_card = gtk::Box::new(gtk::Orientation::Vertical, 0);
        dev_card.add_css_class("card");
        let dev_inner = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .margin_top(12)
            .margin_bottom(12)
            .margin_start(14)
            .margin_end(14)
            .build();
        let dev_title = gtk::Label::builder()
            .label("Mid-Call Hot-Swap Devices")
            .xalign(0.0)
            .build();
        dev_title.add_css_class("heading");
        dev_inner.append(&dev_title);
        let dev_list = gtk::Label::builder()
            .label("Mic:     PipeWire Default (Hot-Swap)\nSpeaker: PipeWire Default (AEC Probe)\nCamera:  V4L2 / PipeWire + VA-API H.264")
            .xalign(0.0)
            .wrap(true)
            .build();
        dev_list.add_css_class("monospace");
        dev_list.add_css_class("caption");
        dev_inner.append(&dev_list);
        dev_card.append(&dev_inner);
        right_col.append(&dev_card);
        columns.append(&right_col);

        tv.set_content(Some(&columns));
        win.set_content(Some(&tv));
        win
    }

    #[cfg(feature = "qa")]
    pub(crate) fn qa_exercise_controls(&self) -> (bool, bool, bool) {
        let w = self.widgets();
        w.mic_button.set_active(true);
        let mic_toggled = w.mic_button.is_active();
        w.mic_button.set_active(false);
        w.speaker_button.set_active(true);
        let spk_toggled = w.speaker_button.is_active();
        w.speaker_button.set_active(false);
        let parts_before = w.participants_sidebar.is_visible();
        w.participants_button.set_active(!parts_before);
        let parts_toggled = w.participants_sidebar.is_visible() != parts_before;
        w.participants_button.set_active(parts_before);
        (mic_toggled, spk_toggled, parts_toggled)
    }

    /// Whether this window is still running a call (1-on-1 or group).
    pub(crate) fn is_in_use(&self) -> bool {
        !self.imp().state.borrow().ended
    }

    /// Whether this is the window of that 1-on-1 call. Every account counts its own call ids.
    pub(crate) fn is_for_call(&self, session: &model::ClientStateSession, call_id: i32) -> bool {
        let state = self.imp().state.borrow();
        state.kind == CallKind::P2p
            && state.call_id == call_id
            && self.session().as_ref() == Some(session)
    }
}

/// "Microphone muted · Camera off" for what the peer reported, or nothing
/// when there is nothing to say (a voice call says nothing of the camera).
fn peer_media_text(media: &signaling::MediaState, video_call: bool) -> String {
    use signaling::VideoState;
    let mut parts: Vec<String> = Vec::new();
    if media.is_muted {
        parts.push(gettext("Microphone muted"));
    }
    match (media.video_state, media.screencast_state) {
        (_, VideoState::Active) => parts.push(gettext("Sharing screen")),
        (VideoState::Active, _) => {}
        (VideoState::Suspended, _) if video_call => parts.push(gettext("Camera paused")),
        (VideoState::Inactive, _) if video_call => parts.push(gettext("Camera off")),
        _ => {}
    }
    if media.is_battery_low {
        parts.push(gettext("Low battery"));
    }
    parts.join(" · ")
}

fn initials_of(title: &str) -> String {
    let initials: String = title
        .split_whitespace()
        .filter_map(|word| word.chars().next())
        .take(2)
        .collect::<String>()
        .to_uppercase();
    if initials.is_empty() {
        "?".to_string()
    } else {
        initials
    }
}

fn fill_dropdown(
    dropdown: &gtk::DropDown,
    ids_storage: &RefCell<Vec<String>>,
    devices: Vec<(String, String)>,
    current: &str,
) {
    let mut ids: Vec<String> = vec![String::new()];
    let mut labels: Vec<String> = vec![gettext("System default").to_string()];
    let mut selected = 0u32;
    for (index, (id, label)) in devices.into_iter().enumerate() {
        if id == current {
            selected = (index + 1) as u32;
        }
        ids.push(id);
        labels.push(label);
    }
    let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
    let model = gtk::StringList::new(&label_refs);
    *ids_storage.borrow_mut() = ids;
    dropdown.set_model(Some(&model));
    dropdown.set_selected(selected);
}

fn configured_device(key: &str) -> Option<String> {
    let value = utils::setting_string(key, "");
    if value.is_empty() {
        None
    } else {
        Some(value)
    }
}

impl CallWindow {
    fn spawn_engine_event_loop(
        &self,
        receiver: async_channel::Receiver<EngineEvent>,
    ) {
        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            while let Ok(event) = receiver.recv().await {
                obj.handle_engine_event(event);
            }
        }));
    }

    /// Starts the call's media. `false` when it could not start; the caller ends the call.
    fn start_p2p_engine(&self, ready: &tdlib::types::CallStateReady) -> bool {
        // The camera as the user left it: a video call switched to camera-off while it rang
        // connects with the camera off.
        let (is_outgoing, with_video, decided_route) = {
            let state = self.imp().state.borrow();
            (state.is_outgoing, state.want_video, state.route.clone())
        };
        let Some(call_route) = decided_route.or_else(|| route::fallback_route().ok()) else {
            // Never a direct connection by default: without a settled route there is no media.
            log::warn!("call: no route was settled for the media; not starting it");
            self.toast(gettext(
                "Calls are not routed through your proxy, so this call was not connected",
            ));
            return false;
        };
        // The engine opens the camera itself: a V4L2 device streams to one pipeline at a time.
        self.stop_camera_preview();
        let (sender, receiver) = async_channel::unbounded::<EngineEvent>();
        let config = engine::P2pCallConfig {
            servers: ready.servers.clone(),
            is_outgoing,
            with_video,
            audio_input_device: configured_device("call-audio-input-device"),
            audio_output_device: configured_device("call-audio-output-device"),
            video_device: configured_device("call-video-device"),
            dsp: engine::AudioDspConfig::from_settings(),
            prefer_hw_h264: false,
            impairment: None,
            route: call_route.clone(),
            allow_p2p: ready.allow_p2p,
        };
        match engine::CallEngine::start_p2p(config, sender) {
            Ok(engine) => {
                log::info!(
                    "call {}: media started ({}, {}, {}{})",
                    self.imp().state.borrow().call_id,
                    if is_outgoing { "caller" } else { "callee" },
                    if with_video { "camera on" } else { "camera off" },
                    call_route.describe(),
                    if call_route.relay_only(ready.allow_p2p) { ", relays only" } else { "" }
                );
                self.apply_mute_state(&engine);
                *self.imp().engine.borrow_mut() = Some(engine);
                self.spawn_engine_event_loop(receiver);
                if with_video {
                    // Only now that the engine is in place: it says whether its camera runs, and
                    // no preview opens the camera a second time.
                    if self.widgets().camera_button.is_active() {
                        self.switch_camera(true);
                    } else {
                        self.widgets().camera_button.set_active(true);
                    }
                }
                self.apply_record_by_default();
                true
            }
            Err(error) => {
                log::warn!("call: media could not start: {error}");
                self.toast(gettext_f(
                    "Could not start call media: {error}",
                    &[("error", &error)],
                ));
                false
            }
        }
    }

    /// Ends the call towards Telegram and closes the window with `status`: used
    /// when this end cannot carry the call.
    fn abort_call(&self, status: String) {
        let (call_id, is_video, client_id) = {
            let state = self.imp().state.borrow();
            (state.call_id, state.is_video, self.client_id())
        };
        if let (true, Some(client_id)) = (call_id != 0, client_id) {
            utils::spawn(async move {
                let _ = tdlib::functions::discard_call(
                    call_id,
                    false,
                    String::new(),
                    0,
                    is_video,
                    0,
                    client_id,
                )
                .await;
            });
        }
        self.finish_call(status);
    }

    /// Settles how this call's media may leave the machine. `None` when the
    /// call must not go ahead (refused, the user chose not to connect outside
    /// the proxy, or the Snap may not use the microphone); the reason has been shown.
    async fn choose_route(&self, wants_proxy_tunnel: bool) -> Option<route::CallRoute> {
        if self.imp().state.borrow().ended {
            // While the desktop asked about the camera.
            return None;
        }
        // A microphone that never opens would keep the call from connecting.
        if !crate::ui::helpers::allowed_by_snap(self, &["audio-record"]).await {
            return None;
        }
        let client_id = self.client_id()?;
        let inputs = route::current_inputs(client_id).await;
        match route::decide(&inputs, wants_proxy_tunnel) {
            route::RouteDecision::Direct => Some(route::CallRoute::default()),
            route::RouteDecision::ViaProxy(proxy) => {
                Some(route::CallRoute { proxy: Some(proxy), direct_confirmed: false })
            }
            route::RouteDecision::Refuse => {
                self.toast(gettext(
                    "Calls cannot go through your proxy, and Never connect directly is on, so no call can be made",
                ));
                None
            }
            route::RouteDecision::ConfirmDirect => {
                let dialog = adw::MessageDialog::new(
                    Some(self),
                    Some(&gettext("Calls are not routed through your proxy")),
                    Some(&gettext(
                        "Your proxy cannot carry call media. Continuing connects this call directly, which can show your IP address to Telegram's call servers and to the other person.",
                    )),
                );
                dialog.add_response("cancel", &gettext("_Cancel"));
                dialog.add_response("direct", &gettext("Call Directly"));
                dialog.set_response_appearance("direct", adw::ResponseAppearance::Destructive);
                dialog.set_default_response(Some("cancel"));
                dialog.set_close_response("cancel");
                (dialog.choose_future().await == "direct")
                    .then(|| route::CallRoute { proxy: None, direct_confirmed: true })
            }
        }
    }

    /// How this window's call is named in the log.
    fn log_label(&self) -> String {
        let state = self.imp().state.borrow();
        match state.kind {
            CallKind::Group => format!("group call {}", state.group_call_id),
            CallKind::P2p => format!("call {}", state.call_id),
        }
    }

    /// One line per `MEDIA_HEALTH_INTERVAL` while a real call runs: what the camera, the
    /// others' video, the microphone and the speaker delivered, or that no media runs at all.
    /// A call that "connects" but carries nothing shows here.
    fn log_media_health(&self) {
        if self.session().is_none() {
            return; // a QA demo window
        }
        let (ended, connected, camera_on, health) = {
            let mut state = self.imp().state.borrow_mut();
            let health = std::mem::take(&mut state.health);
            (state.ended, state.connected_at.is_some(), state.camera_on, health)
        };
        if ended {
            return;
        }
        let label = self.log_label();
        if self.imp().engine.borrow().is_none() {
            if connected || self.imp().state.borrow().kind == CallKind::Group {
                log::warn!("{label}: no call media is running");
            }
            return;
        }
        let secs = MEDIA_HEALTH_INTERVAL.as_secs();
        log::info!(
            "{label}: media in the last {secs} s: your camera {} frames ({}), others' video {} frames, mic {} readings peak {:.2}, speaker {} readings peak {:.2}",
            health.own_frames,
            if camera_on { "on" } else { "off" },
            health.others_frames,
            health.mic_readings,
            health.mic_peak,
            health.speaker_readings,
            health.speaker_peak
        );
        if health.mic_readings == 0 {
            log::warn!("{label}: no microphone readings: the microphone chain is not running");
        }
    }

    /// Shows the camera in the corner before the call's media runs: while a video call rings,
    /// or when the camera is switched on before the call is connected. Nothing starts once the
    /// media engine has (it owns the camera then), for a demo window, or after the call ended.
    fn start_camera_preview(&self) {
        let imp = self.imp();
        {
            let state = imp.state.borrow();
            if !imp.preview_allowed.get()
                || state.engine_started
                || state.ended
                || state.kind != CallKind::P2p
                || imp.engine.borrow().is_some()
                || imp.preview.borrow().is_some()
            {
                return;
            }
        }
        let (sender, receiver) = async_channel::unbounded::<EngineEvent>();
        match engine::CameraPreview::start(configured_device("call-video-device"), sender) {
            Ok(preview) => {
                imp.preview.replace(Some(preview));
                let generation = imp.preview_generation.get().wrapping_add(1);
                imp.preview_generation.set(generation);
                // Its own loop: a frame or failure still queued when this preview is stopped,
                // replaced or handed over to the call must not reach the call's camera.
                utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
                    while let Ok(event) = receiver.recv().await {
                        if obj.imp().preview_generation.get() != generation {
                            break;
                        }
                        obj.handle_engine_event(event);
                    }
                }));
            }
            Err(error) => {
                log::warn!("call camera: preview could not start: {error}");
                self.toast(gettext_f(
                    "Could not start the camera: {error}",
                    &[("error", &error)],
                ));
                self.widgets().camera_button.set_active(false);
            }
        }
    }

    fn stop_camera_preview(&self) {
        let imp = self.imp();
        imp.preview_generation.set(imp.preview_generation.get().wrapping_add(1));
        let stopped = imp.preview.borrow_mut().take().is_some();
        if stopped && self.imp().engine.borrow().is_none() {
            self.widgets().pip_box.set_visible(false);
        }
    }

    /// Starts the camera preview of an outgoing video call without TDLib, for the QA sandbox.
    #[cfg(feature = "qa")]
    pub(crate) fn qa_ringing_video_call(parent: Option<&gtk::Window>) -> Self {
        let mut builder = glib::Object::builder::<Self>();
        if let Some(parent) = parent {
            builder = builder.property("transient-for", parent);
        }
        let obj: Self = builder.build();
        {
            let mut state = obj.imp().state.borrow_mut();
            state.kind = CallKind::P2p;
            state.is_outgoing = true;
            state.is_video = true;
            state.want_video = true;
        }
        obj.imp().preview_allowed.set(true);
        obj.set_call_kind_label(true);
        obj.set_status(gettext("Calling…"));
        obj.widgets().camera_button.set_active(true);
        obj
    }

    fn set_call_kind_label(&self, is_video: bool) {
        self.widgets().audio_subtitle_label.set_label(&if is_video {
            gettext("Video call")
        } else {
            gettext("Voice call")
        });
    }

    /// What the QA sandbox reads of the self-view: (preview running, corner shown, frame size).
    #[cfg(feature = "qa")]
    pub(crate) fn qa_self_view(&self) -> (bool, bool, Option<(i32, i32)>) {
        let widgets = self.widgets();
        let size = widgets
            .local_picture
            .paintable()
            .map(|p| (p.intrinsic_width(), p.intrinsic_height()));
        (self.imp().preview.borrow().is_some(), widgets.pip_box.is_visible(), size)
    }

    /// Switches the camera button as the user would, for the QA sandbox; returns whether the
    /// call would now connect with the camera on.
    #[cfg(feature = "qa")]
    pub(crate) fn qa_set_camera(&self, on: bool) -> bool {
        self.widgets().camera_button.set_active(on);
        self.imp().state.borrow().want_video
    }

    /// Ends the preview as connecting a call does, for the QA sandbox.
    #[cfg(feature = "qa")]
    pub(crate) fn qa_hand_camera_over(&self) {
        self.imp().state.borrow_mut().engine_started = true;
        self.stop_camera_preview();
    }

    fn start_group_engine(&self, with_video: bool) {
        {
            // Every caller (join, rejoin, camera) passes through the route check.
            let state = self.imp().state.borrow();
            if state.ended || !state.group_route_accepted {
                log::info!("{}: group media not started (route not accepted or call ended)", self.log_label());
                return;
            }
        }
        self.stop_camera_preview();
        // Replace any previous engine (group rejoin / camera renegotiation).
        let previous = self.imp().engine.borrow_mut().take();
        if let Some(previous) = previous {
            // `stop` takes its time on another thread, and the new engine needs the camera now.
            let _ = previous.set_camera_enabled(false);
            previous.stop();
        }
        {
            let mut state = self.imp().state.borrow_mut();
            state.joining = true;
            // An answer still on its way is for the media that ended above.
            state.join_source = 0;
            state.group_offer_had_video = with_video;
            state.engine_started = false;
        }
        let (sender, receiver) = async_channel::unbounded::<EngineEvent>();
        let config = engine::GroupCallConfig {
            with_video,
            audio_input_device: configured_device("call-audio-input-device"),
            audio_output_device: configured_device("call-audio-output-device"),
            video_device: configured_device("call-video-device"),
            dsp: engine::AudioDspConfig::from_settings(),
        };
        let label = self.log_label();
        match engine::CallEngine::start_group(config, sender) {
            Ok(engine) => {
                log::info!(
                    "{label}: media started ({})",
                    if with_video { "camera on" } else { "camera off" }
                );
                self.imp().state.borrow_mut().engine_started = true;
                self.apply_mute_state(&engine);
                *self.imp().engine.borrow_mut() = Some(engine);
                self.spawn_engine_event_loop(receiver);
                self.apply_record_by_default();
            }
            Err(error) => {
                log::warn!("{label}: media could not start: {error}");
                self.imp().state.borrow_mut().joining = false;
                self.set_status(gettext("Media unavailable"));
                self.toast(gettext_f(
                    "Could not start call media: {error}",
                    &[("error", &error)],
                ));
            }
        }
    }

    fn apply_mute_state(&self, engine: &engine::CallEngine) {
        let (mic_muted, speaker_muted) = {
            let state = self.imp().state.borrow();
            (state.mic_muted, state.speaker_muted)
        };
        engine.set_mic_muted(mic_muted);
        engine.set_speaker_muted(speaker_muted);
    }

    fn apply_record_by_default(&self) {
        // The setting switched the Record button on when the window opened; since then the
        // button decides.
        if !self.imp().state.borrow().recording {
            return;
        }
        if let Some(engine) = self.imp().engine.borrow().as_ref() {
            match engine.toggle_recording(true) {
                Ok(Some(path)) => {
                    self.imp().state.borrow_mut().recording = true;
                    self.widgets().record_button.set_active(true);
                    self.toast(gettext_f(
                        "Recording the other person's audio to {path}",
                        &[("path", &path)],
                    ));
                }
                Ok(None) => {
                    // Armed: it starts with the other person's audio.
                    self.imp().state.borrow_mut().recording = true;
                    self.widgets().record_button.set_active(true);
                }
                Err(error) => log::warn!("call window: auto-record failed: {error}"),
            }
        }
    }

    fn handle_engine_event(&self, event: EngineEvent) {
        match event {
            EngineEvent::LocalSignaling(bytes) => self.relay_local_signaling(bytes),
            EngineEvent::LocalGroupJoinPayload {
                audio_source_id,
                payload_json,
            } => self.join_group_call_with_payload(audio_source_id, payload_json),
            EngineEvent::LocalVideoFrame(texture)
                if self.imp().preview.borrow().is_none() && !self.imp().state.borrow().camera_on =>
            {
                // A frame still on its way from a preview that was stopped.
                let _ = texture;
            }
            EngineEvent::LocalVideoFrame(texture) => {
                self.imp().state.borrow_mut().health.own_frames += 1;
                let widgets = self.widgets();
                widgets.local_picture.set_paintable(Some(&texture));
                widgets.pip_box.set_visible(true);
            }
            EngineEvent::RemoteVideoFrame(texture) => {
                self.imp().state.borrow_mut().health.others_frames += 1;
                let widgets = self.widgets();
                widgets.remote_picture.set_paintable(Some(&texture));
                widgets.audio_card.set_visible(false);
            }
            EngineEvent::ConnectionState(text) => {
                let mut state = self.imp().state.borrow_mut();
                if state.status_text != text {
                    log::info!("call {}: {text}", state.call_id);
                }
                if text.starts_with("Connected") {
                    state.connected_at.get_or_insert_with(Instant::now);
                }
                if state.kind == CallKind::Group
                    && state.status_text.contains("participants")
                    && text.starts_with("Connected")
                {
                    // Keep the richer group status; duration still accrues.
                } else {
                    state.status_text = text;
                }
                drop(state);
                self.refresh_status_label();
            }
            EngineEvent::StatsUpdate(snap) => {
                let widgets = self.widgets();
                for cls in [
                    "call-quality-excellent",
                    "call-quality-good",
                    "call-quality-fair",
                    "call-quality-poor",
                ] {
                    widgets.quality_label.remove_css_class(cls);
                }
                widgets.quality_label.add_css_class(snap.quality.css_class());
                let mut pill = vec![snap.quality.label().to_string()];
                if let Some(rtt) = snap.rtt_ms {
                    pill.push(format!("{rtt} ms"));
                }
                if let Some(loss) = snap.packet_loss_pct {
                    if loss > 0.0 {
                        pill.push(format!("{loss:.1}% loss"));
                    }
                }
                widgets.quality_label.set_label(&pill.join(" · "));

                let detail = format!(
                    "Quality:   {}
ICE State: {} ({})
Audio:     {} (AEC3/NS/AGC)
Video:     {}{}
RTT:       {}
Jitter:    {}
Loss:      {}
Buffer:    {} ms
Bitrate:   {}",
                    snap.quality.label(),
                    snap.ice_state,
                    snap.ice_candidate_type,
                    snap.audio_codec,
                    snap.video_codec,
                    if snap.hw_encoder { " [HW]" } else { "" },
                    snap.rtt_ms.map(|v| format!("{v} ms")).unwrap_or_else(|| "—".into()),
                    snap.jitter_ms.map(|v| format!("{v:.1} ms")).unwrap_or_else(|| "—".into()),
                    snap.packet_loss_pct.map(|v| format!("{v:.1}%")).unwrap_or_else(|| "0.0%".into()),
                    snap.playout_ms,
                    snap.bitrate_kbps.map(|v| format!("{v} kbps")).unwrap_or_else(|| "—".into()),
                );
                widgets.stats_detail_label.set_label(&detail);
            }
            EngineEvent::AudioLevels {
                local_level,
                remote_level,
                fresh,
            } => {
                {
                    // Only the chain that produced this reading counts: the other level is a
                    // cached value and says nothing about now.
                    let health = &mut self.imp().state.borrow_mut().health;
                    match fresh {
                        engine::LevelSource::Microphone => {
                            health.mic_peak = health.mic_peak.max(local_level);
                            health.mic_readings += 1;
                        }
                        engine::LevelSource::Speaker => {
                            health.speaker_peak = health.speaker_peak.max(remote_level);
                            health.speaker_readings += 1;
                        }
                    }
                }
                let widgets = self.widgets();
                widgets.mic_vu_bar.set_value(local_level.clamp(0.0, 1.0));
                widgets.remote_vu_bar.set_value(remote_level.clamp(0.0, 1.0));
            }
            EngineEvent::Error(message) => {
                log::warn!("call window: engine error: {message}");
                self.toast(message);
            }
            EngineEvent::EncryptionUnverified(reason) => {
                log::warn!("{}: ending the call, its encryption is not verified: {reason}", self.log_label());
                // Shown on the window the call came from: this one closes now.
                let parent = self.transient_for().or_else(|| utils::main_window().and_upcast());
                self.end_call();
                let dialog = adw::AlertDialog::new(
                    Some(&gettext("Call Ended")),
                    Some(&gettext(
                        "The other side's encryption could not be verified, so the call was ended \
                         before any of your audio or video was sent. Someone between you may have \
                         tried to listen in.",
                    )),
                );
                dialog.add_response("ok", &gettext("_OK"));
                dialog.set_close_response("ok");
                if let Some(parent) = parent {
                    dialog.present(Some(&parent));
                }
            }
            EngineEvent::PeerMediaState(media) => self.show_peer_media_state(media),
            EngineEvent::RecordingStarted(path) => {
                self.imp().state.borrow_mut().recording = true;
                self.toast(gettext_f(
                    "Recording the other person's audio to {path}",
                    &[("path", &path)],
                ));
            }
            // One failure can bring several messages; after the first the camera is off.
            EngineEvent::CameraFailed(_) if !self.widgets().camera_button.is_active() => {}
            EngineEvent::CameraFailed(message) => {
                self.toast(gettext_f(
                    "Could not start the camera: {error}",
                    &[("error", &message)],
                ));
                self.stop_camera_preview();
                // Off as far as the call and the others in it are concerned too.
                self.widgets().camera_button.set_active(false);
            }
            EngineEvent::ScreenShareFailed(_) if !self.widgets().screen_button.is_active() => {}
            EngineEvent::ScreenShareFailed(message) => {
                self.toast(gettext_f(
                    "Could not share the screen: {error}",
                    &[("error", &message)],
                ));
                self.widgets().screen_button.set_active(false);
            }
        }
    }

    /// Shows whether the other person's microphone is muted and camera is off.
    fn show_peer_media_state(&self, media: signaling::MediaState) {
        use signaling::VideoState;
        if self.imp().state.borrow().kind != CallKind::P2p {
            return;
        }
        let video_call = {
            let state = self.imp().state.borrow();
            state.is_video || state.camera_on
        };
        let text = peer_media_text(&media, video_call);
        let widgets = self.widgets();
        widgets.peer_state_label.set_label(&text);
        widgets.peer_state_label.set_visible(!text.is_empty());
        let video_on = media.video_state == VideoState::Active
            || media.screencast_state == VideoState::Active;
        // A voice call's card says it too.
        widgets.audio_subtitle_label.set_label(&if video_on || text.is_empty() {
            gettext("Voice call")
        } else {
            text
        });
        self.imp().state.borrow_mut().peer_media = Some(media);
    }

    fn relay_local_signaling(&self, plain: Vec<u8>) {
        let (call_id, client_id) = {
            let state = self.imp().state.borrow();
            (state.call_id, self.client_id())
        };
        let Some(client_id) = client_id else {
            return;
        };
        if call_id == 0 {
            log::warn!("call: signaling from the media before the call id is known; dropped");
            return;
        }
        if let Ok(message) = signaling::SignalingMessage::parse(&plain) {
            log::info!("call {call_id}: sending {}", message.summary());
        }
        let packet = {
            let mut crypto = self.imp().crypto.borrow_mut();
            let Some(crypto) = crypto.as_mut() else {
                log::warn!("call window: dropping signaling, encryption not ready");
                return;
            };
            crypto.encrypt_raw(&plain)
        };
        let data = crypto::encode_base64(&packet);
        utils::spawn(async move {
            if let Err(e) =
                tdlib::functions::send_call_signaling_data(call_id, data, client_id).await
            {
                log::warn!("call {call_id}: sendCallSignalingData failed: {} {}", e.code, e.message);
            }
        });
    }

    fn join_group_call_with_payload(&self, audio_source_id: i32, payload_json: String) {
        let (group_call_id, is_muted, with_video, client_id) = {
            let mut state = self.imp().state.borrow_mut();
            state.join_source = audio_source_id;
            (
                state.group_call_id,
                state.mic_muted,
                // It may have been switched off, or have failed, since the offer was made.
                state.group_offer_had_video && state.camera_on,
                self.client_id(),
            )
        };
        let Some(client_id) = client_id else {
            return;
        };
        log::info!(
            "group call {group_call_id}: joining (camera {}, mic {})",
            if with_video { "on" } else { "off" },
            if is_muted { "muted" } else { "on" }
        );
        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            let answer = tdlib::functions::join_video_chat(
                group_call_id,
                None,
                tdlib::types::GroupCallJoinParameters {
                    audio_source_id,
                    payload: payload_json,
                    is_muted,
                    is_my_video_enabled: with_video,
                },
                String::new(),
                client_id,
            )
            .await;
            let muted_now = {
                let mut state = obj.imp().state.borrow_mut();
                if state.ended || state.join_source != audio_source_id {
                    // Left, or joined anew with the camera, in the meantime.
                    return;
                }
                state.joining = false;
                state.mic_muted
            };
            // The reason is shown on the window the call came from: this one closes.
            let parent = obj.transient_for();
            let tell = |text: String| {
                if let Some(parent) = &parent {
                    utils::show_toast(parent, text);
                }
            };
            match answer {
                Ok(tdlib::enums::Text::Text(response)) => {
                    let result = obj
                        .imp()
                        .engine
                        .borrow()
                        .as_ref()
                        .map(|engine| engine.apply_remote_group_answer(&response.text));
                    match result {
                        Some(Ok(())) => {
                            log::info!("group call {group_call_id}: joined, Telegram's answer applied");
                            obj.set_status(gettext("Connecting ICE…"));
                            if muted_now != is_muted {
                                obj.tell_group_about_mute(muted_now);
                            }
                        }
                        Some(Err(error)) => {
                            log::warn!("group call {group_call_id}: Telegram's answer could not be applied: {error}");
                            tell(gettext_f(
                                "Could not apply the group call answer: {error}",
                                &[("error", &error)],
                            ));
                            obj.end_call();
                        }
                        None => log::warn!("group call {group_call_id}: Telegram's answer arrived without call media running"),
                    }
                }
                Err(e) => {
                    log::warn!("group call {group_call_id}: joinVideoChat failed: {} {}", e.code, e.message);
                    tell(gettext_f(
                        "Joining the video chat failed: {error}",
                        &[("error", &e.message)],
                    ));
                    // Without this the microphone stays on in a chat nobody hears.
                    obj.finish_call(gettext("Could not join the video chat"));
                }
            }
        }));
    }

    // --- Public update hooks (called by Session) ---------------------------

    pub(crate) fn handle_call_update(&self, call: &tdlib::types::Call) {
        {
            let mut state = self.imp().state.borrow_mut();
            if state.kind != CallKind::P2p || state.ended {
                return;
            }
            if state.call_id == 0 {
                // Outgoing window waiting for its call to appear.
                if !call.is_outgoing || call.user_id != state.peer_user_id {
                    return;
                }
                state.call_id = call.id;
                state.is_video = call.is_video;
            } else if call.id != state.call_id {
                return;
            }
            state.is_outgoing = call.is_outgoing;
        }

        let peer_name = self.peer_display_name(call.user_id);
        self.set_title_text(&peer_name);
        let widgets = self.widgets();

        let line = call_state_log_line(call);
        let changed = {
            let mut state = self.imp().state.borrow_mut();
            (state.logged_state != line).then(|| std::mem::replace(&mut state.logged_state, line.clone()))
        };
        if changed.is_some() {
            if matches!(call.state, tdlib::enums::CallState::Error(_)) {
                log::warn!("call {}: {line}", call.id);
            } else {
                log::info!("call {}: {line}", call.id);
            }
        }

        match &call.state {
            tdlib::enums::CallState::Pending(_) => {
                if self.imp().ringtone.borrow().is_none() {
                    let kind = if call.is_outgoing {
                        ringtone::RingtoneKind::OutgoingRingback
                    } else {
                        ringtone::RingtoneKind::Incoming
                    };
                    *self.imp().ringtone.borrow_mut() = Some(ringtone::RingtonePlayer::start_on(
                        kind,
                        configured_device("call-audio-output-device").as_deref(),
                    ));
                }
                if call.is_outgoing {
                    self.set_status(gettext("Ringing…"));
                    widgets.incoming_bar.set_visible(false);
                } else {
                    let incoming = if call.is_video {
                        gettext("Incoming video call…")
                    } else {
                        gettext("Incoming voice call…")
                    };
                    self.set_status(incoming);
                    widgets.incoming_bar.set_visible(true);
                }
            }
            tdlib::enums::CallState::ExchangingKeys => {
                self.stop_ringtone();
                widgets.incoming_bar.set_visible(false);
                self.set_status(gettext("Exchanging E2EE Keys…"));
            }
            tdlib::enums::CallState::Ready(ready) => {
                self.stop_ringtone();
                widgets.incoming_bar.set_visible(false);
                self.set_status(gettext("Connecting ICE…"));
                if !ready.emojis.is_empty() {
                    widgets
                        .fingerprint_label
                        .set_label(&format!("🔐 {}", ready.emojis.join(" ")));
                    widgets.fingerprint_label.set_visible(true);
                }
                if self.imp().state.borrow().engine_started {
                    return;
                }
                match crypto::decode_tdlib_key_base64(&ready.encryption_key) {
                    Ok(key) => {
                        *self.imp().crypto.borrow_mut() =
                            Some(crypto::SignalingEncryption::new(key, call.is_outgoing));
                        if self.start_p2p_engine(ready) {
                            self.imp().state.borrow_mut().engine_started = true;
                            self.replay_early_signaling();
                        } else {
                            // A call whose media cannot run is ended, not left to ring on.
                            self.abort_call(gettext("Media unavailable"));
                        }
                    }
                    Err(error) => {
                        log::warn!("call window: invalid call encryption key");
                        self.set_status(gettext("Encryption key error"));
                        self.toast(gettext_f(
                            "Could not read the call encryption key: {error}",
                            &[("error", &error)],
                        ));
                    }
                }
            }
            tdlib::enums::CallState::HangingUp => {
                self.set_status(gettext("Hanging up…"));
            }
            tdlib::enums::CallState::Discarded(_) => {
                self.finish_call(gettext("Call ended"));
            }
            tdlib::enums::CallState::Error(_) => {
                self.toast(gettext("The call ended with an error"));
                self.finish_call(gettext("Call error"));
            }
        }
    }

    /// Feeds the packets kept from before the call's key to the media.
    fn replay_early_signaling(&self) {
        let call_id = self.imp().state.borrow().call_id;
        let kept = std::mem::take(&mut *self.imp().early_signaling.borrow_mut());
        if !kept.is_empty() {
            log::info!("call {call_id}: replaying {} early signaling packet(s)", kept.len());
        }
        for data in kept {
            self.handle_signaling_data(call_id, &data);
        }
    }

    pub(crate) fn handle_signaling_data(&self, call_id: i32, data_b64: &str) {
        {
            let state = self.imp().state.borrow();
            // A window whose call id is not known yet cannot tell whose packet this is.
            if state.kind != CallKind::P2p
                || state.ended
                || state.call_id == 0
                || call_id != state.call_id
            {
                return;
            }
        }
        if self.imp().crypto.borrow().is_none() {
            // The packet beat the call's key: keep it (bounded) and replay it once
            // the media runs, since 7.0.0 does not resend.
            let mut early = self.imp().early_signaling.borrow_mut();
            if early.len() < MAX_EARLY_SIGNALING && data_b64.len() <= MAX_EARLY_SIGNALING_BYTES {
                early.push(data_b64.to_string());
                log::debug!("call {call_id}: signaling arrived before the call's key; kept");
            } else {
                log::warn!("call {call_id}: too much signaling before the call's key; dropped");
            }
            return;
        }
        let packet = match crypto::decode_base64_lenient(data_b64) {
            Ok(packet) => packet,
            Err(error) => {
                log::debug!("call window: ignoring undecodable signaling packet: {error}");
                return;
            }
        };
        let plain = {
            let mut crypto = self.imp().crypto.borrow_mut();
            let Some(crypto) = crypto.as_mut() else {
                return;
            };
            match crypto.decrypt_raw(&packet) {
                Ok(plain) => plain,
                Err(error) => {
                    // Duplicates relayed through both the session signal and
                    // Session's direct forwarding land here as replays.
                    log::debug!("call window: dropping signaling packet: {error}");
                    return;
                }
            }
        };
        match signaling::SignalingMessage::parse(&plain) {
            Ok(message) => {
                log::info!("call {call_id}: received {}", message.summary());
                if let Some(engine) = self.imp().engine.borrow().as_ref() {
                    engine.apply_remote_signaling(&message);
                } else {
                    log::warn!(
                        "call {call_id}: {} arrived before the call media started; dropped",
                        message.summary()
                    );
                }
            }
            Err(_) => {
                // A message an official client sends that this build cannot read. Its text is
                // not logged: it may carry addresses.
                log::warn!("call {call_id}: unreadable signaling message ({} bytes)", plain.len());
            }
        }
    }

    pub(crate) fn handle_group_call_update(&self, group_call: &tdlib::types::GroupCall) {
        {
            let state = self.imp().state.borrow();
            if state.kind != CallKind::Group
                || state.ended
                || group_call.id != state.group_call_id
            {
                return;
            }
        }
        if !group_call.title.is_empty() {
            self.set_title_text(&group_call.title);
        }
        let widgets = self.widgets();
        widgets
            .participants_count_label
            .set_label(&gettext_f(
                "Participants ({count})",
                &[("count", &group_call.participant_count.to_string())],
            ));

        let (was_connected, joining, camera_on) = {
            let state = self.imp().state.borrow();
            (
                state.connected_at.is_some(),
                state.joining,
                state.camera_on,
            )
        };
        if !group_call.is_active {
            log::info!("{}: the video chat is no longer active", self.log_label());
            if group_call.is_joined || was_connected {
                self.finish_call(gettext("Video chat ended"));
            }
            return;
        }

        let status = gettext_f(
            "Group Video Chat · {count} participants",
            &[("count", &group_call.participant_count.to_string())],
        );
        self.set_status(status);

        if group_call.need_rejoin && !joining {
            log::info!("{}: Telegram asks to rejoin; restarting the media", self.log_label());
            self.set_status(gettext("Reconnecting…"));
            self.start_group_engine(camera_on);
        }
    }

    pub(crate) fn handle_group_participant_update(
        &self,
        group_call_id: i32,
        participant: &tdlib::types::GroupCallParticipant,
    ) {
        {
            let state = self.imp().state.borrow();
            if state.kind != CallKind::Group || group_call_id != state.group_call_id {
                return;
            }
        }
        let key = participant_sender_key(&participant.participant_id);
        {
            let mut participants = self.imp().participants.borrow_mut();
            if participant.order.is_empty() {
                participants.remove(&key);
            } else {
                participants.insert(key, participant.clone());
            }
        }
        // Keep our own toggle in sync with the server's view (admins can
        // lower hands remotely).
        if participant.is_current_user {
            let changed = {
                let mut state = self.imp().state.borrow_mut();
                let changed = state.hand_raised != participant.is_hand_raised;
                state.hand_raised = participant.is_hand_raised;
                changed
            };
            if changed {
                self.widgets()
                    .hand_button
                    .set_active(participant.is_hand_raised);
            }
            // Only when Telegram's word changes: an update from before a click must not undo it.
            let muted = participant.is_muted_for_all_users;
            let changed = {
                let mut state = self.imp().state.borrow_mut();
                let changed = !participant.order.is_empty() && state.muted_for_group != muted;
                if changed {
                    state.muted_for_group = muted;
                    state.mic_muted = muted;
                }
                changed
            };
            if changed {
                self.widgets().mic_button.set_active(muted);
            }
        }
        self.schedule_participant_rebuild();
    }

    /// Rebuilds the list once for a burst of participant updates (a large chat
    /// sends hundreds as it connects), not once per update.
    fn schedule_participant_rebuild(&self) {
        if self.imp().participants_dirty.replace(true) {
            return;
        }
        glib::timeout_add_local_once(
            Duration::from_millis(150),
            clone!(#[weak(rename_to = obj)] self, move || {
                obj.imp().participants_dirty.set(false);
                obj.rebuild_participant_list();
            }),
        );
    }

    fn rebuild_participant_list(&self) {
        let widgets = self.widgets();
        let list = &widgets.participants_list;
        while let Some(child) = list.first_child() {
            list.remove(&child);
        }

        let mut participants: Vec<tdlib::types::GroupCallParticipant> =
            self.imp().participants.borrow().values().cloned().collect();
        participants.sort_by(|a, b| b.order.cmp(&a.order));

        for participant in &participants {
            let row = gtk::ListBoxRow::new();
            let row_box = gtk::Box::builder()
                .orientation(gtk::Orientation::Horizontal)
                .spacing(6)
                .margin_top(4)
                .margin_bottom(4)
                .margin_start(8)
                .margin_end(8)
                .build();
            let name = self.participant_display_name(participant);
            let name_label = gtk::Label::builder()
                .label(name)
                .xalign(0.0)
                .hexpand(true)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .build();
            row_box.append(&name_label);
            if participant.is_speaking {
                let badge = make_pill_label(&gettext("Speaking"));
                badge.add_css_class("accent");
                row_box.append(&badge);
            }
            if participant.is_hand_raised {
                row_box.append(&make_pill_label("✋ Raised"));
            }
            if participant.video_info.is_some() {
                row_box.append(&make_pill_label("🎥 Video"));
            }
            if participant.screen_sharing_video_info.is_some() {
                row_box.append(&make_pill_label("🖥 Sharing"));
            }
            if participant.is_muted_for_all_users || participant.is_muted_for_current_user {
                row_box.append(&make_pill_label("🔇 Muted"));
            }
            row.set_child(Some(&row_box));
            list.append(&row);
        }
    }

    fn participant_display_name(
        &self,
        participant: &tdlib::types::GroupCallParticipant,
    ) -> String {
        match &participant.participant_id {
            tdlib::enums::MessageSender::User(user) => {
                if participant.is_current_user {
                    format!("{} ({})", self.peer_display_name(user.user_id), gettext("You"))
                } else {
                    self.peer_display_name(user.user_id)
                }
            }
            tdlib::enums::MessageSender::Chat(chat) => self
                .session()
                .and_then(|session| session.try_chat(chat.chat_id))
                .map(|chat| chat.title())
                .unwrap_or_else(|| format!("Chat #{}", chat.chat_id)),
        }
    }
}

fn participant_sender_key(sender: &tdlib::enums::MessageSender) -> i64 {
    match sender {
        tdlib::enums::MessageSender::User(user) => user.user_id,
        tdlib::enums::MessageSender::Chat(chat) => chat.chat_id,
    }
}

impl CallWindow {
    fn accept_incoming(&self, with_video: bool) {
        let (call_id, client_id) = {
            let mut state = self.imp().state.borrow_mut();
            state.want_video = with_video;
            (state.call_id, self.client_id())
        };
        let Some(client_id) = client_id else {
            return;
        };
        if call_id == 0 {
            return;
        }
        if self.imp().state.borrow().route.is_some() {
            // Already answering (a second click).
            return;
        }
        self.widgets().incoming_bar.set_visible(false);
        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            // After a "no" the call is answered with the camera off.
            if with_video {
                obj.may_use_camera().await;
            }
            // How the media may leave this machine is settled before the call is answered.
            let Some(call_route) = obj.choose_route(true).await else {
                // Still ringing: the user can decline, or answer again.
                let ended = obj.imp().state.borrow().ended;
                obj.widgets().incoming_bar.set_visible(!ended);
                return;
            };
            if obj.imp().state.borrow().ended {
                return;
            }
            let protocol = signaling::call_protocol(call_route.offers_p2p());
            obj.imp().state.borrow_mut().route = Some(call_route);
            obj.set_status(gettext("Exchanging E2EE Keys…"));
            if let Err(e) = tdlib::functions::accept_call(call_id, protocol, client_id).await {
                obj.toast(gettext_f(
                    "Could not accept the call: {error}",
                    &[("error", &e.message)],
                ));
                obj.imp().state.borrow_mut().route = None;
                obj.widgets().incoming_bar.set_visible(true);
            }
        }));
    }

    /// The task, if there is one, ends once Telegram knows that the call is over.
    fn end_call(&self) -> Option<glib::JoinHandle<()>> {
        // cleanup_for_close discards the 1-on-1 call / leaves the group
        // call exactly once, stops the engine and cancels timers.
        let told = self.cleanup_for_close();
        self.close();
        told
    }

    /// Handles a remotely-ended call: stops media and closes shortly after,
    /// leaving the final status visible for a moment.
    fn finish_call(&self, status: String) {
        {
            let mut state = self.imp().state.borrow_mut();
            if state.ended {
                return;
            }
            state.ended = true;
        }
        log::info!("{}: window closing ({status})", self.log_label());
        // The ringtone and the timers end with the call, not with the window.
        self.stop_ringtone();
        self.stop_camera_preview();
        self.stop_engine();
        self.release_call_secrets();
        self.widgets().incoming_bar.set_visible(false);
        self.set_status(status);
        glib::timeout_add_local_once(
            Duration::from_millis(1400),
            clone!(#[weak(rename_to = obj)] self, move || {
                // Not `close()`: it does nothing for a window that was never shown (a call
                // missed behind the lock).
                obj.cleanup_for_close();
                obj.destroy();
            }),
        );
    }

    /// Drops the call's key and any share of the screen as soon as the call is over.
    fn release_call_secrets(&self) {
        *self.imp().crypto.borrow_mut() = None;
        self.imp().early_signaling.borrow_mut().clear();
        *self.imp().screencast.borrow_mut() = None;
    }

    fn stop_engine(&self) {
        if let Some(engine) = self.imp().engine.borrow_mut().take() {
            engine.stop();
        }
        self.imp().state.borrow_mut().engine_started = false;
    }

    fn cleanup_for_close(&self) -> Option<glib::JoinHandle<()>> {
        if self.imp().state.borrow().recording {
            if let Some(engine) = self.imp().engine.borrow().as_ref() {
                let _ = engine.toggle_recording(false);
            }
        }
        self.stop_camera_preview();
        self.stop_engine();
        self.stop_timers();
        self.release_call_secrets();
        // Open, it would wait for its answer for ever and keep this window in memory.
        if let Some(dialog) = self.visible_dialog() {
            dialog.force_close();
        }

        // If the window is closed while the call is still live, make sure
        // TDLib is told to end it (end_call takes this same path, so guard
        // against double-discard with `ended`).
        let was_ended = {
            let mut state = self.imp().state.borrow_mut();
            std::mem::replace(&mut state.ended, true)
        };
        if was_ended {
            return None;
        }
        log::info!("{}: left (window closed)", self.log_label());
        let (kind, call_id, group_call_id, is_video, duration) = {
            let state = self.imp().state.borrow();
            let duration = state
                .connected_at
                .map(|started| started.elapsed().as_secs() as i32)
                .unwrap_or(0);
            (
                state.kind,
                state.call_id,
                state.group_call_id,
                state.is_video,
                duration,
            )
        };
        let client_id = self.client_id()?;
        Some(glib::spawn_future_local(async move {
            match kind {
                CallKind::P2p => {
                    if call_id != 0 {
                        let _ = tdlib::functions::discard_call(
                            call_id,
                            false,
                            String::new(),
                            duration,
                            is_video,
                            0,
                            client_id,
                        )
                        .await;
                    }
                }
                CallKind::Group => {
                    if group_call_id != 0 {
                        let _ =
                            tdlib::functions::leave_group_call(group_call_id, client_id).await;
                    }
                }
            }
        }))
    }

    fn handoff_to_telegram(&self) {
        if !std::path::Path::new("/opt/Telegram/Telegram").exists() {
            self.toast(gettext("Telegram Desktop is not installed at /opt/Telegram"));
            return;
        }
        match telegram_handoff_command().spawn() {
            Ok(_) => self.toast(gettext("Launched Telegram Desktop for call media")),
            Err(error) => self.toast(gettext_f(
                "Could not launch /opt/Telegram: {error}",
                &[("error", &error.to_string())],
            )),
        }
    }

    // --- Control toggles ---------------------------------------------------

    fn send_media_state(&self) {
        let state = self.imp().state.borrow();
        let (muted, camera, screen) = (state.mic_muted, state.camera_on, state.screen_on);
        drop(state);
        if let Some(engine) = self.imp().engine.borrow().as_ref() {
            engine.send_media_state(muted, camera, screen);
        }
    }

    fn on_mic_toggled(&self, muted: bool) {
        let (by_telegram, in_group) = {
            let mut state = self.imp().state.borrow_mut();
            let by_telegram = std::mem::replace(&mut state.mic_muted, muted) == muted;
            // While joining, the group learns it from the join or right after it.
            let in_group = state.kind == CallKind::Group && state.join_source != 0 && !state.joining;
            (by_telegram, in_group)
        };
        if in_group && !by_telegram {
            self.tell_group_about_mute(muted);
        }
        if let Some(engine) = self.imp().engine.borrow().as_ref() {
            engine.set_mic_muted(muted);
        }
        self.widgets().mic_button.set_icon_name(if muted {
            "microphone-disabled-symbolic"
        } else {
            "audio-input-microphone-symbolic"
        });
        self.send_media_state();
    }

    fn tell_group_about_mute(&self, muted: bool) {
        let group_call_id = self.imp().state.borrow().group_call_id;
        let (Some(client_id), Some(participant_id)) = (self.client_id(), self.own_sender()) else {
            return;
        };
        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            if let Err(e) = tdlib::functions::toggle_group_call_participant_is_muted(
                group_call_id,
                participant_id,
                muted,
                client_id,
            )
            .await
            {
                obj.toast(gettext_f(
                    "Could not update your microphone in the group: {error}",
                    &[("error", &e.message)],
                ));
                if !muted {
                    // Still muted for the group, for example by an admin: the button says so.
                    obj.imp().state.borrow_mut().mic_muted = true;
                    obj.widgets().mic_button.set_active(true);
                }
            }
        }));
    }

    /// This account as a member of a group call.
    fn own_sender(&self) -> Option<tdlib::enums::MessageSender> {
        let user_id = self.session()?.me_().id();
        Some(tdlib::enums::MessageSender::User(tdlib::types::MessageSenderUser { user_id }))
    }

    fn on_speaker_toggled(&self, muted: bool) {
        self.imp().state.borrow_mut().speaker_muted = muted;
        if let Some(engine) = self.imp().engine.borrow().as_ref() {
            engine.set_speaker_muted(muted);
        }
        self.widgets().speaker_button.set_icon_name(if muted {
            "audio-volume-muted-symbolic"
        } else {
            "audio-volume-high-symbolic"
        });
    }

    /// Whether the camera may be used, for which the desktop may have to ask. After a "no" the
    /// call goes on without it.
    async fn may_use_camera(&self) -> bool {
        let Err(error) = portal::ask_for_camera().await else {
            return true;
        };
        self.imp().state.borrow_mut().want_video = false;
        self.toast(gettext_f(
            "Could not start the camera: {error}",
            &[("error", &error)],
        ));
        false
    }

    fn on_camera_toggled(&self, enabled: bool) {
        if !enabled || !portal::in_flatpak() {
            self.switch_camera(enabled);
            return;
        }
        if self.imp().camera_pending.replace(true) {
            return;
        }
        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            let allowed = obj.may_use_camera().await;
            obj.imp().camera_pending.set(false);
            if obj.imp().state.borrow().ended || !obj.widgets().camera_button.is_active() {
                // The call ended, or the camera was switched off again, while the question was open.
                return;
            }
            if allowed {
                // The cameras can be listed only now.
                obj.refresh_device_lists();
                obj.switch_camera(true);
            } else {
                obj.widgets().camera_button.set_active(false);
            }
        }));
    }

    fn switch_camera(&self, enabled: bool) {
        let kind = self.imp().state.borrow().kind;
        match kind {
            CallKind::P2p => {
                let result = self
                    .imp()
                    .engine
                    .borrow()
                    .as_ref()
                    .map(|engine| engine.set_camera_enabled(enabled));
                match result {
                    Some(Ok(())) => {
                        self.imp().state.borrow_mut().camera_on = enabled;
                        if !enabled {
                            self.widgets().pip_box.set_visible(false);
                            self.widgets().audio_card.set_visible(true);
                        } else {
                            self.widgets().audio_card.set_visible(false);
                        }
                        self.send_media_state();
                    }
                    Some(Err(error)) => {
                        self.widgets().camera_button.set_active(false);
                        self.toast(gettext_f(
                            "Could not start the camera: {error}",
                            &[("error", &error)],
                        ));
                    }
                    None => {
                        // Not connected yet: the camera is shown on its own until it is.
                        self.imp().state.borrow_mut().want_video = enabled;
                        if enabled {
                            self.start_camera_preview();
                        } else {
                            self.stop_camera_preview();
                        }
                    }
                }
            }
            CallKind::Group => {
                let (group_call_id, client_id) = {
                    let state = self.imp().state.borrow();
                    if state.ended || !state.group_route_accepted {
                        // Joining has not been authorized yet (or is over).
                        drop(state);
                        self.widgets().camera_button.set_active(false);
                        return;
                    }
                    (state.group_call_id, self.client_id())
                };
                if enabled {
                    // The SFU negotiates media at join time, and a camera that
                    // was off comes back as a new stream: restart the engine
                    // so the new offer carries it.
                    log::info!("{}: restarting the media to add the camera", self.log_label());
                    self.imp().state.borrow_mut().camera_on = true;
                    self.widgets().audio_card.set_visible(false);
                    self.start_group_engine(true);
                } else if let Some(engine) = self.imp().engine.borrow().as_ref() {
                    match engine.set_camera_enabled(enabled) {
                        Ok(()) => {
                            self.imp().state.borrow_mut().camera_on = enabled;
                            self.widgets().pip_box.set_visible(false);
                            self.widgets().audio_card.set_visible(true);
                        }
                        Err(error) => {
                            self.widgets().camera_button.set_active(false);
                            self.toast(gettext_f(
                                "Could not start the camera: {error}",
                                &[("error", &error)],
                            ));
                            return;
                        }
                    }
                }
                if let Some(client_id) = client_id {
                    utils::spawn(async move {
                        let _ = tdlib::functions::toggle_group_call_is_my_video_enabled(
                            group_call_id,
                            enabled,
                            client_id,
                        )
                        .await;
                    });
                }
            }
        }
    }

    fn on_screen_toggled(&self, enabled: bool) {
        if !enabled {
            self.apply_screen_share(false, engine::ScreenSource::X11);
            // Ends the portal's share (and its "screen is being shared" indicator).
            *self.imp().screencast.borrow_mut() = None;
            return;
        }
        if !screencast::is_wayland_session() {
            self.apply_screen_share(true, engine::ScreenSource::X11);
            return;
        }
        // Wayland: the desktop asks what to share and hands over a PipeWire stream.
        if self.imp().engine.borrow().is_none() {
            self.widgets().screen_button.set_active(false);
            self.toast(gettext("Screen sharing needs an active call"));
            return;
        }
        if self.imp().screencast_pending.replace(true) {
            return;
        }
        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            let started = screencast::start().await;
            obj.imp().screencast_pending.set(false);
            if obj.imp().state.borrow().ended || !obj.widgets().screen_button.is_active() {
                // The call ended, or sharing was switched off again, while the picker was open.
                return;
            }
            match started {
                Ok(session) => {
                    let source = engine::ScreenSource::Portal {
                        fd: session.raw_fd(),
                        node_id: session.node_id(),
                    };
                    *obj.imp().screencast.borrow_mut() = Some(session);
                    obj.apply_screen_share(true, source);
                    if !obj.imp().state.borrow().screen_on {
                        *obj.imp().screencast.borrow_mut() = None;
                    }
                }
                Err(error) => {
                    obj.widgets().screen_button.set_active(false);
                    if error != portal::CANCELLED {
                        obj.toast(gettext_f(
                            "Could not share the screen: {error}",
                            &[("error", &error)],
                        ));
                    }
                }
            }
        }));
    }

    fn apply_screen_share(&self, enabled: bool, source: engine::ScreenSource) {
        let result = self
            .imp()
            .engine
            .borrow()
            .as_ref()
            .map(|engine| engine.set_screen_share_enabled(enabled, source));
        match result {
            Some(Ok(())) => {
                self.imp().state.borrow_mut().screen_on = enabled;
                self.send_media_state();
            }
            Some(Err(error)) => {
                self.widgets().screen_button.set_active(false);
                self.toast(gettext_f(
                    "Could not share the screen: {error}",
                    &[("error", &error)],
                ));
            }
            None => {
                self.widgets().screen_button.set_active(false);
                self.toast(gettext("Screen sharing needs an active call"));
            }
        }
    }

    fn on_record_toggled(&self, enabled: bool) {
        let result = self
            .imp()
            .engine
            .borrow()
            .as_ref()
            .map(|engine| engine.toggle_recording(enabled));
        match result {
            Some(Ok(Some(path))) => {
                self.imp().state.borrow_mut().recording = enabled;
                if enabled {
                    self.toast(gettext_f(
                        "Recording the other person's audio to {path}",
                        &[("path", &path)],
                    ));
                } else {
                    self.toast(gettext_f("Recording saved to {path}", &[("path", &path)]));
                }
            }
            Some(Ok(None)) => {
                // Switched on before the other person's audio arrived: it starts with that audio.
                self.imp().state.borrow_mut().recording = enabled;
                if enabled {
                    self.toast(gettext(
                        "Recording starts when the other person's audio connects",
                    ));
                }
            }
            Some(Err(error)) => {
                self.widgets().record_button.set_active(!enabled);
                self.toast(gettext_f(
                    "Recording failed: {error}",
                    &[("error", &error)],
                ));
            }
            None => {
                // Remember the choice; it applies when the engine starts
                // (see apply_record_by_default). The button keeps its state.
                self.imp().state.borrow_mut().recording = enabled;
            }
        }
    }

    fn on_hand_toggled(&self, raised: bool) {
        let group_call_id = self.imp().state.borrow().group_call_id;
        let (Some(client_id), Some(participant_id)) = (self.client_id(), self.own_sender()) else {
            return;
        };
        self.imp().state.borrow_mut().hand_raised = raised;
        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            if let Err(e) = tdlib::functions::toggle_group_call_participant_is_hand_raised(
                group_call_id,
                participant_id,
                raised,
                client_id,
            )
            .await
            {
                obj.toast(gettext_f(
                    "Could not update your raised hand: {error}",
                    &[("error", &e.message)],
                ));
            }
        }));
    }
}

/// Telegram Desktop started with `DESKTOPINTEGRATION=1` so `InstallLauncher()`
/// in tdesktop's `platform/linux/specific_linux.cpp` returns early instead of
/// rewriting `.desktop` associations for `tg://` links. Keeps its Mini App web
/// view on Mesa EGL where proprietary NVIDIA drivers can segfault.
fn telegram_handoff_command() -> std::process::Command {
    const MESA_EGL_VENDOR: &str = "/usr/share/glvnd/egl_vendor.d/50_mesa.json";
    let mut command = std::process::Command::new("/opt/Telegram/Telegram");
    command
        .env("DESKTOPINTEGRATION", "1")
        .env("NO_AT_BRIDGE", "1")
        // Ensure external apps never inherit any private library overrides.
        .env_remove("LD_LIBRARY_PATH")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    if std::path::Path::new(MESA_EGL_VENDOR).exists() {
        command
            .env("__EGL_VENDOR_LIBRARY_FILENAMES", MESA_EGL_VENDOR)
            .env("LIBGL_ALWAYS_SOFTWARE", "1");
    }
    command
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    #[test]
    fn peer_media_state_is_described_truthfully() {
        use crate::calls::signaling::{MediaState, VideoState};
        let muted = MediaState { is_muted: true, ..MediaState::default() };
        assert_eq!(super::peer_media_text(&muted, false), "Microphone muted");
        assert_eq!(super::peer_media_text(&muted, true), "Microphone muted · Camera off");
        assert_eq!(super::peer_media_text(&MediaState::default(), false), "");
        let live = MediaState { video_state: VideoState::Active, ..MediaState::default() };
        assert_eq!(super::peer_media_text(&live, true), "");
        let sharing = MediaState { screencast_state: VideoState::Active, ..MediaState::default() };
        assert_eq!(super::peer_media_text(&sharing, true), "Sharing screen");
    }

    #[test]
    fn telegram_handoff_does_not_claim_tg_links() {
        let command = super::telegram_handoff_command();
        // None: not touched. Some(None): removed. Some(Some(value)): set.
        let env = |name: &str| {
            command
                .get_envs()
                .find(|(key, _)| *key == OsStr::new(name))
                .map(|(_, value)| value)
        };
        assert_eq!(env("DESKTOPINTEGRATION"), Some(Some(OsStr::new("1"))));
        assert_eq!(env("NO_AT_BRIDGE"), Some(Some(OsStr::new("1"))));
        assert_eq!(env("LD_LIBRARY_PATH"), Some(None));
        let mesa = std::path::Path::new("/usr/share/glvnd/egl_vendor.d/50_mesa.json").exists();
        assert_eq!(env("__EGL_VENDOR_LIBRARY_FILENAMES").is_some(), mesa);
        assert_eq!(env("LIBGL_ALWAYS_SOFTWARE").is_some(), mesa);
    }
}

/// A call's state for the log: what Telegram offered for connecting (protocol, peer-to-peer,
/// the kinds of servers) and how a call ended. No address, key or fingerprint.
fn call_state_log_line(call: &tdlib::types::Call) -> String {
    use tdlib::enums::{CallServerType, CallState};
    match &call.state {
        CallState::Pending(p) => format!(
            "pending ({} {} call, created {}, received {})",
            if call.is_outgoing { "outgoing" } else { "incoming" },
            if call.is_video { "video" } else { "voice" },
            p.is_created,
            p.is_received
        ),
        CallState::ExchangingKeys => "exchanging keys".to_string(),
        CallState::Ready(ready) => {
            let (mut stun, mut turn, mut relays) = (0, 0, 0);
            for server in &ready.servers {
                match &server.r#type {
                    CallServerType::Webrtc(webrtc) => {
                        stun += usize::from(webrtc.supports_stun);
                        turn += usize::from(webrtc.supports_turn);
                    }
                    CallServerType::TelegramReflector(_) => relays += 1,
                }
            }
            format!(
                "ready: tgcalls {:?}, peer-to-peer {}, {} servers ({stun} STUN, {turn} TURN, {relays} Telegram relays; relays are not supported here)",
                ready.protocol.library_versions,
                if ready.allow_p2p { "allowed" } else { "not allowed" },
                ready.servers.len()
            )
        }
        CallState::HangingUp => "hanging up".to_string(),
        CallState::Discarded(discarded) => format!("ended: {:?}", discarded.reason),
        CallState::Error(error) => format!("error {} {}", error.error.code, error.error.message),
    }
}
