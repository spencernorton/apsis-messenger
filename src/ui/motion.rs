//! Motion shared by the chat view: Telegram-style message entrances and small helpers.
//!
//! An entrance is keyed by message id and timed from when it started, not owned by a row
//! widget. `GtkListView` may rebind a message to another row while it animates (recycling,
//! or the item swap when the server confirms a sent message), and the new row then picks
//! the motion up at the same point instead of snapping to its final place.

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::Duration;
use std::time::Instant;

use gtk::glib;
use gtk::prelude::*;

use crate::theme::BubbleAnimation;

/// Spring and timing of one entrance style.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct EntranceCurve {
    /// How long the row takes to open to its full height.
    pub(crate) height_ms: f64,
    /// Damping ratio of the bubble's spring (1 = no overshoot).
    pub(crate) damping: f64,
    /// Angular frequency of the bubble's spring, in radians per second.
    pub(crate) omega: f64,
    /// Scale the bubble grows from.
    pub(crate) scale_from: f64,
    /// How far below its place the bubble starts, in pixels.
    pub(crate) rise_px: f64,
    /// Total length, after which the entrance is over.
    pub(crate) total_ms: f64,
}

impl EntranceCurve {
    pub(crate) fn for_style(style: BubbleAnimation) -> Option<Self> {
        match style {
            BubbleAnimation::Off => None,
            BubbleAnimation::Snappy => Some(Self {
                height_ms: 260.0,
                damping: 0.78,
                omega: 24.0,
                scale_from: 0.88,
                rise_px: 22.0,
                total_ms: 420.0,
            }),
            BubbleAnimation::Spring => Some(Self {
                height_ms: 300.0,
                damping: 0.55,
                omega: 20.0,
                scale_from: 0.80,
                rise_px: 28.0,
                total_ms: 620.0,
            }),
            BubbleAnimation::Calm => Some(Self {
                height_ms: 240.0,
                damping: 1.0,
                omega: 16.0,
                scale_from: 1.0,
                rise_px: 10.0,
                total_ms: 380.0,
            }),
        }
    }

    /// Fraction of the row's height shown `t_ms` into the entrance (0..=1, no overshoot).
    pub(crate) fn height_at(&self, t_ms: f64) -> f64 {
        ease_out_cubic((t_ms / self.height_ms).clamp(0.0, 1.0))
    }

    /// The bubble's spring position `t_ms` into the entrance (0 → 1, may overshoot).
    pub(crate) fn spring_at(&self, t_ms: f64) -> f64 {
        spring_position(t_ms / 1000.0, self.damping, self.omega)
    }
}

pub(crate) fn ease_out_cubic(x: f64) -> f64 {
    let inv = 1.0 - x.clamp(0.0, 1.0);
    1.0 - inv * inv * inv
}

/// Position of a unit spring released from 0 toward 1 (closed form, so any row can
/// evaluate it from the entrance's start time).
pub(crate) fn spring_position(t: f64, damping: f64, omega: f64) -> f64 {
    if t <= 0.0 {
        return 0.0;
    }
    if damping >= 1.0 {
        // Critically damped.
        return 1.0 - (1.0 + omega * t) * (-omega * t).exp();
    }
    let wd = omega * (1.0 - damping * damping).sqrt();
    let envelope = (-damping * omega * t).exp();
    1.0 - envelope * ((wd * t).cos() + (damping * omega / wd) * (wd * t).sin())
}

/// Whether things may move by themselves: GTK's global switch, and the desktop's Reduced Motion
/// setting, which leaves that switch on.
pub(crate) fn motion_allowed() -> bool {
    gtk::Settings::default()
        .is_none_or(|settings| settings.is_gtk_enable_animations() && !reduced_motion(&settings))
}

/// Read by name: only GTK 4.22 and newer has this setting.
fn reduced_motion(settings: &gtk::Settings) -> bool {
    const NAME: &str = "gtk-interface-reduced-motion";
    settings.find_property(NAME).is_some()
        && glib::EnumValue::from_value(&settings.property_value(NAME))
            .is_some_and(|(_, value)| value.nick() == "reduce")
}

/// Whether chat motion should play: `motion_allowed` and the user's bubble animation style.
pub(crate) fn animations_enabled() -> bool {
    motion_allowed() && crate::theme::current_bubble_animation() != BubbleAnimation::Off
}

/// An entrance belongs to one message of one chat of one account (message ids are
/// only unique within their chat).
pub(crate) type EntranceKey = (i32, i64, i64);

pub(crate) fn entrance_key(message: &crate::model::Message) -> EntranceKey {
    let chat = message.chat_();
    (chat.session_().client_().id(), chat.id(), message.id())
}

thread_local! {
    static ENTRANCES: RefCell<HashMap<EntranceKey, Instant>> = RefCell::new(HashMap::new());
}

/// Entrances older than this are forgotten.
const ENTRANCE_TTL: Duration = Duration::from_millis(1500);

fn prune(map: &mut HashMap<EntranceKey, Instant>, now: Instant) {
    map.retain(|_, started| now.duration_since(*started) < ENTRANCE_TTL);
}

/// Starts (or keeps) the entrance of a message and returns when it started.
pub(crate) fn begin_entrance(key: EntranceKey) -> Instant {
    let now = Instant::now();
    ENTRANCES.with(|e| {
        let mut map = e.borrow_mut();
        prune(&mut map, now);
        *map.entry(key).or_insert(now)
    })
}

/// When the entrance of a message started, if one is still running.
pub(crate) fn entrance_started(key: EntranceKey) -> Option<Instant> {
    let now = Instant::now();
    ENTRANCES.with(|e| {
        e.borrow()
            .get(&key)
            .copied()
            .filter(|started| now.duration_since(*started) < ENTRANCE_TTL)
    })
}

/// A sent message got its server id: its entrance carries on under the new id.
pub(crate) fn carry_entrance(old: EntranceKey, new: EntranceKey) {
    ENTRANCES.with(|e| {
        let mut map = e.borrow_mut();
        if let Some(started) = map.remove(&old) {
            map.insert(new, started);
        }
    });
}

static LIST_EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();

/// Records a chat entering a chat list; returns the time to keep on the item.
pub(crate) fn note_list_item_created() -> Instant {
    let now = Instant::now();
    LIST_EPOCH.get_or_init(|| now);
    now
}

/// A chat that entered its list within the last second, well after the first chats
/// loaded (so the initial load and account switches do not cascade).
pub(crate) fn is_fresh_list_entry(created: Instant) -> bool {
    let Some(epoch) = LIST_EPOCH.get() else {
        return false;
    };
    created.elapsed() < Duration::from_millis(1000)
        && created.duration_since(*epoch) > Duration::from_secs(5)
}

thread_local! {
    /// The pending timer of each one-shot class, by widget address and class.
    static PULSES: RefCell<HashMap<(usize, &'static str), glib::SourceId>> = RefCell::default();
}

/// Plays the CSS animation of `class` on `widget` once, see `hold_css_class`.
/// Nothing plays when animations are off (the system's settings or the Bubble animation "Off").
pub(crate) fn pulse_css_class(widget: &impl IsA<gtk::Widget>, class: &'static str, ms: u64) {
    if animations_enabled() {
        hold_css_class(widget, class, ms);
    }
}

/// Keeps `class` on `widget` for `ms`. A second call starts over, its CSS animation included.
pub(crate) fn hold_css_class(widget: &impl IsA<gtk::Widget>, class: &'static str, ms: u64) {
    let widget = widget.as_ref();
    if widget.has_css_class(class) {
        widget.remove_css_class(class);
        // Asking for the color makes GTK work out the style without the class. Otherwise the
        // next frame sees no change and the animation does not start over.
        widget.color();
    }
    widget.add_css_class(class);

    let key = (widget.as_ptr() as usize, class);
    let weak = widget.downgrade();
    let timer = glib::timeout_add_local_once(Duration::from_millis(ms), move || {
        PULSES.with_borrow_mut(|pulses| pulses.remove(&key));
        if let Some(widget) = weak.upgrade() {
            widget.remove_css_class(class);
        }
    });
    if let Some(older) = PULSES.with_borrow_mut(|pulses| pulses.insert(key, timer)) {
        older.remove();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn springs_start_at_zero_and_settle_at_one() {
        for style in [BubbleAnimation::Snappy, BubbleAnimation::Spring, BubbleAnimation::Calm] {
            let c = EntranceCurve::for_style(style).unwrap();
            assert_eq!(c.spring_at(0.0), 0.0);
            assert!((c.spring_at(c.total_ms) - 1.0).abs() < 0.03, "{style:?} settles");
            assert_eq!(c.height_at(0.0), 0.0);
            assert_eq!(c.height_at(c.height_ms), 1.0);
        }
        assert!(EntranceCurve::for_style(BubbleAnimation::Off).is_none());
    }

    #[test]
    fn height_never_overshoots_but_spring_style_bounces() {
        let c = EntranceCurve::for_style(BubbleAnimation::Spring).unwrap();
        let mut peak: f64 = 0.0;
        for ms in 0..700 {
            let h = c.height_at(ms as f64);
            assert!((0.0..=1.0).contains(&h));
            peak = peak.max(c.spring_at(ms as f64));
        }
        assert!(peak > 1.05, "spring style overshoots ({peak})");
        let calm = EntranceCurve::for_style(BubbleAnimation::Calm).unwrap();
        for ms in 0..700 {
            assert!(calm.spring_at(ms as f64) <= 1.0 + 1e-9);
        }
    }

    #[test]
    fn entrances_carry_over_to_the_confirmed_id_within_their_chat() {
        let started = begin_entrance((1, 77, -42));
        assert_eq!(begin_entrance((1, 77, -42)), started, "a second begin keeps the start");
        assert!(entrance_started((1, 78, -42)).is_none(), "same id, other chat");
        assert!(entrance_started((2, 77, -42)).is_none(), "same chat id, other account");
        carry_entrance((1, 77, -42), (1, 77, 4242));
        assert!(entrance_started((1, 77, -42)).is_none());
        assert_eq!(entrance_started((1, 77, 4242)), Some(started));
    }
}
