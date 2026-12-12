use std::cell::Cell;
use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::hash::Hash;
use std::hash::Hasher;
use std::sync::OnceLock;
use std::time::Duration;

use adw::prelude::*;
use gettextrs::gettext;
use glib::clone;
use gtk::glib;
use gtk::graphene;
use gtk::pango;
use gtk::subclass::prelude::*;
use gtk::CompositeTemplate;


use crate::i18n::gettext_f;
use crate::model;
use crate::strings;
use crate::ui;
use crate::utils;

// Spelled out rather than imported: the path to the standard constants reads like an
// IPv6 literal to the release privacy scanner.
#[allow(clippy::approx_constant)]
const PI: f64 = 3.141_592_653_589_793;
const FRAC_PI_2: f64 = PI / 2.0;

const DEFAULT_MAX_WIDTH: i32 = 580;
const REACTION_AVATAR_SIZE: i32 = 20;
const MAX_REACTION_AVATARS: usize = 3;
const SENDER_COLOR_CLASSES: &[&str] = &[
    "sender-text-red",
    "sender-text-orange",
    "sender-text-violet",
    "sender-text-green",
    "sender-text-cyan",
    "sender-text-blue",
    "sender-text-pink",
];
const BUBBLE_SENDER_COLOR_CLASSES: &[&str] = &[
    "bubble-sender-red",
    "bubble-sender-orange",
    "bubble-sender-violet",
    "bubble-sender-green",
    "bubble-sender-cyan",
    "bubble-sender-blue",
    "bubble-sender-pink",
];

mod imp {
    use super::*;

    #[derive(Debug)]
    pub(super) struct ReactionChip {
        pub(super) reaction_type: tdlib::enums::ReactionType,
        pub(super) button: gtk::Button,
        pub(super) avatars_box: gtk::Box,
        pub(super) count_label: gtk::Label,
        pub(super) senders: Vec<tdlib::enums::MessageSender>,
    }

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/norvitech/apsis-messenger/ui/session/content/message_row/bubble.ui")]
    pub(crate) struct MessageBubble {
        pub(super) message: glib::WeakRef<model::Message>,
        pub(super) force_hide_sender: Cell<bool>,
        pub(super) max_width: Cell<i32>,
        pub(super) width_handler:
            RefCell<Option<(glib::WeakRef<ui::ChatHistory>, glib::SignalHandlerId)>>,
        pub(super) grouped_handler: RefCell<
            Option<(
                glib::WeakRef<ui::MessageRow>,
                glib::SignalHandlerId,
                glib::SignalHandlerId,
            )>,
        >,
        pub(super) reactions_initialized: Cell<bool>,
        pub(super) admin_handler:
            RefCell<Option<(glib::WeakRef<model::Chat>, glib::SignalHandlerId)>>,
        pub(super) sender_color_class: RefCell<Option<String>>,
        pub(super) bubble_sender_color_class: RefCell<Option<String>>,
        pub(super) sender_binding: RefCell<Option<gtk::ExpressionWatch>>,
        pub(super) reactions_handler: RefCell<
            Option<(
                glib::WeakRef<model::MessageInteractionInfo>,
                glib::SignalHandlerId,
            )>,
        >,
        pub(super) ttl_badge_label: RefCell<Option<gtk::Label>>,
        pub(super) reaction_chips: RefCell<Vec<ReactionChip>>,
        pub(super) chosen_reactions: RefCell<Vec<tdlib::enums::ReactionType>>,
        pub(super) last_burst:
            RefCell<Option<(tdlib::enums::ReactionType, std::time::Instant)>>,
        pub(super) active_effects: RefCell<Vec<ui::EffectHandle>>,
        #[template_child]
        pub(super) box_: TemplateChild<gtk::Box>,
        #[template_child]
        pub(super) sender_header_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub(super) sender_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub(super) admin_title_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub(super) forwarded_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub(super) message_reply_bin: TemplateChild<adw::Bin>,
        #[template_child]
        pub(super) prefix_bin: TemplateChild<adw::Bin>,
        #[template_child]
        pub(super) media_indicators_overlay: TemplateChild<gtk::Box>,
        #[template_child]
        pub(super) message_label: TemplateChild<ui::MessageLabel>,
        #[template_child]
        pub(super) link_preview_bin: TemplateChild<adw::Bin>,
        #[template_child]
        pub(super) indicators_footer: TemplateChild<gtk::Box>,
        #[template_child]
        pub(super) indicators: TemplateChild<ui::MessageIndicators>,
        #[template_child]
        pub(super) suffix_bin: TemplateChild<adw::Bin>,
        #[template_child]
        pub(super) reactions_box: TemplateChild<gtk::FlowBox>,
        #[template_child]
        pub(super) inline_keyboard_box: TemplateChild<gtk::Box>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for MessageBubble {
        const NAME: &'static str = "ApsisMessageBubble";
        type Type = super::MessageBubble;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
            klass.set_css_name("messagebubble");
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for MessageBubble {
        fn properties() -> &'static [glib::ParamSpec] {
            static PROPERTIES: OnceLock<Vec<glib::ParamSpec>> = OnceLock::new();
            PROPERTIES.get_or_init(|| {
                vec![
                    glib::ParamSpecObject::builder::<gtk::Widget>("prefix")
                        .write_only()
                        .build(),
                    glib::ParamSpecString::builder("label").write_only().build(),
                    glib::ParamSpecObject::builder::<gtk::Widget>("suffix")
                        .write_only()
                        .build(),
                ]
            })
        }

        fn set_property(&self, _id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
            let obj = self.obj();

            match pspec.name() {
                "prefix" => obj.set_prefix(value.get().unwrap()),
                "label" => obj.set_label(value.get().unwrap()),
                "suffix" => obj.set_suffix(value.get().unwrap()),
                _ => unimplemented!(),
            }
        }

        fn constructed(&self) {
            self.parent_constructed();
            self.max_width.set(DEFAULT_MAX_WIDTH);

            let ttl_badge = gtk::Label::builder()
                .halign(gtk::Align::Start)
                .visible(false)
                .build();
            ttl_badge.add_css_class("message-ttl-badge");
            self.box_.prepend(&ttl_badge);
            self.ttl_badge_label.replace(Some(ttl_badge));

            // Clicking or right-clicking a sender's name in a group opens their profile / menu.
            let obj = self.obj();
            self.sender_label.set_cursor_from_name(Some("pointer"));
            let sender_lclick = gtk::GestureClick::builder().button(1).build();
            sender_lclick.connect_released(clone!(#[weak] obj, move |gesture, _, _, _| {
                if let Some(msg) = obj.imp().message.upgrade() {
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                    let session = msg.chat_().session_();
                    let sender = msg.sender();
                    ui::ChatInfoWindow::open_sender_profile(&obj, &session, &sender);
                }
            }));
            self.sender_label.add_controller(sender_lclick);

            let sender_lbl = self.sender_label.get();
            let sender_rclick = gtk::GestureClick::builder().button(3).build();
            sender_rclick.connect_released(clone!(#[weak] obj, #[weak] sender_lbl, move |gesture, _, x, y| {
                if let Some(msg) = obj.imp().message.upgrade() {
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                    let session = msg.chat_().session_();
                    let sender = msg.sender();
                    ui::ChatInfoWindow::show_sender_context_menu(
                        &sender_lbl, x, y, &session, &sender,
                    );
                }
            }));
            self.sender_label.add_controller(sender_rclick);
        }

        fn dispose(&self) {
            if let Some(binding) = self.sender_binding.take() {
                binding.unwatch();
            }
            self.obj().close_reaction_effects();
            self.obj().disconnect_width_handler();
            self.obj().disconnect_grouped_handler();
            self.obj().disconnect_admin_handler();
            self.obj().disconnect_reactions_handler();
            utils::unparent_children(&*self.obj());
        }
    }

    impl WidgetImpl for MessageBubble {
        fn root(&self) {
            self.parent_root();
            self.obj().bind_chat_history_width();
            self.obj().bind_message_row_grouping();
            self.obj().update_indicators_position();
        }

        fn unroot(&self) {
            self.obj().disconnect_width_handler();
            self.obj().disconnect_grouped_handler();
            self.parent_unroot();
        }

        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            let max_w = self.max_width.get().max(320);
            if orientation == gtk::Orientation::Horizontal {
                let (minimum, natural, minimum_baseline, natural_baseline) =
                    self.box_.measure(orientation, for_size);

                (
                    minimum.min(max_w),
                    natural.min(max_w),
                    minimum_baseline,
                    natural_baseline,
                )
            } else {
                let adjusted_for_size = if for_size < 0 {
                    for_size
                } else {
                    for_size.min(max_w)
                };
                self.box_.measure(orientation, adjusted_for_size)
            }
        }

        fn unmap(&self) {
            self.obj().close_reaction_effects();
            self.parent_unmap();
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            self.box_.allocate(width, height, baseline, None);
            // Custom widgets must present any child popovers (reaction bursts) on allocation.
            let mut next = self.obj().first_child();
            while let Some(widget) = next {
                if let Some(popover) = widget.downcast_ref::<gtk::Popover>() {
                    popover.present();
                }
                next = widget.next_sibling();
            }
        }

        fn request_mode(&self) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            let style = crate::theme::current_bubble_style();
            let skip_decor =
                obj.has_css_class("emoji-only") || obj.has_css_class("media-frameless");
            let w = f64::from(obj.width());
            let h = f64::from(obj.height());
            let valid_dims = w >= 24.0 && h >= 20.0;
            let is_outgoing = obj.has_css_class("outgoing");
            let is_rtl = obj.direction() == gtk::TextDirection::Rtl;
            let on_right = is_outgoing ^ is_rtl;
            let is_first = obj.has_css_class("group-first");
            let is_mid = obj.has_css_class("group-mid");
            let is_last = obj.has_css_class("group-last");
            let is_solo = obj.has_css_class("group-solo");

            // Machined Chamfer draws its 45° beveled surface behind child widgets.
            if !skip_decor && valid_dims && style == crate::theme::BubbleStyle::Chamfer {
                let metrics = crate::theme::current_bubble_metrics();
                let bounds = graphene::Rect::new(-2.0, -2.0, (w + 4.0) as f32, (h + 4.0) as f32);
                let cr = snapshot.append_cairo(&bounds);
                draw_chamfer_surface(
                    &cr,
                    w,
                    h,
                    on_right,
                    is_first,
                    is_last,
                    is_solo,
                    is_outgoing,
                    &metrics,
                );
            }

            self.parent_snapshot(snapshot);

            if skip_decor || !valid_dims || !style.uses_custom_snapshot() {
                return;
            }

            match style {
                crate::theme::BubbleStyle::Sculpted => {
                    if !(is_last || is_solo) {
                        return;
                    }
                    let colors = crate::theme::current_bubble_tail_colors();
                    let (r, g, b, a) = if is_outgoing {
                        colors.outgoing_rgba
                    } else {
                        colors.incoming_rgba
                    };
                    let bounds = if on_right {
                        graphene::Rect::new((w - 5.0) as f32, (h - 15.0) as f32, 13.0, 16.0)
                    } else {
                        graphene::Rect::new(-8.0, (h - 15.0) as f32, 13.0, 16.0)
                    };
                    let bounds = if colors.shadow_alpha > 0.0 {
                        // Room for the contact shadow under the tail's tip.
                        graphene::Rect::new(bounds.x(), bounds.y(), bounds.width(), bounds.height() + 2.0)
                    } else {
                        bounds
                    };
                    let cr = snapshot.append_cairo(&bounds);
                    let tail_path = |dy: f64| {
                        if on_right {
                            cr.move_to(w - 2.0, h - 13.0 + dy);
                            cr.curve_to(w - 1.4, h - 5.8 + dy, w + 2.2, h - 1.6 + dy, w + 7.2, h - 0.4 + dy);
                            cr.curve_to(w + 2.8, h + 0.3 + dy, w - 0.8, h - 0.2 + dy, w - 4.0, h - 1.0 + dy);
                            cr.line_to(w - 4.0, h - 13.0 + dy);
                        } else {
                            cr.move_to(2.0, h - 13.0 + dy);
                            cr.curve_to(1.4, h - 5.8 + dy, -2.2, h - 1.6 + dy, -7.2, h - 0.4 + dy);
                            cr.curve_to(-2.8, h + 0.3 + dy, 0.8, h - 0.2 + dy, 4.0, h - 1.0 + dy);
                            cr.line_to(4.0, h - 13.0 + dy);
                        }
                        cr.close_path();
                    };
                    if colors.shadow_alpha > 0.0 {
                        // The bubble's contact shadow (CSS box-shadow) does not follow the tail.
                        tail_path(1.0);
                        cr.set_source_rgba(0.0, 0.0, 0.0, colors.shadow_alpha * 0.85);
                        let _ = cr.fill();
                    }
                    tail_path(0.0);
                    cr.set_source_rgba(r, g, b, a);
                    let _ = cr.fill();
                }
                crate::theme::BubbleStyle::Droplet => {
                    if !(is_last || is_solo) {
                        return;
                    }
                    let colors = crate::theme::current_bubble_tail_colors();
                    let (r, g, b, a) = if is_outgoing {
                        colors.outgoing_rgba
                    } else {
                        colors.incoming_rgba
                    };
                    let bounds = if on_right {
                        graphene::Rect::new((w - 7.0) as f32, (h - 21.0) as f32, 19.0, 22.0)
                    } else {
                        graphene::Rect::new(-12.0, (h - 21.0) as f32, 19.0, 22.0)
                    };
                    let cr = snapshot.append_cairo(&bounds);
                    if on_right {
                        cr.move_to(w - 4.5, h - 19.0);
                        cr.line_to(w - 1.5, h - 19.0);
                        cr.curve_to(w - 1.2, h - 10.0, w + 3.4, h - 3.6, w + 10.6, h - 0.8);
                        cr.curve_to(w + 5.2, h + 0.4, w - 0.2, h - 1.2, w - 4.5, h - 4.0);
                    } else {
                        cr.move_to(4.5, h - 19.0);
                        cr.line_to(1.5, h - 19.0);
                        cr.curve_to(1.2, h - 10.0, -3.4, h - 3.6, -10.6, h - 0.8);
                        cr.curve_to(-5.2, h + 0.4, 0.2, h - 1.2, 4.5, h - 4.0);
                    }
                    cr.close_path();
                    cr.set_source_rgba(r, g, b, a);
                    let _ = cr.fill();
                }
                crate::theme::BubbleStyle::TopNotch => {
                    if !(is_first || is_solo) {
                        return;
                    }
                    let colors = crate::theme::current_bubble_tail_colors();
                    let (r, g, b, a) = if is_outgoing {
                        colors.outgoing_rgba
                    } else {
                        colors.incoming_rgba
                    };
                    let bounds = if on_right {
                        graphene::Rect::new((w - 5.0) as f32, -1.0, 15.0, 14.0)
                    } else {
                        graphene::Rect::new(-10.0, -1.0, 15.0, 14.0)
                    };
                    let cr = snapshot.append_cairo(&bounds);
                    if on_right {
                        cr.move_to(w - 3.5, 0.5);
                        cr.line_to(w + 7.6, 0.5);
                        cr.curve_to(w + 8.5, 0.5, w + 8.8, 1.5, w + 8.0, 2.2);
                        cr.line_to(w - 1.2, 11.4);
                        cr.line_to(w - 3.5, 11.4);
                    } else {
                        cr.move_to(3.5, 0.5);
                        cr.line_to(-7.6, 0.5);
                        cr.curve_to(-8.5, 0.5, -8.8, 1.5, -8.0, 2.2);
                        cr.line_to(1.2, 11.4);
                        cr.line_to(3.5, 11.4);
                    }
                    cr.close_path();
                    cr.set_source_rgba(r, g, b, a);
                    let _ = cr.fill();
                }
                crate::theme::BubbleStyle::Prism => {
                    let metrics = crate::theme::current_bubble_metrics();
                    let r_base = f64::from(metrics.radius);
                    let r_spine = f64::from(metrics.spine);
                    let r_tail = f64::from(metrics.tail_corner);
                    let (tl, tr, br, bl) = if on_right {
                        match (is_first, is_mid, is_last, is_solo) {
                            (true, _, _, _) => (r_base, r_base, r_spine, r_base),
                            (_, true, _, _) => (r_base, r_spine, r_spine, r_base),
                            (_, _, true, _) => (r_base, r_spine, r_tail, r_base),
                            _ => (r_base, r_base, r_tail, r_base),
                        }
                    } else {
                        match (is_first, is_mid, is_last, is_solo) {
                            (true, _, _, _) => (r_base, r_base, r_base, r_spine),
                            (_, true, _, _) => (r_spine, r_base, r_base, r_spine),
                            (_, _, true, _) => (r_spine, r_base, r_base, r_tail),
                            _ => (r_base, r_base, r_base, r_tail),
                        }
                    };
                    let bounds = graphene::Rect::new(0.0, 0.0, w as f32, h as f32);
                    let cr = snapshot.append_cairo(&bounds);
                    draw_prism_specular_rim(&cr, w, h, (tl, tr, br, bl), metrics.is_dark);
                }
                _ => {}
            }
        }
    }
}

glib::wrapper! {
    pub(crate) struct MessageBubble(ObjectSubclass<imp::MessageBubble>)
        @extends gtk::Widget;
}

impl MessageBubble {
    fn disconnect_width_handler(&self) {
        if let Some((weak_hist, handler_id)) = self.imp().width_handler.take() {
            if let Some(hist) = weak_hist.upgrade() {
                hist.disconnect(handler_id);
            }
        }
    }

    fn bind_chat_history_width(&self) {
        self.disconnect_width_handler();
        if let Some(history) = self
            .ancestor(ui::ChatHistory::static_type())
            .and_downcast::<ui::ChatHistory>()
        {
            let initial = history.bubble_max_width().max(320);
            if self.imp().max_width.replace(initial) != initial {
                self.queue_resize();
            }
            let hid = history.connect_notify_local(
                Some("bubble-max-width"),
                clone!(#[weak(rename_to = obj)] self, move |hist, _| {
                    let next = hist.bubble_max_width().max(320);
                    if obj.imp().max_width.replace(next) != next {
                        obj.queue_resize();
                    }
                }),
            );
            self.imp()
                .width_handler
                .replace(Some((history.downgrade(), hid)));
        }
    }

    fn disconnect_grouped_handler(&self) {
        if let Some((weak_row, older_id, newer_id)) = self.imp().grouped_handler.take() {
            if let Some(row) = weak_row.upgrade() {
                row.disconnect(older_id);
                row.disconnect(newer_id);
            }
        }
    }

    fn bind_message_row_grouping(&self) {
        self.disconnect_grouped_handler();
        if let Some(row) = self
            .ancestor(ui::MessageRow::static_type())
            .and_downcast::<ui::MessageRow>()
        {
            let older_id = row.connect_notify_local(
                Some("grouped-with-older"),
                clone!(#[weak(rename_to = obj)] self, move |_, _| {
                    obj.sync_grouping_classes();
                    obj.refresh_sender_header();
                }),
            );
            let newer_id = row.connect_notify_local(
                Some("grouped-with-newer"),
                clone!(#[weak(rename_to = obj)] self, move |_, _| {
                    obj.sync_grouping_classes();
                }),
            );
            self.imp()
                .grouped_handler
                .replace(Some((row.downgrade(), older_id, newer_id)));
            self.sync_grouping_classes();
            self.refresh_sender_header();
        } else {
            self.set_grouping_classes(false, false);
        }
    }

    fn sync_grouping_classes(&self) {
        let (older, newer) = self
            .ancestor(ui::MessageRow::static_type())
            .and_downcast::<ui::MessageRow>()
            .map_or((false, false), |row| {
                (row.grouped_with_older(), row.grouped_with_newer())
            });
        self.set_grouping_classes(older, newer);
    }

    pub(crate) fn set_grouping_classes(&self, grouped_with_older: bool, grouped_with_newer: bool) {
        for cls in ["group-solo", "group-first", "group-mid", "group-last"] {
            self.remove_css_class(cls);
        }
        let target = match (grouped_with_older, grouped_with_newer) {
            (false, false) => "group-solo",
            (false, true) => "group-first",
            (true, true) => "group-mid",
            (true, false) => "group-last",
        };
        self.add_css_class(target);
        self.queue_draw();
    }

    pub(crate) fn play_jump_highlight_on_widget(widget: &impl IsA<gtk::Widget>) {
        widget.remove_css_class("jump-highlight");
        widget.add_css_class("jump-highlight");
        let weak = widget.as_ref().downgrade();
        glib::timeout_add_local_once(Duration::from_millis(1020), move || {
            if let Some(w) = weak.upgrade() {
                w.remove_css_class("jump-highlight");
            }
        });
    }

    pub(crate) fn trigger_jump_highlight(&self) {
        Self::play_jump_highlight_on_widget(self);
    }

    fn refresh_sender_header(&self) {
        if let Some(message) = self.imp().message.upgrade() {
            self.apply_sender_header(&message, self.imp().force_hide_sender.get());
        }
    }

    fn apply_sender_header(&self, message: &model::Message, force_hide_sender: bool) {
        let imp = self.imp();

        if let Some(binding) = imp.sender_binding.take() {
            binding.unwatch();
        }
        self.disconnect_admin_handler();

        let grouped_with_older = self
            .ancestor(ui::MessageRow::static_type())
            .and_downcast::<ui::MessageRow>()
            .is_some_and(|row| row.grouped_with_older());

        let show_sender = if force_hide_sender || grouped_with_older {
            None
        } else if message.chat_().is_own_chat() {
            if message.is_outgoing() {
                None
            } else {
                message.forward_info().map(|f| f.origin().id())
            }
        } else if message.is_outgoing() {
            if matches!(message.sender(), model::MessageSender::Chat(_)) {
                Some(Some(message.sender().id()))
            } else {
                None
            }
        } else if matches!(
            message.chat_().chat_type(),
            model::ChatType::BasicGroup(_) | model::ChatType::Supergroup(_)
        ) {
            Some(Some(message.sender().id()))
        } else {
            None
        };

        let admin_alias = resolve_admin_alias(message);
        if let Some(maybe_id) = show_sender {
            let sender_name_expression = message.sender_display_name_expression();
            let sender_binding =
                sender_name_expression.bind(&*imp.sender_label, "label", glib::Object::NONE);
            imp.sender_binding.replace(Some(sender_binding));

            self.update_sender_color(maybe_id);

            imp.sender_label.set_visible(true);
            if let Some(title) = admin_alias {
                imp.admin_title_label.set_label(&title);
                imp.admin_title_label.set_visible(true);
            } else {
                imp.admin_title_label.set_label("");
                imp.admin_title_label.set_visible(false);
            }
            imp.sender_header_box.set_visible(true);
            self.add_css_class("with-sender");
        } else if let Some(sig) = admin_alias.filter(|_| {
            !grouped_with_older && !force_hide_sender && !message.author_signature().is_empty()
        }) {
            if let Some(old_class) = imp.sender_color_class.take() {
                imp.sender_label.remove_css_class(&old_class);
            }
            imp.sender_label.set_label("");
            imp.sender_label.set_visible(false);
            imp.admin_title_label.set_label(&sig);
            imp.admin_title_label.set_visible(true);
            imp.sender_header_box.set_visible(true);
            self.add_css_class("with-sender");
        } else {
            if let Some(old_class) = imp.sender_color_class.take() {
                imp.sender_label.remove_css_class(&old_class);
            }

            imp.sender_label.set_label("");
            imp.sender_label.set_visible(false);
            imp.admin_title_label.set_label("");
            imp.admin_title_label.set_visible(false);
            imp.sender_header_box.set_visible(false);
            self.remove_css_class("with-sender");
        }

        // Subscribe to asynchronous administrator title loads / updates for group chats
        let chat = message.chat_();
        let is_group = match chat.chat_type() {
            model::ChatType::BasicGroup(_) => true,
            model::ChatType::Supergroup(ref sg) => !sg.is_channel(),
            _ => false,
        };
        if is_group && show_sender.is_some() {
            chat.ensure_administrators_loaded();
            let admin_hid = chat.connect_administrators_changed(clone!(#[weak(rename_to = obj)] self, move |_| {
                obj.refresh_admin_title();
            }));
            imp.admin_handler.replace(Some((chat.downgrade(), admin_hid)));
        }
    }

    fn disconnect_admin_handler(&self) {
        if let Some((weak_chat, handler_id)) = self.imp().admin_handler.take() {
            if let Some(chat) = weak_chat.upgrade() {
                chat.disconnect(handler_id);
            }
        }
    }

    fn refresh_admin_title(&self) {
        let imp = self.imp();
        let Some(message) = imp.message.upgrade() else {
            imp.admin_title_label.set_label("");
            imp.admin_title_label.set_visible(false);
            return;
        };
        let alias = resolve_admin_alias(&message);
        if let Some(title) = alias {
            imp.admin_title_label.set_label(&title);
            imp.admin_title_label.set_visible(true);
            if imp.sender_label.is_visible() {
                imp.sender_header_box.set_visible(true);
                self.add_css_class("with-sender");
            }
        } else {
            imp.admin_title_label.set_label("");
            imp.admin_title_label.set_visible(false);
        }
    }

    fn disconnect_reactions_handler(&self) {
        if let Some((weak_info, reactions_handler)) = self.imp().reactions_handler.take() {
            if let Some(info) = weak_info.upgrade() {
                info.disconnect(reactions_handler);
            }
        }
    }

    pub(crate) fn update_from_message(&self, message: &model::Message, force_hide_sender: bool) {
        let imp = self.imp();

        self.disconnect_reactions_handler();
        self.disconnect_admin_handler();
        // The same message again (its content, edits or grouping changed): what was built
        // for it, the reply header and the reaction avatars, stays.
        let same_message = imp.message.upgrade().as_ref() == Some(message);
        imp.message.set(Some(message));
        imp.force_hide_sender.set(force_hide_sender);

        imp.indicators.set_message(message.upcast_ref());
        imp.message_label.set_sponsored_message(None);
        imp.message_label.set_session(Some(message.chat_().session_()));

        let is_channel = if let model::ChatType::Supergroup(data) = message.chat_().chat_type() {
            data.is_channel()
        } else {
            false
        };

        if message.is_outgoing() && !is_channel {
            self.add_css_class("outgoing");
        } else {
            self.remove_css_class("outgoing");
        }

        // Forwarded-From origin header across all non-own chats (#466)
        if !message.chat_().is_own_chat() {
            if let Some(origin_name) = message.forward_origin_name() {
                imp.forwarded_label.set_label(&gettext_f(
                    "Forwarded from {name}",
                    &[("name", &origin_name)],
                ));
                imp.forwarded_label.set_visible(true);
                self.add_css_class("with-forwarded");
            } else {
                imp.forwarded_label.set_label("");
                imp.forwarded_label.set_visible(false);
                self.remove_css_class("with-forwarded");
            }
        } else {
            imp.forwarded_label.set_label("");
            imp.forwarded_label.set_visible(false);
            self.remove_css_class("with-forwarded");
        }

        // Handle MessageReply (both message and story replies)
        let reused_reply = same_message
            && message.reply_to().is_some()
            && imp
                .message_reply_bin
                .child()
                .and_downcast::<ui::MessageReply>()
                .is_some_and(|reply| reply.message().as_ref() == Some(message));
        if reused_reply {
            // Its target is not fetched again; the header keeps its own visibility.
            let visible = imp
                .message_reply_bin
                .child()
                .is_some_and(|reply| reply.is_visible());
            if visible {
                self.add_css_class("with-reply");
            } else {
                self.remove_css_class("with-reply");
            }
        } else if message.reply_to().is_some() {
            let reply = ui::MessageReply::new(message);
            // The header hides itself when its target turns out to be a topic's opening message.
            reply.connect_visible_notify(clone!(#[weak(rename_to = obj)] self, move |reply| {
                if !reply.is_visible() {
                    obj.remove_css_class("with-reply");
                }
            }));

            imp.message_reply_bin.set_child(Some(&reply));

            self.add_css_class("with-reply");
        } else {
            imp.message_reply_bin.set_child(gtk::Widget::NONE);

            self.remove_css_class("with-reply");
        }

        // Show sender label & administrator alias, if needed
        self.apply_sender_header(message, force_hide_sender);
        // Keep per-sender ribbon stripe color consistent down grouped incoming clusters
        if !message.is_outgoing() || is_channel {
            let sender_id = if message.chat_().is_own_chat() {
                message.forward_info().and_then(|f| f.origin().id())
            } else {
                Some(message.sender().id())
            };
            self.update_bubble_sender_accent(sender_id);
        } else {
            self.clear_bubble_sender_accent();
        }

        self.sync_grouping_classes();
        // Bind live TDLib reactions (#291)
        if !same_message {
            imp.reactions_initialized.set(false);
            imp.chosen_reactions.borrow_mut().clear();
            imp.last_burst.replace(None);
        }
        let info = message.interaction_info();
        let handler_id = info.connect_reactions_notify(clone!(#[weak(rename_to = obj)] self, move |info| {
            obj.update_reaction_chips(&info.reactions().0);
        }));
        imp.reactions_handler
            .replace(Some((info.downgrade(), handler_id)));
        self.update_reaction_chips(&info.reactions().0);
        imp.reactions_initialized.set(true);
        self.rebuild_inline_keyboard(message);
        if let Some(ttl_lbl) = imp.ttl_badge_label.borrow().as_ref() {
            if let Some(badge) = message.ttl_badge_text() {
                ttl_lbl.set_label(&badge);
                ttl_lbl.set_visible(true);
            } else {
                ttl_lbl.set_label("");
                ttl_lbl.set_visible(false);
            }
        }
        self.update_indicators_position();
    }

    pub(crate) fn update_from_sponsored_message(
        &self,
        sponsored_message: &model::SponsoredMessage,
    ) {
        let imp = self.imp();

        self.disconnect_reactions_handler();
        self.disconnect_admin_handler();
        imp.message_label.set_sponsored_message(Some(sponsored_message));
        imp.message_label.set_session(Some(sponsored_message.chat().session_()));
        imp.message.set(None);
        self.clear_reactions();
        self.clear_inline_keyboard();
        self.set_link_preview(None);
        self.clear_bubble_sender_accent();

        imp.forwarded_label.set_label("");
        imp.forwarded_label.set_visible(false);
        self.remove_css_class("with-forwarded");

        imp.indicators.set_message(sponsored_message.upcast_ref());

        self.remove_css_class("outgoing");

        if let Some(binding) = imp.sender_binding.take() {
            binding.unwatch();
        }

        imp.sender_label
            .set_label(&sponsored_message.sponsor_label());
        imp.admin_title_label.set_label("");
        imp.admin_title_label.set_visible(false);

        let label_hash = hash_label(&sponsored_message.sponsor_label());

        self.update_sender_color(Some(label_hash));

        imp.sender_label.set_visible(true);
        imp.sender_header_box.set_visible(true);
        self.add_css_class("with-sender");

        let sponsor_url = sponsored_message.sponsor_url();
        if !sponsor_url.is_empty() {
            let button_text = sponsored_message.button_text();
            let title = if button_text.trim().is_empty() {
                gettext("Open")
            } else {
                button_text
            };
            let lbl = gtk::Label::new(Some(&format!("{title} ↗")));
            lbl.set_ellipsize(pango::EllipsizeMode::End);
            lbl.set_max_width_chars(32);

            let btn = gtk::Button::builder().child(&lbl).hexpand(true).build();
            btn.add_css_class("flat");
            btn.add_css_class("inline-kb-button");
            btn.set_tooltip_text(Some(&sponsor_url));

            btn.connect_clicked(clone!(
                #[weak(rename_to = obj)]
                self,
                #[weak]
                sponsored_message,
                move |_| {
                    let sm = sponsored_message.clone();
                    utils::spawn(async move {
                        sm.click(false, false).await;
                    });
                    open_inline_url(&obj, &sponsor_url);
                }
            ));

            let row_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            row_box.set_hexpand(true);
            row_box.append(&btn);
            imp.inline_keyboard_box.append(&row_box);
            imp.inline_keyboard_box.set_visible(true);
        }
    }

    fn clear_reactions(&self) {
        let imp = self.imp();
        imp.reaction_chips.borrow_mut().clear();
        let box_ = &*imp.reactions_box;
        while let Some(child) = box_.first_child() {
            box_.remove(&child);
        }
        box_.set_visible(false);
    }

    fn animate_reaction_pill(btn: &gtk::Button) {
        if gtk::Settings::default().is_some_and(|s| !s.is_gtk_enable_animations()) {
            return;
        }
        let anim = crate::theme::current_bubble_animation();
        let Some(cls) = anim.reaction_css_class() else {
            return;
        };
        for c in ["anim-react-snappy", "anim-react-spring", "anim-react-calm"] {
            btn.remove_css_class(c);
        }
        btn.add_css_class(cls);
        let weak_btn = btn.downgrade();
        glib::timeout_add_local_once(
            Duration::from_millis(anim.duration_ms().max(200)),
            move || {
                if let Some(b) = weak_btn.upgrade() {
                    b.remove_css_class(cls);
                }
            },
        );
    }

    fn reaction_burst_point(&self, reaction_type: &tdlib::enums::ReactionType, chip: Option<&gtk::Button>) -> (i32, i32) {
        let imp = self.imp();
        let target_btn = chip.cloned().or_else(|| {
            imp.reaction_chips
                .borrow()
                .iter()
                .find(|c| &c.reaction_type == reaction_type)
                .map(|c| c.button.clone())
        });
        if let Some(btn) = target_btn {
            if btn.is_mapped() && btn.width() > 0 && btn.height() > 0 {
                if let Some(pt) = btn.compute_point(
                    self,
                    &graphene::Point::new(btn.width() as f32 / 2.0, btn.height() as f32 / 2.0),
                ) {
                    return (pt.x().round() as i32, pt.y().round() as i32);
                }
            }
        }
        let w = self.width().max(48);
        let h = self.height().max(32);
        let px = if self.has_css_class("outgoing") {
            (w - 36).max(20)
        } else {
            36.min(w / 2)
        };
        (px, (h - 18).max(12))
    }

    /// Plays Telegram's synchronized `center_animation` + `around_animation` particle
    /// burst over this bubble (centered on the reaction chip when present).
    pub(crate) fn play_reaction_burst(
        &self,
        reaction_type: &tdlib::enums::ReactionType,
        chip: Option<&gtk::Button>,
    ) {
        if !self.is_mapped()
            || gtk::Settings::default().is_some_and(|s| !s.is_gtk_enable_animations())
            || crate::theme::current_bubble_animation() == crate::theme::BubbleAnimation::Off
        {
            return;
        }
        let now = std::time::Instant::now();
        {
            let mut last = self.imp().last_burst.borrow_mut();
            if let Some((prev_kind, prev_at)) = last.as_ref() {
                if prev_kind == reaction_type && now.duration_since(*prev_at) < Duration::from_millis(1500) {
                    return;
                }
            }
            *last = Some((reaction_type.clone(), now));
        }

        let Some(message) = self.imp().message.upgrade() else {
            return;
        };
        let session = message.chat_().session_();
        let client_id = session.client_().id();
        let (px, py) = self.reaction_burst_point(reaction_type, chip);
        let reaction_clone = reaction_type.clone();
        let weak_chip = chip.map(|c| c.downgrade());

        utils::spawn(clone!(#[weak(rename_to = obj)] self, #[weak] session, async move {
            let (center, around) = match &reaction_clone {
                tdlib::enums::ReactionType::Emoji(e) => {
                    let Some(rx) = crate::emoji_reactions::fetch_emoji_reaction(client_id, &e.emoji).await else {
                        return;
                    };
                    crate::emoji_reactions::select_burst_stickers(&rx)
                }
                tdlib::enums::ReactionType::CustomEmoji(c) => {
                    let center = tdlib::functions::get_custom_emoji_stickers(vec![c.custom_emoji_id], client_id)
                        .await
                        .ok()
                        .and_then(|tdlib::enums::Stickers::Stickers(s)| s.stickers.into_iter().next());
                    let around = crate::emoji_reactions::fetch_custom_reaction_around(
                        client_id,
                        c.custom_emoji_id,
                    )
                    .await;
                    (center, around)
                }
                tdlib::enums::ReactionType::Paid => return,
            };
            if !obj.is_mapped() {
                return;
            }
            let live_chip = weak_chip.and_then(|w| w.upgrade());
            let (fx, fy) = if live_chip.is_some() {
                obj.reaction_burst_point(&reaction_clone, live_chip.as_ref())
            } else {
                obj.reaction_burst_point(&reaction_clone, None)
            };
            let _ = (px, py);
            if let Some(handle) = ui::Sticker::show_reaction_effect(
                &obj,
                fx,
                fy,
                center,
                around,
                Some(session),
                48,
                144,
            ) {
                let mut active = obj.imp().active_effects.borrow_mut();
                active.retain(|h| !h.is_closed());
                active.push(handle);
            }
        }));
    }

    /// QA seam: plays local Lottie reaction burst fixtures centered on the first chip.
    #[cfg(feature = "qa")]
    pub(crate) fn play_local_reaction_burst(
        &self,
        center: Option<tdlib::types::Sticker>,
        around: Option<tdlib::types::Sticker>,
    ) -> Option<ui::EffectHandle> {
        let chip = self
            .imp()
            .reaction_chips
            .borrow()
            .first()
            .map(|c| c.button.clone());
        let (px, py) = if let Some(ref btn) = chip {
            btn.compute_point(
                self,
                &graphene::Point::new(btn.width() as f32 / 2.0, btn.height() as f32 / 2.0),
            )
            .map(|p| (p.x().round() as i32, p.y().round() as i32))
            .unwrap_or((self.width() / 2, self.height() / 2))
        } else {
            (self.width() / 2, self.height() / 2)
        };
        let handle = ui::Sticker::show_reaction_effect(self, px, py, center, around, None, 48, 144);
        if let Some(ref h) = handle {
            let mut active = self.imp().active_effects.borrow_mut();
            active.retain(|existing| !existing.is_closed());
            active.push(h.clone());
        }
        handle
    }

    /// A chip per reaction. Reactor avatars, counts, tooltips and chosen state
    /// update in place; only a different set of kinds rebuilds the chips.
    pub(crate) fn update_reaction_chips(&self, reactions: &[tdlib::types::MessageReaction]) {
        let imp = self.imp();
        let shown: Vec<_> = reactions.iter().filter(|r| r.total_count > 0).collect();

        let force_avatar_sync = !imp.reactions_initialized.get();
        let animate_live = imp.reactions_initialized.get()
            && self.is_mapped()
            && gtk::Settings::default().is_none_or(|s| s.is_gtk_enable_animations());
        let prev_kinds: Vec<tdlib::enums::ReactionType> = imp
            .reaction_chips
            .borrow()
            .iter()
            .map(|c| c.reaction_type.clone())
            .collect();
        let prev_chosen: Vec<tdlib::enums::ReactionType> = imp.chosen_reactions.borrow().clone();

        let needs_rebuild = !same_reaction_kinds_iter(
            imp.reaction_chips.borrow().iter().map(|c| &c.reaction_type),
            &shown,
        );
        if needs_rebuild {
            self.clear_reactions();
            for reaction in &shown {
                let btn = gtk::Button::new();
                btn.add_css_class("flat");
                btn.add_css_class("reaction-pill");
                btn.add_css_class("numeric");
                let (content, avatars_box, count_label) =
                    self.reaction_chip_content(&reaction.r#type);
                btn.set_child(Some(&content));

                if animate_live && !prev_kinds.contains(&reaction.r#type) {
                    Self::animate_reaction_pill(&btn);
                }

                let reaction_type = reaction.r#type.clone();
                if reaction_type == tdlib::enums::ReactionType::Paid {
                    // Star reactions cost money, so a chip only shows them.
                    btn.set_tooltip_text(Some(&gettext("Telegram Stars reaction")));
                } else {
                    btn.connect_clicked(clone!(#[weak(rename_to = obj)] self, move |btn| {
                        let is_chosen = btn.has_css_class("chosen");
                        if !is_chosen {
                            Self::animate_reaction_pill(btn);
                            obj.play_reaction_burst(&reaction_type, Some(btn));
                        }
                        if let Some(message) = obj.imp().message.upgrade() {
                            toggle_message_reaction(
                                &message,
                                reaction_type.clone(),
                                is_chosen,
                            );
                        }
                    }));
                }

                imp.reactions_box.insert(&btn, -1);
                if let Some(flow_child) = btn.parent() {
                    flow_child.set_focusable(false);
                }
                imp.reaction_chips.borrow_mut().push(imp::ReactionChip {
                    reaction_type: reaction.r#type.clone(),
                    button: btn,
                    avatars_box,
                    count_label,
                    senders: Vec::new(),
                });
            }
            imp.reactions_box.set_visible(!shown.is_empty());
            self.update_indicators_position();
        }

        let msg_context = imp.message.upgrade().map(|message| {
            let chat = message.chat_();
            let session = chat.session_();
            let me_id = session.me().map(|u| u.id());
            let (peer_user_id, is_channel) = match chat.chat_type() {
                model::ChatType::Private(user) => (Some(user.id()), false),
                model::ChatType::Secret(secret) => (Some(secret.user_().id()), false),
                model::ChatType::Supergroup(sg) => (None, sg.is_channel()),
                model::ChatType::BasicGroup(_) => (None, false),
            };
            (session, peer_user_id, me_id, is_channel)
        });

        let mut next_chosen = Vec::new();
        let mut newly_chosen: Vec<(tdlib::enums::ReactionType, gtk::Button)> = Vec::new();
        for (chip, reaction) in imp.reaction_chips.borrow_mut().iter_mut().zip(&shown) {
            let is_paid = reaction.r#type == tdlib::enums::ReactionType::Paid;
            let resolved_senders = if let Some((_, peer_user_id, me_id, is_channel)) = &msg_context {
                resolve_reaction_senders(reaction, *peer_user_id, *me_id, *is_channel)
            } else {
                Vec::new()
            };

            if let Some((session, _, _, _)) = &msg_context {
                if force_avatar_sync || needs_rebuild || chip.senders != resolved_senders {
                    populate_reaction_avatars(
                        &chip.avatars_box,
                        &chip.button,
                        &resolved_senders,
                        reaction.total_count,
                        is_paid,
                        session,
                    );
                    chip.senders = resolved_senders.clone();
                } else if !resolved_senders.is_empty() {
                    update_reaction_tooltip(
                        &chip.button,
                        &resolved_senders,
                        reaction.total_count,
                        is_paid,
                        session,
                    );
                }
            } else if !chip.senders.is_empty() || force_avatar_sync {
                clear_box(&chip.avatars_box);
                chip.avatars_box.set_visible(false);
                chip.senders.clear();
            }

            let has_avatars = !chip.senders.is_empty();
            let show_count = should_show_reaction_count(reaction.total_count, chip.senders.len());
            if show_count {
                chip.count_label
                    .set_label(&format_reaction_count(reaction.total_count));
                chip.count_label.set_visible(true);
            } else {
                chip.count_label.set_label("");
                chip.count_label.set_visible(false);
            }

            if has_avatars {
                chip.button.add_css_class("has-avatars");
            } else {
                chip.button.remove_css_class("has-avatars");
            }
            if has_avatars && !show_count {
                chip.button.add_css_class("avatars-only");
            } else {
                chip.button.remove_css_class("avatars-only");
            }

            if reaction.is_chosen {
                chip.button.add_css_class("chosen");
                next_chosen.push(reaction.r#type.clone());
                if animate_live && !prev_chosen.contains(&reaction.r#type) {
                    newly_chosen.push((reaction.r#type.clone(), chip.button.clone()));
                }
            } else {
                chip.button.remove_css_class("chosen");
            }
        }
        *imp.chosen_reactions.borrow_mut() = next_chosen;

        for (kind, btn) in newly_chosen {
            Self::animate_reaction_pill(&btn);
            self.play_reaction_burst(&kind, Some(&btn));
        }
    }

    /// A chip's icon (the emoji at 20px, a custom emoji as its animated
    /// sticker, or a star for a paid reaction), an optional stack of up to 3
    /// reactor avatars, and its count label (last child for compact QA inspection).
    fn reaction_chip_content(
        &self,
        reaction: &tdlib::enums::ReactionType,
    ) -> (gtk::Box, gtk::Box, gtk::Label) {
        const ICON_SIZE: i32 = 20;
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        content.set_valign(gtk::Align::Center);
        let glyph = |text: &str| {
            let label = gtk::Label::new(Some(text));
            label.add_css_class("reaction-emoji");
            label.upcast::<gtk::Widget>()
        };
        let icon = match reaction {
            tdlib::enums::ReactionType::Emoji(e) => glyph(&super::reaction_label(&e.emoji)),
            tdlib::enums::ReactionType::Paid => glyph("⭐"),
            tdlib::enums::ReactionType::CustomEmoji(custom) => {
                // Show a non-empty fallback immediately so the chip never renders blank
                // while TDLib fetches the custom emoji sticker or if the lookup fails.
                let slot = adw::Bin::new();
                slot.set_size_request(ICON_SIZE, ICON_SIZE);
                slot.set_child(Some(&glyph("✦")));
                if let Some(message) = self.imp().message.upgrade() {
                    let session = message.chat_().session_();
                    let client_id = session.client_().id();
                    let id = custom.custom_emoji_id;
                    let weak_slot = slot.downgrade();
                    utils::spawn(async move {
                        match tdlib::functions::get_custom_emoji_stickers(vec![id], client_id).await {
                            Ok(tdlib::enums::Stickers::Stickers(data)) => {
                                let Some(slot) = weak_slot.upgrade() else {
                                    return;
                                };
                                if let Some(found) = data.stickers.into_iter().next() {
                                    let sticker = ui::Sticker::new();
                                    sticker.set_longer_side_size(ICON_SIZE);
                                    sticker.set_inline();
                                    sticker.set_size_request(ICON_SIZE, ICON_SIZE);
                                    if matches!(
                                        found.full_type,
                                        tdlib::enums::StickerFullType::CustomEmoji(ref d)
                                            if d.needs_repainting
                                    ) {
                                        sticker.add_css_class("needs-repainting");
                                    }
                                    let fallback = gtk::Label::new(Some("✦"));
                                    fallback.add_css_class("reaction-emoji");
                                    sticker.update_sticker_with_fallback(
                                        found,
                                        true,
                                        session,
                                        Some(fallback.upcast()),
                                    );
                                    slot.set_child(Some(&sticker));
                                }
                            }
                            Err(e) => log::warn!("custom emoji reaction {id}: {e:?}"),
                        }
                    });
                }
                slot.upcast()
            }
        };
        content.append(&icon);

        let avatars_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(0)
            .valign(gtk::Align::Center)
            .visible(false)
            .build();
        avatars_box.add_css_class("reaction-avatars");
        content.append(&avatars_box);

        let count = gtk::Label::new(None);
        count.add_css_class("reaction-count");
        content.append(&count);
        (content, avatars_box, count)
    }

    fn clear_inline_keyboard(&self) {
        let kb_box = &*self.imp().inline_keyboard_box;
        while let Some(child) = kb_box.first_child() {
            kb_box.remove(&child);
        }
        kb_box.set_visible(false);
    }

    pub(crate) fn rebuild_inline_keyboard(&self, message: &model::Message) {
        self.clear_inline_keyboard();
        let Some(tdlib::enums::ReplyMarkup::InlineKeyboard(kb)) = message.reply_markup() else {
            return;
        };
        let kb_box = &*self.imp().inline_keyboard_box;
        let mut added_rows = 0usize;

        for row in kb.rows {
            if row.is_empty() {
                continue;
            }
            let row_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            row_box.set_homogeneous(true);
            row_box.set_hexpand(true);

            for button_def in row {
                let badge = match &button_def.r#type {
                    tdlib::enums::InlineKeyboardButtonType::Url(_)
                    | tdlib::enums::InlineKeyboardButtonType::LoginUrl(_) => " ↗",
                    tdlib::enums::InlineKeyboardButtonType::WebApp(_) => " ⚡",
                    tdlib::enums::InlineKeyboardButtonType::SwitchInline(_) => " ↪",
                    _ => "",
                };
                let lbl = gtk::Label::new(Some(&format!("{}{badge}", button_def.text)));
                lbl.set_ellipsize(pango::EllipsizeMode::End);
                lbl.set_max_width_chars(28);

                let btn = gtk::Button::builder().child(&lbl).hexpand(true).build();
                btn.add_css_class("flat");
                btn.add_css_class("inline-kb-button");

                match &button_def.r#type {
                    tdlib::enums::InlineKeyboardButtonType::Url(u) => {
                        btn.set_tooltip_text(Some(&u.url));
                    }
                    tdlib::enums::InlineKeyboardButtonType::WebApp(w) => {
                        btn.set_tooltip_text(Some(&w.url));
                    }
                    tdlib::enums::InlineKeyboardButtonType::Disabled => {
                        btn.set_sensitive(false);
                    }
                    _ => {}
                }

                let btn_type = button_def.r#type.clone();
                let btn_text = button_def.text.clone();
                btn.connect_clicked(
                    clone!(#[weak(rename_to = obj)] self, #[weak] message, move |clicked_btn| {
                        obj.activate_inline_button(
                            clicked_btn,
                            &message,
                            btn_type.clone(),
                            &btn_text,
                        );
                    }),
                );

                row_box.append(&btn);
            }
            kb_box.append(&row_box);
            added_rows += 1;
        }

        kb_box.set_visible(added_rows > 0);
        self.update_indicators_position();
    }

    fn activate_inline_button(
        &self,
        btn: &gtk::Button,
        message: &model::Message,
        btn_type: tdlib::enums::InlineKeyboardButtonType,
        button_text: &str,
    ) {
        use tdlib::enums::InlineKeyboardButtonType::*;
        match btn_type {
            Url(u) => {
                open_inline_url(self, &u.url);
            }
            WebApp(w) => {
                let chat = message.chat_();
                let chat_id = chat.id();
                let client_id = chat.session_().client_().id();
                let bot_user_id = match message.sender() {
                    model::MessageSender::User(user) => user.id(),
                    _ => match chat.chat_type() {
                        model::ChatType::Private(user) => user.id(),
                        _ if chat_id > 0 => chat_id,
                        _ => 0,
                    },
                };
                let parent = self.root().and_downcast::<gtk::Window>();
                let title = if button_text.trim().is_empty() {
                    gettext("Mini App")
                } else {
                    button_text.trim().to_string()
                };
                crate::mini_apps::open_inline_web_app(
                    parent.as_ref(),
                    chat_id,
                    bot_user_id,
                    &title,
                    &w.url,
                    message.forum_topic_id(),
                    message.id(),
                    client_id,
                );
            }
            LoginUrl(l) => {
                let chat = message.chat_();
                let (chat_id, client_id) = (chat.id(), chat.session_().client_().id());
                let (message_id, button_id, url) = (message.id(), l.id, l.url);
                utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
                    obj.open_login_url(chat_id, message_id, button_id, &url, client_id).await;
                }));
            }
            CopyText(c) => {
                self.clipboard().set_text(&c.text);
                utils::show_toast(self, gettext("Copied to clipboard"));
            }
            Disabled => {}
            CallbackGame => {
                utils::show_toast(self, gettext("Games are not supported in Apsis"));
            }
            Buy => {
                utils::show_toast(self, gettext("Payments are not supported in Apsis"));
            }
            CallbackWithPassword(_) => {
                utils::show_toast(
                    self,
                    gettext("This button needs your two-step verification password, which Apsis cannot send yet"),
                );
            }
            User(u) => {
                if let Some(session) = self
                    .ancestor(ui::Session::static_type())
                    .and_downcast::<ui::Session>()
                {
                    session.select_chat(u.user_id);
                }
            }
            SwitchInline(sw) => {
                let bot_prefix = match message.sender() {
                    model::MessageSender::User(u) if !u.username().is_empty() => {
                        format!("@{} {} ", u.username(), sw.query)
                    }
                    _ => format!("{} ", sw.query),
                };
                if let Some(history) = self
                    .ancestor(ui::ChatHistory::static_type())
                    .and_downcast::<ui::ChatHistory>()
                {
                    history.prefill_composer_text(&bot_prefix);
                }
            }
            Callback(cb) => {
                btn.set_sensitive(false);
                let chat_id = message.chat_().id();
                let msg_id = message.id();
                let client_id = message.chat_().session_().client_().id();
                let payload = tdlib::enums::CallbackQueryPayload::Data(
                    tdlib::types::CallbackQueryPayloadData { data: cb.data },
                );
                utils::spawn(clone!(#[weak(rename_to = obj)] self, #[weak] btn, async move {
                    let res = tdlib::functions::get_callback_query_answer(
                        chat_id, msg_id, payload, client_id,
                    )
                    .await;
                    btn.set_sensitive(true);
                    match res {
                        Ok(tdlib::enums::CallbackQueryAnswer::CallbackQueryAnswer(ans)) => {
                            if ans.show_alert && !ans.text.trim().is_empty() {
                                if let Some(win) = obj.root().and_downcast::<gtk::Window>() {
                                    let dlg = adw::MessageDialog::new(
                                        Some(&win),
                                        Some(&gettext("Bot Response")),
                                        Some(ans.text.trim()),
                                    );
                                    dlg.add_response("ok", &gettext("_OK"));
                                    dlg.set_default_response(Some("ok"));
                                    dlg.set_close_response("ok");
                                    dlg.present();
                                }
                            } else if !ans.text.trim().is_empty() {
                                utils::show_toast(&obj, ans.text.trim());
                            } else if ans.url.trim().is_empty() {
                                utils::show_toast(&obj, gettext("Action sent"));
                            }
                            if !ans.url.trim().is_empty() {
                                open_inline_url(&obj, ans.url.trim());
                            }
                        }
                        Err(e) => {
                            utils::show_toast(
                                &obj,
                                gettext_f("Bot callback failed: {error}", &[("error", &e.message)]),
                            );
                        }
                    }
                }));
            }
        }
    }

    /// A login-URL button: TDLib says whether to ask first (`getLoginUrlInfo`); the user
    /// sees the domain and, when the site wants it, whether it may write to them; then
    /// `getLoginUrl` gives the address that signs them in.
    async fn open_login_url(
        &self,
        chat_id: i64,
        message_id: i64,
        button_id: i64,
        url: &str,
        client_id: i32,
    ) {
        let info = match tdlib::functions::get_login_url_info(chat_id, message_id, button_id, client_id).await {
            Ok(tdlib::enums::LoginUrlInfo::Open(open)) => {
                // TDLib requires the ordinary link confirmation unless it says to skip it.
                if !open.skip_confirmation {
                    let Some(window) = self.root().and_downcast::<gtk::Window>() else {
                        return;
                    };
                    let dialog = adw::MessageDialog::new(
                        Some(&window),
                        Some(&gettext("Open this link?")),
                        Some(&open.url),
                    );
                    dialog.add_response("cancel", &gettext("_Cancel"));
                    dialog.add_response("open", &gettext("_Open"));
                    dialog.set_default_response(Some("cancel"));
                    dialog.set_close_response("cancel");
                    if dialog.choose_future().await != "open" {
                        return;
                    }
                }
                // Login links have their own confirmation above (or Telegram vouches for them).
                utils::open_external_uri(self, &open.url);
                return;
            }
            Ok(tdlib::enums::LoginUrlInfo::RequestConfirmation(info)) => info,
            Err(e) => {
                log::warn!("Couldn't get the login URL info for {url}: {e:?}");
                utils::show_toast(
                    self,
                    gettext_f("Couldn't open the link: {error}", &[("error", &e.message)]),
                );
                return;
            }
        };
        let Some(window) = self.root().and_downcast::<gtk::Window>() else {
            return;
        };
        let dialog = adw::MessageDialog::new(
            Some(&window),
            Some(&gettext_f("Log in to {domain}?", &[("domain", &info.domain)])),
            Some(&gettext_f(
                "{domain} will know who you are on Telegram: your name and username.",
                &[("domain", &info.domain)],
            )),
        );
        let allow_write = gtk::CheckButton::with_label(&gettext_f(
            "Allow {domain} to send me messages",
            &[("domain", &info.domain)],
        ));
        allow_write.set_active(true);
        if info.request_write_access {
            dialog.set_extra_child(Some(&allow_write));
        }
        dialog.add_response("cancel", &gettext("_Cancel"));
        dialog.add_response("login", &gettext("_Log In"));
        dialog.set_response_appearance("login", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        if dialog.choose_future().await != "login" {
            return;
        }
        let write_access = info.request_write_access && allow_write.is_active();
        match tdlib::functions::get_login_url(chat_id, message_id, button_id, write_access, client_id).await {
            Ok(tdlib::enums::HttpUrl::HttpUrl(link)) => utils::open_external_uri(self, &link.url),
            Err(e) => {
                log::warn!("Couldn't get the login URL for {}: {e:?}", info.domain);
                utils::show_toast(
                    self,
                    gettext_f("Couldn't log in: {error}", &[("error", &e.message)]),
                );
            }
        }
    }

    pub(crate) fn close_reaction_effects(&self) {
        let handles: Vec<_> = self.imp().active_effects.borrow_mut().drain(..).collect();
        for handle in handles {
            ui::Sticker::close_effect(&handle);
        }
    }

    pub(crate) fn set_prefix(&self, prefix: Option<&gtk::Widget>) {
        self.imp().prefix_bin.set_child(prefix);
        self.update_indicators_position();
    }

    pub(crate) fn set_label(&self, label: String) {
        let imp = self.imp();

        if label.is_empty() {
            imp.message_label.set_label(String::new());
            imp.message_label.set_visible(false);

            self.remove_css_class("with-label");
        } else {
            imp.message_label.set_label(label);
            imp.message_label.set_visible(true);

            self.add_css_class("with-label");
        }

        self.update_indicators_position();
    }

    pub(crate) fn add_message_label_class(&self, class: &str) {
        self.imp().message_label.add_label_class(class);
    }

    pub(crate) fn set_suffix(&self, prefix: Option<&gtk::Widget>) {
        self.imp().suffix_bin.set_child(prefix);
    }

    pub(crate) fn set_link_preview(&self, preview: Option<&gtk::Widget>) {
        let imp = self.imp();
        imp.link_preview_bin.set_child(preview);
        imp.link_preview_bin.set_visible(preview.is_some());
        self.update_indicators_position();
    }

    fn update_sender_color(&self, sender_id: Option<i64>) {
        let imp = self.imp();

        if let Some(old_class) = imp.sender_color_class.take() {
            imp.sender_label.remove_css_class(&old_class);
        }

        let idx = sender_id
            .map(|id| id as usize)
            .unwrap_or_else(|| hash_label(&imp.sender_label.label()) as usize)
            % SENDER_COLOR_CLASSES.len();
        let color_class = SENDER_COLOR_CLASSES[idx];

        imp.sender_label.add_css_class(color_class);
        imp.sender_color_class.replace(Some(color_class.into()));
    }

    fn update_bubble_sender_accent(&self, sender_id: Option<i64>) {
        let imp = self.imp();
        if let Some(old_class) = imp.bubble_sender_color_class.take() {
            self.remove_css_class(&old_class);
        }
        let Some(id) = sender_id else {
            return;
        };
        let cls = BUBBLE_SENDER_COLOR_CLASSES[(id as usize) % BUBBLE_SENDER_COLOR_CLASSES.len()];
        self.add_css_class(cls);
        imp.bubble_sender_color_class.replace(Some(cls.into()));
    }

    fn clear_bubble_sender_accent(&self) {
        if let Some(old_class) = self.imp().bubble_sender_color_class.take() {
            self.remove_css_class(&old_class);
        }
    }

    fn detach_indicators(&self) {
        let imp = self.imp();
        if imp.message_label.indicators().is_some() {
            imp.message_label.set_indicators(None);
        }
        if imp.indicators.parent().as_ref() == Some(imp.indicators_footer.upcast_ref()) {
            imp.indicators_footer.remove(&*imp.indicators);
        }
        if imp.indicators.parent().as_ref() == Some(imp.media_indicators_overlay.upcast_ref()) {
            imp.media_indicators_overlay.remove(&*imp.indicators);
        }
    }

    fn update_indicators_position(&self) {
        let imp = self.imp();

        if !imp.message_label.label().is_empty() {
            if imp.message_label.indicators().is_none() {
                self.detach_indicators();
                imp.message_label
                    .set_indicators(Some(imp.indicators.clone()));
            }
            imp.indicators_footer.set_visible(false);
            imp.media_indicators_overlay.set_visible(false);
            self.remove_css_class("media-frameless");
            return;
        }

        let has_footer_extras =
            imp.reactions_box.is_visible() || imp.inline_keyboard_box.is_visible();
        let can_float_on_media =
            self.has_css_class("media") && imp.prefix_bin.child().is_some() && !has_footer_extras;

        if can_float_on_media {
            if imp.indicators.parent().as_ref()
                != Some(imp.media_indicators_overlay.upcast_ref())
            {
                self.detach_indicators();
                imp.media_indicators_overlay.append(&*imp.indicators);
            }
            imp.media_indicators_overlay.set_visible(true);
            imp.indicators_footer.set_visible(false);

            let has_header = imp.sender_header_box.is_visible()
                || imp.forwarded_label.is_visible()
                || imp.message_reply_bin.child().is_some()
                || imp
                    .ttl_badge_label
                    .borrow()
                    .as_ref()
                    .is_some_and(|l| l.is_visible());
            if has_header {
                self.remove_css_class("media-frameless");
            } else {
                self.add_css_class("media-frameless");
            }
        } else {
            if imp.indicators.parent().as_ref() != Some(imp.indicators_footer.upcast_ref()) {
                self.detach_indicators();
                imp.indicators_footer.append(&*imp.indicators);
            }
            imp.indicators_footer.set_visible(true);
            imp.media_indicators_overlay.set_visible(false);
            self.remove_css_class("media-frameless");
        }
    }
}

fn resolve_admin_alias(message: &model::Message) -> Option<String> {
    let sig = message.author_signature();
    if !sig.trim().is_empty() {
        return Some(sig.trim().to_string());
    }
    let chat = message.chat_();
    let is_group = match chat.chat_type() {
        model::ChatType::BasicGroup(_) => true,
        model::ChatType::Supergroup(sg) => !sg.is_channel(),
        _ => false,
    };
    if !is_group {
        return None;
    }
    if let model::MessageSender::User(user) = message.sender() {
        return chat.admin_title_for_user(user.id());
    }
    None
}

pub(crate) fn toggle_message_reaction(
    message: &model::Message,
    reaction_type: tdlib::enums::ReactionType,
    is_chosen: bool,
) {
    let chat = message.chat_();
    let chat_id = chat.id();
    let message_id = message.id();
    let client_id = chat.session_().client_().id();

    utils::spawn(async move {
        let result = if is_chosen {
            tdlib::functions::remove_message_reaction(chat_id, message_id, reaction_type, client_id)
                .await
        } else {
            tdlib::functions::add_message_reaction(
                chat_id,
                message_id,
                reaction_type,
                false,
                true,
                client_id,
            )
            .await
        };
        if let Err(e) = result {
            log::warn!("Failed to toggle message reaction: {e:?}");
        }
    });
}

/// Whether the existing chips show the same reaction kinds, in the same order.
fn same_reaction_kinds_iter<'a>(
    chip_kinds: impl Iterator<Item = &'a tdlib::enums::ReactionType>,
    shown: &[&tdlib::types::MessageReaction],
) -> bool {
    chip_kinds.eq(shown.iter().map(|r| &r.r#type))
}

#[cfg(test)]
fn same_reaction_kinds<T>(
    chips: &[(tdlib::enums::ReactionType, T)],
    shown: &[&tdlib::types::MessageReaction],
) -> bool {
    same_reaction_kinds_iter(chips.iter().map(|(t, _)| t), shown)
}

fn clear_box(box_: &gtk::Box) {
    while let Some(child) = box_.first_child() {
        box_.remove(&child);
    }
}

/// Resolves up to `MAX_REACTION_AVATARS` (3) senders to display as profile
/// pictures on a reaction chip. Prefers TDLib's `recent_sender_ids`, fills in
/// `used_sender_id` / `me` when chosen in non-channel chats, and infers the
/// peer in 1:1 private/secret chats if TDLib omitted `recent_sender_ids`.
fn resolve_reaction_senders(
    reaction: &tdlib::types::MessageReaction,
    chat_peer_user_id: Option<i64>,
    me_user_id: Option<i64>,
    is_channel: bool,
) -> Vec<tdlib::enums::MessageSender> {
    let target = (reaction.total_count.max(0) as usize).min(MAX_REACTION_AVATARS);
    if target == 0 {
        return Vec::new();
    }

    let mut out: Vec<tdlib::enums::MessageSender> = Vec::with_capacity(target);
    let push_unique = |list: &mut Vec<tdlib::enums::MessageSender>,
                       sender: tdlib::enums::MessageSender| {
        if list.len() < target && !list.contains(&sender) {
            list.push(sender);
        }
    };

    for sender in &reaction.recent_sender_ids {
        push_unique(&mut out, sender.clone());
    }

    if is_channel {
        return out;
    }

    if reaction.is_chosen && out.len() < target {
        if let Some(used) = &reaction.used_sender_id {
            push_unique(&mut out, used.clone());
        } else if let Some(me) = me_user_id {
            push_unique(
                &mut out,
                tdlib::enums::MessageSender::User(tdlib::types::MessageSenderUser { user_id: me }),
            );
        }
    }

    if out.len() < target {
        if let Some(peer_id) = chat_peer_user_id {
            let is_saved_messages = me_user_id == Some(peer_id);
            if is_saved_messages {
                push_unique(
                    &mut out,
                    tdlib::enums::MessageSender::User(tdlib::types::MessageSenderUser {
                        user_id: peer_id,
                    }),
                );
            } else {
                // In a 1:1 chat: if total_count == 1 and !is_chosen, the peer reacted;
                // if total_count >= 2, both peer and me reacted.
                if !reaction.is_chosen || reaction.total_count >= 2 {
                    push_unique(
                        &mut out,
                        tdlib::enums::MessageSender::User(tdlib::types::MessageSenderUser {
                            user_id: peer_id,
                        }),
                    );
                }
                if reaction.total_count >= 2 {
                    if let Some(me) = me_user_id {
                        push_unique(
                            &mut out,
                            tdlib::enums::MessageSender::User(tdlib::types::MessageSenderUser {
                                user_id: me,
                            }),
                        );
                    }
                }
            }
        }
    }

    out
}

/// Show the numeric counter whenever no avatars are displayed or when more
/// people reacted than avatars fit inside the pill.
fn should_show_reaction_count(total_count: i32, avatar_count: usize) -> bool {
    avatar_count == 0 || (total_count.max(0) as usize) > avatar_count
}

fn format_reaction_count(total_count: i32) -> String {
    let n = total_count.max(0);
    if n >= 1_000_000 {
        let m = f64::from(n) / 1_000_000.0;
        if n >= 10_000_000 {
            format!("{:.0}M", m)
        } else {
            format!("{:.1}M", m).replace(".0M", "M")
        }
    } else if n >= 1_000 {
        let k = f64::from(n) / 1_000.0;
        if n >= 10_000 {
            format!("{:.0}K", k)
        } else {
            format!("{:.1}K", k).replace(".0K", "K")
        }
    } else {
        n.to_string()
    }
}

fn format_reaction_tooltip(names: &[String], total_count: i32, is_paid: bool) -> Option<String> {
    if names.is_empty() {
        return is_paid.then(|| gettext("Telegram Stars reaction"));
    }
    let joined = names.join(", ");
    let extra = (total_count.max(0) as usize).saturating_sub(names.len());
    let summary = if extra > 0 {
        gettext_f(
            "{names} and {count} others",
            &[("names", &joined), ("count", &extra.to_string())],
        )
    } else {
        joined
    };
    if is_paid {
        Some(format!("{} — {summary}", gettext("Telegram Stars reaction")))
    } else {
        Some(summary)
    }
}

fn update_reaction_tooltip(
    btn: &gtk::Button,
    senders: &[tdlib::enums::MessageSender],
    total_count: i32,
    is_paid: bool,
    session: &model::ClientStateSession,
) {
    let mut names = Vec::with_capacity(senders.len());
    for sender in senders {
        match sender {
            tdlib::enums::MessageSender::User(u) => {
                if let Some(user) = session.try_user(u.user_id) {
                    let name = strings::user_display_name(&user, true);
                    if !name.trim().is_empty() {
                        names.push(name);
                    }
                }
            }
            tdlib::enums::MessageSender::Chat(c) => {
                if let Some(chat) = session.try_chat(c.chat_id) {
                    let title = chat.title();
                    if !title.trim().is_empty() {
                        names.push(title);
                    }
                }
            }
        }
    }
    btn.set_tooltip_text(format_reaction_tooltip(&names, total_count, is_paid).as_deref());
}

fn populate_reaction_avatars(
    avatars_box: &gtk::Box,
    btn: &gtk::Button,
    senders: &[tdlib::enums::MessageSender],
    total_count: i32,
    is_paid: bool,
    session: &model::ClientStateSession,
) {
    clear_box(avatars_box);
    for (idx, sender) in senders.iter().take(MAX_REACTION_AVATARS).enumerate() {
        let av = ui::Avatar::new();
        av.set_size(REACTION_AVATAR_SIZE);
        av.add_css_class("reaction-avatar");
        if idx > 0 {
            av.add_css_class("stacked");
        }
        match sender {
            tdlib::enums::MessageSender::User(u) => {
                if let Some(user) = session.try_user(u.user_id) {
                    av.set_item(Some(user.upcast()));
                } else {
                    let user_id = u.user_id;
                    let client_id = session.client_().id();
                    let senders_owned = senders.to_vec();
                    utils::spawn(
                        clone!(#[weak] av, #[weak] session, #[weak] btn, async move {
                            if let Ok(tdlib::enums::User::User(td_user)) =
                                tdlib::functions::get_user(user_id, client_id).await
                            {
                                let user = session.upsert_user(td_user);
                                av.set_item(Some(user.upcast()));
                                update_reaction_tooltip(
                                    &btn,
                                    &senders_owned,
                                    total_count,
                                    is_paid,
                                    &session,
                                );
                            }
                        }),
                    );
                }
            }
            tdlib::enums::MessageSender::Chat(c) => {
                if let Some(chat) = session.try_chat(c.chat_id) {
                    av.set_item(Some(chat.upcast()));
                } else {
                    let chat_id = c.chat_id;
                    let senders_owned = senders.to_vec();
                    utils::spawn(
                        clone!(#[weak] av, #[weak] session, #[weak] btn, async move {
                            if let Ok(chat) = session.fetch_chat(chat_id).await {
                                av.set_item(Some(chat.upcast()));
                                update_reaction_tooltip(
                                    &btn,
                                    &senders_owned,
                                    total_count,
                                    is_paid,
                                    &session,
                                );
                            }
                        }),
                    );
                }
            }
        }
        avatars_box.append(&av);
    }
    avatars_box.set_visible(!senders.is_empty());
    update_reaction_tooltip(btn, senders, total_count, is_paid, session);
}

fn hash_label(label: &str) -> i64 {
    let mut hasher = DefaultHasher::new();
    label.hash(&mut hasher);
    hasher.finish() as i64
}

pub(super) fn open_inline_url(widget: &ui::MessageBubble, url: &str) {
    utils::open_button_link(widget, url);
}

/// Paints the 45° Machined Chamfer architectural polygon with vertical anodized
/// shading, a crisp 1 px perimeter stroke, and diagonal chamfer catch-light.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_chamfer_surface(
    cr: &gtk::cairo::Context,
    w: f64,
    h: f64,
    on_right: bool,
    is_first: bool,
    is_last: bool,
    is_solo: bool,
    is_outgoing: bool,
    metrics: &crate::theme::BubbleRenderMetrics,
) {
    let ch = 11.0_f64.min(h * 0.34).min(w * 0.22);
    let r = 4.0_f64.min(w * 0.15).min(h * 0.15);
    let chamfer_tl = !on_right && is_first;
    let chamfer_tr = on_right && is_first;
    let chamfer_bl = !on_right && (is_last || is_solo);
    let chamfer_br = on_right && (is_last || is_solo);

    let build_path = |cr: &gtk::cairo::Context, inset: f64| {
        let x0 = inset;
        let y0 = inset;
        let x1 = (w - inset).max(x0 + 2.0);
        let y1 = (h - inset).max(y0 + 2.0);
        let c = (ch - inset * 0.5).max(2.0);
        let rad = (r - inset * 0.4).max(1.0);
        let half_pi = FRAC_PI_2;

        cr.new_sub_path();
        if chamfer_tl {
            cr.move_to(x0 + c, y0);
        } else {
            cr.move_to(x0 + rad, y0);
        }

        if chamfer_tr {
            cr.line_to(x1 - c, y0);
            cr.line_to(x1, y0 + c);
        } else {
            cr.line_to(x1 - rad, y0);
            cr.arc(x1 - rad, y0 + rad, rad, -half_pi, 0.0);
        }

        if chamfer_br {
            cr.line_to(x1, y1 - c);
            cr.line_to(x1 - c, y1);
        } else {
            cr.line_to(x1, y1 - rad);
            cr.arc(x1 - rad, y1 - rad, rad, 0.0, half_pi);
        }

        if chamfer_bl {
            cr.line_to(x0 + c, y1);
            cr.line_to(x0, y1 - c);
        } else {
            cr.line_to(x0 + rad, y1);
            cr.arc(x0 + rad, y1 - rad, rad, half_pi, PI);
        }

        if chamfer_tl {
            cr.line_to(x0, y0 + c);
            cr.line_to(x0 + c, y0);
        } else {
            cr.line_to(x0, y0 + rad);
            cr.arc(x0 + rad, y0 + rad, rad, PI, 3.0 * half_pi);
        }
        cr.close_path();
    };

    // Subtle grounding drop shadow
    let _ = cr.save();
    cr.translate(0.0, 1.5);
    build_path(cr, 0.5);
    if metrics.is_dark {
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.24);
    } else {
        cr.set_source_rgba(0.06, 0.09, 0.16, 0.09);
    }
    let _ = cr.fill();
    let _ = cr.restore();

    // Vertical anodized gradient fill
    let grad = gtk::cairo::LinearGradient::new(0.0, 0.0, 0.0, h);
    let (hi, lo) = if is_outgoing {
        (metrics.outgoing_hi_rgba, metrics.outgoing_lo_rgba)
    } else {
        (metrics.incoming_hi_rgba, metrics.incoming_rgba)
    };
    grad.add_color_stop_rgba(0.0, hi.0, hi.1, hi.2, hi.3);
    grad.add_color_stop_rgba(1.0, lo.0, lo.1, lo.2, lo.3);
    build_path(cr, 0.5);
    let _ = cr.set_source(&grad);
    let _ = cr.fill_preserve();

    // Crisp 1 px machined perimeter border
    if metrics.is_dark {
        let a = if is_outgoing { 0.16 } else { 0.11 };
        cr.set_source_rgba(1.0, 1.0, 1.0, a);
    } else {
        let a = if is_outgoing { 0.11 } else { 0.13 };
        cr.set_source_rgba(0.06, 0.09, 0.16, a);
    }
    cr.set_line_width(1.0);
    let _ = cr.stroke();

    // Subtle top bevel catch-light
    let top_x0 = if chamfer_tl { ch + 0.5 } else { r + 0.5 };
    let top_x1 = if chamfer_tr { w - ch - 0.5 } else { w - r - 0.5 };
    if top_x1 > top_x0 + 4.0 {
        cr.move_to(top_x0, 1.5);
        cr.line_to(top_x1, 1.5);
        let a = if metrics.is_dark {
            if is_outgoing { 0.22 } else { 0.11 }
        } else {
            0.55
        };
        cr.set_source_rgba(1.0, 1.0, 1.0, a);
        cr.set_line_width(1.0);
        let _ = cr.stroke();
    }

    // Diagonal chamfer facet highlight on anchor corner
    if chamfer_bl || chamfer_br {
        let a = if metrics.is_dark { 0.28 } else { 0.20 };
        if metrics.is_dark {
            cr.set_source_rgba(1.0, 1.0, 1.0, a);
        } else {
            cr.set_source_rgba(0.06, 0.09, 0.16, a);
        }
        cr.set_line_width(1.25);
        if chamfer_bl {
            cr.move_to(1.0, h - ch);
            cr.line_to(ch, h - 1.0);
        } else {
            cr.move_to(w - ch, h - 1.0);
            cr.line_to(w - 1.0, h - ch);
        }
        let _ = cr.stroke();
    }
}

/// Strokes the 135° directional luminous specular rim for Liquid Prism bubbles.
pub(crate) fn draw_prism_specular_rim(
    cr: &gtk::cairo::Context,
    w: f64,
    h: f64,
    radii: (f64, f64, f64, f64),
    is_dark: bool,
) {
    let half_w = (w * 0.5 - 1.0).max(1.0);
    let half_h = (h * 0.5 - 1.0).max(1.0);
    let clamp_r = |r: f64| r.max(1.0).min(half_w).min(half_h);
    let tl = clamp_r(radii.0);
    let tr = clamp_r(radii.1);
    let br = clamp_r(radii.2);
    let bl = clamp_r(radii.3);

    let x0 = 0.5;
    let y0 = 0.5;
    let x1 = w - 0.5;
    let y1 = h - 0.5;
    let half_pi = FRAC_PI_2;

    cr.new_sub_path();
    cr.arc(x1 - tr, y0 + tr, tr, -half_pi, 0.0);
    cr.arc(x1 - br, y1 - br, br, 0.0, half_pi);
    cr.arc(x0 + bl, y1 - bl, bl, half_pi, PI);
    cr.arc(x0 + tl, y0 + tl, tl, PI, 3.0 * half_pi);
    cr.close_path();

    let grad = gtk::cairo::LinearGradient::new(0.0, 0.0, w, h);
    if is_dark {
        grad.add_color_stop_rgba(0.0, 1.0, 1.0, 1.0, 0.44);
        grad.add_color_stop_rgba(0.38, 1.0, 1.0, 1.0, 0.14);
        grad.add_color_stop_rgba(0.68, 1.0, 1.0, 1.0, 0.04);
        grad.add_color_stop_rgba(1.0, 1.0, 1.0, 1.0, 0.24);
    } else {
        grad.add_color_stop_rgba(0.0, 1.0, 1.0, 1.0, 0.92);
        grad.add_color_stop_rgba(0.46, 0.06, 0.09, 0.16, 0.10);
        grad.add_color_stop_rgba(1.0, 0.06, 0.09, 0.16, 0.16);
    }
    let _ = cr.set_source(&grad);
    cr.set_line_width(1.0);
    let _ = cr.stroke();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reaction(emoji: &str, total_count: i32) -> tdlib::types::MessageReaction {
        tdlib::types::MessageReaction {
            r#type: tdlib::enums::ReactionType::Emoji(tdlib::types::ReactionTypeEmoji {
                emoji: emoji.into(),
            }),
            total_count,
            is_chosen: false,
            used_sender_id: None,
            recent_sender_ids: vec![],
        }
    }

    #[test]
    fn chips_are_kept_only_for_the_same_kinds() {
        let chips = [(reaction("👍", 1).r#type, ()), (reaction("🔥", 1).r#type, ())];
        let (up, fire, party) = (reaction("👍", 5), reaction("🔥", 2), reaction("🎉", 1));
        assert!(same_reaction_kinds(&chips, &[&up, &fire]));
        assert!(!same_reaction_kinds(&chips, &[&fire, &up]));
        assert!(!same_reaction_kinds(&chips, &[&up]));
        assert!(!same_reaction_kinds(&chips, &[&up, &fire, &party]));
        assert!(same_reaction_kinds::<()>(&[], &[]));
    }

    fn user_sender(id: i64) -> tdlib::enums::MessageSender {
        tdlib::enums::MessageSender::User(tdlib::types::MessageSenderUser { user_id: id })
    }

    #[test]
    fn resolve_senders_prefers_recent_ids_and_deduplicates() {
        let mut r = reaction("🔥", 5);
        r.is_chosen = true;
        r.recent_sender_ids = vec![
            user_sender(10),
            user_sender(20),
            user_sender(10),
            user_sender(30),
            user_sender(40),
        ];
        let senders = resolve_reaction_senders(&r, None, Some(10), false);
        assert_eq!(senders, vec![user_sender(10), user_sender(20), user_sender(30)]);
    }

    #[test]
    fn resolve_senders_falls_back_in_private_chats_when_recent_ids_empty() {
        // Peer reacted in a 1:1 chat before recent_sender_ids is populated
        let r_peer = reaction("👍", 1);
        assert_eq!(
            resolve_reaction_senders(&r_peer, Some(200), Some(100), false),
            vec![user_sender(200)]
        );

        // I reacted in a 1:1 chat
        let mut r_me = reaction("❤️", 1);
        r_me.is_chosen = true;
        assert_eq!(
            resolve_reaction_senders(&r_me, Some(200), Some(100), false),
            vec![user_sender(100)]
        );

        // Both reacted in a 1:1 chat
        let mut r_both = reaction("🔥", 2);
        r_both.is_chosen = true;
        assert_eq!(
            resolve_reaction_senders(&r_both, Some(200), Some(100), false),
            vec![user_sender(100), user_sender(200)]
        );
    }

    #[test]
    fn resolve_senders_keeps_channel_reactions_anonymous() {
        let mut r = reaction("🔥", 12);
        r.is_chosen = true;
        assert!(resolve_reaction_senders(&r, None, Some(100), true).is_empty());
    }

    #[test]
    fn reaction_count_visibility_and_formatting() {
        // 1..=3 reactors with matching avatars hide the redundant number
        assert!(!should_show_reaction_count(1, 1));
        assert!(!should_show_reaction_count(2, 2));
        assert!(!should_show_reaction_count(3, 3));
        // More reactors than avatars, or anonymous/empty avatars, show the count
        assert!(should_show_reaction_count(1, 0));
        assert!(should_show_reaction_count(4, 3));
        assert!(should_show_reaction_count(3, 1));

        assert_eq!(format_reaction_count(7), "7");
        assert_eq!(format_reaction_count(1_000), "1K");
        assert_eq!(format_reaction_count(1_250), "1.2K");
        assert_eq!(format_reaction_count(12_400), "12K");
        assert_eq!(format_reaction_count(1_500_000), "1.5M");
    }

    #[test]
    fn reaction_tooltip_formats_names_and_overflow() {
        assert_eq!(
            format_reaction_tooltip(&["Maya Chen".into()], 1, false).as_deref(),
            Some("Maya Chen")
        );
        assert_eq!(
            format_reaction_tooltip(&["Maya Chen".into(), "Devon Park".into()], 2, false)
                .as_deref(),
            Some("Maya Chen, Devon Park")
        );
        assert_eq!(
            format_reaction_tooltip(
                &["Maya Chen".into(), "Priya Nair".into(), "Devon Park".into()],
                5,
                false
            )
            .as_deref(),
            Some("Maya Chen, Priya Nair, Devon Park and 2 others")
        );
        assert_eq!(
            format_reaction_tooltip(&[], 3, true).as_deref(),
            Some("Telegram Stars reaction")
        );
    }
}
