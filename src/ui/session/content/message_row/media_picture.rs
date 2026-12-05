use std::cell::Cell;
use std::cell::RefCell;
use std::sync::OnceLock;

use glib::clone;
use gtk::gdk;
use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::CompositeTemplate;

const DEFAULT_ASPECT_RATIO: f64 = 1.0;

/// Media category controlling chat preview geometry so GIFs stay compact,
/// landscape charts stay wide, and tall phone screenshots stay readable inline.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MediaKind {
    #[default]
    Photo,
    Video,
    Gif,
}

/// Computes balanced `(width, height)` in logical pixels for a chat media preview.
pub(crate) fn compute_media_display_size(
    kind: MediaKind,
    native_w: i32,
    native_h: i32,
    aspect_ratio_fallback: f64,
    avail_w: Option<i32>,
) -> (i32, i32) {
    let has_native = native_w > 0 && native_h > 0;
    let raw_ratio = if has_native {
        f64::from(native_w) / f64::from(native_h)
    } else if aspect_ratio_fallback.is_finite() && aspect_ratio_fallback > 0.0 {
        aspect_ratio_fallback
    } else {
        DEFAULT_ASPECT_RATIO
    };

    let (min_ratio, max_ratio, max_w, max_h, min_w, min_h, max_upscale) = match kind {
        // GIFs stay compact and never stretch into blurry half-screen banners.
        MediaKind::Gif => (0.55, 2.20, 320.0, 260.0, 150.0, 110.0, 1.25),
        // Videos stay balanced for both 16:9 widescreen and 9:16 vertical clips.
        MediaKind::Video => {
            if raw_ratio < 0.85 {
                (0.50, 2.40, 360.0, 480.0, 200.0, 140.0, 1.25)
            } else if raw_ratio <= 1.18 {
                (0.50, 2.40, 360.0, 360.0, 200.0, 140.0, 1.25)
            } else {
                (0.50, 2.40, 440.0, 360.0, 200.0, 140.0, 1.25)
            }
        }
        // Photos & screenshots: tall phone screenshots get up to 600px height so
        // inline text (~275–330px wide) is legible without opening the viewer.
        MediaKind::Photo => {
            if raw_ratio <= 0.58 {
                (0.44, 2.60, 460.0, 600.0, 220.0, 140.0, 1.35)
            } else if raw_ratio < 0.85 {
                (0.44, 2.60, 420.0, 540.0, 220.0, 140.0, 1.35)
            } else if raw_ratio <= 1.18 {
                (0.44, 2.60, 400.0, 400.0, 200.0, 140.0, 1.35)
            } else {
                (0.44, 2.60, 460.0, 380.0, 220.0, 140.0, 1.35)
            }
        }
    };

    let display_ratio = raw_ratio.clamp(min_ratio, max_ratio);

    let mut w = max_w;
    let mut h = w / display_ratio;
    if h > max_h {
        h = max_h;
        w = h * display_ratio;
    }

    // Avoid blowing up small low-res images/GIFs into blurry blocks.
    if has_native {
        let cap_w = (f64::from(native_w) * max_upscale).max(min_w);
        let cap_h = (f64::from(native_h) * max_upscale).max(min_h);
        if w > cap_w {
            w = cap_w;
            h = w / display_ratio;
        }
        if h > cap_h {
            h = cap_h;
            w = h * display_ratio;
        }
    }

    if w < min_w {
        w = min_w.min(max_w);
        h = (w / display_ratio).clamp(min_h, max_h);
    }
    if h < min_h {
        h = min_h.min(max_h);
        w = (h * display_ratio).clamp(min_w, max_w);
    }

    if let Some(limit_w) = avail_w {
        if limit_w > 0 && f64::from(limit_w) < w {
            let scale = f64::from(limit_w) / w;
            w = f64::from(limit_w);
            h = (h * scale).max(1.0);
        }
    }

    (w.round().max(1.0) as i32, h.round().max(1.0) as i32)
}

mod imp {
    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/norvitech/apsis-messenger/ui/session/content/message_row/media_picture.ui")]
    pub(crate) struct MediaPicture {
        pub(super) aspect_ratio: Cell<f64>,
        pub(super) media_kind: Cell<MediaKind>,
        pub(super) native_width: Cell<i32>,
        pub(super) native_height: Cell<i32>,
        /// "Tap to view" badge drawn over a blurred picture (see `set_concealed`).
        pub(super) conceal_label: RefCell<Option<gtk::Label>>,
        #[template_child]
        pub(super) picture: TemplateChild<gtk::Picture>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for MediaPicture {
        const NAME: &'static str = "ApsisMessageMediaPicture";
        type Type = super::MediaPicture;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            Self::bind_template(klass);
            klass.set_css_name("mediapicture");
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for MediaPicture {
        fn properties() -> &'static [glib::ParamSpec] {
            static PROPERTIES: OnceLock<Vec<glib::ParamSpec>> = OnceLock::new();
            PROPERTIES.get_or_init(|| {
                vec![
                    glib::ParamSpecObject::builder::<gdk::Paintable>("paintable")
                        .explicit_notify()
                        .build(),
                    glib::ParamSpecDouble::builder("aspect-ratio")
                        .explicit_notify()
                        .build(),
                ]
            })
        }

        fn set_property(&self, _id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
            let obj = self.obj();

            match pspec.name() {
                "paintable" => obj.set_paintable(value.get::<Option<&gdk::Paintable>>().unwrap()),
                "aspect-ratio" => obj.set_aspect_ratio(value.get().unwrap()),
                _ => unimplemented!(),
            }
        }

        fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            let obj = self.obj();

            match pspec.name() {
                "paintable" => obj.paintable().to_value(),
                "aspect-ratio" => obj.aspect_ratio().to_value(),
                _ => unimplemented!(),
            }
        }

        fn constructed(&self) {
            self.parent_constructed();

            let obj = self.obj();
            obj.set_overflow(gtk::Overflow::Hidden);

            self.picture
                .connect_paintable_notify(clone!(#[weak] obj, move |_| {
                    obj.notify("paintable");
                }));
        }

        fn dispose(&self) {
            if let Some(label) = self.conceal_label.take() {
                label.unparent();
            }
            self.picture.unparent();
        }
    }

    impl WidgetImpl for MediaPicture {
        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            let kind = self.media_kind.get();
            let native_w = self.native_width.get();
            let native_h = self.native_height.get();
            let fallback_ratio = self.aspect_ratio.get();
            let has_metadata =
                (native_w > 0 && native_h > 0) || (fallback_ratio.is_finite() && fallback_ratio > 0.0);

            if !has_metadata {
                return match orientation {
                    gtk::Orientation::Horizontal => (120, 240, -1, -1),
                    gtk::Orientation::Vertical => (100, 160, -1, -1),
                    _ => (120, 160, -1, -1),
                };
            }

            let (nat_w, nat_h) =
                compute_media_display_size(kind, native_w, native_h, fallback_ratio, None);
            let min_w = nat_w.min(120).max(1);

            if let gtk::Orientation::Horizontal = orientation {
                let natural = if for_size > 0 && for_size < nat_h {
                    ((f64::from(for_size) * (f64::from(nat_w) / f64::from(nat_h.max(1)))).round()
                        as i32)
                        .clamp(1, nat_w)
                } else {
                    nat_w
                };
                let minimum = min_w.min(natural);
                (minimum, natural, -1, -1)
            } else if for_size > 0 {
                // For a given width, lock minimum == natural height so containers
                // preserve the exact media aspect ratio instead of vertically squashing it.
                let (_, h) = compute_media_display_size(
                    kind,
                    native_w,
                    native_h,
                    fallback_ratio,
                    Some(for_size),
                );
                (h, h, -1, -1)
            } else {
                let (_, min_h) = compute_media_display_size(
                    kind,
                    native_w,
                    native_h,
                    fallback_ratio,
                    Some(min_w),
                );
                (min_h.min(nat_h), nat_h, -1, -1)
            }
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            self.picture.allocate(width, height, baseline, None);
            if let Some(label) = self.conceal_label.borrow().as_ref() {
                label.allocate(width, height, baseline, None);
            }
        }

        fn request_mode(&self) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }
    }
}

glib::wrapper! {
    pub(crate) struct MediaPicture(ObjectSubclass<imp::MediaPicture>)
        @extends gtk::Widget;
}

impl MediaPicture {
    pub(crate) fn paintable(&self) -> Option<gdk::Paintable> {
        self.imp().picture.paintable()
    }

    pub(crate) fn set_paintable(&self, paintable: Option<&impl IsA<gdk::Paintable>>) {
        self.imp().picture.set_paintable(paintable);
    }

    /// Hides the picture behind a blur with `hint` on top ("Tap to view"), or shows it again
    /// with `None`. The blur is only a courtesy on top of the caller showing nothing but the
    /// tiny minithumbnail while the media is concealed.
    pub(crate) fn set_concealed(&self, hint: Option<&str>) {
        let imp = self.imp();
        match hint {
            Some(hint) => {
                self.add_css_class("concealed");
                let existing = imp.conceal_label.borrow().clone();
                let label = existing.unwrap_or_else(|| {
                    let label = gtk::Label::builder()
                        .halign(gtk::Align::Center)
                        .valign(gtk::Align::Center)
                        .can_target(false)
                        .css_classes(["conceal-hint"])
                        .build();
                    label.set_parent(self);
                    imp.conceal_label.replace(Some(label.clone()));
                    label
                });
                label.set_label(hint);
            }
            None => {
                self.remove_css_class("concealed");
                if let Some(label) = imp.conceal_label.take() {
                    label.unparent();
                }
            }
        }
        self.queue_allocate();
    }

    pub(crate) fn aspect_ratio(&self) -> f64 {
        self.imp().aspect_ratio.get()
    }

    pub(crate) fn set_aspect_ratio(&self, aspect_ratio: f64) {
        let aspect_ratio = if aspect_ratio.is_finite() && aspect_ratio > 0.0 {
            aspect_ratio
        } else {
            DEFAULT_ASPECT_RATIO
        };
        let imp = self.imp();
        let w_changed = imp.native_width.replace(0) != 0;
        let h_changed = imp.native_height.replace(0) != 0;
        let r_changed = (imp.aspect_ratio.replace(aspect_ratio) - aspect_ratio).abs() > f64::EPSILON;
        if !(w_changed || h_changed || r_changed) {
            return;
        }
        self.queue_resize();
        self.notify("aspect-ratio");
    }

    pub(crate) fn set_media_dimensions(&self, kind: MediaKind, width: i32, height: i32) {
        let imp = self.imp();
        let w = width.max(0);
        let h = height.max(0);
        let ratio = if w > 0 && h > 0 {
            f64::from(w) / f64::from(h)
        } else {
            DEFAULT_ASPECT_RATIO
        };
        // Update all four cells unconditionally (avoid short-circuit `||` skipping writes).
        let kind_changed = imp.media_kind.replace(kind) != kind;
        let w_changed = imp.native_width.replace(w) != w;
        let h_changed = imp.native_height.replace(h) != h;
        let ratio_changed = (imp.aspect_ratio.replace(ratio) - ratio).abs() > f64::EPSILON;
        if kind_changed || w_changed || h_changed || ratio_changed {
            self.queue_resize();
            self.notify("aspect-ratio");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gif_stays_compact_and_never_stretches_to_banner() {
        // Typical 16:9 Tenor/Giphy reaction GIF (498x278)
        let (w, h) = compute_media_display_size(MediaKind::Gif, 498, 278, 1.0, None);
        assert_eq!((w, h), (320, 179));

        // Small low-res GIF (240x180) is capped at 1.25x instead of getting blurry
        let (sw, sh) = compute_media_display_size(MediaKind::Gif, 240, 180, 1.0, None);
        assert_eq!((sw, sh), (300, 225));

        // Large square GIF stays compact
        let (qw, qh) = compute_media_display_size(MediaKind::Gif, 500, 500, 1.0, None);
        assert_eq!((qw, qh), (260, 260));
    }

    #[test]
    fn phone_screenshots_are_readable_inline_while_charts_stay_balanced() {
        // Modern iPhone 9:19.5 screenshot (1179x2556) — previously crushed to 161x350
        let (pw, ph) = compute_media_display_size(MediaKind::Photo, 1179, 2556, 1.0, None);
        assert!(pw >= 270 && pw <= 290, "expected readable phone width, got {pw}x{ph}");
        assert_eq!(ph, 600);

        // 9:16 portrait screenshot
        let (p16w, p16h) = compute_media_display_size(MediaKind::Photo, 1080, 1920, 1.0, None);
        assert!(p16w >= 320 && p16h == 600, "got {p16w}x{p16h}");

        // Landscape desktop stock chart (1600x900)
        let (lw, lh) = compute_media_display_size(MediaKind::Photo, 1600, 900, 1.0, None);
        assert_eq!((lw, lh), (460, 259));

        // Ultra-tall scrolling screenshot clamps aspect ratio instead of collapsing
        let (tw, th) = compute_media_display_size(MediaKind::Photo, 1179, 4800, 1.0, None);
        assert!(tw >= 250 && th == 600, "expected readable clamped width, got {tw}x{th}");
    }

    #[test]
    fn video_handles_landscape_portrait_and_narrow_pane() {
        let (lw, lh) = compute_media_display_size(MediaKind::Video, 1920, 1080, 1.0, None);
        assert_eq!((lw, lh), (440, 248));

        let (pw, ph) = compute_media_display_size(MediaKind::Video, 1080, 1920, 1.0, None);
        assert_eq!((pw, ph), (270, 480));

        // Narrow window scales proportionally
        let (nw, nh) = compute_media_display_size(MediaKind::Video, 1920, 1080, 1.0, Some(220));
        assert_eq!((nw, nh), (220, 124));
    }
}
