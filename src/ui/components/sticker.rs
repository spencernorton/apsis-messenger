use std::cell::Cell;
use std::cell::RefCell;
use std::collections::HashMap;

use adw::prelude::*;
use adw::subclass::prelude::*;
use glib::clone;
use gtk::gdk;
use gtk::gio;
use gtk::glib;

use crate::model;
use crate::ui;
use crate::utils;

use super::LottieAnimation;

/// Decoders that emoji drawn inside text (`set_inline`) may hold in the whole app at one
/// time. Every emoji has one of its own, except video emoji, which share one player per
/// file. An emoji that finds no place keeps its fallback until a place frees up.
const MAX_LIVE_INLINE_EMOJI: usize = 96;
/// Video (WebM) players among them. Each one is a whole playback pipeline: 17 open files,
/// 13 threads, 18 MB and 6 to 8% of a core measured with GTK drawing on the GPU,
/// and the app may have 1024 open files.
/// (A stock GTK 4.22.4 also leaves 3 threads and 9 open files behind per destroyed
/// player; the private GTK frees them since v0.10.3.)
const MAX_LIVE_INLINE_VIDEO_EMOJI: usize = 8;

/// Whether one more decoder fits, given the decoders that emoji hold on their own and the
/// shared video players.
fn inline_emoji_has_room(video: bool, own: usize, players: usize) -> bool {
    own + players < MAX_LIVE_INLINE_EMOJI && (!video || players < MAX_LIVE_INLINE_VIDEO_EMOJI)
}

/// What an inline sticker holds of the limits above.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Place {
    #[default]
    None,
    /// A decoder of its own.
    Own,
    /// A picture of a shared video player.
    Shared,
}

#[derive(Default)]
struct InlinePlaces {
    /// Stickers holding `Place::Own`.
    own: usize,
    /// The player of each video file, looping or not, alive for as long as a picture
    /// shows it and, when its last picture goes before its pipeline has settled, until
    /// it has (`remove_child`). It holds its place for as long as it is alive.
    players: HashMap<(String, bool), glib::WeakRef<gtk::MediaFile>>,
    /// Visible (in-view, active window) stickers currently displaying each shared player.
    /// When the count reaches zero, the shared player is paused to avoid idle commits.
    active_viewers: HashMap<(String, bool), usize>,
    /// Stickers that found no place, in the order they asked.
    waiting: Vec<glib::WeakRef<Sticker>>,
    wake_queued: bool,
    /// Times the waiting stickers were woken (for the QA sandbox).
    wakes: usize,
}

thread_local! {
    static INLINE: RefCell<InlinePlaces> = RefCell::default();
}

fn new_player(path: &str, looped: bool) -> gtk::MediaFile {
    let media = utils::new_silent_media_file(path);
    if looped {
        utils::loop_media(&media);
    }
    media
}

/// Takes a sticker's child off. A video player it shows is let go of only once its
/// pipeline has settled (`utils::release_player`); a shared one lives on while other
/// pictures show it.
fn remove_child(child: gtk::Widget) {
    let picture = child.downcast_ref::<gtk::Picture>();
    let media = picture
        .and_then(|picture| picture.paintable())
        .and_downcast::<gtk::MediaFile>();
    if let (Some(picture), Some(_)) = (picture, &media) {
        // The player must not depend on who else still holds the picture.
        picture.set_paintable(gdk::Paintable::NONE);
    }
    child.unparent();
    drop(child);
    if let Some(media) = media {
        // One hold per picture: equal emoji that go together each keep their player.
        utils::release_player(media, |media| {
            drop(media);
            place_given_back(false);
        });
    }
}

/// Lets the waiting stickers try again when a place has come back: a decoder of an emoji's
/// own (`own`), or a shared player that is gone. Nothing else wakes them, so a sticker that
/// is refused again cannot wake itself, and a player kept until its pipeline has settled
/// wakes them when it goes, not when its last picture did.
fn place_given_back(own: bool) {
    INLINE.with_borrow_mut(|places| {
        let players = places.players.len();
        places
            .players
            .retain(|_, player| player.upgrade().is_some());
        places
            .active_viewers
            .retain(|key, count| *count > 0 && places.players.contains_key(key));
        if !own && places.players.len() == players {
            return;
        }
        if places.waiting.is_empty() || std::mem::replace(&mut places.wake_queued, true) {
            return;
        }
        // Once per turn of the main loop, however many places come back in it.
        glib::idle_add_local_once(|| {
            let waiting = INLINE.with_borrow_mut(|places| {
                places.wake_queued = false;
                places.wakes += 1;
                std::mem::take(&mut places.waiting)
            });
            for sticker in waiting {
                // Weak until it runs: a sticker dropped meanwhile builds nothing.
                utils::spawn(async move {
                    let Some(sticker) = sticker.upgrade() else {
                        return;
                    };
                    let load = sticker.imp().load.get();
                    if let Some((path, looped, format)) = sticker.imp().waiting.take() {
                        // TDLib may have cleaned the file up meanwhile: the fallback
                        // stays, as for a failed download.
                        if std::path::Path::new(&path).exists() {
                            sticker.load_sticker(path, load, looped, format).await;
                        }
                    }
                });
            }
        });
    });
}

mod imp {
    use super::*;

    #[derive(Default, glib::Properties)]
    #[properties(wrapper_type = super::Sticker)]
    pub(crate) struct Sticker {
        pub(super) file_id: Cell<i32>,
        /// Counts `start` calls: a load that is no longer the latest builds nothing.
        pub(super) load: Cell<u32>,
        pub(super) aspect_ratio: Cell<f64>,
        pub(super) child: RefCell<Option<gtk::Widget>>,

        #[property(get, set = Self::set_longer_side_size)]
        pub(super) longer_side_size: Cell<i32>,
        pub(super) mirrored: Cell<bool>,
        pub(super) shrinkable: Cell<bool>,
        pub(super) on_finished: RefCell<Option<Box<dyn FnOnce()>>>,
        /// An emoji inside text: limited app-wide, see `InlinePlaces`.
        pub(super) inline: Cell<bool>,
        pub(super) place: Cell<Place>,
        /// The load that found no place: path, looped, format.
        pub(super) waiting: RefCell<Option<(String, bool, tdlib::enums::StickerFormat)>>,
        pub(super) looped: Cell<bool>,
        /// Playback intent for the current child, separated from visibility so a one-shot
        /// loaded before `map()` (or paused while off-screen/unfocused) starts/resumes cleanly.
        pub(super) want_play: Cell<bool>,
        /// True once a non-looped animation genuinely ran to completion.
        pub(super) finished: Cell<bool>,
        /// True while visibility/window state paused the child (guards `watch_finished`
        /// against firing `on_finished` on a visibility pause).
        pub(super) paused_by_visibility: Cell<bool>,
        /// When enabled (lone `MessageAnimatedEmoji`), replays a finished non-looped
        /// animation from frame 0 whenever the widget re-enters the viewport.
        pub(super) replay_on_enter_view: Cell<bool>,
        /// Tracks whether the widget was visible on the previous `sync_playback` pass.
        pub(super) was_in_view: Cell<bool>,
        pub(super) shared_video_key: RefCell<Option<(String, bool)>>,
        pub(super) active_shared_viewer: Cell<bool>,
        pub(super) scroll_handlers: RefCell<Vec<(gtk::Adjustment, glib::SignalHandlerId)>>,
        pub(super) suspend_handler:
            RefCell<Option<(glib::WeakRef<gtk::Window>, glib::SignalHandlerId)>>,
        pub(super) active_handler:
            RefCell<Option<(glib::WeakRef<gtk::Window>, glib::SignalHandlerId)>>,
        pub(super) view_check: RefCell<Option<(gdk::FrameClock, glib::SignalHandlerId)>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Sticker {
        const NAME: &'static str = "ApsisSticker";
        type Type = super::Sticker;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for Sticker {
        fn properties() -> &'static [glib::ParamSpec] {
            Self::derived_properties()
        }

        fn set_property(&self, id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
            Self::derived_set_property(self, id, value, pspec)
        }

        fn property(&self, id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            Self::derived_property(self, id, pspec)
        }

        fn dispose(&self) {
            self.obj().disconnect_visibility_watches();
            self.obj().release_shared_viewer();
            if let Some(child) = self.child.replace(None) {
                remove_child(child);
            }
            self.obj().leave_place();
            // Click effects parented as fallback popovers.
            while let Some(popover) = self.obj().first_child().and_downcast::<gtk::Popover>() {
                if popover.has_css_class("emoji-effect") {
                    popover.popdown();
                    popover.unparent();
                    ACTIVE_EFFECTS.set(ACTIVE_EFFECTS.get().saturating_sub(1));
                } else {
                    break;
                }
            }
        }
    }

    impl WidgetImpl for Sticker {
        fn map(&self) {
            self.parent_map();
            let obj = self.obj();
            // Watch both axes on every enclosing ScrolledWindow so horizontal scrolling
            // and nested scrollers keep viewport state accurate.
            let mut handlers = Vec::new();
            let mut cursor = obj.parent();
            while let Some(ancestor) = cursor {
                if let Some(scrolled) = ancestor.downcast_ref::<gtk::ScrolledWindow>() {
                    for adjustment in [scrolled.vadjustment(), scrolled.hadjustment()] {
                        let handler = adjustment.connect_value_changed(
                            clone!(#[weak] obj, move |_| obj.queue_view_check()),
                        );
                        handlers.push((adjustment, handler));
                    }
                }
                cursor = ancestor.parent();
            }
            self.scroll_handlers.replace(handlers);
            if let Some(window) = obj.root().and_downcast::<gtk::Window>() {
                let suspend_handler =
                    window.connect_suspended_notify(clone!(#[weak] obj, move |_| {
                        obj.sync_playback();
                    }));
                self.suspend_handler
                    .replace(Some((window.downgrade(), suspend_handler)));
                let active_handler =
                    window.connect_is_active_notify(clone!(#[weak] obj, move |_| {
                        obj.sync_playback();
                    }));
                self.active_handler
                    .replace(Some((window.downgrade(), active_handler)));
            }
            obj.sync_playback();
            obj.queue_view_check();
        }

        fn unmap(&self) {
            let obj = self.obj();
            self.was_in_view.set(false);
            obj.disconnect_visibility_watches();
            obj.pause_for_invisibility();
            self.parent_unmap();
        }

        fn request_mode(&self) -> gtk::SizeRequestMode {
            if self.shrinkable.get() {
                gtk::SizeRequestMode::HeightForWidth
            } else {
                gtk::SizeRequestMode::ConstantSize
            }
        }

        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            let size_longer = self.longer_side_size.get().max(1);
            let raw_ratio = self.aspect_ratio.get();
            let aspect_ratio = if raw_ratio.is_finite() && raw_ratio > 0.0 {
                raw_ratio
            } else {
                1.0
            };

            let min_size = 1;

            let size = if let gtk::Orientation::Horizontal = orientation {
                if aspect_ratio >= 1.0 {
                    size_longer
                } else {
                    (size_longer as f64 * aspect_ratio) as i32
                }
            } else if aspect_ratio >= 1.0 {
                (size_longer as f64 / aspect_ratio) as i32
            } else {
                size_longer
            }
            .max(min_size);

            if self.shrinkable.get() {
                // Narrower than natural: scale down proportionally.
                if let gtk::Orientation::Horizontal = orientation {
                    return (min_size, size, -1, -1);
                }
                let width = if aspect_ratio >= 1.0 {
                    size_longer
                } else {
                    (size_longer as f64 * aspect_ratio) as i32
                };
                if for_size > 0 && for_size < width {
                    let height = ((for_size as f64 / aspect_ratio) as i32).max(min_size);
                    return (height, height, -1, -1);
                }
            }

            (size, size, -1, -1)
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            if let Some(child) = &*self.child.borrow() {
                let transform = self.mirrored.get().then(|| {
                    gtk::gsk::Transform::new()
                        .translate(&gtk::graphene::Point::new(width as f32, 0.0))
                        .scale(-1.0, 1.0)
                });
                child.allocate(width, height, baseline, transform);
            }
            // Custom widgets must present their popovers when allocating.
            let mut next = self.obj().first_child();
            while let Some(widget) = next {
                if let Some(popover) = widget.downcast_ref::<gtk::Popover>() {
                    popover.present();
                }
                next = widget.next_sibling();
            }
            // Window resize or content reflow can move this widget into or out of view
            // without changing any adjustment value; recheck once layout settles.
            if self.obj().is_mapped() && !self.scroll_handlers.borrow().is_empty() {
                self.obj().queue_view_check();
            }
        }
    }

    impl Sticker {
        fn set_longer_side_size(&self, size: i32) {
            self.longer_side_size.set(size);
            self.obj().queue_resize();
        }
    }
}

glib::wrapper! {
    pub(crate) struct Sticker(ObjectSubclass<imp::Sticker>)
        @extends gtk::Widget;
}

impl Sticker {
    pub(crate) fn new() -> Self {
        glib::Object::new()
    }

    pub(crate) fn update_sticker(
        &self,
        sticker: tdlib::types::Sticker,
        looped: bool,
        session: model::ClientStateSession,
    ) {
        self.update_sticker_with_fallback(sticker, looped, session, None);
    }

    pub(crate) fn update_sticker_with_fallback(
        &self,
        sticker: tdlib::types::Sticker,
        looped: bool,
        session: model::ClientStateSession,
        fallback: Option<gtk::Widget>,
    ) {
        self.start(sticker, looped, Some(session), fallback);
    }

    /// Like `update_sticker`, but only for files that are already downloaded.
    pub(crate) fn update_sticker_local(&self, sticker: tdlib::types::Sticker, looped: bool) {
        self.start(sticker, looped, None, None);
    }

    /// Like `update_sticker_local`, showing `fallback` until the sticker is decoded.
    pub(crate) fn update_sticker_local_with_fallback(
        &self,
        sticker: tdlib::types::Sticker,
        looped: bool,
        fallback: Option<gtk::Widget>,
    ) {
        self.start(sticker, looped, None, fallback);
    }

    /// Lets the sticker shrink below its size in a narrow container, keeping its aspect ratio.
    pub(crate) fn set_shrinkable(&self, shrinkable: bool) {
        self.imp().shrinkable.set(shrinkable);
        self.queue_resize();
    }

    /// Replays a finished non-looped animation from frame 0 each time this widget
    /// transitions from out-of-view to in-view (Telegram lone animated emoji behavior).
    pub(crate) fn set_replay_on_enter_view(&self, replay: bool) {
        self.imp().replay_on_enter_view.set(replay);
    }

    pub(crate) fn set_mirrored(&self, mirrored: bool) {
        self.imp().mirrored.set(mirrored);
        self.queue_allocate();
    }

    /// For an emoji inside text: it animates only while the app-wide limits have a place
    /// for it and waits for one otherwise, and a video shares its player with every other
    /// inline sticker of the same file. Call before the first `update_sticker*`.
    pub(crate) fn set_inline(&self) {
        self.imp().inline.set(true);
    }

    /// Whether an inline sticker holds the place it needs to animate.
    #[cfg(feature = "qa")]
    pub(crate) fn has_place(&self) -> bool {
        self.imp().place.get() != Place::None
    }

    /// Video players that inline stickers may share at one time, and how many they do
    /// (for the QA sandbox).
    #[cfg(feature = "qa")]
    pub(crate) const MAX_INLINE_PLAYERS: usize = MAX_LIVE_INLINE_VIDEO_EMOJI;

    #[cfg(feature = "qa")]
    pub(crate) fn inline_players() -> usize {
        INLINE.with_borrow(|places| {
            let live = places
                .players
                .values()
                .filter(|player| player.upgrade().is_some());
            live.count()
        })
    }

    /// Decoders that inline stickers hold on their own (for the QA sandbox).
    #[cfg(feature = "qa")]
    pub(crate) fn inline_own() -> usize {
        INLINE.with_borrow(|places| places.own)
    }

    /// How often the waiting stickers were woken (for the QA sandbox: it stands still
    /// while no place is given back).
    #[cfg(feature = "qa")]
    pub(crate) fn inline_wakes() -> usize {
        INLINE.with_borrow(|places| places.wakes)
    }

    /// Whether a wake of the waiting stickers is due (for the QA sandbox).
    #[cfg(feature = "qa")]
    pub(crate) fn inline_wake_queued() -> bool {
        INLINE.with_borrow(|places| places.wake_queued)
    }

    /// Runs `f` once when a non-looped animation ends.
    pub(crate) fn connect_finished(&self, f: impl FnOnce() + 'static) {
        self.imp().on_finished.replace(Some(Box::new(f)));
    }

    fn start(
        &self,
        sticker: tdlib::types::Sticker,
        looped: bool,
        session: Option<model::ClientStateSession>,
        fallback: Option<gtk::Widget>,
    ) {
        let imp = self.imp();

        let file_id = sticker.sticker.id;
        if self.imp().file_id.replace(file_id) == file_id {
            return;
        }

        let load = imp.load.get().wrapping_add(1);
        imp.load.set(load);

        // Show optional fallback (e.g. colored forum-topic badge) while downloading/decoding
        self.set_child(fallback);
        imp.waiting.take();
        self.leave_place();

        let aspect_ratio = if sticker.width > 0 && sticker.height > 0 {
            sticker.width as f64 / sticker.height as f64
        } else {
            1.0
        };
        imp.aspect_ratio.set(aspect_ratio);

        let format = sticker.format;
        let local = sticker.sticker.local;

        // Weak across the download: a sticker whose row went away meanwhile builds nothing.
        let weak = self.downgrade();
        utils::spawn(async move {
            let path = if local.is_downloading_completed
                && !local.path.is_empty()
                && std::path::Path::new(&local.path).exists()
            {
                local.path
            } else {
                let Some(session) = session else { return };
                match session.download_file(file_id).await {
                    Ok(file) => file.local.path,
                    Err(e) => {
                        log::warn!("Failed to download a sticker: {e:?}");
                        return;
                    }
                }
            };
            if let Some(obj) = weak.upgrade() {
                obj.load_sticker(path, load, looped, format).await;
            }
        });
    }

    /// Takes the place an inline sticker needs before it builds a decoder; without one
    /// the sticker joins the waiting list.
    fn take_place(&self, path: &str, video: bool, looped: bool) -> bool {
        let placed = INLINE.with_borrow_mut(|places| {
            places
                .players
                .retain(|_, player| player.upgrade().is_some());
            let players = places.players.len();
            // One more picture of a video that already plays costs no decoder.
            let shared = video && places.players.contains_key(&(path.to_owned(), looped));
            if !shared && !inline_emoji_has_room(video, places.own, players) {
                // Forget dead waiters whenever the list would grow, so it stays bounded.
                if places.waiting.len() == places.waiting.capacity() {
                    places.waiting.retain(|sticker| sticker.upgrade().is_some());
                }
                places.waiting.push(self.downgrade());
                return false;
            }
            if !video {
                places.own += 1;
            }
            true
        });
        if placed {
            let place = if video { Place::Shared } else { Place::Own };
            self.imp().place.set(place);
        }
        placed
    }

    /// Gives the place back. A picture of a shared player gives nothing back by itself:
    /// the player's place comes back when the player is gone (`remove_child`).
    fn leave_place(&self) {
        let own = match self.imp().place.take() {
            Place::None => return,
            Place::Own => true,
            Place::Shared => false,
        };
        if own {
            INLINE.with_borrow_mut(|places| places.own = places.own.saturating_sub(1));
        }
        place_given_back(own);
    }

    fn disconnect_visibility_watches(&self) {
        let imp = self.imp();
        for (adjustment, handler) in imp.scroll_handlers.borrow_mut().drain(..) {
            adjustment.disconnect(handler);
        }
        if let Some((window, handler)) = imp.suspend_handler.take() {
            if let Some(window) = window.upgrade() {
                window.disconnect(handler);
            }
        }
        if let Some((window, handler)) = imp.active_handler.take() {
            if let Some(window) = window.upgrade() {
                window.disconnect(handler);
            }
        }
        if let Some((clock, handler)) = imp.view_check.take() {
            clock.disconnect(handler);
        }
    }

    fn window_paused(&self) -> bool {
        self.root().and_downcast::<gtk::Window>().is_some_and(|w| {
            w.is_suspended() || (!utils::qa_ignore_window_focus() && !w.is_active())
        })
    }

    /// Whether this sticker intersects the content viewport of every enclosing
    /// `ScrolledWindow`. Returns `true` when there is no enclosing `ScrolledWindow`
    /// (popovers, standalone windows) or before the first layout allocation completes.
    pub(crate) fn in_view(&self) -> bool {
        if !self.is_mapped() {
            return false;
        }
        if self.width() <= 0 && self.height() <= 0 {
            return true;
        }
        let mut cursor = self.parent();
        while let Some(ancestor) = cursor {
            if let Some(scrolled) = ancestor.downcast_ref::<gtk::ScrolledWindow>() {
                let clip = scrolled
                    .child()
                    .unwrap_or_else(|| scrolled.clone().upcast());
                if clip.width() > 0 && clip.height() > 0 {
                    let view = gtk::graphene::Rect::new(
                        0.0,
                        0.0,
                        clip.width() as f32,
                        clip.height() as f32,
                    );
                    if !self
                        .compute_bounds(&clip)
                        .is_some_and(|bounds| bounds.intersection(&view).is_some())
                    {
                        return false;
                    }
                }
            }
            cursor = ancestor.parent();
        }
        true
    }

    fn should_animate(&self) -> bool {
        self.is_mapped() && !self.window_paused() && self.in_view()
    }

    fn queue_view_check(&self) {
        let imp = self.imp();
        if imp.view_check.borrow().is_some() {
            return;
        }
        let Some(clock) = self.frame_clock() else {
            return;
        };
        let handler = clock.connect_after_paint(clone!(#[weak(rename_to = obj)] self, move |_| {
            if let Some((clock, handler)) = obj.imp().view_check.take() {
                clock.disconnect(handler);
            }
            glib::idle_add_local_once(clone!(#[weak] obj, move || obj.sync_playback()));
        }));
        imp.view_check.replace(Some((clock, handler)));
    }

    fn release_shared_viewer(&self) {
        let imp = self.imp();
        if !imp.active_shared_viewer.replace(false) {
            return;
        }
        let Some(key) = imp.shared_video_key.borrow().clone() else {
            return;
        };
        let media = imp
            .child
            .borrow()
            .as_ref()
            .and_then(|c| c.downcast_ref::<gtk::Picture>())
            .and_then(|p| p.paintable())
            .and_downcast::<gtk::MediaFile>();
        let remaining = INLINE.with_borrow_mut(|places| {
            let entry = places.active_viewers.entry(key.clone()).or_insert(0);
            *entry = entry.saturating_sub(1);
            let rem = *entry;
            if rem == 0 {
                places.active_viewers.remove(&key);
            }
            rem
        });
        if remaining == 0 {
            if let Some(media) = media {
                if media.is_playing() {
                    media.pause();
                }
            }
        }
    }

    fn pause_for_invisibility(&self) {
        self.release_shared_viewer();
        let imp = self.imp();
        imp.paused_by_visibility.set(true);
        if let Some(child) = &*imp.child.borrow() {
            if let Some(animation) = child.downcast_ref::<LottieAnimation>() {
                if animation.is_playing() {
                    animation.pause();
                }
            } else if imp.shared_video_key.borrow().is_none() {
                if let Some(media) = child
                    .downcast_ref::<gtk::Picture>()
                    .and_then(|p| p.paintable())
                    .and_downcast::<gtk::MediaFile>()
                {
                    if media.is_playing() {
                        media.pause();
                    }
                }
            }
        }
    }

    /// Single source of truth for child playback, reconciling playback intent (`want_play`
    /// and `looped`) with viewport visibility and window suspension/focus.
    fn sync_playback(&self) {
        let imp = self.imp();
        let looped = imp.looped.get();
        let visible_now = self.should_animate();
        let in_view_now = self.is_mapped() && self.in_view();
        let previously_in_view = imp.was_in_view.replace(in_view_now);
        let entered_view = in_view_now && !previously_in_view;
        let motion = ui::motion::motion_allowed();
        if entered_view
            && motion
            && imp.replay_on_enter_view.get()
            && !looped
            && imp.finished.get()
        {
            imp.finished.set(false);
            imp.want_play.set(true);
            if imp.shared_video_key.borrow().is_none() {
                if let Some(child) = &*imp.child.borrow() {
                    if let Some(animation) = child.downcast_ref::<LottieAnimation>() {
                        if !animation.is_playing() {
                            animation.set_property("progress", 0.0_f64);
                        }
                    } else if let Some(media) = child
                        .downcast_ref::<gtk::Picture>()
                        .and_then(|p| p.paintable())
                        .and_downcast::<gtk::MediaFile>()
                    {
                        if !media.is_playing() && media.is_ended() {
                            media.seek(0);
                        }
                    }
                }
            }
        }
        // With motion off a sticker shows its first frame. One that plays once still does: the end
        // of a dice animation is its result.
        let intended = if looped {
            motion
        } else {
            imp.want_play.get() && !imp.finished.get()
        };
        let should_run = intended && visible_now;

        if let Some(key) = imp.shared_video_key.borrow().clone() {
            let media = imp
                .child
                .borrow()
                .as_ref()
                .and_then(|c| c.downcast_ref::<gtk::Picture>())
                .and_then(|p| p.paintable())
                .and_downcast::<gtk::MediaFile>();
            if should_run {
                imp.paused_by_visibility.set(false);
                if !imp.active_shared_viewer.replace(true) {
                    let count = INLINE.with_borrow_mut(|places| {
                        let entry = places.active_viewers.entry(key).or_insert(0);
                        *entry += 1;
                        *entry
                    });
                    if count >= 1 {
                        if let Some(media) = media {
                            if !media.is_playing() {
                                media.play();
                            }
                        }
                    }
                }
            } else {
                imp.paused_by_visibility.set(intended);
                self.release_shared_viewer();
            }
            return;
        }

        if let Some(child) = &*imp.child.borrow() {
            if let Some(animation) = child.downcast_ref::<LottieAnimation>() {
                if should_run {
                    imp.paused_by_visibility.set(false);
                    if !animation.is_playing() {
                        animation.play();
                    }
                } else {
                    imp.paused_by_visibility.set(intended);
                    if animation.is_playing() {
                        animation.pause();
                    }
                }
            } else if let Some(media) = child
                .downcast_ref::<gtk::Picture>()
                .and_then(|p| p.paintable())
                .and_downcast::<gtk::MediaFile>()
            {
                if should_run {
                    imp.paused_by_visibility.set(false);
                    if !media.is_playing() {
                        media.play();
                    }
                } else {
                    imp.paused_by_visibility.set(intended);
                    if media.is_playing() {
                        media.pause();
                    }
                }
            }
        }
    }

    /// Requests playback (or replays a finished non-looped animation from frame 0) through
    /// the central visibility/refcount state machine.
    pub(crate) fn play_animation(&self) {
        let imp = self.imp();
        imp.finished.set(false);
        imp.want_play.set(true);
        if imp.shared_video_key.borrow().is_none() {
            if let Some(child) = &*imp.child.borrow() {
                if let Some(animation) = child.downcast_ref::<LottieAnimation>() {
                    if !animation.is_playing() && !imp.looped.get() {
                        animation.set_property("progress", 0.0_f64);
                    }
                } else if let Some(media) = child
                    .downcast_ref::<gtk::Picture>()
                    .and_then(|p| p.paintable())
                    .and_downcast::<gtk::MediaFile>()
                {
                    if !media.is_playing() && media.is_ended() {
                        media.seek(0);
                    }
                }
            }
        }
        self.sync_playback();
    }

    /// QA seam: total active viewer credits across all shared inline video players.
    #[cfg(feature = "qa")]
    pub(crate) fn qa_shared_active_viewers() -> usize {
        INLINE.with_borrow(|places| places.active_viewers.values().sum())
    }

    /// QA seam: whether the sticker's child animation or video is currently playing.
    #[cfg(feature = "qa")]
    pub(crate) fn qa_is_finished(&self) -> bool {
        self.imp().finished.get()
    }

    #[cfg(feature = "qa")]
    pub(crate) fn qa_is_animating(&self) -> bool {
        self.imp().child.borrow().as_ref().is_some_and(|child| {
            if let Some(animation) = child.downcast_ref::<LottieAnimation>() {
                animation.is_playing()
            } else if let Some(media) = child
                .downcast_ref::<gtk::Picture>()
                .and_then(|p| p.paintable())
                .and_downcast::<gtk::MediaFile>()
            {
                media.is_playing()
            } else {
                false
            }
        })
    }

    async fn load_sticker(
        &self,
        path: String,
        load: u32,
        looped: bool,
        format: tdlib::enums::StickerFormat,
    ) {
        let imp = self.imp();
        // Recycled by ListView meanwhile: build nothing for the old file.
        if imp.load.get() != load {
            return;
        }
        let video = matches!(format, tdlib::enums::StickerFormat::Webm);
        if imp.inline.get() && !self.take_place(&path, video, looped) {
            imp.waiting.replace(Some((path, looped, format)));
            return;
        }

        let mut shared_key: Option<(String, bool)> = None;
        let widget: gtk::Widget = match format {
            tdlib::enums::StickerFormat::Tgs => {
                let animation = LottieAnimation::from_filename(&path);
                animation.set_loop(looped);
                animation.use_cache(looped);
                animation.upcast()
            }
            tdlib::enums::StickerFormat::Webp => {
                let result = gio::spawn_blocking(move || utils::decode_image_shared(&path))
                    .await
                    .unwrap();

                match result {
                    Ok(texture) => {
                        let picture = gtk::Picture::new();
                        picture.set_paintable(Some(&texture));
                        picture.set_can_shrink(true);
                        picture.set_content_fit(gtk::ContentFit::Contain);
                        picture.upcast()
                    }
                    Err(e) => {
                        log::warn!("Error decoding a sticker: {e:?}");
                        // Still this load's place: `start` gives it back for a new file.
                        if imp.load.get() == load {
                            self.leave_place();
                        }
                        return;
                    }
                }
            }
            tdlib::enums::StickerFormat::Webm => {
                let key = (path, looped);
                let shared = imp.inline.get().then(|| {
                    INLINE.with_borrow(|places| {
                        places.players.get(&key).and_then(glib::WeakRef::upgrade)
                    })
                });
                let media = shared.flatten().unwrap_or_else(|| {
                    let media = new_player(&key.0, looped);
                    if imp.inline.get() {
                        INLINE.with_borrow_mut(|places| {
                            places.players.insert(key.clone(), media.downgrade())
                        });
                    }
                    media
                });
                if imp.inline.get() {
                    shared_key = Some(key);
                }
                let picture = gtk::Picture::for_paintable(&media);
                picture.set_can_shrink(true);
                picture.set_content_fit(gtk::ContentFit::Contain);
                picture.upcast()
            }
        };

        // Skip if widget was recycled by ListView
        if imp.load.get() == load {
            imp.looped.set(looped);
            imp.finished.set(false);
            // An emoji that plays each time it comes into view does so only with motion on.
            imp.want_play
                .set(!imp.replay_on_enter_view.get() || ui::motion::motion_allowed());
            imp.paused_by_visibility.set(false);
            if !looped {
                self.watch_finished(&widget);
            }
            self.set_child(Some(widget));
            imp.shared_video_key.replace(shared_key);
            self.sync_playback();
            if self.is_mapped() {
                self.queue_view_check();
            }
        }
    }

    fn watch_finished(&self, widget: &gtk::Widget) {
        let this = self.downgrade();
        let done = move || {
            if let Some(s) = this.upgrade() {
                if s.imp().paused_by_visibility.get() {
                    return;
                }
                s.imp().finished.set(true);
                s.imp().want_play.set(false);
                if let Some(f) = s.imp().on_finished.take() {
                    f();
                }
            }
        };
        if let Some(animation) = widget.downcast_ref::<LottieAnimation>() {
            animation.connect_notify_local(Some("playing"), move |a, _| {
                if !a.is_playing() {
                    done();
                }
            });
        } else if let Some(media) = widget
            .downcast_ref::<gtk::Picture>()
            .and_then(|p| p.paintable().and_downcast::<gtk::MediaFile>())
        {
            media.connect_ended_notify(move |m| {
                if m.is_ended() {
                    done();
                }
            });
        }
    }

    fn set_child(&self, child: Option<gtk::Widget>) {
        let imp = self.imp();
        self.release_shared_viewer();
        imp.shared_video_key.take();

        if let Some(ref child) = child {
            child.set_parent(self);
        }

        if let Some(old) = imp.child.replace(child) {
            remove_child(old);
        }
    }
}

thread_local! {
    static ACTIVE_EFFECTS: Cell<u32> = const { Cell::new(0) };
}

const MAX_EFFECTS: u32 = 3;
// Safety net for failed downloads and static effects, which never report an end.
const EFFECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

#[derive(Clone, Debug)]
enum EffectTarget {
    /// Frameless in-app canvas overlay directly inside `ChatHistory`'s
    /// transparent click-through `GtkFixed` layer — zero popup card or surface.
    Overlay {
        fixed: glib::WeakRef<gtk::Fixed>,
        widget: glib::WeakRef<gtk::Widget>,
    },
    /// Fallback frameless popover used only outside `ChatHistory` (standalone windows / QA).
    Popover(gtk::Popover),
}

#[derive(Clone, Debug)]
pub(crate) struct EffectHandle {
    target: EffectTarget,
    closed: std::rc::Rc<Cell<bool>>,
}

impl EffectHandle {
    pub(crate) fn close(&self) {
        if self.closed.replace(true) {
            return;
        }
        ACTIVE_EFFECTS.set(ACTIVE_EFFECTS.get().saturating_sub(1));
        match &self.target {
            EffectTarget::Overlay { fixed, widget } => {
                if let Some(w) = widget.upgrade() {
                    if let Some(f) = fixed.upgrade() {
                        if w.parent().as_ref() == Some(f.upcast_ref::<gtk::Widget>()) {
                            f.remove(&w);
                        }
                    } else if w.parent().is_some() {
                        w.unparent();
                    }
                }
            }
            EffectTarget::Popover(popover) => {
                if popover.parent().is_some() {
                    popover.popdown();
                    popover.unparent();
                }
            }
        }
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.closed.get()
    }

    #[cfg(feature = "qa")]
    pub(crate) fn is_mapped(&self) -> bool {
        match &self.target {
            EffectTarget::Overlay { widget, .. } => {
                widget.upgrade().is_some_and(|w| w.is_mapped())
            }
            EffectTarget::Popover(p) => p.is_mapped(),
        }
    }

    #[cfg(feature = "qa")]
    pub(crate) fn has_parent(&self) -> bool {
        match &self.target {
            EffectTarget::Overlay { widget, .. } => {
                widget.upgrade().is_some_and(|w| w.parent().is_some())
            }
            EffectTarget::Popover(p) => p.parent().is_some(),
        }
    }

    #[cfg(feature = "qa")]
    pub(crate) fn can_target(&self) -> bool {
        match &self.target {
            EffectTarget::Overlay { widget, .. } => {
                widget.upgrade().is_some_and(|w| w.can_target())
            }
            EffectTarget::Popover(p) => p.can_target(),
        }
    }

    #[cfg(feature = "qa")]
    pub(crate) fn child(&self) -> Option<gtk::Widget> {
        match &self.target {
            EffectTarget::Overlay { widget, .. } => widget.upgrade(),
            EffectTarget::Popover(p) => p.child(),
        }
    }

    #[cfg(feature = "qa")]
    pub(crate) fn as_popover(&self) -> Option<&gtk::Popover> {
        match &self.target {
            EffectTarget::Popover(p) => Some(p),
            EffectTarget::Overlay { .. } => None,
        }
    }
}

impl Sticker {
    fn mount_effect(
        anchor: &impl IsA<gtk::Widget>,
        point_x: i32,
        point_y: i32,
        content: &gtk::Widget,
        size: i32,
    ) -> EffectHandle {
        content.set_can_target(false);
        content.set_focusable(false);
        content.add_css_class("emoji-effect-canvas");

        // Prefer direct in-app rendering on ChatHistory's transparent click-through
        // overlay layer so animations float directly over the chat with zero popup card.
        if let Some(history) = anchor
            .ancestor(crate::ui::ChatHistory::static_type())
            .and_downcast::<crate::ui::ChatHistory>()
        {
            let fixed = history.effect_overlay_layer();
            if let Some(pt) = anchor.compute_point(
                &fixed,
                &gtk::graphene::Point::new(point_x as f32, point_y as f32),
            ) {
                let layer_w = fixed.width().max(size) as f64;
                let layer_h = fixed.height().max(size) as f64;
                let x = (f64::from(pt.x()) - f64::from(size) / 2.0)
                    .clamp(0.0, (layer_w - f64::from(size)).max(0.0));
                let y = (f64::from(pt.y()) - f64::from(size) / 2.0)
                    .clamp(0.0, (layer_h - f64::from(size)).max(0.0));
                fixed.put(content, x, y);
                return EffectHandle {
                    target: EffectTarget::Overlay {
                        fixed: fixed.downgrade(),
                        widget: content.downgrade(),
                    },
                    closed: std::rc::Rc::new(Cell::new(false)),
                };
            }
        }

        let popover = gtk::Popover::builder()
            .autohide(false)
            .has_arrow(false)
            .can_target(false)
            .focusable(false)
            .position(gtk::PositionType::Bottom)
            .css_classes(["emoji-effect"])
            .child(content)
            .build();
        popover.set_parent(anchor);
        popover.set_pointing_to(Some(&gdk::Rectangle::new(point_x, point_y, 1, 1)));
        // A popover that does not fit inside the window is hidden, so keep it inside.
        let offset = anchor.root().and_then(|root| {
            let root = root.upcast_ref::<gtk::Widget>();
            let centre = anchor.compute_point(
                root,
                &gtk::graphene::Point::new(point_x as f32, point_y as f32),
            )?;
            let (cx, cy) = (centre.x() as i32, centre.y() as i32);
            let left = (cx - size / 2).clamp(0, (root.width() - size).max(0));
            let top = (cy - size / 2).clamp(0, (root.height() - size).max(0));
            Some((left - (cx - size / 2), top - cy))
        });
        let (dx, dy) = offset.unwrap_or((0, -size / 2));
        popover.set_offset(dx, dy);
        popover.popup();
        anchor.queue_allocate();
        EffectHandle {
            target: EffectTarget::Popover(popover),
            closed: std::rc::Rc::new(Cell::new(false)),
        }
    }

    /// Plays `effect` once, `size` px wide and centred on `anchor`, directly over the
    /// chat canvas without drawing a card or touching layout. Returns `None` when too
    /// many effects are already playing.
    pub(crate) fn show_effect(
        anchor: &impl IsA<gtk::Widget>,
        effect: tdlib::types::Sticker,
        session: Option<model::ClientStateSession>,
        size: i32,
        mirrored: bool,
    ) -> Option<EffectHandle> {
        let (w, h) = (anchor.width(), anchor.height());
        Self::show_effect_at(anchor, w / 2, h / 2, effect, session, size, mirrored)
    }

    pub(crate) fn show_effect_at(
        anchor: &impl IsA<gtk::Widget>,
        point_x: i32,
        point_y: i32,
        effect: tdlib::types::Sticker,
        session: Option<model::ClientStateSession>,
        size: i32,
        mirrored: bool,
    ) -> Option<EffectHandle> {
        if ACTIVE_EFFECTS.get() >= MAX_EFFECTS || !ui::motion::motion_allowed() {
            return None;
        }
        ACTIVE_EFFECTS.set(ACTIVE_EFFECTS.get() + 1);

        let sticker = Sticker::new();
        sticker.set_longer_side_size(size);
        sticker.set_mirrored(mirrored);
        sticker.set_can_target(false);

        let handle = Self::mount_effect(anchor, point_x, point_y, sticker.upcast_ref(), size);

        let h_done = handle.clone();
        sticker.connect_finished(move || {
            h_done.close();
        });
        let h_timeout = handle.clone();
        glib::timeout_add_local_once(EFFECT_TIMEOUT, move || {
            h_timeout.close();
        });

        match session {
            Some(session) => sticker.update_sticker(effect, false, session),
            None => sticker.update_sticker_local(effect, false),
        }
        Some(handle)
    }

    /// Plays Telegram's paired reaction animations (`around_animation` particle ring
    /// plus `center_animation` bouncing emoji) synchronized directly over the chat
    /// centered on `(point_x, point_y)` in `anchor`'s coordinates (no popup card).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn show_reaction_effect(
        anchor: &impl IsA<gtk::Widget>,
        point_x: i32,
        point_y: i32,
        center: Option<tdlib::types::Sticker>,
        around: Option<tdlib::types::Sticker>,
        session: Option<model::ClientStateSession>,
        center_size: i32,
        around_size: i32,
    ) -> Option<EffectHandle> {
        if !ui::motion::motion_allowed() {
            return None;
        }
        if center.is_none() && around.is_none() {
            return None;
        }
        if ACTIVE_EFFECTS.get() >= MAX_EFFECTS {
            return None;
        }
        ACTIVE_EFFECTS.set(ACTIVE_EFFECTS.get() + 1);

        let overlay = gtk::Overlay::new();
        overlay.set_can_target(false);
        let box_size = if around.is_some() {
            around_size
        } else {
            center_size
        };
        overlay.set_size_request(box_size, box_size);

        let total_layers = u8::from(center.is_some()) + u8::from(around.is_some());
        let remaining = std::rc::Rc::new(Cell::new(total_layers));

        let handle = Self::mount_effect(anchor, point_x, point_y, overlay.upcast_ref(), box_size);

        let on_layer_done = |h: EffectHandle, rem: std::rc::Rc<Cell<u8>>| {
            move || {
                let left = rem.get().saturating_sub(1);
                rem.set(left);
                if left == 0 {
                    h.close();
                }
            }
        };

        if let Some(around_st) = around {
            let st = Sticker::new();
            st.set_longer_side_size(around_size);
            st.set_halign(gtk::Align::Center);
            st.set_valign(gtk::Align::Center);
            st.set_can_target(false);
            st.connect_finished(on_layer_done(handle.clone(), remaining.clone()));
            match session.clone() {
                Some(sess) => st.update_sticker(around_st, false, sess),
                None => st.update_sticker_local(around_st, false),
            }
            overlay.set_child(Some(&st));
        }

        if let Some(center_st) = center {
            let st = Sticker::new();
            st.set_longer_side_size(center_size);
            st.set_halign(gtk::Align::Center);
            st.set_valign(gtk::Align::Center);
            st.set_can_target(false);
            st.connect_finished(on_layer_done(handle.clone(), remaining.clone()));
            match session {
                Some(sess) => st.update_sticker(center_st, false, sess),
                None => st.update_sticker_local(center_st, false),
            }
            if overlay.child().is_none() {
                overlay.set_child(Some(&st));
            } else {
                overlay.add_overlay(&st);
            }
        }

        let h_timeout = handle.clone();
        glib::timeout_add_local_once(std::time::Duration::from_secs(6), move || {
            h_timeout.close();
        });

        Some(handle)
    }

    pub(crate) fn close_effect(handle: &EffectHandle) {
        handle.close();
    }

    #[cfg(feature = "qa")]
    pub(crate) fn active_effects() -> u32 {
        ACTIVE_EFFECTS.get()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn video_emoji_have_a_lower_limit_of_their_own() {
        let full = MAX_LIVE_INLINE_VIDEO_EMOJI;
        assert!(inline_emoji_has_room(true, 0, full - 1));
        assert!(!inline_emoji_has_room(true, 0, full));
        // Other emoji still fit when every video place is taken.
        assert!(inline_emoji_has_room(false, 0, full));
        // The video limit counts players, not every decoder: with more decoders than the
        // video limit, a video fits until the players alone reach it.
        assert!(inline_emoji_has_room(true, full + 5, full - 1));
        assert!(!inline_emoji_has_room(true, full + 5, full));
        // Nothing fits past the overall limit, which counts both kinds together.
        let rest = MAX_LIVE_INLINE_EMOJI - full;
        assert!(inline_emoji_has_room(false, rest - 1, full));
        assert!(!inline_emoji_has_room(false, rest, full));
        assert!(!inline_emoji_has_room(false, MAX_LIVE_INLINE_EMOJI, 0));
        assert!(inline_emoji_has_room(true, rest, full - 1));
        assert!(!inline_emoji_has_room(true, rest + 1, full - 1));
    }
}
