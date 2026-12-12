use std::cell::Cell;
use std::cell::RefCell;
use std::sync::OnceLock;
use std::time::Instant;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::gettext;
use gtk::glib;
use gtk::graphene;

use crate::model;
use crate::strings;
use crate::ui;

/// How far a message must be pulled aside to reply when let go, and the most it moves.
const SWIPE_THRESHOLD: f64 = 64.0;
const SWIPE_MAX: f64 = 96.0;

mod imp {
    use super::*;

    /// A message arriving: the row opens to its height while the bubble rises into place.
    #[derive(Debug, Clone, Copy)]
    pub(crate) struct Entrance {
        pub(super) message_id: i64,
        pub(super) started: Instant,
        pub(super) curve: ui::motion::EntranceCurve,
        /// Grows from the bottom-right (sent) or bottom-left (received) corner.
        pub(super) outgoing: bool,
    }

    #[derive(Debug)]
    pub(crate) struct ChatHistoryRow {
        /// An `ChatHistoryItem` or `SponsoredMessage`
        pub(super) item: RefCell<Option<glib::Object>>,
        pub(super) entrance: Cell<Option<Entrance>>,
        pub(super) grouping_handler:
            RefCell<Option<(glib::WeakRef<model::ChatHistoryItem>, glib::SignalHandlerId)>>,
        /// Shown fraction of the row's height (1 when not entering).
        pub(super) height_frac: Cell<f64>,
        /// The bubble's spring position (1 when not entering; may overshoot).
        pub(super) spring: Cell<f64>,
        pub(super) ticking: Cell<bool>,
        /// Swipe to reply: how far the message is pulled aside, and the gesture state.
        pub(super) swipe: Cell<f64>,
        /// The message the current swipe began on (0 when none).
        pub(super) swipe_target: Cell<i64>,
        pub(super) swipe_armed: Cell<bool>,
        pub(super) swipe_release: Cell<Option<(Instant, f64)>>,
        pub(super) swipe_ticking: Cell<bool>,
    }

    impl Default for ChatHistoryRow {
        fn default() -> Self {
            Self {
                item: RefCell::default(),
                entrance: Cell::new(None),
                grouping_handler: RefCell::default(),
                height_frac: Cell::new(1.0),
                spring: Cell::new(1.0),
                ticking: Cell::new(false),
                swipe: Cell::new(0.0),
                swipe_target: Cell::new(0),
                swipe_armed: Cell::new(false),
                swipe_release: Cell::new(None),
                swipe_ticking: Cell::new(false),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ChatHistoryRow {
        const NAME: &'static str = "ApsisChatHistoryRow";
        type Type = super::ChatHistoryRow;
        type ParentType = adw::Bin;
    }

    impl ObjectImpl for ChatHistoryRow {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            // Measured and allocated by the vfuncs below (the entrance changes height).
            obj.set_layout_manager(None::<gtk::LayoutManager>);
        }

        fn properties() -> &'static [glib::ParamSpec] {
            static PROPERTIES: OnceLock<Vec<glib::ParamSpec>> = OnceLock::new();
            PROPERTIES.get_or_init(|| {
                vec![glib::ParamSpecObject::builder::<glib::Object>("item")
                    .explicit_notify()
                    .build()]
            })
        }

        fn set_property(&self, _id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
            let obj = self.obj();

            match pspec.name() {
                "item" => obj.set_item(value.get().unwrap()),
                _ => unimplemented!(),
            }
        }

        fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            let obj = self.obj();

            match pspec.name() {
                "item" => obj.item().to_value(),
                _ => unimplemented!(),
            }
        }
    }

    impl WidgetImpl for ChatHistoryRow {
        fn map(&self) {
            self.parent_map();
            self.on_map_item();
        }

        fn unmap(&self) {
            self.on_unmap_item();
            self.obj().finish_entrance();
            self.obj().swipe_cancel();
            self.parent_unmap();
        }

        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            // `AdwBin` lays out through a `GtkBinLayout`, which would bypass these vfuncs;
            // `constructed` removes it and the child is measured here.
            let (min, nat, min_base, nat_base) = self
                .obj()
                .child()
                .map_or((0, 0, -1, -1), |child| child.measure(orientation, for_size));
            let frac = self.height_frac.get();
            if orientation == gtk::Orientation::Vertical && frac < 1.0 {
                let scale = |v: i32| (f64::from(v) * frac).ceil() as i32;
                return (scale(min), scale(nat), -1, -1);
            }
            (min, nat, min_base, nat_base)
        }

        fn request_mode(&self) -> gtk::SizeRequestMode {
            // Height depends on width (text wraps): without this GTK would cache one
            // height per row across window widths and rows would overlap after a resize.
            self.obj()
                .child()
                .map_or(gtk::SizeRequestMode::ConstantSize, |child| child.request_mode())
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            // While the row opens, its content keeps its full height and hangs below the
            // row's edge, where the history's viewport hides it: the bubble rises from
            // under the composer as the row grows and pushes older messages up.
            if self.height_frac.get() < 1.0 {
                if let Some(child) = self.obj().child() {
                    let (min, nat, _, _) = child.measure(gtk::Orientation::Vertical, width);
                    child.allocate(width, nat.max(min).max(height), -1, None);
                    return;
                }
            }
            if let Some(child) = self.obj().child() {
                child.allocate(width, height, baseline, None);
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            let swipe = self.swipe.get();
            if swipe > 0.5 {
                obj.snapshot_swipe(snapshot, swipe);
                return;
            }
            let (Some(entrance), Some(child)) = (self.entrance.get(), obj.child()) else {
                self.parent_snapshot(snapshot);
                return;
            };
            let p = self.spring.get();
            let curve = entrance.curve;
            let opacity = (p * 1.6).clamp(0.0, 1.0);
            let scale = (curve.scale_from + (1.0 - curve.scale_from) * p) as f32;
            let rise = ((1.0 - p) * curve.rise_px) as f32;
            let on_right = entrance.outgoing ^ (obj.direction() == gtk::TextDirection::Rtl);
            let pivot_x = if on_right { obj.width() as f32 } else { 0.0 };
            let pivot_y = child.height() as f32;

            snapshot.push_opacity(opacity);
            snapshot.save();
            snapshot.translate(&graphene::Point::new(pivot_x, pivot_y + rise));
            snapshot.scale(scale, scale);
            snapshot.translate(&graphene::Point::new(-pivot_x, -pivot_y));
            obj.snapshot_child(&child, snapshot);
            snapshot.restore();
            snapshot.pop();
        }
    }
    impl BinImpl for ChatHistoryRow {}

    impl ChatHistoryRow {
        fn chat_history(&self) -> Option<ui::ChatHistory> {
            self.obj()
                .ancestor(ui::ChatHistory::static_type())
                .and_downcast::<ui::ChatHistory>()
        }

        pub(super) fn on_map_item(&self) {
            let Some(chat_history) = self.chat_history() else {
                return;
            };

            // Whether it is on screen is for the history to judge once laid out (a row can
            // be mapped above the view, or before the view has settled on its start).
            chat_history.schedule_visible_rescan();
            let ids = self.item_message_ids();
            if chat_history.consume_pending_highlight(&ids) {
                if let Some(row) = self
                    .obj()
                    .child()
                    .and_then(|w| w.downcast::<ui::MessageRow>().ok())
                {
                    row.trigger_jump_highlight();
                }
            }
        }

        pub(super) fn on_unmap_item(&self) {
            let Some(chat_history) = self.chat_history() else {
                return;
            };

            for id in self.item_message_ids() {
                chat_history.remove_from_viewed_message_ids(id);
            }
        }

        pub(super) fn item_message_ids(&self) -> Vec<i64> {
            let item = self.item.borrow();
            let Some(item) = item.as_ref() else {
                return vec![];
            };
            if let Some(item) = item.downcast_ref::<model::ChatHistoryItem>() {
                return item.all_message_ids();
            } else if let Some(message) = item.downcast_ref::<model::SponsoredMessage>() {
                return vec![message.message_id()];
            }
            vec![]
        }
    }
}

glib::wrapper! {
    pub(crate) struct ChatHistoryRow(ObjectSubclass<imp::ChatHistoryRow>)
        @extends gtk::Widget, adw::Bin;
}

impl Default for ChatHistoryRow {
    fn default() -> Self {
        Self::new()
    }
}

impl ChatHistoryRow {
    pub(crate) fn new() -> Self {
        glib::Object::new()
    }

    pub(crate) fn item(&self) -> Option<glib::Object> {
        self.imp().item.borrow().to_owned()
    }

    pub(crate) fn set_item(&self, item: Option<glib::Object>) {
        if self.item() == item {
            if let Some(hist_item) = item
                .as_ref()
                .and_then(|o| o.downcast_ref::<model::ChatHistoryItem>())
            {
                if let Some(row) = self.child().and_then(|w| w.downcast::<ui::MessageRow>().ok()) {
                    row.set_grouped_with_older(hist_item.grouped_with_older());
                    row.set_grouped_with_newer(hist_item.grouped_with_newer());
                }
                let fresh = hist_item.take_animate_entrance();
                self.start_or_resume_entrance(hist_item, fresh);
            }
            return;
        }

        if self.is_mapped() {
            self.imp().on_unmap_item();
        }
        // A recycled row must not carry another message's entrance or swipe.
        self.finish_entrance();
        self.swipe_cancel();
        self.follow_grouping(item.as_ref().and_then(|o| o.downcast_ref::<model::ChatHistoryItem>()));
        let mut entering: Option<(model::ChatHistoryItem, bool)> = None;

        if let Some(ref item) = item {
            if let Some(item) = item.downcast_ref::<model::ChatHistoryItem>() {
                match item.type_() {
                    model::ChatHistoryItemType::Message(message) => {
                        if message.is_event_line() {
                            self.get_or_create_event_row()
                                .set_label(&strings::message_content(message));
                        } else {
                            self.update_or_create_message_row_grouped(
                                message.to_owned().upcast(),
                                item.grouped_with_older(),
                                item.grouped_with_newer(),
                            );
                            entering = Some((item.clone(), item.take_animate_entrance()));
                        }
                    }
                    model::ChatHistoryItemType::Album(_) => {
                        self.update_or_create_message_row_grouped(
                            item.to_owned().upcast(),
                            item.grouped_with_older(),
                            item.grouped_with_newer(),
                        );
                        entering = Some((item.clone(), item.take_animate_entrance()));
                    }
                    model::ChatHistoryItemType::DayDivider(date) => {
                        let same_year = glib::DateTime::now_local()
                            .ok()
                            .map(|now| date.year() == now.year())
                            .unwrap_or(false);
                        let fmt = if same_year {
                            // Translators: This is a date format in the day divider without the year
                            gettext("%B %e")
                        } else {
                            // Translators: This is a date format in the day divider with the year
                            gettext("%B %e, %Y")
                        };
                        let date = date
                            .format(&fmt)
                            .map(|s| s.to_string())
                            .unwrap_or_default();

                        let child = self.get_or_create_event_row();
                        child.set_label(&date);
                    }
                }
            } else if let Some(sponsored_message) = item.downcast_ref::<model::SponsoredMessage>() {
                let content = &sponsored_message.content().0;
                if !matches!(
                    content,
                    tdlib::enums::MessageContent::MessageText(_)
                        | tdlib::enums::MessageContent::MessagePhoto(_)
                        | tdlib::enums::MessageContent::MessageVideo(_)
                        | tdlib::enums::MessageContent::MessageAnimation(_)
                ) {
                    log::warn!("Unexpected sponsored message of type: {:?}", content);
                }

                self.update_or_create_message_row(sponsored_message.to_owned().upcast());
            } else {
                unreachable!("Unexpected item type: {:?}", item);
            }
        }

        self.imp().item.replace(item);
        if self.is_mapped() {
            self.imp().on_map_item();
        }
        if let Some((item, fresh)) = entering {
            self.start_or_resume_entrance(&item, fresh);
        }
        self.notify("item");
    }

    /// The message a reply swipe on this row would answer, if replying is possible.
    fn swipe_message_id(&self) -> Option<i64> {
        let can_reply = self
            .child()
            .and_then(|w| w.downcast::<ui::MessageRow>().ok())
            .is_some_and(|row| row.can_reply_to_message());
        if !can_reply {
            return None;
        }
        self.imp()
            .item
            .borrow()
            .as_ref()
            .and_then(|o| o.downcast_ref::<model::ChatHistoryItem>())
            .and_then(|i| i.message().map(|m| m.id()))
    }

    /// Swipe to reply begins on this row (the chat history decides the gesture is
    /// sideways); returns the message it targets.
    pub(crate) fn swipe_begin(&self) -> Option<i64> {
        let target = self.swipe_message_id()?;
        let imp = self.imp();
        imp.swipe_target.set(target);
        imp.swipe_armed.set(false);
        imp.swipe_release.set(None);
        Some(target)
    }

    /// Follows the gesture: `travel` is the sideways distance so far (either way pulls
    /// toward the reply badge, with rubber-band resistance past the threshold).
    pub(crate) fn swipe_update(&self, travel: f64) {
        let imp = self.imp();
        if imp.swipe_target.get() == 0 {
            return;
        }
        let raw = travel.abs() * 1.4;
        let pulled = if raw <= SWIPE_THRESHOLD {
            raw
        } else {
            SWIPE_THRESHOLD + (raw - SWIPE_THRESHOLD) * 0.35
        }
        .min(SWIPE_MAX);
        imp.swipe_armed.set(pulled >= SWIPE_THRESHOLD);
        imp.swipe.set(pulled);
        self.queue_draw();
    }

    /// Lets go: replies when armed and the row still shows the message the gesture
    /// began on, then springs back.
    pub(crate) fn swipe_end(&self) {
        let imp = self.imp();
        let target = imp.swipe_target.replace(0);
        if target == 0 {
            return;
        }
        if imp.swipe_armed.replace(false) && self.swipe_message_id() == Some(target) {
            let _ = self.activate_action("chat-history.reply", Some(&target.to_variant()));
        }
        imp.swipe_release.set(Some((Instant::now(), imp.swipe.get())));
        if !imp.swipe_ticking.replace(true) {
            self.add_tick_callback(|row, _| {
                let imp = row.imp();
                let Some((started, from)) = imp.swipe_release.get() else {
                    imp.swipe_ticking.set(false);
                    return glib::ControlFlow::Break;
                };
                let t = started.elapsed().as_secs_f64();
                let back = ui::motion::spring_position(t, 0.72, 26.0);
                let value = from * (1.0 - back);
                if t > 0.6 || value.abs() < 0.5 {
                    imp.swipe.set(0.0);
                    imp.swipe_release.set(None);
                    row.queue_draw();
                    imp.swipe_ticking.set(false);
                    return glib::ControlFlow::Break;
                }
                imp.swipe.set(value.max(0.0));
                row.queue_draw();
                glib::ControlFlow::Continue
            });
        }
    }

    /// Drops any swipe at once (the row is rebound to another message or unmapped).
    pub(crate) fn swipe_cancel(&self) {
        let imp = self.imp();
        imp.swipe_target.set(0);
        imp.swipe_armed.set(false);
        imp.swipe_release.set(None);
        if imp.swipe.replace(0.0) != 0.0 {
            self.queue_draw();
        }
    }

    #[cfg(feature = "qa")]
    pub(crate) fn qa_swipe_offset(&self) -> f64 {
        self.imp().swipe.get()
    }

    /// The message pulled aside by `offset` with the reply badge in the space it leaves.
    fn snapshot_swipe(&self, snapshot: &gtk::Snapshot, offset: f64) {
        let Some(child) = self.child() else {
            return;
        };
        let rtl = self.direction() == gtk::TextDirection::Rtl;
        let w = self.width() as f32;
        let h = self.height() as f32;
        let dx = if rtl { offset as f32 } else { -(offset as f32) };
        snapshot.save();
        snapshot.translate(&graphene::Point::new(dx, 0.0));
        self.snapshot_child(&child, snapshot);
        snapshot.restore();

        // The badge: a circle in the accent colour with the reply arrow, fading in and
        // growing as the pull nears the threshold, a little larger once armed.
        let progress = (offset / SWIPE_THRESHOLD).clamp(0.0, 1.0) as f32;
        let armed = self.imp().swipe_armed.get();
        let size = 30.0 * (0.6 + 0.4 * progress) * if armed { 1.1 } else { 1.0 };
        let cx = if rtl { offset as f32 * 0.5 } else { w - offset as f32 * 0.5 };
        let cy = h - 26.0_f32.min(h / 2.0);
        #[allow(deprecated)]
        let fill = self
            .style_context()
            .lookup_color("accent_bg_color")
            .unwrap_or(gtk::gdk::RGBA::new(0.21, 0.52, 0.89, 1.0));
        let rect = graphene::Rect::new(cx - size / 2.0, cy - size / 2.0, size, size);
        let rounded = gtk::gsk::RoundedRect::from_rect(rect, size / 2.0);
        snapshot.push_opacity(f64::from(progress) * if armed { 1.0 } else { 0.85 });
        snapshot.push_rounded_clip(&rounded);
        snapshot.append_color(&fill, &rect);
        snapshot.pop();
        if let Some(display) = gtk::gdk::Display::default() {
            let theme = gtk::IconTheme::for_display(&display);
            let icon = theme.lookup_icon(
                "mail-reply-sender-symbolic",
                &[],
                16,
                self.scale_factor(),
                self.direction(),
                gtk::IconLookupFlags::empty(),
            );
            let isz = size * 0.55;
            snapshot.save();
            snapshot.translate(&graphene::Point::new(cx - isz / 2.0, cy - isz / 2.0));
            use gtk::prelude::SymbolicPaintableExt;
            icon.snapshot_symbolic(
                snapshot,
                f64::from(isz),
                f64::from(isz),
                &[gtk::gdk::RGBA::WHITE],
            );
            snapshot.restore();
        }
        snapshot.pop();
    }

    /// Keeps the bound message row's cluster look (sender photo, name, tail) in step
    /// when a neighbouring message arrives or leaves.
    fn follow_grouping(&self, item: Option<&model::ChatHistoryItem>) {
        if let Some((old, handler)) = self.imp().grouping_handler.take() {
            if let Some(old) = old.upgrade() {
                old.disconnect(handler);
            }
        }
        let Some(item) = item else {
            return;
        };
        let handler = item.connect_grouping_changed(glib::clone!(#[weak(rename_to = obj)] self, move |item| {
            if let Some(row) = obj.child().and_then(|w| w.downcast::<ui::MessageRow>().ok()) {
                row.set_grouped_with_older(item.grouped_with_older());
                row.set_grouped_with_newer(item.grouped_with_newer());
            }
        }));
        self.imp()
            .grouping_handler
            .replace(Some((item.downgrade(), handler)));
    }

    /// Starts a new message's entrance (`fresh`), or picks up one already running for
    /// this message on another row (recycling, or the swap when a sent message is
    /// confirmed by the server).
    fn start_or_resume_entrance(&self, item: &model::ChatHistoryItem, fresh: bool) {
        let Some(message) = item.message() else {
            return;
        };
        let message_id = message.id();
        if self.imp().entrance.get().is_some_and(|e| e.message_id == message_id) {
            return;
        }
        if !ui::motion::animations_enabled() {
            return;
        }
        let Some(curve) =
            ui::motion::EntranceCurve::for_style(crate::theme::current_bubble_animation())
        else {
            return;
        };
        let key = ui::motion::entrance_key(message);
        let started = if fresh {
            ui::motion::begin_entrance(key)
        } else {
            match ui::motion::entrance_started(key) {
                Some(started) => started,
                None => return,
            }
        };
        if started.elapsed().as_secs_f64() * 1000.0 >= curve.total_ms {
            return;
        }
        let imp = self.imp();
        imp.entrance.set(Some(imp::Entrance {
            message_id,
            started,
            curve,
            outgoing: message.is_outgoing(),
        }));
        self.update_entrance_frame();
        if !imp.ticking.replace(true) {
            self.add_tick_callback(|row, _clock| {
                if row.update_entrance_frame() {
                    glib::ControlFlow::Continue
                } else {
                    row.imp().ticking.set(false);
                    glib::ControlFlow::Break
                }
            });
        }
    }

    /// Advances the entrance to now; returns whether it is still running.
    fn update_entrance_frame(&self) -> bool {
        let imp = self.imp();
        let Some(entrance) = imp.entrance.get() else {
            return false;
        };
        let t = entrance.started.elapsed().as_secs_f64() * 1000.0;
        if t >= entrance.curve.total_ms {
            self.finish_entrance();
            return false;
        }
        let height = entrance.curve.height_at(t);
        let was_open = imp.height_frac.replace(height) >= 1.0;
        imp.spring.set(entrance.curve.spring_at(t));
        if height < 1.0 || !was_open {
            self.queue_resize();
        } else {
            self.queue_draw();
        }
        true
    }

    /// Ends any entrance at once, leaving the row at its natural size and place.
    pub(crate) fn finish_entrance(&self) {
        let imp = self.imp();
        if imp.entrance.take().is_none() {
            return;
        }
        let was_open = imp.height_frac.replace(1.0) >= 1.0;
        imp.spring.set(1.0);
        if was_open {
            self.queue_draw();
        } else {
            self.queue_resize();
        }
    }

    fn update_or_create_message_row(&self, message: glib::Object) {
        self.update_or_create_message_row_grouped(message, false, false);
    }

    fn update_or_create_message_row_grouped(
        &self,
        message: glib::Object,
        grouped_with_older: bool,
        grouped_with_newer: bool,
    ) {
        match self
            .child()
            .and_then(|w| w.downcast::<ui::MessageRow>().ok())
        {
            Some(child) => {
                child.set_grouping_and_message(grouped_with_older, grouped_with_newer, message);
            }
            None => {
                let child = ui::MessageRow::new_grouped(
                    &message,
                    grouped_with_older,
                    grouped_with_newer,
                );
                self.set_child(Some(&child));
            }
        }
    }

    /// The ids of the messages this row shows.
    pub(crate) fn message_ids(&self) -> Vec<i64> {
        self.imp().item_message_ids()
    }

    pub(crate) fn matches_message_id(&self, message_id: i64) -> bool {
        self.imp()
            .item
            .borrow()
            .as_ref()
            .and_then(|o| o.downcast_ref::<model::ChatHistoryItem>())
            .is_some_and(|item| item.contains_message_id(message_id))
    }

    /// Plays a one-shot CSS animation on this row's bubble (or its content).
    pub(crate) fn pulse_bubble(&self, class: &'static str, ms: u64) {
        if let Some(row) = self.child().and_then(|w| w.downcast::<ui::MessageRow>().ok()) {
            row.pulse_bubble(class, ms);
        }
    }

    pub(crate) fn trigger_jump_highlight(&self) {
        if let Some(row) = self.child().and_then(|w| w.downcast::<ui::MessageRow>().ok()) {
            row.trigger_jump_highlight();
        }
    }

    fn get_or_create_event_row(&self) -> ui::EventRow {
        if let Some(Ok(child)) = self.child().map(|w| w.downcast::<ui::EventRow>()) {
            child
        } else {
            let child = ui::EventRow::new();
            self.set_child(Some(&child));
            child
        }
    }
}
