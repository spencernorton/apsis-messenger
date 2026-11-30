use std::cell::RefCell;
use std::sync::OnceLock;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::gettext;
use gtk::glib;

use crate::model;
use crate::strings;
use crate::ui;

mod imp {
    use super::*;

    #[derive(Debug, Default)]
    pub(crate) struct ChatHistoryRow {
        /// An `ChatHistoryItem` or `SponsoredMessage`
        pub(super) item: RefCell<Option<glib::Object>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ChatHistoryRow {
        const NAME: &'static str = "PaplChatHistoryRow";
        type Type = super::ChatHistoryRow;
        type ParentType = adw::Bin;
    }

    impl ObjectImpl for ChatHistoryRow {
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
            self.parent_unmap();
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

            let ids = self.item_message_ids();
            for &id in &ids {
                chat_history.add_to_viewed_message_ids(id);
            }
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

        fn item_message_ids(&self) -> Vec<i64> {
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
                    if hist_item.take_animate_entrance() {
                        row.trigger_entrance_animation();
                    }
                }
            }
            return;
        }

        if self.is_mapped() {
            self.imp().on_unmap_item();
        }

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
                                item.take_animate_entrance(),
                            );
                        }
                    }
                    model::ChatHistoryItemType::Album(_) => {
                        self.update_or_create_message_row_grouped(
                            item.to_owned().upcast(),
                            item.grouped_with_older(),
                            item.grouped_with_newer(),
                            item.take_animate_entrance(),
                        );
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
                if !matches!(content, tdlib::enums::MessageContent::MessageText(_)) {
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
        self.notify("item");
    }

    fn update_or_create_message_row(&self, message: glib::Object) {
        self.update_or_create_message_row_grouped(message, false, false, false);
    }

    fn update_or_create_message_row_grouped(
        &self,
        message: glib::Object,
        grouped_with_older: bool,
        grouped_with_newer: bool,
        animate_entrance: bool,
    ) {
        let row = match self
            .child()
            .and_then(|w| w.downcast::<ui::MessageRow>().ok())
        {
            Some(child) => {
                child.set_grouped_with_older(grouped_with_older);
                child.set_grouped_with_newer(grouped_with_newer);
                child.set_message(message);
                child
            }
            None => {
                let child = ui::MessageRow::new_grouped(
                    &message,
                    grouped_with_older,
                    grouped_with_newer,
                );
                self.set_child(Some(&child));
                child
            }
        };
        if animate_entrance {
            row.trigger_entrance_animation();
        }
    }

    pub(crate) fn matches_message_id(&self, message_id: i64) -> bool {
        self.imp()
            .item
            .borrow()
            .as_ref()
            .and_then(|o| o.downcast_ref::<model::ChatHistoryItem>())
            .is_some_and(|item| item.contains_message_id(message_id))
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
