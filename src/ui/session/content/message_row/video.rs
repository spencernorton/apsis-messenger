use std::cell::Cell;
use std::cell::RefCell;
use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

use gettextrs::gettext;
use glib::clone;
use gtk::gdk;
use gtk::gio;
use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::CompositeTemplate;

use crate::model;
use crate::ui;
use crate::ui::MessageBaseExt;
use crate::utils;

/// Larger GIFs and videos never play in the chat.
const MAX_INLINE_BYTES: i64 = 50 * 1024 * 1024;
/// A row must stay in view this long before it downloads or plays, so fast scrolling
/// starts nothing (#410, #493).
const START_DELAY: Duration = Duration::from_millis(300);

thread_local! {
    /// Inline GIF and video players in the whole app; each is a pipeline with its own decoder.
    static LIVE_INLINE: Cell<usize> = const { Cell::new(0) };
    /// Whole-file downloads for inline play still running; each will want a player.
    static PENDING_INLINE: Cell<usize> = const { Cell::new(0) };
    /// Visible rows that wanted an inline slot while MAX_LIVE_INLINE were busy.
    static WAITING_INLINE: RefCell<Vec<glib::WeakRef<MessageVideo>>> = const { RefCell::new(Vec::new()) };
    static SETTINGS: utils::ApsisSettings = utils::ApsisSettings::default();
}

/// Frame area (1080p with a little slack) above which nothing plays inline: a small file can
/// still hold a huge frame, and every player decodes at full size.
const MAX_INLINE_PIXELS: i64 = 2_304_000;

/// Whether a GIF or video plays muted in the chat in place of its thumbnail. An unknown size
/// (0) never qualifies; an unknown frame size (0) is judged by its byte size alone.
fn plays_inline(
    is_animation: bool,
    autoplay_videos: bool,
    auto_download_ok: bool,
    size_bytes: i64,
    pixels: i64,
) -> bool {
    (is_animation || autoplay_videos)
        && auto_download_ok
        && size_bytes > 0
        && size_bytes <= MAX_INLINE_BYTES
        && pixels <= MAX_INLINE_PIXELS
}

/// Returns `(idle_label, playing_muted_label)` for a video indicator badge.
fn format_video_indicators(duration_secs: i32, size_bytes: i64) -> (String, String) {
    let dur_str = super::audio::format_duration(i64::from(duration_secs.max(0)));
    let idle = if size_bytes > 0 {
        format!("{dur_str}  {}", glib::format_size(size_bytes as u64))
    } else {
        dur_str.clone()
    };
    let playing = format!("🔇 {dur_str}");
    (idle, playing)
}

fn enqueue_waiting_inline(video: &MessageVideo) {
    WAITING_INLINE.with(|queue| {
        let mut q = queue.borrow_mut();
        q.retain(|w| w.upgrade().is_some());
        if !q.iter().any(|w| w.upgrade().as_ref() == Some(video)) {
            q.push(video.downgrade());
        }
    });
}

fn wake_waiting_inline() {
    glib::idle_add_local_once(|| {
        let candidates: Vec<MessageVideo> = WAITING_INLINE.with(|queue| {
            let mut q = queue.borrow_mut();
            q.drain(..)
                .filter_map(|weak| weak.upgrade())
                .filter(|video| video.in_view())
                .collect()
        });
        for video in candidates {
            if LIVE_INLINE.with(Cell::get) + PENDING_INLINE.with(Cell::get)
                >= MessageVideo::MAX_LIVE_INLINE
            {
                enqueue_waiting_inline(&video);
            } else {
                video.check_view();
            }
        }
    });
}

/// Frees a player, and its place, once its pipeline has settled (`utils::release_player`);
/// it is muted and no longer shown.
fn release_player(media: gtk::MediaFile) {
    utils::release_player(media, |media| {
        media.pause();
        media.clear();
        LIVE_INLINE.with(|live| live.set(live.get().saturating_sub(1)));
        wake_waiting_inline();
    });
}

mod imp {
    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/norvitech/apsis-messenger/ui/session/content/message_row/video.ui")]
    pub(crate) struct MessageVideo {
        pub(super) handler_id: RefCell<Option<glib::SignalHandlerId>>,
        pub(super) message: glib::WeakRef<model::Message>,
        pub(super) media_file: RefCell<Option<gtk::MediaFile>>,
        pub(super) is_animation: Cell<bool>,
        /// Frame area of the shown GIF or video, 0 when unknown.
        pub(super) pixels: Cell<i64>,
        /// The user tapped a spoiler open; reset when the row is bound to another message.
        pub(super) revealed: Cell<bool>,
        pub(super) load_seq: Cell<u64>,
        /// The GIF or video that plays in place of the thumbnail while the row is in view.
        pub(super) inline_file: RefCell<Option<tdlib::types::File>>,
        pub(super) still: RefCell<Option<gdk::Paintable>>,
        pub(super) downloading: Cell<bool>,
        /// The row holds one of the PENDING_INLINE places.
        pub(super) pending: Cell<bool>,
        /// Media viewers opened from this row and still open: the row plays nothing meanwhile.
        pub(super) held: Cell<u32>,
        pub(super) start_timer: RefCell<Option<glib::SourceId>>,
        pub(super) scroll_handlers: RefCell<Option<(gtk::Adjustment, Vec<glib::SignalHandlerId>)>>,
        pub(super) settings_handlers: RefCell<Vec<glib::SignalHandlerId>>,
        pub(super) indicator_idle: RefCell<String>,
        pub(super) indicator_playing: RefCell<String>,
        pub(super) suspend_handler:
            RefCell<Option<(glib::WeakRef<gtk::Window>, glib::SignalHandlerId)>>,
        pub(super) active_handler:
            RefCell<Option<(glib::WeakRef<gtk::Window>, glib::SignalHandlerId)>>,
        /// The content shown: edits of the reply markup and "content opened" notify it unchanged.
        pub(super) content: RefCell<Option<model::BoxedMessageContent>>,
        pub(super) view_check: RefCell<Option<(gdk::FrameClock, glib::SignalHandlerId)>>,
        #[template_child]
        pub(super) message_bubble: TemplateChild<ui::MessageBubble>,
        #[template_child]
        pub(super) overlay: TemplateChild<gtk::Overlay>,
        #[template_child]
        pub(super) picture: TemplateChild<ui::MediaPicture>,
        #[template_child]
        pub(super) indicator: TemplateChild<gtk::Label>,
        #[template_child]
        pub(super) play_badge: TemplateChild<gtk::Box>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for MessageVideo {
        const NAME: &'static str = "ApsisMessageVideo";
        type Type = super::MessageVideo;
        type ParentType = ui::MessageBase;

        fn class_init(klass: &mut Self::Class) {
            Self::bind_template(klass);
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for MessageVideo {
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
            let click = gtk::GestureClick::builder().button(1).build();
            click.connect_released(clone!(#[weak] obj, move |gesture, n_press, _, _| {
                if n_press == 1 {
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                    // A spoiler first unveils in place; everything else opens the viewer.
                    if obj.imp().picture.has_css_class("concealed")
                        && obj.imp().message.upgrade().and_then(|m| utils::media_concealment(&m))
                            == Some(utils::MediaConcealment::Spoiler)
                    {
                        obj.imp().revealed.set(true);
                        if let Some(message) = obj.imp().message.upgrade() {
                            obj.update_content(&message);
                        }
                        return;
                    }
                    if let (Some(window), Some(message)) = (
                        obj.root().and_downcast::<gtk::Window>(),
                        obj.imp().message.upgrade(),
                    ) {
                        let viewer = ui::MediaViewerWindow::new(&window, &message);
                        obj.pause_for(&viewer);
                        viewer.present();
                    }
                }
            }));
            self.overlay.add_controller(click);
        }

        fn dispose(&self) {
            self.load_seq.set(self.load_seq.get().wrapping_add(1));
            self.obj().clear_media();
            if let Some(old_message) = self.message.upgrade() {
                if let Some(handler_id) = self.handler_id.take() {
                    old_message.disconnect(handler_id);
                }
            }
        }
    }

    impl WidgetImpl for MessageVideo {
        fn map(&self) {
            self.parent_map();
            let obj = self.obj();
            if let Some(scrolled) = obj
                .ancestor(gtk::ScrolledWindow::static_type())
                .and_downcast::<gtk::ScrolledWindow>()
            {
                let adjustment = scrolled.vadjustment();
                let handlers = vec![
                    adjustment
                        .connect_value_changed(clone!(#[weak] obj, move |_| obj.queue_view_check())),
                    adjustment
                        .connect_upper_notify(clone!(#[weak] obj, move |_| obj.queue_view_check())),
                    adjustment.connect_page_size_notify(clone!(#[weak] obj, move |_| {
                        obj.queue_view_check()
                    })),
                ];
                self.scroll_handlers.replace(Some((adjustment, handlers)));
            }
            let handlers = SETTINGS.with(|settings| {
                let mut ids = Vec::new();
                for key in ["autoplay-videos", "auto-download-enabled", "auto-download-max-video-mb"] {
                    if utils::has_setting_key(settings, key) {
                        let id = settings.connect_changed(
                            Some(key),
                            clone!(#[weak] obj, move |_, _| {
                                if !obj.imp().is_animation.get() {
                                    obj.clear_media();
                                }
                                obj.check_view();
                            }),
                        );
                        ids.push(id);
                    }
                }
                ids
            });
            self.settings_handlers.replace(handlers);
            if let Some(window) = obj.root().and_downcast::<gtk::Window>() {
                // Paused, not dropped: each player GTK 4.22.4 frees leaks files and a GL context.
                let handler = window.connect_suspended_notify(clone!(#[weak] obj, move |window| {
                    if !window.is_suspended() {
                        obj.resume();
                    } else if let Some(media) = obj.imp().media_file.borrow().as_ref() {
                        media.pause();
                    }
                }));
                self.suspend_handler
                    .replace(Some((window.downgrade(), handler)));
                let active_handler = window.connect_is_active_notify(clone!(#[weak] obj, move |window| {
                    if window.is_active() {
                        obj.resume();
                    } else if !utils::qa_ignore_window_focus() {
                        if let Some(media) = obj.imp().media_file.borrow().as_ref() {
                            media.pause();
                        }
                    }
                }));
                self.active_handler
                    .replace(Some((window.downgrade(), active_handler)));
            }
            obj.queue_view_check();
        }

        fn unmap(&self) {
            if let Some((adjustment, handlers)) = self.scroll_handlers.take() {
                for handler in handlers {
                    adjustment.disconnect(handler);
                }
            }
            let settings_ids: Vec<_> = self.settings_handlers.borrow_mut().drain(..).collect();
            if !settings_ids.is_empty() {
                SETTINGS.with(|settings| {
                    for handler in settings_ids {
                        settings.disconnect(handler);
                    }
                });
            }
            if let Some((window, handler)) = self.suspend_handler.take() {
                if let Some(window) = window.upgrade() {
                    window.disconnect(handler);
                }
            }
            if let Some((window, handler)) = self.active_handler.take() {
                if let Some(window) = window.upgrade() {
                    window.disconnect(handler);
                }
            }
            if let Some((clock, handler)) = self.view_check.take() {
                clock.disconnect(handler);
            }
            self.obj().clear_media();
            self.parent_unmap();
        }
    }

    impl ui::MessageBaseImpl for MessageVideo {}
}

glib::wrapper! {
    pub(crate) struct MessageVideo(ObjectSubclass<imp::MessageVideo>)
        @extends gtk::Widget, ui::MessageBase;
}

impl ui::MessageBaseExt for MessageVideo {
    type Message = model::Message;

    fn set_message(&self, message: &Self::Message) {
        let imp = self.imp();

        let old_message = imp.message.upgrade();
        if old_message.as_ref() == Some(message) {
            return;
        }

        if let Some(old_message) = old_message {
            if let Some(handler_id) = imp.handler_id.take() {
                old_message.disconnect(handler_id);
            }
        }

        imp.message.set(Some(message));
        imp.revealed.set(false);
        // A reused row is not held by viewers of the message it showed before.
        imp.held.set(0);
        imp.message_bubble.update_from_message(message, false);

        let handler_id =
            message.connect_content_notify(clone!(#[weak(rename_to = obj)] self, move |message| {
                if obj.imp().content.borrow().as_ref() != Some(&message.content()) {
                    obj.update_content(message);
                }
            }));
        imp.handler_id.replace(Some(handler_id));

        self.update_content(message);

        self.notify("message");
    }
}

impl MessageVideo {
    fn next_seq(&self) -> u64 {
        let imp = self.imp();
        let next = imp.load_seq.get().wrapping_add(1);
        imp.load_seq.set(next);
        next
    }

    /// Drops the player (which frees its decoder) and any pending start; the row shows its
    /// thumbnail again.
    fn clear_media(&self) {
        let imp = self.imp();
        if let Some(timer) = imp.start_timer.take() {
            timer.remove();
        }
        // A download still running goes on, but no longer keeps rows in view from playing.
        if imp.pending.replace(false) {
            PENDING_INLINE.with(|pending| pending.set(pending.get().saturating_sub(1)));
            wake_waiting_inline();
        }
        if let Some(media) = imp.media_file.take() {
            imp.picture.set_paintable(imp.still.borrow().as_ref());
            let idle_label = imp.indicator_idle.borrow();
            if !idle_label.is_empty() {
                imp.indicator.set_label(&idle_label);
            }
            imp.play_badge.set_visible(!imp.is_animation.get());
            release_player(media);
        }
    }

    fn update_content(&self, message: &model::Message) {
        let imp = self.imp();
        let session = message.chat_().session_();
        let seq = self.next_seq();
        self.clear_media();
        imp.inline_file.replace(None);
        imp.downloading.set(false);
        imp.content.replace(Some(message.content()));
        // Timed, view-once and spoiler media plays only in the viewer, which opens the content;
        // until then only the blurred minithumbnail shows.
        let concealment = match utils::media_concealment(message) {
            Some(utils::MediaConcealment::Spoiler) if imp.revealed.get() => None,
            other => other,
        };
        let private = utils::media_concealment(message).is_some();
        imp.picture.set_concealed(concealment.map(|c| match c {
            utils::MediaConcealment::Spoiler => gettext("Spoiler — tap to reveal"),
            utils::MediaConcealment::SelfDestruct => gettext("Tap to view"),
        }).as_deref());

        match message.content().0 {
            tdlib::enums::MessageContent::MessageAnimation(data) => {
                imp.is_animation.set(true);
                imp.pixels.set(i64::from(data.animation.width) * i64::from(data.animation.height));
                imp.indicator_idle.replace("GIF".to_string());
                imp.indicator_playing.replace("GIF".to_string());
                imp.indicator.set_label("GIF");
                imp.picture.set_media_dimensions(
                    super::MediaKind::Gif,
                    data.animation.width,
                    data.animation.height,
                );
                imp.message_bubble
                    .set_label(utils::parse_formatted_text(data.caption));

                let file = data.animation.animation;
                let size = file.size.max(file.expected_size);
                let already_local = file.local.is_downloading_completed
                    && !file.local.path.is_empty()
                    && Path::new(&file.local.path).exists();
                let auto_download_ok = already_local || utils::should_auto_download_video_or_gif(size);
                imp.play_badge.set_visible(
                    concealment.is_none()
                        && (private
                            || !ui::motion::motion_allowed()
                            || !plays_inline(true, true, auto_download_ok, size, imp.pixels.get())),
                );
                self.set_minithumbnail(data.animation.minithumbnail);
                if concealment.is_none() {
                    self.load_static_thumbnail(data.animation.thumbnail, &session, seq);
                }
                if !private {
                    imp.inline_file.replace(Some(file));
                }
            }
            tdlib::enums::MessageContent::MessageVideo(data) => {
                imp.message_bubble
                    .set_label(utils::parse_formatted_text(data.caption));
                self.set_minithumbnail(data.video.minithumbnail.clone());
                if concealment.is_none() {
                    self.load_static_thumbnail(data.video.thumbnail.clone(), &session, seq);
                }
                self.show_video(&data.video);
                if private {
                    imp.inline_file.replace(None);
                }
                if concealment.is_some() {
                    imp.play_badge.set_visible(false);
                }
            }
            _ => {}
        }
        self.check_view();
    }

    /// Aspect ratio, "duration  size" label and the file to play for a video message.
    fn show_video(&self, video: &tdlib::types::Video) {
        let imp = self.imp();
        imp.is_animation.set(false);
        imp.pixels.set(i64::from(video.width) * i64::from(video.height));
        imp.play_badge.set_visible(true);

        imp.picture.set_media_dimensions(
            super::MediaKind::Video,
            video.width,
            video.height,
        );

        let size = video.video.size.max(video.video.expected_size);
        let (idle_label, playing_label) = format_video_indicators(video.duration, size);
        imp.indicator.set_label(&idle_label);
        imp.indicator_idle.replace(idle_label);
        imp.indicator_playing.replace(playing_label);
        imp.inline_file.replace(Some(video.video.clone()));
    }

    fn set_minithumbnail(&self, minithumbnail: Option<tdlib::types::Minithumbnail>) {
        self.show_still(
            minithumbnail
                .and_then(|m| {
                    gdk::Texture::from_bytes(&glib::Bytes::from_owned(glib::base64_decode(&m.data)))
                        .ok()
                })
                .map(|texture| texture.upcast()),
        );
    }

    /// The image shown whenever no player runs.
    fn show_still(&self, still: Option<gdk::Paintable>) {
        let imp = self.imp();
        // A player shows only from its first frame (play_inline); until then the still does.
        let player_shown = imp.media_file.borrow().as_ref().is_some_and(|media| {
            imp.picture.paintable().as_ref() == Some(media.upcast_ref::<gdk::Paintable>())
        });
        if !player_shown {
            imp.picture.set_paintable(still.as_ref());
        }
        imp.still.replace(still);
    }

    fn load_static_thumbnail(
        &self,
        thumbnail: Option<tdlib::types::Thumbnail>,
        session: &model::ClientStateSession,
        seq: u64,
    ) {
        let Some(thumbnail) = thumbnail else {
            return;
        };
        if !matches!(
            thumbnail.format,
            tdlib::enums::ThumbnailFormat::Jpeg
                | tdlib::enums::ThumbnailFormat::Png
                | tdlib::enums::ThumbnailFormat::Webp
        ) {
            return;
        }

        if thumbnail.file.local.is_downloading_completed
            && !thumbnail.file.local.path.is_empty()
            && Path::new(&thumbnail.file.local.path).exists()
        {
            self.decode_thumbnail(thumbnail.file.local.path, seq);
        } else {
            let file_id = thumbnail.file.id;
            utils::spawn(clone!(#[weak(rename_to = obj)] self, #[weak] session, async move {
                if let Ok(file) = session.download_file(file_id).await {
                    if obj.imp().load_seq.get() == seq {
                        obj.decode_thumbnail(file.local.path, seq);
                    }
                }
            }));
        }
    }

    fn decode_thumbnail(&self, path: String, seq: u64) {
        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            if let Ok(Ok(texture)) =
                gio::spawn_blocking(move || utils::decode_image_shared(&path)).await
            {
                if obj.imp().load_seq.get() == seq {
                    obj.show_still(Some(texture.upcast()));
                }
            }
        }));
    }

    /// Whether the picture is inside the visible part of its scrolled window: a list view keeps
    /// rows outside the viewport alive and mapped.
    fn in_view(&self) -> bool {
        if !self.is_mapped() {
            return false;
        }
        let Some(scrolled) = self.ancestor(gtk::ScrolledWindow::static_type()) else {
            return true;
        };
        let view = gtk::graphene::Rect::new(
            0.0,
            0.0,
            scrolled.width() as f32,
            scrolled.height() as f32,
        );
        self.imp()
            .overlay
            .compute_bounds(&scrolled)
            .is_some_and(|bounds| bounds.intersection(&view).is_some())
    }

    /// Checks the row against the view once the next frame is laid out (rows only move at
    /// the next layout), outside the frame, where it may drop a player.
    fn queue_view_check(&self) {
        let imp = self.imp();
        if imp.view_check.borrow().is_some() {
            return;
        }
        let Some(clock) = self.frame_clock() else {
            glib::idle_add_local_once(clone!(#[weak(rename_to = obj)] self, move || obj.check_view()));
            return;
        };
        let handler = clock.connect_after_paint(clone!(#[weak(rename_to = obj)] self, move |_| {
            if let Some((clock, handler)) = obj.imp().view_check.take() {
                clock.disconnect(handler);
            }
            glib::idle_add_local_once(clone!(#[weak] obj, move || obj.check_view()));
        }));
        imp.view_check.replace(Some((clock, handler)));
    }

    /// Plays the GIF or video once the row has stayed in view for START_DELAY, and drops the
    /// player as soon as it leaves.
    fn check_view(&self) {
        let imp = self.imp();
        if !self.in_view() {
            self.clear_media();
        } else if imp.inline_file.borrow().is_some()
            && imp.media_file.borrow().is_none()
            && imp.start_timer.borrow().is_none()
        {
            let timer = glib::timeout_add_local_once(
                START_DELAY,
                clone!(#[weak(rename_to = obj)] self, move || {
                    obj.imp().start_timer.take();
                    if obj.in_view() {
                        obj.start_inline();
                    }
                }),
            );
            imp.start_timer.replace(Some(timer));
        }
    }

    /// Plays the file once it is fully local (no streaming), downloading it first.
    fn start_inline(&self) {
        let imp = self.imp();
        // Nothing starts in a hidden window or under an open viewer; `resume` looks again.
        if imp.held.get() > 0 || self.window_suspended() {
            return;
        }
        let Some(file) = imp.inline_file.borrow().clone() else {
            return;
        };
        let already_local = file.local.is_downloading_completed
            && !file.local.path.is_empty()
            && Path::new(&file.local.path).exists();
        let mut size = file.size.max(file.expected_size);
        if size <= 0 && already_local {
            size = std::fs::metadata(&file.local.path).map_or(0, |m| m.len() as i64);
        }
        // Read through the object that carries the changed handler, so that it keeps firing.
        let autoplay_videos = SETTINGS.with(|settings| {
            !utils::has_setting_key(settings, "autoplay-videos")
                || settings.boolean("autoplay-videos")
        });
        let auto_download_ok = already_local || utils::should_auto_download_video_or_gif(size);
        if !ui::motion::motion_allowed()
            || !plays_inline(
                imp.is_animation.get(),
                autoplay_videos,
                auto_download_ok,
                size,
                imp.pixels.get(),
            )
        {
            return;
        }
        if LIVE_INLINE.with(Cell::get) + PENDING_INLINE.with(Cell::get) >= Self::MAX_LIVE_INLINE {
            enqueue_waiting_inline(self);
            return;
        }
        if already_local {
            self.play_inline(&file.local.path);
            return;
        }
        let Some(message) = imp.message.upgrade() else {
            return;
        };
        // One download per message: it finishes even when the row scrolls away, and scrolling
        // back does not start another.
        if imp.downloading.replace(true) {
            return;
        }
        let session = message.chat_().session_();
        let seq = imp.load_seq.get();
        // Counted before the spawn: timers that fire together all pass the gate before a task runs.
        PENDING_INLINE.with(|pending| pending.set(pending.get() + 1));
        imp.pending.set(true);
        utils::spawn(clone!(#[weak(rename_to = obj)] self, #[weak] session, async move {
            let result = session.download_file(file.id).await;
            let imp = obj.imp();
            // Another message or a dropped row gave the place back in clear_media.
            if imp.load_seq.get() != seq {
                return;
            }
            if imp.pending.replace(false) {
                PENDING_INLINE.with(|pending| pending.set(pending.get().saturating_sub(1)));
                wake_waiting_inline();
            }
            imp.downloading.set(false);
            match result {
                Ok(file) => {
                    if file.local.is_downloading_completed {
                        imp.inline_file.replace(Some(file));
                        if obj.in_view() {
                            obj.start_inline();
                        }
                    }
                }
                Err(e) => {
                    log::warn!("Inline video auto-download failed: {e:?}");
                }
            }
        }));
    }

    fn play_inline(&self, path: &str) {
        let imp = self.imp();
        if imp.media_file.borrow().is_some()
            || LIVE_INLINE.with(Cell::get) >= Self::MAX_LIVE_INLINE
        {
            return;
        }
        LIVE_INLINE.with(|live| live.set(live.get() + 1));
        let media = utils::new_silent_media_file(path);
        utils::loop_media(&media);
        // Shown from its first frame (none is drawn before), only while the row still holds it.
        media.connect_invalidate_contents(clone!(#[weak(rename_to = obj)] self, move |media| {
            let imp = obj.imp();
            if imp.media_file.borrow().as_ref() == Some(media) {
                imp.picture.set_paintable(Some(media));
                let playing_label = imp.indicator_playing.borrow();
                if !playing_label.is_empty() {
                    imp.indicator.set_label(&playing_label);
                }
                imp.play_badge.set_visible(false);
            }
        }));
        let path_owned = path.to_string();
        media.connect_error_notify(clone!(#[weak(rename_to = obj)] self, move |media| {
            if obj.imp().media_file.borrow().as_ref() == Some(media) {
                log::warn!(
                    "Inline video playback failed for {}: {:?}",
                    path_owned,
                    media.error()
                );
                obj.clear_media();
                // Forgotten, so that every scroll does not try it again.
                obj.imp().inline_file.replace(None);
            }
        }));
        media.play();
        imp.media_file.replace(Some(media));
    }

    /// Holds the inline player still while `viewer`, which decodes the file itself, is open.
    /// Paused, not dropped, so it goes on where it was: each player GTK 4.22.4 frees leaks.
    pub(crate) fn pause_for(&self, viewer: &impl IsA<gtk::Widget>) {
        let imp = self.imp();
        if let Some(timer) = imp.start_timer.take() {
            timer.remove();
        }
        if let Some(media) = imp.media_file.borrow().as_ref() {
            media.pause();
        }
        imp.held.set(imp.held.get() + 1);
        let released = Cell::new(false);
        let message = imp.message.upgrade();
        viewer.connect_unmap(clone!(#[weak(rename_to = obj)] self, move |_| {
            let imp = obj.imp();
            if !released.replace(true) && imp.message.upgrade() == message {
                imp.held.set(imp.held.get().saturating_sub(1));
                obj.resume();
            }
        }));
    }

    /// Plays again once no viewer holds the row and its window is shown: the paused player
    /// if the row is in view, else whatever the view calls for.
    fn resume(&self) {
        if self.imp().held.get() > 0 || self.window_suspended() {
            return;
        }
        let media = self.imp().media_file.borrow().clone();
        match media {
            Some(media) if self.in_view() => media.play(),
            _ => self.check_view(),
        }
    }

    fn window_suspended(&self) -> bool {
        self.root().and_downcast::<gtk::Window>().is_some_and(|w| {
            w.is_suspended() || (!utils::qa_ignore_window_focus() && !w.is_active())
        })
    }

    /// Inline players in the whole app at one time, GIFs included; rows beyond this keep
    /// their thumbnail. Six 720p players measured +626 open files of the 1024 allowed with
    /// software decoding (+240 with NVDEC), so four.
    pub(crate) const MAX_LIVE_INLINE: usize = 4;

    #[cfg(feature = "qa")]
    pub(crate) fn live_inline_players() -> usize {
        LIVE_INLINE.with(Cell::get)
    }

    /// QA seam: shows `video`, whose file is already local, as if its download had just
    /// finished; it then plays under the normal in-view rules.
    #[cfg(feature = "qa")]
    pub(crate) fn qa_play_local(&self, video: &tdlib::types::Video) {
        self.show_video(video);
        self.check_view();
    }

    #[cfg(feature = "qa")]
    pub(crate) fn qa_media(&self) -> Option<gtk::MediaFile> {
        self.imp().media_file.borrow().clone()
    }

    #[cfg(feature = "qa")]
    pub(crate) fn qa_picture(&self) -> Option<gdk::Paintable> {
        self.imp().picture.paintable()
    }

    /// Whether the row still has a file to play.
    #[cfg(feature = "qa")]
    pub(crate) fn qa_will_play(&self) -> bool {
        self.imp().inline_file.borrow().is_some()
    }

    /// QA seam: a new player at once, as when the start delay ends.
    #[cfg(feature = "qa")]
    pub(crate) fn qa_restart(&self) {
        self.clear_media();
        self.start_inline();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn videos_play_inline_only_when_switched_on_and_small_enough() {
        let mb = 1024 * 1024;
        let hd = 1920 * 1080;
        assert!(plays_inline(false, true, true, 5 * mb, hd));
        assert!(!plays_inline(false, false, true, 5 * mb, hd));
        // GIFs ignore the switch, as before it existed.
        assert!(plays_inline(true, false, true, 5 * mb, hd));
        // Auto-download off, or the file over its limit.
        assert!(!plays_inline(true, true, false, 5 * mb, hd));
        assert!(!plays_inline(false, true, false, 5 * mb, hd));
        assert!(plays_inline(false, true, true, 50 * mb, hd));
        assert!(!plays_inline(false, true, true, 50 * mb + 1, hd));
        assert!(!plays_inline(true, true, true, 51 * mb, hd));
        // Size not known: never inline.
        assert!(!plays_inline(false, true, true, 0, hd));
        // A small file with a huge frame is over the pixel budget; unknown dimensions are not.
        assert!(!plays_inline(false, true, true, 5 * mb, 4096 * 2160));
        assert!(plays_inline(false, true, true, 5 * mb, 0));
    }

    #[test]
    fn video_indicator_shows_muted_badge_while_autoplaying() {
        let (idle, playing) = format_video_indicators(14, 4 * 1024 * 1024);
        assert!(idle.starts_with("0:14"));
        assert_eq!(playing, "🔇 0:14");
        let (idle_no_size, playing_no_size) = format_video_indicators(65, 0);
        assert_eq!(idle_no_size, "1:05");
        assert_eq!(playing_no_size, "🔇 1:05");
    }
}
