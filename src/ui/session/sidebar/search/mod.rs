mod item_row;
mod row;
mod section;
mod section_row;

use std::cell::Cell;
use std::sync::OnceLock;

use adw::prelude::*;
use gettextrs::gettext;
use glib::clone;
use glib::subclass::Signal;
use gtk::gio;
use gtk::glib;
use gtk::subclass::prelude::*;
use gtk::CompositeTemplate;

pub(crate) use self::item_row::ItemRow;
pub(crate) use self::row::Row;
pub(crate) use self::section::Section;
pub(crate) use self::section::SectionType;
pub(crate) use self::section_row::SectionRow;
use crate::i18n::gettext_f;
use crate::model;
use crate::ui;
use crate::utils;

mod imp {
    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/norvitech/apsis-messenger/ui/session/sidebar/search/mod.ui")]
    pub(crate) struct Search {
        pub(super) session: glib::WeakRef<model::ClientStateSession>,
        pub(super) media_filter_index: Cell<u32>,
        pub(super) global_seq: Cell<u64>,
        /// Generation of the running chat search; an older search stops when it sees a newer one.
        pub(super) search_seq: Cell<u64>,
        #[template_child]
        pub(super) toolbar_view: TemplateChild<adw::ToolbarView>,
        #[template_child]
        pub(super) search_entry: TemplateChild<gtk::SearchEntry>,
        #[template_child]
        pub(super) media_filter_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub(super) global_hits_revealer: TemplateChild<gtk::Revealer>,
        #[template_child]
        pub(super) global_hits_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub(super) stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub(super) selection: TemplateChild<gtk::NoSelection>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Search {
        const NAME: &'static str = "ApsisSidebarSearch";
        type Type = super::Search;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
            klass.bind_template_instance_callbacks();

            klass.set_css_name("sidebarsearch");

            klass.install_action_async(
                "sidebar-search.clear-recent-chats",
                None,
                |widget, _, _| async move {
                    let session = widget.session().unwrap();
                    if let Err(e) =
                        tdlib::functions::clear_recently_found_chats(session.client_().id()).await
                    {
                        log::warn!("Failed to clear recently found chats: {:?}", e);
                    }

                    // Update search view
                    widget.search().await;
                },
            );
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for Search {
        fn signals() -> &'static [Signal] {
            static SIGNALS: OnceLock<Vec<Signal>> = OnceLock::new();
            SIGNALS.get_or_init(|| vec![Signal::builder("close").build()])
        }

        fn properties() -> &'static [glib::ParamSpec] {
            static PROPERTIES: OnceLock<Vec<glib::ParamSpec>> = OnceLock::new();
            PROPERTIES.get_or_init(|| {
                vec![
                    glib::ParamSpecObject::builder::<model::ClientStateSession>("session")
                        .explicit_notify()
                        .build(),
                ]
            })
        }

        fn set_property(&self, _id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
            let obj = self.obj();

            match pspec.name() {
                "session" => obj.set_session(value.get().unwrap()),
                _ => unimplemented!(),
            }
        }

        fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            let obj = self.obj();

            match pspec.name() {
                "session" => obj.session().to_value(),
                _ => unimplemented!(),
            }
        }

        fn constructed(&self) {
            self.parent_constructed();
            self.obj().setup_media_filter_bar();
        }

        fn dispose(&self) {
            self.dispose_template();
        }
    }

    impl WidgetImpl for Search {
        fn grab_focus(&self) -> bool {
            self.search_entry.grab_focus();
            true
        }
    }
}

glib::wrapper! {
    pub(crate) struct Search(ObjectSubclass<imp::Search>)
        @extends gtk::Widget;
}

#[gtk::template_callbacks]
impl Search {
    pub(crate) fn reset(&self) {
        let imp = self.imp();
        if imp.search_entry.text().is_empty() {
            // Update recently found chats
            utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
                obj.search().await;
            }));
        } else {
            // Reset the search entry. This will also start the search
            // for getting the recently found chats.
            imp.search_entry.set_text("");
        }
    }

    /// Starts a search for `query` (the text of the search entry is replaced).
    pub(crate) fn set_query(&self, query: &str) {
        self.imp().search_entry.set_text(query);
    }

    pub(crate) fn session(&self) -> Option<model::ClientStateSession> {
        self.imp().session.upgrade()
    }

    pub(crate) fn set_session(&self, session: Option<&model::ClientStateSession>) {
        if self.session().as_ref() == session {
            return;
        }
        self.imp().session.set(session);
        self.notify("session");
    }

    fn setup_media_filter_bar(&self) {
        let imp = self.imp();
        let labels = ["All", "Photos", "Videos", "Files", "Links", "Voice", "Audio"];
        let mut group_leader: Option<gtk::ToggleButton> = None;
        for (index, label) in labels.iter().enumerate() {
            let button = gtk::ToggleButton::with_label(&gettext(*label));
            button.add_css_class("flat");
            button.add_css_class("pill");
            if index == 0 {
                button.set_active(true);
                group_leader = Some(button.clone());
            } else if let Some(leader) = group_leader.as_ref() {
                button.set_group(Some(leader));
            }
            let filter_index = index as u32;
            button.connect_toggled(clone!(#[weak(rename_to = obj)] self, move |btn| {
                if btn.is_active() {
                    obj.imp().media_filter_index.set(filter_index);
                    if obj.session().is_some() {
                        utils::spawn(clone!(#[weak] obj, async move {
                            obj.search().await;
                        }));
                    }
                }
            }));
            imp.media_filter_box.append(&button);
        }
    }

    fn clear_global_hits(&self) {
        let imp = self.imp();
        while let Some(child) = imp.global_hits_list.first_child() {
            imp.global_hits_list.remove(&child);
        }
        imp.global_hits_revealer.set_reveal_child(false);
    }

    async fn search_global_messages(&self, session: &model::ClientStateSession, query: &str) {
        let imp = self.imp();
        let seq = imp.global_seq.get().wrapping_add(1);
        imp.global_seq.set(seq);

        let Some(filter) = media_filter_for_index(imp.media_filter_index.get()) else {
            self.clear_global_hits();
            return;
        };
        let client_id = session.client_().id();
        let query = query.to_string();

        let result = tdlib::functions::search_messages(
            None,
            query,
            String::new(),
            50,
            Some(filter),
            None,
            0,
            0,
            client_id,
        )
        .await;

        if self.imp().global_seq.get() != seq {
            return;
        }

        self.clear_global_hits();

        let found = match result {
            Ok(tdlib::enums::FoundMessages::FoundMessages(found)) => found,
            Err(e) => {
                log::warn!("Error searching messages globally: {e:?}");
                return;
            }
        };
        if found.messages.is_empty() {
            return;
        }

        let icon_name = media_icon_for_index(imp.media_filter_index.get());
        let imp = self.imp();
        for td_message in found.messages.into_iter().take(50) {
            let hit_chat_id = td_message.chat_id;
            let hit_message_id = td_message.id;
            let chat_title = session
                .try_chat(hit_chat_id)
                .map(|chat| {
                    if chat.is_own_chat() {
                        gettext("Saved Messages")
                    } else {
                        chat.title()
                    }
                })
                .filter(|title| !title.trim().is_empty())
                .unwrap_or_else(|| format!("Chat {hit_chat_id}"));
            let date_text = glib::DateTime::from_unix_utc(td_message.date.into())
                .and_then(|time| time.to_local())
                .and_then(|time| time.format("%Y-%m-%d %H:%M"))
                .map(|text| text.to_string())
                .unwrap_or_default();
            let preview = global_hit_preview(&td_message.content);
            let subtitle = if date_text.is_empty() {
                preview.clone()
            } else if preview.is_empty() {
                date_text.clone()
            } else {
                format!("{preview} · {date_text}")
            };

            let row = adw::ActionRow::builder()
                .title(utils::escape(&chat_title))
                .subtitle(utils::escape(&subtitle))
                .activatable(true)
                .build();
            row.add_prefix(&gtk::Image::from_icon_name(icon_name));
            row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
            row.connect_activated(clone!(#[weak(rename_to = obj)] self, move |_| {
                if let Some(session_ui) = obj
                    .ancestor(ui::Session::static_type())
                    .and_downcast::<ui::Session>()
                {
                    session_ui.select_chat_and_message(hit_chat_id, hit_message_id);
                }
                obj.emit_by_name::<()>("close", &[]);
            }));
            imp.global_hits_list.append(&row);
        }
        imp.global_hits_revealer.set_reveal_child(true);
    }

    #[template_callback]
    async fn search(&self) {
        let imp = self.imp();
        let Some(session) = self.session() else {
            return;
        };
        let seq = imp.search_seq.get().wrapping_add(1);
        imp.search_seq.set(seq);
        let query = imp.search_entry.text().to_string();
        let list = gio::ListStore::new::<glib::Object>();
        let mut found_chat_ids: Vec<i64> = vec![];
        let mut chats_section_added = false;

        const MAX_KNOWN_CHATS: i32 = 50;

        imp.selection.set_model(Some(&list));
        list.connect_items_changed(clone!(#[weak(rename_to = obj)] self, move |list, _, _, _| {
            // A superseded search must not flip the page of the one now shown.
            if obj.imp().search_seq.get() != seq {
                return;
            }
            obj.imp().stack.set_visible_child_name(if list.n_items() > 0 {
                "results"
            } else {
                "empty"
            });
        }));

        // Show the results page prematurely, so that we don't show the empty page
        // before even starting the search.
        imp.stack.set_visible_child_name("results");

        if !query.is_empty()
            && gettext("Saved Messages")
                .to_lowercase()
                .contains(&query.to_lowercase())
        {
            let own_user_id = session.me_().id();
            if let Some(own_chat) = session.try_chat(own_user_id) {
                list.append(&Section::new(SectionType::Chats));
                chats_section_added = true;

                found_chat_ids.push(own_user_id);
                list.append(&own_chat);
            }
        }

        // Search chats locally (or get the recently found chats if the query is empty)
        let local = tdlib::functions::search_chats(query.clone(), None, 30, session.client_().id()).await;
        if imp.search_seq.get() != seq {
            return;
        }
        match local {
            Ok(tdlib::enums::Chats::Chats(mut data)) if !data.chat_ids.is_empty() => {
                // Saved Messages already opened the "Chats" section.
                if !chats_section_added {
                    list.append(&Section::new(if query.is_empty() {
                        SectionType::Recent
                    } else {
                        SectionType::Chats
                    }));
                }

                let chats: Vec<model::Chat> = data
                    .chat_ids
                    .iter()
                    .filter(|id| !found_chat_ids.contains(id))
                    .map(|id| session.chat(*id))
                    .collect();

                found_chat_ids.append(&mut data.chat_ids);
                list.extend_from_slice(&chats);
            }
            Err(e) => {
                log::warn!("Error searching chats: {:?}", e);
            }
            _ => {}
        }

        // Show the empty page if there are no results after the first part of the search
        if list.n_items() == 0 {
            imp.stack.set_visible_child_name("empty");
        }

        // If the query is empty, we can stop the search here as we just need the
        // recently found chats that the previous search call returned.
        if query.is_empty() {
            self.search_global_messages(&session, &query).await;
            return;
        }

        // Search known chats on server
        let on_server = tdlib::functions::search_chats_on_server(
            query.clone(),
            None,
            MAX_KNOWN_CHATS - found_chat_ids.len() as i32,
            session.client_().id(),
        )
        .await;
        if imp.search_seq.get() != seq {
            return;
        }
        match on_server {
            Ok(tdlib::enums::Chats::Chats(data)) if !data.chat_ids.is_empty() => {
                if found_chat_ids.is_empty() {
                    list.append(&Section::new(SectionType::Chats));
                }

                let chats: Vec<model::Chat> = data
                    .chat_ids
                    .into_iter()
                    .filter_map(|id| {
                        if found_chat_ids.contains(&id) {
                            None
                        } else {
                            found_chat_ids.push(id);
                            Some(session.chat(id))
                        }
                    })
                    .collect();

                list.extend_from_slice(&chats);
            }
            Err(e) => {
                log::warn!("Error searching chats on server: {:?}", e);
            }
            _ => {}
        }

        if found_chat_ids.len() as i32 >= MAX_KNOWN_CHATS {
            return;
        }

        // Search contacts
        let contacts = tdlib::functions::search_contacts(
            query.clone(),
            MAX_KNOWN_CHATS - found_chat_ids.len() as i32,
            session.client_().id(),
        )
        .await;
        if imp.search_seq.get() != seq {
            return;
        }
        match contacts {
            Ok(tdlib::enums::Users::Users(data)) if !data.user_ids.is_empty() => {
                if found_chat_ids.is_empty() {
                    list.append(&Section::new(SectionType::Chats));
                }

                let users: Vec<model::User> = data
                    .user_ids
                    .into_iter()
                    .filter_map(|id| {
                        // The user IDs are the same as their respective private chat IDs,
                        // so we can just check for chat IDs here.
                        if found_chat_ids.contains(&id) {
                            None
                        } else {
                            found_chat_ids.push(id);
                            Some(session.user(id))
                        }
                    })
                    .collect();

                list.extend_from_slice(&users);
            }
            Err(e) => {
                log::warn!("Error searching contacts: {:?}", e);
            }
            _ => {}
        }

        // Search public chats
        let public = tdlib::functions::search_public_chats(query.clone(), None, session.client_().id()).await;
        if imp.search_seq.get() != seq {
            return;
        }
        match public {
            Ok(tdlib::enums::Chats::Chats(data)) if !data.chat_ids.is_empty() => {
                list.append(&Section::new(SectionType::Global));

                let chats: Vec<model::Chat> = data
                    .chat_ids
                    .into_iter()
                    .filter_map(|id| {
                        if found_chat_ids.contains(&id) {
                            None
                        } else {
                            Some(session.chat(id))
                        }
                    })
                    .collect();

                list.extend_from_slice(&chats);
            }
            Err(e) => {
                log::warn!("Error searching public chats: {:?}", e);
            }
            _ => {}
        }

        self.search_global_messages(&session, &query).await;
    }

    #[template_callback]
    async fn list_activate(&self, position: u32) {
        let Some(item) = self.imp().selection.item(position) else {
            return;
        };
        let Some(session) = self.session() else {
            return;
        };
        let sidebar = utils::ancestor::<_, ui::Sidebar>(self);

        if let Some(chat) = item.downcast_ref::<model::Chat>() {
            sidebar.set_selected_chat(Some(chat));

            if let Err(e) =
                tdlib::functions::add_recently_found_chat(chat.id(), session.client_().id()).await
            {
                log::warn!("Failed to add recently found chat: {:?}", e);
            }
        } else if let Some(user) = item.downcast_ref::<model::User>() {
            // A contact without a chat yet: open (creating it if needed) the private chat.
            match session.fetch_chat(user.id()).await {
                Ok(chat) => sidebar.set_selected_chat(Some(&chat)),
                Err(e) => {
                    log::warn!("Failed to open the chat with user {}: {e:?}", user.id());
                    utils::show_toast(
                        self,
                        gettext_f("Could not open the chat: {error}", &[("error", &e.message)]),
                    );
                    return;
                }
            }

            if let Err(e) =
                tdlib::functions::add_recently_found_chat(user.id(), session.client_().id()).await
            {
                log::warn!("Failed to add recently found chat: {:?}", e);
            }
        } else {
            log::warn!("Unexpected item type: {:?}", item);
        }

        self.emit_by_name::<()>("close", &[]);
    }
}

fn media_filter_for_index(index: u32) -> Option<tdlib::enums::SearchMessagesFilter> {
    use tdlib::enums::SearchMessagesFilter::*;
    match index {
        1 => Some(Photo),
        2 => Some(Video),
        3 => Some(Document),
        4 => Some(Url),
        5 => Some(VoiceNote),
        6 => Some(Audio),
        _ => None,
    }
}

fn media_icon_for_index(index: u32) -> &'static str {
    match index {
        1 => "image-x-generic-symbolic",
        2 => "video-x-generic-symbolic",
        3 => "x-office-document-symbolic",
        4 => "insert-link-symbolic",
        5 => "audio-input-microphone-symbolic",
        6 => "audio-x-generic-symbolic",
        _ => "mail-unread-symbolic",
    }
}

fn global_hit_preview(content: &tdlib::enums::MessageContent) -> String {
    use tdlib::enums::MessageContent::*;
    let text = match content {
        MessageText(data) => data.text.text.clone(),
        MessageAnimatedEmoji(data) => data.emoji.clone(),
        MessagePhoto(data) => {
            if data.caption.text.trim().is_empty() {
                gettext("Photo")
            } else {
                data.caption.text.clone()
            }
        }
        MessageVideo(data) => {
            if !data.video.file_name.is_empty() {
                crate::utils::sanitize_file_name_for_display(&data.video.file_name)
            } else if !data.caption.text.trim().is_empty() {
                data.caption.text.clone()
            } else {
                gettext("Video")
            }
        }
        MessageDocument(data) => {
            if data.document.file_name.is_empty() {
                gettext("File")
            } else {
                crate::utils::sanitize_file_name_for_display(&data.document.file_name)
            }
        }
        MessageAudio(data) => {
            let title = data.audio.title.trim();
            let performer = data.audio.performer.trim();
            if !title.is_empty() && !performer.is_empty() {
                format!("{performer} — {title}")
            } else if !title.is_empty() {
                title.to_string()
            } else if !data.audio.file_name.is_empty() {
                crate::utils::sanitize_file_name_for_display(&data.audio.file_name)
            } else {
                gettext("Audio")
            }
        }
        MessageVoiceNote(data) => format!("{} ({}s)", gettext("Voice Note"), data.voice_note.duration),
        MessageAnimation(data) => {
            if data.caption.text.trim().is_empty() {
                "GIF".to_string()
            } else {
                data.caption.text.clone()
            }
        }
        MessageSticker(data) => format!("{} {}", gettext("Sticker"), data.sticker.emoji),
        MessagePoll(data) => data.poll.question.text.clone(),
        _ => gettext("Message"),
    };
    let first_line = text.lines().next().unwrap_or("").trim();
    first_line.chars().take(90).collect()
}
