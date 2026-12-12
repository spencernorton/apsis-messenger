use std::cell::Cell;
use std::cell::RefCell;
use std::collections::HashMap;
use std::collections::HashSet;
use std::sync::OnceLock;

use glib::clone;

use gtk::glib;
use gtk::graphene;
use gtk::gsk;
use gtk::pango;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::CompositeTemplate;

use crate::model;
use crate::ui;
use crate::utils;

const OBJECT_REPLACEMENT_CHARACTER: char = '\u{FFFC}';
const INDICATORS_SPACING: i32 = 10;
/// Custom emoji past this many in one text stay plain fallback characters.
const MAX_INLINE_EMOJI: usize = 50;
/// Telegram accepts at most 100 ids per `getCustomEmojiStickers`.
const EMOJI_FETCH_CHUNK: usize = 100;
/// A custom emoji in the label text: byte range of its fallback characters and its id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct EmojiSlot {
    start: usize,
    end: usize,
    id: i64,
}

/// Side of the square reserved for an inline emoji: 1.25x the font size.
/// `size` is the Pango font size (points unless `absolute`).
fn emoji_square_px(size: i32, absolute: bool, dpi: f64) -> i32 {
    if size <= 0 {
        return 20;
    }
    let mut px = f64::from(size) / f64::from(pango::SCALE);
    if !absolute {
        px *= dpi / 72.0;
    }
    ((px * 1.25).round() as i32).clamp(12, 64)
}

mod imp {
    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/norvitech/apsis-messenger/ui/session/content/message_row/label.ui")]
    pub(crate) struct MessageLabel {
        pub(super) text: RefCell<String>,
        pub(super) indicators: RefCell<Option<ui::MessageIndicators>>,
        pub(super) indicators_handler:
            RefCell<Option<(glib::WeakRef<ui::MessageIndicators>, glib::SignalHandlerId)>>,
        pub(super) indicators_size: Cell<Option<(i32, i32)>>,
        pub(super) is_opposite_dir: Cell<bool>,
        pub(super) session: RefCell<Option<model::ClientStateSession>>,
        pub(super) slots: RefCell<Vec<EmojiSlot>>,
        /// One widget per slot while mapped, empty otherwise.
        pub(super) children: RefCell<Vec<gtk::Widget>>,
        pub(super) stickers: RefCell<HashMap<i64, tdlib::types::Sticker>>,
        pub(super) requested: RefCell<HashSet<i64>>,
        pub(super) emoji_px: Cell<i32>,
        /// Only the QA sandbox sets this: a continuously redrawing widget cannot be captured.
        pub(super) emoji_play_once: Cell<bool>,
        /// Top of the emoji square relative to the baseline, in Pango units.
        pub(super) emoji_top: Cell<i32>,
        /// Serial of the label's Pango context when the caches below were last valid.
        pub(super) font_serial: Cell<u32>,
        pub(super) horiz_cache: Cell<Option<(i32, i32, i32, i32)>>,
        pub(super) vert_cache: Cell<Option<(i32, i32, i32, i32, i32)>>,
        pub(super) sponsored_message: glib::WeakRef<model::SponsoredMessage>,
        #[template_child]
        pub(super) label: TemplateChild<gtk::Label>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for MessageLabel {
        const NAME: &'static str = "ApsisMessageLabel";
        type Type = super::MessageLabel;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
            klass.set_css_name("messagelabel");
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for MessageLabel {
        fn properties() -> &'static [glib::ParamSpec] {
            static PROPERTIES: OnceLock<Vec<glib::ParamSpec>> = OnceLock::new();
            PROPERTIES.get_or_init(|| {
                vec![
                    glib::ParamSpecString::builder("label")
                        .explicit_notify()
                        .build(),
                    glib::ParamSpecObject::builder::<ui::MessageIndicators>("indicators")
                        .construct_only()
                        .build(),
                ]
            })
        }

        fn set_property(&self, _id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
            let obj = self.obj();

            match pspec.name() {
                "label" => obj.set_label(value.get().unwrap()),
                "indicators" => obj.set_indicators(value.get().unwrap()),
                _ => unimplemented!(),
            }
        }

        fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            let obj = self.obj();

            match pspec.name() {
                "label" => obj.label().to_value(),
                "indicators" => obj.indicators().to_value(),
                _ => unimplemented!(),
            }
        }

        fn constructed(&self) {
            self.parent_constructed();

            let obj = self.obj();
            self.label.connect_activate_link(glib::clone!(#[weak] obj, #[upgrade_or] glib::Propagation::Proceed,
                move |_, uri| {
                    if let Some(sm) = obj.imp().sponsored_message.upgrade() {
                        utils::spawn(async move {
                            sm.click(false, false).await;
                        });
                    }
                    utils::open_external_uri(&obj, uri);
                    glib::Propagation::Stop
                }
            ));
        }

        fn dispose(&self) {
            if let Some((weak_ind, hid)) = self.indicators_handler.take() {
                if let Some(ind) = weak_ind.upgrade() {
                    ind.disconnect(hid);
                }
            }
            self.obj().clear_children();
            self.label.unparent();
            if let Some(indicators) = self.indicators.take() {
                indicators.unparent();
            }
        }
    }

    impl WidgetImpl for MessageLabel {
        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            let obj = self.obj();

            // A font change (message font size in Preferences) reaches rows that are
            // already on screen: forget sizes measured with the old font.
            let serial = self.label.pango_context().serial();
            if self.font_serial.replace(serial) != serial {
                self.horiz_cache.set(None);
                self.vert_cache.set(None);
                obj.schedule_emoji_refresh();
            }

            if let Some(indicators) = self.indicators.borrow().as_ref() {
                let (_, ind_w, _, _) = indicators.measure(gtk::Orientation::Horizontal, -1);
                let (_, ind_h, _, _) = indicators.measure(gtk::Orientation::Vertical, -1);
                if self.indicators_size.replace(Some((ind_w, ind_h))) != Some((ind_w, ind_h)) {
                    self.horiz_cache.set(None);
                    self.vert_cache.set(None);
                    let obj_clone = obj.clone();
                    glib::idle_add_local_once(move || {
                        obj_clone.refresh_indicators_layout();
                    });
                }

                if orientation == gtk::Orientation::Horizontal && for_size == -1 {
                    if let Some(cached) = self.horiz_cache.get() {
                        return cached;
                    }
                } else if orientation == gtk::Orientation::Vertical {
                    if let Some((cached_for, min, nat, min_b, nat_b)) = self.vert_cache.get() {
                        if cached_for == for_size {
                            return (min, nat, min_b, nat_b);
                        }
                    }
                }

                let (mut minimum, mut natural, minimum_baseline, natural_baseline) =
                    self.label.measure(orientation, for_size);
                let (indicators_min, indicators_nat) = match orientation {
                    gtk::Orientation::Horizontal => (ind_w, ind_w),
                    gtk::Orientation::Vertical => (ind_h, ind_h),
                    _ => {
                        let (m, n, _, _) = indicators.measure(orientation, for_size);
                        (m, n)
                    }
                };

                minimum = minimum.max(indicators_min);
                natural = natural.max(indicators_nat);

                if orientation == gtk::Orientation::Vertical && self.is_opposite_dir.get() {
                    minimum += indicators_min;
                    natural += indicators_nat;
                }

                let res = (minimum, natural, minimum_baseline, natural_baseline);
                if orientation == gtk::Orientation::Horizontal && for_size == -1 {
                    self.horiz_cache.set(Some(res));
                } else if orientation == gtk::Orientation::Vertical {
                    self.vert_cache
                        .set(Some((for_size, res.0, res.1, res.2, res.3)));
                }
                res
            } else {
                if orientation == gtk::Orientation::Horizontal && for_size == -1 {
                    if let Some(cached) = self.horiz_cache.get() {
                        return cached;
                    }
                    let res = self.label.measure(orientation, for_size);
                    self.horiz_cache.set(Some(res));
                    return res;
                } else if orientation == gtk::Orientation::Vertical {
                    if let Some((cached_for, min, nat, min_b, nat_b)) = self.vert_cache.get() {
                        if cached_for == for_size {
                            return (min, nat, min_b, nat_b);
                        }
                    }
                    let res = self.label.measure(orientation, for_size);
                    self.vert_cache
                        .set(Some((for_size, res.0, res.1, res.2, res.3)));
                    return res;
                }
                self.label.measure(orientation, for_size)
            }
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            self.label.allocate(width, height, baseline, None);
            if let Some(indicators) = self.indicators.borrow().as_ref() {
                let (_, ind_w, _, _) = indicators.measure(gtk::Orientation::Horizontal, -1);
                let (_, ind_h, _, _) = indicators.measure(gtk::Orientation::Vertical, -1);
                let alloc_w = ind_w.min(width).max(0);
                let alloc_h = ind_h.min(height).max(0);
                let x = if self.obj().direction() == gtk::TextDirection::Rtl {
                    0
                } else {
                    (width - alloc_w).max(0)
                };
                let y = (height - alloc_h).max(0);
                let transform =
                    gsk::Transform::new().translate(&graphene::Point::new(x as f32, y as f32));
                indicators.allocate(alloc_w, alloc_h, -1, Some(transform));
            }
            self.obj().allocate_emoji_children();
        }

        fn map(&self) {
            self.parent_map();
            let obj = self.obj();
            if self.slots.borrow().is_empty() {
                return;
            }
            obj.refresh_emoji_metrics();
            obj.rebuild_children();
            obj.fetch_missing_stickers();
            obj.schedule_emoji_refresh();
        }

        fn unmap(&self) {
            // Dropping the widgets stops the animations; a video shared with another
            // label stops with the last label that shows it.
            self.obj().clear_children();
            self.parent_unmap();
        }

        fn request_mode(&self) -> gtk::SizeRequestMode {
            self.label.request_mode()
        }

        fn direction_changed(&self, _previous_direction: gtk::TextDirection) {
            self.obj().update_label();
        }
    }
}

glib::wrapper! {
    pub(crate) struct MessageLabel(ObjectSubclass<imp::MessageLabel>)
        @extends gtk::Widget;
}

impl MessageLabel {
    pub(crate) fn set_sponsored_message(&self, sponsored_message: Option<&model::SponsoredMessage>) {
        self.imp().sponsored_message.set(sponsored_message);
    }
    fn invalidate_measure_cache(&self) {
        let imp = self.imp();
        imp.horiz_cache.set(None);
        imp.vert_cache.set(None);
    }

    fn insert_shape(attrs: &pango::AttrList, start: usize, end: usize, rect: &pango::Rectangle) {
        let mut shape = pango::AttrShape::new(rect, rect);
        shape.set_start_index(start as u32);
        shape.set_end_index(end as u32);
        attrs.insert(shape);
    }

    /// Reserves the space of the indicators and of every inline emoji with Pango shapes.
    /// The emoji square is the same whether the sticker is loaded or not, so text never moves.
    fn apply_attributes(&self) {
        let imp = self.imp();
        let text = imp.label.text();
        let attrs = pango::AttrList::new();
        let mut any = false;

        if let (Some((ind_width, ind_height)), Some(start_index)) = (
            imp.indicators_size.get(),
            text.rfind(OBJECT_REPLACEMENT_CHARACTER),
        ) {
            let width = ind_width + INDICATORS_SPACING + 4;
            let height = ind_height.max(1);
            let logical_rect = pango::Rectangle::new(
                0,
                -(height - (height / 4)) * pango::SCALE,
                width * pango::SCALE,
                height * pango::SCALE,
            );
            Self::insert_shape(
                &attrs,
                start_index,
                start_index + OBJECT_REPLACEMENT_CHARACTER.len_utf8(),
                &logical_rect,
            );
            any = true;
        }

        let size = imp.emoji_px.get() * pango::SCALE;
        let top = imp.emoji_top.get();
        for slot in imp.slots.borrow().iter() {
            // The first character gets the square; any further characters of a
            // multi-character fallback get none, so the entity takes one square.
            let first_end = (slot.start
                + text[slot.start..].chars().next().map_or(0, char::len_utf8))
            .min(slot.end);
            Self::insert_shape(&attrs, slot.start, first_end, &pango::Rectangle::new(0, top, size, size));
            if first_end < slot.end {
                Self::insert_shape(&attrs, first_end, slot.end, &pango::Rectangle::new(0, top, 0, size));
            }
            // The id travels in the underline and strikethrough colours; inside a link
            // or struck-out text those lines would be drawn in them.
            for mut line in [
                pango::AttrInt::new_underline(pango::Underline::None),
                pango::AttrInt::new_strikethrough(false),
            ] {
                line.set_start_index(slot.start as u32);
                line.set_end_index(slot.end as u32);
                attrs.insert(line);
            }
            any = true;
        }

        imp.label.set_attributes(any.then_some(&attrs));
    }

    /// Finds the custom emoji entities in the parsed markup (see `utils::convert_to_markup`).
    fn collect_emoji_slots(&self) {
        let imp = self.imp();
        let text = imp.label.text();
        let mut slots = Vec::new();
        if let Some(attrs) = imp.label.layout().attributes() {
            let rgb = |attr: &pango::Attribute| {
                let color = attr.downcast_ref::<pango::AttrColor>()?.color();
                Some((color.red(), color.green(), color.blue()))
            };
            let attrs = attrs.attributes();
            for mark in attrs.iter().filter(|a| a.type_() == pango::AttrType::StrikethroughColor) {
                let start = mark.start_index() as usize;
                let end = (mark.end_index() as usize).min(text.len());
                // The strikethrough colour is unique per emoji and gives the range; an equal
                // underline colour next door may have been merged into a longer one.
                let id = attrs
                    .iter()
                    .filter(|a| a.type_() == pango::AttrType::UnderlineColor)
                    .find(|a| a.start_index() as usize <= start && start < a.end_index() as usize)
                    .and_then(|underline| utils::custom_emoji_id_from_colors(rgb(underline)?, rgb(mark)?));
                let Some(id) = id else { continue };
                if start < end && text.is_char_boundary(start) && text.is_char_boundary(end) {
                    slots.push(EmojiSlot { start, end, id });
                }
            }
        }
        slots.sort_by_key(|slot| slot.start);
        slots.truncate(MAX_INLINE_EMOJI);

        imp.stickers
            .borrow_mut()
            .retain(|id, _| slots.iter().any(|slot| slot.id == *id));
        imp.requested
            .borrow_mut()
            .retain(|id| slots.iter().any(|slot| slot.id == *id));
        imp.slots.replace(slots);
    }

    /// Recomputes the emoji square from the label's current font; true when it changed.
    fn refresh_emoji_metrics(&self) -> bool {
        let imp = self.imp();
        let ctx = imp.label.pango_context();
        let (size, absolute) = ctx
            .font_description()
            .map_or((0, false), |d| (d.size(), d.is_size_absolute()));
        let dpi = gtk::Settings::default()
            .map(|s| f64::from(s.gtk_xft_dpi()) / 1024.0)
            .filter(|dpi| *dpi > 0.0)
            .unwrap_or(96.0);
        let px = emoji_square_px(size, absolute, dpi);
        let metrics = ctx.metrics(None, None);
        let (ascent, descent) = (metrics.ascent(), metrics.descent());
        let top = -ascent + (ascent + descent - px * pango::SCALE) / 2;

        // `|` not `||`: both cells must always be updated.
        let changed = (imp.emoji_px.replace(px) != px) | (imp.emoji_top.replace(top) != top);
        if changed && !imp.slots.borrow().is_empty() {
            self.apply_attributes();
            self.invalidate_measure_cache();
            self.queue_resize();
            self.rebuild_children();
        }
        changed
    }

    fn schedule_emoji_refresh(&self) {
        if self.imp().slots.borrow().is_empty() {
            return;
        }
        glib::idle_add_local_once(clone!(#[weak(rename_to = obj)] self, move || {
            obj.refresh_emoji_metrics();
        }));
    }

    #[cfg(feature = "qa")]
    pub(crate) fn emoji_px(&self) -> i32 {
        self.imp().emoji_px.get()
    }

    #[cfg(feature = "qa")]
    pub(crate) fn set_emoji_play_once(&self, play_once: bool) {
        self.imp().emoji_play_once.set(play_once);
    }

    /// Bounds of the inline emoji widgets in this label's coordinates, and whether each
    /// has a place to animate in (for the QA sandbox).
    #[cfg(feature = "qa")]
    pub(crate) fn inline_emoji_bounds(&self) -> Vec<(bool, graphene::Rect)> {
        self.imp()
            .children
            .borrow()
            .iter()
            .filter_map(|child| {
                let rect = child.compute_bounds(self)?;
                let placed = child.downcast_ref::<ui::Sticker>().is_some_and(ui::Sticker::has_place);
                Some((placed, rect))
            })
            .collect()
    }

    /// Lets the label fetch custom emoji stickers for its text.
    pub(crate) fn set_session(&self, session: Option<model::ClientStateSession>) {
        self.imp().session.replace(session);
        self.fetch_missing_stickers();
    }

    /// Hands over stickers by custom emoji id without going through TDLib.
    pub(crate) fn provide_custom_emoji_stickers(
        &self,
        stickers: impl IntoIterator<Item = (i64, tdlib::types::Sticker)>,
    ) {
        let imp = self.imp();
        let mut changed = false;
        for (id, sticker) in stickers {
            // A late answer for a message this row no longer shows is dropped.
            if imp.slots.borrow().iter().any(|slot| slot.id == id) {
                imp.stickers.borrow_mut().insert(id, sticker);
                changed = true;
            }
        }
        if changed {
            self.rebuild_children();
        }
    }

    fn fetch_missing_stickers(&self) {
        let imp = self.imp();
        if !self.is_mapped() {
            return;
        }
        let Some(session) = imp.session.borrow().clone() else {
            return;
        };
        let mut missing: Vec<i64> = Vec::new();
        for slot in imp.slots.borrow().iter() {
            if !imp.stickers.borrow().contains_key(&slot.id)
                && !imp.requested.borrow().contains(&slot.id)
                && !missing.contains(&slot.id)
            {
                missing.push(slot.id);
            }
        }
        if missing.is_empty() {
            return;
        }
        imp.requested.borrow_mut().extend(missing.iter().copied());
        let client_id = session.client_().id();

        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            let mut found = Vec::new();
            for chunk in missing.chunks(EMOJI_FETCH_CHUNK) {
                match tdlib::functions::get_custom_emoji_stickers(chunk.to_vec(), client_id).await {
                    Ok(tdlib::enums::Stickers::Stickers(data)) => {
                        for (idx, sticker) in data.stickers.into_iter().enumerate() {
                            let id = match &sticker.full_type {
                                tdlib::enums::StickerFullType::CustomEmoji(ce) => {
                                    Some(ce.custom_emoji_id)
                                }
                                _ => chunk.get(idx).copied(),
                            };
                            found.extend(id.map(|id| (id, sticker)));
                        }
                    }
                    // Not retried: the fallback emoji stays.
                    Err(e) => log::warn!("get_custom_emoji_stickers failed for message text: {e:?}"),
                }
            }
            obj.provide_custom_emoji_stickers(found);
        }));
    }

    fn clear_children(&self) {
        // Dropping a sticker gives its place back (`ui::Sticker::set_inline`).
        for child in self.imp().children.take() {
            child.unparent();
        }
    }

    fn rebuild_children(&self) {
        let imp = self.imp();
        if imp.slots.borrow().is_empty() && imp.children.borrow().is_empty() {
            return;
        }
        self.clear_children();
        if !self.is_mapped() {
            return;
        }
        let text = imp.label.text();
        let session = imp.session.borrow().clone();
        let mut children = Vec::new();
        for slot in imp.slots.borrow().iter() {
            let fallback = gtk::Label::builder()
                .label(&text[slot.start..slot.end])
                // The message text already holds this character for screen readers.
                .accessible_role(gtk::AccessibleRole::Presentation)
                .halign(gtk::Align::Center)
                .valign(gtk::Align::Center)
                .build();
            let sticker = imp.stickers.borrow().get(&slot.id).cloned();
            let child: gtk::Widget = match sticker {
                Some(sticker) => {
                    let widget = ui::Sticker::new();
                    // Limited app-wide: the fallback stays until the sticker has a place.
                    widget.set_inline();
                    widget.set_longer_side_size(imp.emoji_px.get());
                    if matches!(
                        sticker.full_type,
                        tdlib::enums::StickerFullType::CustomEmoji(ref d) if d.needs_repainting
                    ) {
                        widget.add_css_class("needs-repainting");
                    }
                    let looped = !imp.emoji_play_once.get();
                    match session.clone() {
                        Some(session) => widget.update_sticker_with_fallback(
                            sticker,
                            looped,
                            session,
                            Some(fallback.upcast()),
                        ),
                        None => widget.update_sticker_local_with_fallback(
                            sticker,
                            looped,
                            Some(fallback.upcast()),
                        ),
                    }
                    widget.upcast()
                }
                None => fallback.upcast(),
            };
            // Clicks and selection go to the text underneath.
            child.set_can_target(false);
            child.set_can_focus(false);
            child.set_parent(self);
            children.push(child);
        }
        imp.children.replace(children);
        self.queue_allocate();
    }

    /// Top-left of the slot's square in widget coordinates, from the label's layout.
    fn emoji_origin(&self, start: usize) -> Option<(f32, f32)> {
        let imp = self.imp();
        let layout = imp.label.layout();
        let (offset_x, offset_y) = imp.label.layout_offsets();
        let pos = layout.index_to_pos(start as i32);
        let x = pos.x().min(pos.x() + pos.width());

        let mut iter = layout.iter();
        let baseline = loop {
            let line = iter.line_readonly()?;
            let first = line.start_index() as usize;
            if (first..first + line.length() as usize).contains(&start) {
                break iter.baseline();
            }
            if !iter.next_line() {
                return None;
            }
        };
        let scale = pango::SCALE as f32;
        Some((
            offset_x as f32 + x as f32 / scale,
            offset_y as f32 + (baseline + imp.emoji_top.get()) as f32 / scale,
        ))
    }

    fn allocate_emoji_children(&self) {
        let imp = self.imp();
        let slots = imp.slots.borrow();
        let children = imp.children.borrow();
        if slots.len() != children.len() {
            return;
        }
        let side = imp.emoji_px.get() as f32;
        for (slot, child) in slots.iter().zip(children.iter()) {
            let Some((x, y)) = self.emoji_origin(slot.start) else {
                child.set_child_visible(false);
                continue;
            };
            child.set_child_visible(true);
            let (_, w, _, _) = child.measure(gtk::Orientation::Horizontal, -1);
            let (_, h, _, _) = child.measure(gtk::Orientation::Vertical, -1);
            let transform = gsk::Transform::new().translate(&graphene::Point::new(
                x + (side - w as f32) / 2.0,
                y + (side - h as f32) / 2.0,
            ));
            child.allocate(w, h, -1, Some(transform));
        }
    }

    fn refresh_indicators_layout(&self) {
        let imp = self.imp();
        if let Some(indicators) = imp.indicators.borrow().as_ref() {
            let (_, ind_w, _, _) = indicators.measure(gtk::Orientation::Horizontal, -1);
            let (_, ind_h, _, _) = indicators.measure(gtk::Orientation::Vertical, -1);
            imp.indicators_size.set(Some((ind_w, ind_h)));
            self.apply_attributes();
            self.invalidate_measure_cache();
            self.queue_resize();
        }
    }

    fn compute_is_opposite_text_direction(&self) -> bool {
        let text = self.imp().text.borrow();
        let text_direction = pango::find_base_dir(&text);
        let widget_direction = self.direction();

        (text_direction == pango::Direction::Rtl && widget_direction == gtk::TextDirection::Ltr)
            || text_direction == pango::Direction::Ltr
                && widget_direction == gtk::TextDirection::Rtl
    }

    fn update_label(&self) {
        let imp = self.imp();
        let opposite = self.compute_is_opposite_text_direction();
        imp.is_opposite_dir.set(opposite);
        self.invalidate_measure_cache();

        let text = imp.text.borrow();
        // Text without custom emoji, nearly all of it, takes none of the emoji steps.
        let has_emoji = text.contains(utils::CUSTOM_EMOJI_MARKUP_HINT);
        if has_emoji {
            // Start from the markup's own attributes so the emoji can be read from them.
            imp.label.set_attributes(None);
        }
        if let Some(indicators) = imp.indicators.borrow().as_ref() {
            if !opposite {
                imp.label
                    .set_label(&format!("{text}{OBJECT_REPLACEMENT_CHARACTER}"));
            } else {
                imp.label.set_label(&text);
            }

            let (_, ind_w, _, _) = indicators.measure(gtk::Orientation::Horizontal, -1);
            let (_, ind_h, _, _) = indicators.measure(gtk::Orientation::Vertical, -1);
            imp.indicators_size.set(Some((ind_w, ind_h)));
        } else {
            imp.indicators_size.set(None);
            imp.label.set_label(&text);
        }
        drop(text);

        if has_emoji {
            self.collect_emoji_slots();
            // Every time, not only the first: the font size can change in Preferences.
            if !imp.slots.borrow().is_empty() {
                self.refresh_emoji_metrics();
            }
        } else if !imp.slots.borrow().is_empty() {
            imp.slots.borrow_mut().clear();
            imp.stickers.borrow_mut().clear();
            imp.requested.borrow_mut().clear();
            self.clear_children();
        }
        self.apply_attributes();
        if has_emoji && self.is_mapped() {
            self.rebuild_children();
            self.fetch_missing_stickers();
        }
    }

    pub(crate) fn label(&self) -> String {
        self.imp().text.borrow().clone()
    }

    pub(crate) fn set_label(&self, label: String) {
        let imp = self.imp();
        let old = imp.text.replace(label);
        if old != *imp.text.borrow() {
            self.update_label();
            self.notify("label");
        }
    }

    pub(crate) fn add_label_class(&self, class: &str) {
        self.imp().label.add_css_class(class);
        self.invalidate_measure_cache();
        self.schedule_emoji_refresh();
    }

    pub(crate) fn indicators(&self) -> Option<ui::MessageIndicators> {
        self.imp().indicators.borrow().clone()
    }

    pub(crate) fn set_indicators(&self, indicators: Option<ui::MessageIndicators>) {
        let imp = self.imp();
        let old = imp.indicators.replace(indicators);
        if old != *imp.indicators.borrow() {
            if let Some((weak_ind, hid)) = imp.indicators_handler.take() {
                if let Some(ind) = weak_ind.upgrade() {
                    ind.disconnect(hid);
                }
            }
            if let Some(old) = old {
                old.unparent();
            }

            if let Some(indicators) = imp.indicators.borrow().as_ref() {
                indicators.set_parent(self);
                let hid = indicators.connect_updated(glib::clone!(#[weak(rename_to = obj)] self, move |_| {
                    obj.refresh_indicators_layout();
                }));
                imp.indicators_handler
                    .replace(Some((indicators.downgrade(), hid)));
            }

            self.update_label();
            self.notify("indicators");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emoji_square_follows_font_size() {
        // 12pt at 96 dpi is 16px, so 20px; the same size given absolutely.
        assert_eq!(emoji_square_px(12 * pango::SCALE, false, 96.0), 20);
        assert_eq!(emoji_square_px(16 * pango::SCALE, true, 96.0), 20);
        assert_eq!(emoji_square_px(0, false, 96.0), 20);
        assert_eq!(emoji_square_px(1, true, 96.0), 12);
        assert_eq!(emoji_square_px(200 * pango::SCALE, true, 96.0), 64);
    }
}
