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
use crate::ui;
use crate::utils;

const DEFAULT_MAX_WIDTH: i32 = 580;
const SENDER_COLOR_CLASSES: &[&str] = &[
    "sender-text-red",
    "sender-text-orange",
    "sender-text-violet",
    "sender-text-green",
    "sender-text-cyan",
    "sender-text-blue",
    "sender-text-pink",
];

mod imp {
    use super::*;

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
        pub(super) sender_binding: RefCell<Option<gtk::ExpressionWatch>>,
        pub(super) reactions_handler: RefCell<
            Option<(
                glib::WeakRef<model::MessageInteractionInfo>,
                glib::SignalHandlerId,
            )>,
        >,
        pub(super) ttl_badge_label: RefCell<Option<gtk::Label>>,
        pub(super) reaction_chips: RefCell<Vec<(tdlib::enums::ReactionType, gtk::Button)>>,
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
        const NAME: &'static str = "PaplMessageBubble";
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
            sender_lclick.connect_released(clone!(@weak obj => move |gesture, _, _, _| {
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
            sender_rclick.connect_released(clone!(@weak obj, @weak sender_lbl => move |gesture, _, x, y| {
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
            self.parent_snapshot(snapshot);

            let obj = self.obj();
            if !crate::theme::bubble_style_uses_tail()
                || obj.has_css_class("emoji-only")
                || obj.has_css_class("media-frameless")
                || !(obj.has_css_class("group-last") || obj.has_css_class("group-solo"))
            {
                return;
            }
            let w = f64::from(obj.width());
            let h = f64::from(obj.height());
            if w < 24.0 || h < 20.0 {
                return;
            }

            let is_outgoing = obj.has_css_class("outgoing");
            let is_rtl = obj.direction() == gtk::TextDirection::Rtl;
            let on_right = is_outgoing ^ is_rtl;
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
            let cr = snapshot.append_cairo(&bounds);
            if on_right {
                cr.move_to(w - 2.0, h - 13.0);
                cr.curve_to(w - 1.4, h - 5.8, w + 2.2, h - 1.6, w + 7.2, h - 0.4);
                cr.curve_to(w + 2.8, h + 0.3, w - 0.8, h - 0.2, w - 4.0, h - 1.0);
                cr.line_to(w - 4.0, h - 13.0);
            } else {
                cr.move_to(2.0, h - 13.0);
                cr.curve_to(1.4, h - 5.8, -2.2, h - 1.6, -7.2, h - 0.4);
                cr.curve_to(-2.8, h + 0.3, 0.8, h - 0.2, 4.0, h - 1.0);
                cr.line_to(4.0, h - 13.0);
            }
            cr.close_path();
            cr.set_source_rgba(r, g, b, a);
            let _ = cr.fill();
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
                clone!(@weak self as obj => move |hist, _| {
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
                clone!(@weak self as obj => move |_, _| {
                    obj.sync_grouping_classes();
                    obj.refresh_sender_header();
                }),
            );
            let newer_id = row.connect_notify_local(
                Some("grouped-with-newer"),
                clone!(@weak self as obj => move |_, _| {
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

    pub(crate) fn play_entrance_on_widget(widget: &impl IsA<gtk::Widget>) {
        if gtk::Settings::default().is_some_and(|s| !s.is_gtk_enable_animations()) {
            return;
        }
        let anim = crate::theme::current_bubble_animation();
        let Some(cls) = anim.enter_css_class() else {
            return;
        };
        for c in ["anim-enter-snappy", "anim-enter-spring", "anim-enter-calm"] {
            widget.remove_css_class(c);
        }
        widget.add_css_class(cls);
        let weak = widget.as_ref().downgrade();
        glib::timeout_add_local_once(Duration::from_millis(anim.duration_ms()), move || {
            if let Some(w) = weak.upgrade() {
                w.remove_css_class(cls);
            }
        });
    }

    pub(crate) fn trigger_entrance_animation(&self) {
        Self::play_entrance_on_widget(self);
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
            let admin_hid = chat.connect_administrators_changed(clone!(@weak self as obj => move |_| {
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
        imp.message.set(Some(message));
        imp.force_hide_sender.set(force_hide_sender);

        imp.indicators.set_message(message.upcast_ref());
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
        if message.reply_to().is_some() {
            let reply = ui::MessageReply::new(message);
            // The header hides itself when its target turns out to be a topic's opening message.
            reply.connect_visible_notify(clone!(@weak self as obj => move |reply| {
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

        self.sync_grouping_classes();
        // Bind live TDLib reactions (#291)
        imp.reactions_initialized.set(false);
        imp.chosen_reactions.borrow_mut().clear();
        imp.last_burst.replace(None);
        let info = message.interaction_info();
        let handler_id = info.connect_reactions_notify(clone!(@weak self as obj => move |info| {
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
        imp.message.set(None);
        self.clear_reactions();
        self.clear_inline_keyboard();
        self.set_link_preview(None);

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
                .find(|(kind, _)| kind == reaction_type)
                .map(|(_, b)| b.clone())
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

        utils::spawn(clone!(@weak self as obj, @weak session => async move {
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
            .map(|(_, b)| b.clone());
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

    /// A chip per reaction. Counts and the chosen state change in place; only a
    /// different set of kinds rebuilds the chips.
    pub(crate) fn update_reaction_chips(&self, reactions: &[tdlib::types::MessageReaction]) {
        let imp = self.imp();
        let shown: Vec<_> = reactions.iter().filter(|r| r.total_count > 0).collect();

        let animate_live = imp.reactions_initialized.get()
            && self.is_mapped()
            && gtk::Settings::default().is_none_or(|s| s.is_gtk_enable_animations());
        let prev_kinds: Vec<tdlib::enums::ReactionType> = imp
            .reaction_chips
            .borrow()
            .iter()
            .map(|(k, _)| k.clone())
            .collect();
        let prev_chosen: Vec<tdlib::enums::ReactionType> = imp.chosen_reactions.borrow().clone();

        if !same_reaction_kinds(&imp.reaction_chips.borrow(), &shown) {
            self.clear_reactions();
            for reaction in &shown {
                let btn = gtk::Button::new();
                btn.add_css_class("flat");
                btn.add_css_class("reaction-pill");
                btn.add_css_class("numeric");
                btn.set_child(Some(&self.reaction_chip_content(&reaction.r#type)));

                if animate_live && !prev_kinds.contains(&reaction.r#type) {
                    Self::animate_reaction_pill(&btn);
                }

                let reaction_type = reaction.r#type.clone();
                if reaction_type == tdlib::enums::ReactionType::Paid {
                    // Star reactions cost money, so a chip only shows them.
                    btn.set_tooltip_text(Some(&gettext("Telegram Stars reaction")));
                } else {
                    btn.connect_clicked(clone!(@weak self as obj => move |btn| {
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
                imp.reaction_chips
                    .borrow_mut()
                    .push((reaction.r#type.clone(), btn));
            }
            imp.reactions_box.set_visible(!shown.is_empty());
            self.update_indicators_position();
        }

        let mut next_chosen = Vec::new();
        let mut newly_chosen: Vec<(tdlib::enums::ReactionType, gtk::Button)> = Vec::new();
        for ((_, btn), reaction) in imp.reaction_chips.borrow().iter().zip(&shown) {
            if let Some(count) = btn
                .child()
                .and_then(|content| content.last_child())
                .and_downcast::<gtk::Label>()
            {
                count.set_label(&reaction.total_count.to_string());
            }
            if reaction.is_chosen {
                btn.add_css_class("chosen");
                next_chosen.push(reaction.r#type.clone());
                if animate_live && !prev_chosen.contains(&reaction.r#type) {
                    newly_chosen.push((reaction.r#type.clone(), btn.clone()));
                }
            } else {
                btn.remove_css_class("chosen");
            }
        }
        *imp.chosen_reactions.borrow_mut() = next_chosen;

        for (kind, btn) in newly_chosen {
            Self::animate_reaction_pill(&btn);
            self.play_reaction_burst(&kind, Some(&btn));
        }
    }

    /// A chip's icon (the emoji at 20px, a custom emoji as its animated
    /// sticker, or a star for a paid reaction) and its count label.
    fn reaction_chip_content(&self, reaction: &tdlib::enums::ReactionType) -> gtk::Box {
        const ICON_SIZE: i32 = 20;
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 4);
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
        let count = gtk::Label::new(None);
        count.add_css_class("reaction-count");
        content.append(&count);
        content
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
                    _ => {}
                }

                let btn_type = button_def.r#type.clone();
                let btn_text = button_def.text.clone();
                btn.connect_clicked(
                    clone!(@weak self as obj, @weak message => move |clicked_btn| {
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
                open_inline_url(self, &l.url);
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
                utils::spawn(clone!(@weak self as obj, @weak btn => async move {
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
            _ => {
                utils::show_toast(self, gettext("Unsupported bot button action"));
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

        let color_class = SENDER_COLOR_CLASSES[sender_id
            .map(|id| id as usize)
            .unwrap_or_else(|| hash_label(&imp.sender_label.label()) as usize)
            % SENDER_COLOR_CLASSES.len()];

        imp.sender_label.add_css_class(color_class);
        imp.sender_color_class.replace(Some(color_class.into()));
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
fn same_reaction_kinds<T>(
    chips: &[(tdlib::enums::ReactionType, T)],
    shown: &[&tdlib::types::MessageReaction],
) -> bool {
    chips.iter().map(|(t, _)| t).eq(shown.iter().map(|r| &r.r#type))
}

fn hash_label(label: &str) -> i64 {
    let mut hasher = DefaultHasher::new();
    label.hash(&mut hasher);
    hasher.finish() as i64
}

fn open_inline_url(widget: &ui::MessageBubble, url: &str) {
    utils::open_external_uri(widget, url);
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
}
