use std::cell::Cell;
use std::cell::OnceCell;
use std::sync::OnceLock;

use glib::prelude::*;
use glib::subclass::prelude::*;
use glib::subclass::Signal;
use gtk::glib;

use crate::model;

#[derive(Clone, Debug, glib::Boxed)]
#[boxed_type(name = "ChatHistoryItemType")]
pub(crate) enum ChatHistoryItemType {
    Message(model::Message),
    Album(Vec<model::Message>),
    DayDivider(glib::DateTime),
}

mod imp {
    use super::*;

    #[derive(Debug, Default)]
    pub(crate) struct ChatHistoryItem {
        pub(super) type_: OnceCell<ChatHistoryItemType>,
        pub(super) grouped_with_older: Cell<bool>,
        pub(super) grouped_with_newer: Cell<bool>,
        pub(super) animate_entrance: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ChatHistoryItem {
        const NAME: &'static str = "ChatHistoryItem";
        type Type = super::ChatHistoryItem;
    }

    impl ObjectImpl for ChatHistoryItem {
        fn signals() -> &'static [Signal] {
            static SIGNALS: OnceLock<Vec<Signal>> = OnceLock::new();
            // A bound row keeps the same item when only its neighbours change, so GTK
            // does not rebind it; this tells the row its cluster position changed.
            SIGNALS.get_or_init(|| vec![Signal::builder("grouping-changed").build()])
        }

        fn properties() -> &'static [glib::ParamSpec] {
            static PROPERTIES: OnceLock<Vec<glib::ParamSpec>> = OnceLock::new();
            PROPERTIES.get_or_init(|| {
                vec![glib::ParamSpecBoxed::builder::<ChatHistoryItemType>("type")
                    .write_only()
                    .construct_only()
                    .build()]
            })
        }

        fn set_property(&self, _id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
            match pspec.name() {
                "type" => {
                    let type_ = value.get::<ChatHistoryItemType>().unwrap();
                    self.type_.set(type_).unwrap();
                }
                _ => unimplemented!(),
            }
        }
    }
}

glib::wrapper! {
    pub(crate) struct ChatHistoryItem(ObjectSubclass<imp::ChatHistoryItem>);
}

impl ChatHistoryItem {
    pub(crate) fn for_message(message: model::Message) -> Self {
        let type_ = ChatHistoryItemType::Message(message);
        glib::Object::builder().property("type", type_).build()
    }

    pub(crate) fn for_album(messages: Vec<model::Message>) -> Self {
        let type_ = ChatHistoryItemType::Album(messages);
        glib::Object::builder().property("type", type_).build()
    }

    pub(crate) fn for_day_divider(day: glib::DateTime) -> Self {
        let type_ = ChatHistoryItemType::DayDivider(day);
        glib::Object::builder().property("type", type_).build()
    }

    pub(crate) fn type_(&self) -> &ChatHistoryItemType {
        self.imp().type_.get().unwrap()
    }

    pub(crate) fn message(&self) -> Option<&model::Message> {
        match self.type_() {
            ChatHistoryItemType::Message(message) => Some(message),
            ChatHistoryItemType::Album(messages) => messages.first(),
            ChatHistoryItemType::DayDivider(_) => None,
        }
    }

    pub(crate) fn album_messages(&self) -> Option<&[model::Message]> {
        if let ChatHistoryItemType::Album(messages) = self.type_() {
            Some(messages.as_slice())
        } else {
            None
        }
    }

    pub(crate) fn contains_message_id(&self, target_id: i64) -> bool {
        match self.type_() {
            ChatHistoryItemType::Message(m) => m.id() == target_id,
            ChatHistoryItemType::Album(ms) => ms.iter().any(|m| m.id() == target_id),
            ChatHistoryItemType::DayDivider(_) => false,
        }
    }

    pub(crate) fn all_message_ids(&self) -> Vec<i64> {
        match self.type_() {
            ChatHistoryItemType::Message(m) => vec![m.id()],
            ChatHistoryItemType::Album(ms) => ms.iter().map(model::Message::id).collect(),
            ChatHistoryItemType::DayDivider(_) => vec![],
        }
    }

    pub(crate) fn grouped_with_older(&self) -> bool {
        self.imp().grouped_with_older.get()
    }

    pub(crate) fn set_grouped_with_older(&self, grouped: bool) {
        if self.imp().grouped_with_older.replace(grouped) != grouped {
            self.emit_by_name::<()>("grouping-changed", &[]);
        }
    }

    pub(crate) fn grouped_with_newer(&self) -> bool {
        self.imp().grouped_with_newer.get()
    }

    pub(crate) fn set_grouped_with_newer(&self, grouped: bool) {
        if self.imp().grouped_with_newer.replace(grouped) != grouped {
            self.emit_by_name::<()>("grouping-changed", &[]);
        }
    }

    pub(crate) fn connect_grouping_changed<F: Fn(&Self) + 'static>(
        &self,
        f: F,
    ) -> glib::SignalHandlerId {
        self.connect_local("grouping-changed", true, move |values| {
            f(&values[0].get::<Self>().unwrap());
            None
        })
    }

    /// Marks this item as a freshly sent/received message that should play its
    /// entrance animation once when first bound to a row.
    pub(crate) fn mark_animate_entrance(&self) {
        self.imp().animate_entrance.set(true);
    }

    /// Consumes the one-shot entrance animation flag so recycled rows never replay.
    pub(crate) fn take_animate_entrance(&self) -> bool {
        self.imp().animate_entrance.replace(false)
    }

    pub(crate) fn message_timestamp(&self) -> Option<glib::DateTime> {
        self.message().map(|message| {
            glib::DateTime::from_unix_utc(message.date().into())
                .and_then(|t| t.to_local())
                .unwrap()
        })
    }
}
