use std::cell::Cell;
use std::cell::RefCell;

use glib::Properties;
use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;

use crate::model;

mod imp {
    use super::*;

    #[derive(Debug, Properties, Default)]
    #[properties(wrapper_type = super::MessageInteractionInfo)]
    pub(crate) struct MessageInteractionInfo {
        #[property(get)]
        pub(super) reply_count: Cell<u32>,
        #[property(get)]
        pub(super) reactions: RefCell<model::BoxedMessageReactions>,
        pub(super) recent_replier_ids: RefCell<Vec<tdlib::enums::MessageSender>>,
        pub(super) last_reply_message_id: Cell<i64>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for MessageInteractionInfo {
        const NAME: &'static str = "MessageInteractionInfo";
        type Type = super::MessageInteractionInfo;
    }

    impl ObjectImpl for MessageInteractionInfo {
        fn properties() -> &'static [glib::ParamSpec] {
            Self::derived_properties()
        }
        fn property(&self, id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            self.derived_property(id, pspec)
        }
    }
}

glib::wrapper! {
    pub(crate) struct MessageInteractionInfo(ObjectSubclass<imp::MessageInteractionInfo>);
}

impl From<Option<tdlib::types::MessageInteractionInfo>> for MessageInteractionInfo {
    fn from(interaction_info: Option<tdlib::types::MessageInteractionInfo>) -> Self {
        let obj: Self = glib::Object::new();
        let (reply_count, recent_repliers, last_reply_id, reactions) =
            extract_parts(interaction_info);
        obj.imp().reply_count.set(reply_count);
        obj.imp().recent_replier_ids.replace(recent_repliers);
        obj.imp().last_reply_message_id.set(last_reply_id);
        obj.imp()
            .reactions
            .replace(model::BoxedMessageReactions(reactions));
        obj
    }
}

impl MessageInteractionInfo {
    pub(crate) fn recent_replier_ids(&self) -> Vec<tdlib::enums::MessageSender> {
        self.imp().recent_replier_ids.borrow().clone()
    }

    pub(crate) fn last_reply_message_id(&self) -> i64 {
        self.imp().last_reply_message_id.get()
    }

    pub(crate) fn update(&self, interaction_info: Option<tdlib::types::MessageInteractionInfo>) {
        let (reply_count, recent_repliers, last_reply_id, reactions) =
            extract_parts(interaction_info);
        let imp = self.imp();
        let meta_changed = *imp.recent_replier_ids.borrow() != recent_repliers
            || imp.last_reply_message_id.get() != last_reply_id;
        imp.recent_replier_ids.replace(recent_repliers);
        imp.last_reply_message_id.set(last_reply_id);
        if self.reply_count() != reply_count || meta_changed {
            imp.reply_count.set(reply_count);
            self.notify_reply_count();
        }
        self.set_reactions(model::BoxedMessageReactions(reactions));
    }

    fn set_reactions(&self, reactions: model::BoxedMessageReactions) {
        if *self.imp().reactions.borrow() == reactions {
            return;
        }
        self.imp().reactions.replace(reactions);
        self.notify_reactions();
    }
}

fn extract_parts(
    interaction_info: Option<tdlib::types::MessageInteractionInfo>,
) -> (
    u32,
    Vec<tdlib::enums::MessageSender>,
    i64,
    Vec<tdlib::types::MessageReaction>,
) {
    match interaction_info {
        Some(info) => {
            let (reply_count, repliers, last_id) = match info.reply_info {
                Some(r) => (
                    r.reply_count.max(0) as u32,
                    r.recent_replier_ids,
                    r.last_message_id,
                ),
                None => (0, Vec::new(), 0),
            };
            (
                reply_count,
                repliers,
                last_id,
                info.reactions.map(|r| r.reactions).unwrap_or_default(),
            )
        }
        None => (0, Vec::new(), 0, Vec::new()),
    }
}
