//! A chat's own background drawn behind the whole window, iMessage style.
//!
//! [`ChatArt`] wraps the session (chat list and conversation). When the open
//! chat has its own background (an image, a gradient, a colour or Telegram's
//! animated gradient), it draws that background across the whole window and
//! adds the `chat-art` class to the window, which makes the chat list, the
//! topics column and the title bars transparent. [`FrostBin`]s around those
//! regions then draw their part of one cached, blurred copy of the background
//! plus a tint: the frosted columns and title bar of the approved mock-up. The
//! conversation itself shows the background sharp (with the chat's dim).
//!
//! The drawing of the background stays in [`Background`], which registers
//! itself here while it is mapped.

use std::cell::Cell;
use std::cell::RefCell;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gtk::gdk;
use gtk::glib;
use gtk::graphene;
use gtk::gsk;

use crate::ui::Background;

/// Blur radius of the frosted regions.
const FROST_BLUR: f32 = 36.0;
/// The background is blurred on a larger canvas so the edges do not darken.
const FROST_PAD: f32 = 72.0;

/// A blurred background with the widget size and generation it was made for.
type BlurredCache = Option<(gdk::Texture, (i32, i32), u64)>;
/// The window whose focus changes are watched, and the handler.
type ActiveHandler = Option<(glib::WeakRef<gtk::Window>, glib::SignalHandlerId)>;

mod imp {
    use super::*;

    #[derive(Default)]
    pub(crate) struct ChatArt {
        pub(super) source: glib::WeakRef<Background>,
        pub(super) frosts: RefCell<Vec<glib::WeakRef<super::FrostBin>>>,
        /// Blurred background, with the size and generation it was made for.
        pub(super) blurred: RefCell<BlurredCache>,
        pub(super) generation: Cell<u64>,
        pub(super) size: Cell<(i32, i32)>,
        pub(super) active_handler: RefCell<ActiveHandler>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ChatArt {
        const NAME: &'static str = "ApsisChatArt";
        type Type = super::ChatArt;
        type ParentType = adw::Bin;
    }

    impl ObjectImpl for ChatArt {}

    impl WidgetImpl for ChatArt {
        fn map(&self) {
            self.parent_map();
            let obj = self.obj();
            if let Some(window) = obj.root().and_downcast::<gtk::Window>() {
                let weak = obj.downgrade();
                let id = window.connect_is_active_notify(move |_| {
                    if let Some(obj) = weak.upgrade() {
                        obj.queue_frosts();
                    }
                });
                self.active_handler.replace(Some((window.downgrade(), id)));
            }
            obj.update_window_class();
        }

        fn unmap(&self) {
            if let Some((window, id)) = self.active_handler.take() {
                if let Some(window) = window.upgrade() {
                    window.disconnect(id);
                }
            }
            self.parent_unmap();
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            // `size_allocate` is never called on a widget with a layout
            // manager (AdwBin has one), so a new size is noticed here: the
            // background covers the whole window, so every frosted region's
            // part of it moves.
            let size = (obj.width(), obj.height());
            if self.size.replace(size) != size {
                obj.art_changed();
            }
            // A frosted region that moved without changing size keeps its
            // old render node (and so its old slice) unless told to redraw.
            obj.queue_moved_frosts();
            if let Some(background) = obj.active_source() {
                let bounds = graphene::Rect::new(0.0, 0.0, obj.width() as f32, obj.height() as f32);
                background.snapshot_art(snapshot, &bounds);
                // The chat's dim over the whole conversation column, composer
                // row included; the frosted regions draw over it anyway.
                let dim = background.art_dim();
                if dim > 0.0 {
                    snapshot.append_color(&gdk::RGBA::new(0.0, 0.0, 0.0, dim), &bounds);
                }
            }
            if let Some(child) = obj.child() {
                obj.snapshot_child(&child, snapshot);
            }
        }
    }

    impl BinImpl for ChatArt {}

    #[derive(Default)]
    pub(crate) struct FrostBin {
        pub(super) art: glib::WeakRef<super::ChatArt>,
        /// Where its slice was taken from (offset from ChatArt) last time.
        pub(super) drawn_at: Cell<Option<(f32, f32)>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FrostBin {
        const NAME: &'static str = "ApsisFrostBin";
        type Type = super::FrostBin;
        type ParentType = adw::Bin;
    }

    impl ObjectImpl for FrostBin {}

    impl WidgetImpl for FrostBin {
        fn map(&self) {
            self.parent_map();
            let obj = self.obj();
            if let Some(art) = obj
                .ancestor(super::ChatArt::static_type())
                .and_downcast::<super::ChatArt>()
            {
                art.register_frost(&obj);
                self.art.set(Some(&art));
            }
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            if let Some(art) = self.art.upgrade() {
                obj.snapshot_frost(&art, snapshot);
            }
            if let Some(child) = obj.child() {
                obj.snapshot_child(&child, snapshot);
            }
        }
    }

    impl BinImpl for FrostBin {}
}

glib::wrapper! {
    pub(crate) struct ChatArt(ObjectSubclass<imp::ChatArt>)
        @extends gtk::Widget, adw::Bin;
}

glib::wrapper! {
    pub(crate) struct FrostBin(ObjectSubclass<imp::FrostBin>)
        @extends gtk::Widget, adw::Bin;
}

impl ChatArt {
    /// Called by the conversation's [`Background`] when it is mapped
    /// (`Some`) or unmapped (`None`).
    pub(crate) fn set_source(&self, background: Option<&Background>) {
        let imp = self.imp();
        match background {
            Some(bg) => imp.source.set(Some(bg)),
            None => imp.source.set(None),
        }
        self.art_changed();
    }

    /// The background, when the open chat has one of its own.
    fn active_source(&self) -> Option<Background> {
        self.imp()
            .source
            .upgrade()
            .filter(|bg| bg.is_mapped() && bg.has_art())
    }

    /// Whether a chat's own background currently takes over the window.
    pub(crate) fn is_active(&self) -> bool {
        self.active_source().is_some()
    }

    /// The background or its size changed: drop the blurred copy and redraw.
    pub(crate) fn art_changed(&self) {
        let imp = self.imp();
        imp.generation.set(imp.generation.get().wrapping_add(1));
        imp.blurred.replace(None);
        self.update_window_class();
        self.queue_draw();
        self.queue_frosts();
    }

    fn update_window_class(&self) {
        if let Some(window) = self.root().and_downcast::<gtk::Window>() {
            if self.is_active() {
                window.add_css_class("chat-art");
            } else {
                window.remove_css_class("chat-art");
            }
        }
    }

    fn register_frost(&self, frost: &FrostBin) {
        let mut frosts = self.imp().frosts.borrow_mut();
        frosts.retain(|w| w.upgrade().is_some_and(|f| &f != frost));
        frosts.push(frost.downgrade());
    }

    /// Redraws the frosted regions whose offset from this widget changed
    /// since they last drew (moved by a bar opening above them, say).
    fn queue_moved_frosts(&self) {
        if !self.is_active() {
            return;
        }
        for frost in self
            .imp()
            .frosts
            .borrow()
            .iter()
            .filter_map(|w| w.upgrade())
        {
            let Some(drawn_at) = frost.imp().drawn_at.get() else {
                continue;
            };
            let now = frost
                .compute_point(self, &graphene::Point::new(0.0, 0.0))
                .map(|p| (p.x(), p.y()));
            if now != Some(drawn_at) {
                frost.queue_draw();
            }
        }
    }

    fn queue_frosts(&self) {
        self.imp()
            .frosts
            .borrow_mut()
            .retain(|w| match w.upgrade() {
                Some(frost) => {
                    frost.queue_draw();
                    true
                }
                None => false,
            });
    }

    /// The blurred background at this widget's size, made once per change.
    fn blurred(&self) -> Option<gdk::Texture> {
        let background = self.active_source()?;
        let imp = self.imp();
        let size = (self.width(), self.height());
        if size.0 <= 0 || size.1 <= 0 {
            return None;
        }
        let generation = imp.generation.get();
        if let Some((texture, made_size, made_generation)) = imp.blurred.borrow().as_ref() {
            if *made_size == size && *made_generation == generation {
                return Some(texture.clone());
            }
        }
        let (w, h) = (size.0 as f32, size.1 as f32);
        let bounds = graphene::Rect::new(0.0, 0.0, w, h);
        let renderer = self.native()?.renderer()?;
        // The exact image the window layer draws (same cover crop and
        // gradient ends), so frost and sharp background line up ...
        let sharp_snapshot = gtk::Snapshot::new();
        background.snapshot_art(&sharp_snapshot, &bounds);
        let sharp = renderer.render_texture(sharp_snapshot.to_node()?, Some(&bounds));
        // ... blurred with its edge pixels stretched into a margin, so the
        // window's edges do not darken.
        let snapshot = gtk::Snapshot::new();
        snapshot.push_blur(FROST_BLUR as f64);
        append_edge_clamped(&snapshot, &sharp, w, h, FROST_PAD);
        snapshot.pop();
        let texture = renderer.render_texture(snapshot.to_node()?, Some(&bounds));
        imp.blurred
            .replace(Some((texture.clone(), size, generation)));
        Some(texture)
    }
}

impl FrostBin {
    fn snapshot_frost(&self, art: &ChatArt, snapshot: &gtk::Snapshot) {
        let Some(texture) = art.blurred() else {
            return;
        };
        let Some(origin) = self.compute_point(art, &graphene::Point::new(0.0, 0.0)) else {
            return;
        };
        let (w, h) = (self.width() as f32, self.height() as f32);
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        self.imp().drawn_at.set(Some((origin.x(), origin.y())));
        let own = graphene::Rect::new(0.0, 0.0, w, h);
        snapshot.push_clip(&own);
        snapshot.append_texture(
            &texture,
            &graphene::Rect::new(
                -origin.x(),
                -origin.y(),
                art.width() as f32,
                art.height() as f32,
            ),
        );
        snapshot.pop();
        let focused = self
            .root()
            .and_downcast::<gtk::Window>()
            .is_none_or(|w| w.is_active());
        snapshot.append_color(
            &frost_tint(adw::StyleManager::default().is_dark(), focused),
            &own,
        );
    }
}

/// Draws `texture` at `(0, 0, w, h)` and repeats its outermost row and
/// column of pixels across a `pad`-wide margin around it (GSK has no
/// clamp-to-edge): one texel is stretched over the margin by drawing the
/// whole texture enlarged and clipping to the margin.
fn append_edge_clamped(snapshot: &gtk::Snapshot, texture: &gdk::Texture, w: f32, h: f32, pad: f32) {
    snapshot.append_texture(texture, &graphene::Rect::new(0.0, 0.0, w, h));
    let kx = pad * texture.width().max(1) as f32 / w;
    let ky = pad * texture.height().max(1) as f32 / h;
    // Per axis: (where the drawn texture starts, its length, clip start, clip
    // length) for the first texel stretched over the leading margin, the
    // texture itself, and the last texel over the trailing margin.
    let cols = [
        (-pad, w * kx, -pad, pad),
        (0.0, w, 0.0, w),
        (w + pad - w * kx, w * kx, w, pad),
    ];
    let rows = [
        (-pad, h * ky, -pad, pad),
        (0.0, h, 0.0, h),
        (h + pad - h * ky, h * ky, h, pad),
    ];
    for (ci, &(dx, dw, cx, cw)) in cols.iter().enumerate() {
        for (ri, &(dy, dh, cy, ch)) in rows.iter().enumerate() {
            if ci == 1 && ri == 1 {
                continue;
            }
            snapshot.push_clip(&graphene::Rect::new(cx, cy, cw, ch));
            // Nearest: linear filtering would blend the edge texel with its
            // neighbour across the stretched margin.
            snapshot.append_scaled_texture(
                texture,
                gsk::ScalingFilter::Nearest,
                &graphene::Rect::new(dx, dy, dw, dh),
            );
            snapshot.pop();
        }
    }
}

/// Tint over the blurred background: darker (or lighter, in the light
/// scheme) while the window is focused, thinner when it is not.
pub(crate) fn frost_tint(dark: bool, focused: bool) -> gdk::RGBA {
    match (dark, focused) {
        (true, true) => gdk::RGBA::new(0.10, 0.10, 0.12, 0.46),
        (true, false) => gdk::RGBA::new(0.10, 0.10, 0.12, 0.28),
        (false, true) => gdk::RGBA::new(0.98, 0.98, 0.99, 0.52),
        (false, false) => gdk::RGBA::new(0.98, 0.98, 0.99, 0.34),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frost_is_lighter_when_unfocused() {
        for dark in [true, false] {
            assert!(frost_tint(dark, false).alpha() < frost_tint(dark, true).alpha());
        }
        assert!(frost_tint(true, true).red() < 0.5 && frost_tint(false, true).red() > 0.5);
    }
}
