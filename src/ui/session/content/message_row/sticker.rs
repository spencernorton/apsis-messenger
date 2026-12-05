use std::cell::Cell;
use std::cell::RefCell;
use std::sync::OnceLock;

use adw::prelude::*;
use glib::clone;
use gtk::glib;
use gtk::subclass::prelude::*;
use gtk::CompositeTemplate;

use crate::model;
use crate::ui;
use crate::utils;
use crate::ui::MessageBaseExt;

const MAX_REPLY_CHAR_WIDTH: i32 = 18;

// Stickers stay 256px; lone animated emoji render at 160px (chats mockup) with 336px click effect.
const STICKER_SIZE: i32 = 256;
const EMOJI_SIZE: i32 = 160;
const EFFECT_SIZE: i32 = 336;

mod imp {
    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/norvitech/apsis-messenger/ui/session/content/message_row/sticker.ui")]
    pub(crate) struct MessageSticker {
        pub(super) message: glib::WeakRef<model::Message>,
        #[template_child]
        pub(super) content_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub(super) click: TemplateChild<gtk::GestureClick>,
        #[template_child]
        pub(super) sticker_overlay: TemplateChild<gtk::Overlay>,
        #[template_child]
        pub(super) sticker: TemplateChild<ui::Sticker>,
        #[template_child]
        pub(super) indicators: TemplateChild<ui::MessageIndicators>,
        pub(super) effect: RefCell<Option<ui::EffectHandle>>,
        pub(super) effect_handler: RefCell<Option<glib::SignalHandlerId>>,
        pub(super) reply: RefCell<Option<ui::MessageReply>>,
        pub(super) slot_layers: RefCell<Vec<ui::Sticker>>,
        pub(super) last_dice_key: Cell<Option<(i32, bool)>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for MessageSticker {
        const NAME: &'static str = "ApsisMessageSticker";
        type Type = super::MessageSticker;
        type ParentType = ui::MessageBase;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
            klass.bind_template_callbacks();
            klass.set_css_name("messagesticker");
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for MessageSticker {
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

        fn dispose(&self) {
            self.obj().clear_slot_layers();
            if let Some(reply) = self.reply.take() {
                reply.unparent();
            }
        }
    }

    impl WidgetImpl for MessageSticker {
        fn unmap(&self) {
            self.obj().close_effect();
            self.parent_unmap();
        }
    }
    impl ui::MessageBaseImpl for MessageSticker {}

    #[gtk::template_callbacks]
    impl MessageSticker {
        #[template_callback]
        fn on_pressed(&self, _n_press: i32, _x: f64, _y: f64) {
            self.sticker.play_animation();
            for layer in self.slot_layers.borrow().iter() {
                layer.play_animation();
            }

            let Some(message) = self.message.upgrade() else {
                return;
            };
            if !matches!(
                message.content().0,
                tdlib::enums::MessageContent::MessageAnimatedEmoji(_)
            ) {
                return;
            }
            let (chat_id, message_id) = (message.chat_().id(), message.id());
            let client_id = message.chat_().session_().client_().id();
            let obj = self.obj().clone();
            utils::spawn(clone!(#[weak] obj, async move {
                // An error means this emoji has no effect: the replay above is all there is.
                if let Ok(tdlib::enums::Sticker::Sticker(effect)) =
                    tdlib::functions::click_animated_emoji_message(chat_id, message_id, client_id)
                        .await
                {
                    // The row may show another message by now (list rows are reused).
                    let same_message = obj.imp().message.upgrade().is_some_and(|current| {
                        current.id() == message_id && current.chat_().id() == chat_id
                    });
                    if same_message {
                        obj.play_effect(effect);
                    }
                }
            }));
        }
    }
}

glib::wrapper! {
    pub(crate) struct MessageSticker(ObjectSubclass<imp::MessageSticker>)
        @extends gtk::Widget, ui::MessageBase;
}

impl MessageSticker {
    fn clear_slot_layers(&self) {
        let imp = self.imp();
        for layer in imp.slot_layers.borrow_mut().drain(..) {
            imp.sticker_overlay.remove_overlay(&layer);
        }
    }

    fn close_effect(&self) {
        if let Some(popover) = self.imp().effect.take() {
            ui::Sticker::close_effect(&popover);
        }
    }

    fn play_effect(&self, effect: tdlib::types::Sticker) {
        let imp = self.imp();
        let Some(message) = imp.message.upgrade() else {
            return;
        };
        // Only rows that are on screen play effects.
        if !self.is_mapped() {
            return;
        }
        self.close_effect();
        imp.effect.replace(ui::Sticker::show_effect(
            &*imp.sticker,
            effect,
            Some(message.chat_().session_()),
            EFFECT_SIZE,
            !message.is_outgoing(),
        ));
    }
}

impl ui::MessageBaseExt for MessageSticker {
    type Message = model::Message;

    fn set_message(&self, message: &Self::Message) {
        let imp = self.imp();

        let dice_key = match &message.content().0 {
            tdlib::enums::MessageContent::MessageDice(d) => {
                Some((d.value, d.final_state.is_some()))
            }
            _ => None,
        };
        if imp.message.upgrade().as_ref() == Some(message) && imp.last_dice_key.get() == dice_key {
            return;
        }
        imp.last_dice_key.set(dice_key);

        self.close_effect();
        self.clear_slot_layers();
        if let (Some(old), Some(id)) = (imp.message.upgrade(), imp.effect_handler.take()) {
            old.disconnect(id);
        }

        imp.message.set(Some(message));

        if matches!(
            message.content().0,
            tdlib::enums::MessageContent::MessageAnimatedEmoji(_)
        ) {
            let id = message.connect_local(
                "animated-emoji-clicked",
                false,
                clone!(#[weak(rename_to = obj)] self, #[upgrade_or] None, move |args| {
                    if let Ok(effect) = args[1].get::<model::BoxedSticker>() {
                        obj.play_effect(effect.0);
                    }
                    None
                }),
            );
            imp.effect_handler.replace(Some(id));
        }

        imp.sticker.set_shrinkable(true);
        imp.indicators.set_message(message.upcast_ref());

        if let Some(old_reply) = imp.reply.take() {
            old_reply.unparent();
        }
        if message.reply_to().is_some() {
            let reply = ui::MessageReply::new(message);
            reply.set_valign(gtk::Align::Start);
            reply.set_max_char_width(MAX_REPLY_CHAR_WIDTH);

            // Sticker and the reply sit at opposite sides of the row box.
            if message.is_outgoing() {
                reply.insert_before(self, Some(&imp.content_box.get()));
            } else {
                reply.insert_after(self, Some(&imp.content_box.get()));
            }
            imp.reply.replace(Some(reply));
        }

        let session = message.chat_().session_();
        let (sticker, looped, is_emoji, extra_layers) = match message.content().0 {
            tdlib::enums::MessageContent::MessageSticker(data) => {
                (data.sticker, true, false, Vec::new())
            }
            tdlib::enums::MessageContent::MessageAnimatedEmoji(data) => {
                let Some(sticker) = data.animated_emoji.sticker else {
                    log::warn!("MessageAnimatedEmoji had no sticker payload");
                    self.notify("message");
                    return;
                };
                let looped = matches!(
                    sticker.full_type,
                    tdlib::enums::StickerFullType::CustomEmoji(_)
                );
                (sticker, looped, true, Vec::new())
            }
            tdlib::enums::MessageContent::MessageDice(data) => {
                let is_rolling = data.final_state.is_none();
                let state = data.final_state.or(data.initial_state);
                match state {
                    Some(tdlib::enums::DiceStickers::Regular(reg)) => {
                        (reg.sticker, is_rolling, true, Vec::new())
                    }
                    Some(tdlib::enums::DiceStickers::SlotMachine(sm)) => {
                        let extras = vec![
                            (sm.left_reel, is_rolling),
                            (sm.center_reel, is_rolling),
                            (sm.right_reel, is_rolling),
                            (sm.lever, false),
                        ];
                        (sm.background, false, true, extras)
                    }
                    None => {
                        self.notify("message");
                        return;
                    }
                }
            }
            _ => unreachable!(),
        };

        // TODO: that should be handled a bit better in the future
        match &sticker.full_type {
            tdlib::enums::StickerFullType::CustomEmoji(data) if data.needs_repainting => {
                self.add_css_class("needs-repainting")
            }
            _ => self.remove_css_class("needs-repainting"),
        }

        let (size, margin_bottom) = if is_emoji {
            (EMOJI_SIZE, 8)
        } else {
            (STICKER_SIZE, 0)
        };

        imp.sticker.set_longer_side_size(size);
        imp.sticker.set_margin_bottom(margin_bottom);
        imp.sticker
            .set_replay_on_enter_view(is_emoji && !looped && dice_key.is_none());

        imp.sticker.update_sticker(sticker, looped, session.clone());

        if !extra_layers.is_empty() {
            let mut layers = Vec::with_capacity(extra_layers.len());
            for (layer_st, layer_loop) in extra_layers {
                let st = ui::Sticker::new();
                st.set_shrinkable(true);
                st.set_longer_side_size(size);
                st.set_margin_bottom(margin_bottom);
                st.set_can_target(false);
                st.update_sticker(layer_st, layer_loop, session.clone());
                imp.sticker_overlay.add_overlay(&st);
                layers.push(st);
            }
            *imp.slot_layers.borrow_mut() = layers;
        }

        self.notify("message");
    }
}
