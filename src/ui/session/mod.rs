mod call_window;
mod chat_art;
pub(crate) mod chat_actions;
mod contacts_window;
mod content;
mod preferences_window;
mod row;
mod sidebar;
pub(crate) mod stories_window;
mod switcher;

use std::cell::OnceCell;
use std::cell::RefCell;
use std::sync::OnceLock;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::gettext;
use glib::clone;
use gtk::gdk;
use gtk::glib;
use gtk::CompositeTemplate;

use crate::i18n::gettext_f;

pub(crate) use self::call_window::CallWindow;
pub(crate) use self::chat_art::ChatArt;
pub(crate) use self::chat_art::FrostBin;
pub(crate) use self::contacts_window::ContactsWindow;
pub(crate) use self::contacts_window::Row as ContactRow;
pub(crate) use self::content::can_forward_to_chat;
pub(crate) use self::content::Background;
pub(crate) use self::content::ChatActionBar;
pub(crate) use self::content::MentionCandidate;
pub(crate) use self::content::ChatHistory;
pub(crate) use self::content::ChatHistoryRow;
pub(crate) use self::content::ChatInfoWindow;
pub(crate) use self::content::Content;
pub(crate) use self::content::EventRow;
pub(crate) use self::content::ForwardWindow;
pub(crate) use self::content::MediaKind;
pub(crate) use self::content::MediaPicture;
pub(crate) use self::content::MediaViewerWindow;
pub(crate) use self::content::message_row_audio_format_duration;
pub(crate) use self::content::InlineThread;
pub(crate) use self::content::LinkPreview;
pub(crate) use self::content::MessageAlbum;
pub(crate) use self::content::QaThreadReply;
pub(crate) use self::content::MessageAudio;
pub(crate) use self::content::MessageBase;
pub(crate) use self::content::MessageBaseExt;
pub(crate) use self::content::MessageBaseImpl;
pub(crate) use self::content::draw_chamfer_surface;
pub(crate) use self::content::draw_prism_specular_rim;
pub(crate) use self::content::MessageBubble;
pub(crate) use self::content::MessageDocument;
pub(crate) use self::content::MessageDocumentStatusIndicator;
pub(crate) use self::content::MessageIndicators;
pub(crate) use self::content::MessageLabel;
pub(crate) use self::content::MessageLocation;
pub(crate) use self::content::MessagePhoto;
pub(crate) use self::content::MessagePoll;
pub(crate) use self::content::MessageReply;
pub(crate) use self::content::MessageRow;
pub(crate) use self::content::MessageSticker;
pub(crate) use self::content::MessageText;
pub(crate) use self::content::MessageVenue;
pub(crate) use self::content::MessageVideo;
pub(crate) use self::content::SendMediaWindow;
pub(crate) use self::preferences_window::show_folder_editor_dialog;
pub(crate) use self::preferences_window::PreferencesWindow;
pub(crate) use self::row::Row;
pub(crate) use self::sidebar::Avatar as SidebarAvatar;
pub(crate) use self::sidebar::ChatFolderBar as SidebarChatFolderBar;
pub(crate) use self::sidebar::ChatFolderIcon as SidebarChatFolderIcon;
pub(crate) use self::sidebar::ChatFolderRow as SidebarChatFolderRow;
pub(crate) use self::sidebar::ChatFolderSelection as SidebarChatFolderSelection;
pub(crate) use self::sidebar::ChatList as SidebarChatList;
pub(crate) use self::sidebar::MiniThumbnail as SidebarMiniThumbnail;
pub(crate) use self::sidebar::Row as SidebarRow;
pub(crate) use self::sidebar::Search as SidebarSearch;
pub(crate) use self::sidebar::SearchItemRow as SidebarSearchItemRow;
pub(crate) use self::sidebar::SearchRow as SidebarSearchRow;
pub(crate) use self::sidebar::SearchSection as SidebarSearchSection;
pub(crate) use self::sidebar::SearchSectionRow as SidebarSearchSectionRow;
pub(crate) use self::sidebar::SearchSectionType as SidebarSearchSectionType;
pub(crate) use self::sidebar::Selection as SidebarSelection;
pub(crate) use self::sidebar::Sidebar;
pub(crate) use self::switcher::Switcher;
use crate::model;
use crate::types::ChatId;
use crate::ui;
use crate::utils;

mod imp {
    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/norvitech/apsis-messenger/ui/session/mod.ui")]
    pub(crate) struct Session {
        pub(super) model: glib::WeakRef<model::ClientStateSession>,
        pub(super) settings: OnceCell<utils::ApsisSettings>,
        pub(super) call_window: RefCell<glib::WeakRef<ui::CallWindow>>,
        #[template_child]
        pub(super) call_banner_revealer: TemplateChild<gtk::Revealer>,
        #[template_child]
        pub(super) call_banner_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub(super) call_handoff_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) call_decline_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) split_view: TemplateChild<adw::NavigationSplitView>,
        #[template_child]
        pub(super) sidebar: TemplateChild<ui::Sidebar>,
        #[template_child]
        pub(super) content: TemplateChild<ui::Content>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Session {
        const NAME: &'static str = "Session";
        type Type = super::Session;
        type ParentType = adw::Bin;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();

            klass.install_action("session.show-preferences", None, move |widget, _, _| {
                let parent_window = widget.root().and_then(|r| r.downcast().ok());
                let preferences = ui::PreferencesWindow::new(parent_window.as_ref(), widget);
                preferences.connect_close_request(clone!(#[weak] widget, #[upgrade_or] glib::Propagation::Proceed, move |_| {
                    widget.imp().sidebar.refresh_proxy_badge();
                    glib::Propagation::Proceed
                }));
                preferences.present();
            });
            klass.install_action("session.show-connection-settings", None, move |widget, _, _| {
                let parent_window = widget.root().and_then(|r| r.downcast().ok());
                let preferences = ui::PreferencesWindow::new(parent_window.as_ref(), widget);
                preferences.connect_close_request(clone!(#[weak] widget, #[upgrade_or] glib::Propagation::Proceed, move |_| {
                    widget.imp().sidebar.refresh_proxy_badge();
                    glib::Propagation::Proceed
                }));
                preferences.present();
                preferences.show_connection_page();
            });
            klass.install_action(
                "session.start-voice-call",
                Some(glib::VariantTy::INT64),
                move |widget, _, param| {
                    if let Some(user_id) = param.and_then(|v| v.get::<i64>()) {
                        widget.start_p2p_call(user_id, false);
                    }
                },
            );
            klass.install_action(
                "session.start-video-call",
                Some(glib::VariantTy::INT64),
                move |widget, _, param| {
                    if let Some(user_id) = param.and_then(|v| v.get::<i64>()) {
                        widget.start_p2p_call(user_id, true);
                    }
                },
            );
            klass.install_action(
                "session.open-group-call",
                Some(glib::VariantTy::INT64),
                move |widget, _, param| {
                    if let Some(chat_id) = param.and_then(|v| v.get::<i64>()) {
                        widget.open_or_start_group_call(chat_id);
                    }
                },
            );
            klass.install_action("session.show-contacts", None, move |widget, _, _| {
                let contacts = ui::ContactsWindow::new(widget.clone());

                contacts.connect_contact_activated(clone!(#[weak] widget, move |_, user_id| {
                    widget.select_chat(user_id);
                }));

                contacts.present(Some(widget));
            });
            klass.add_binding_action(
                gdk::Key::n,
                gdk::ModifierType::CONTROL_MASK,
                "session.new-message",
            );
            klass.install_action("session.new-message", None, move |widget, _, _| {
                chat_actions::pick_contact_and_open(widget, false);
            });
            klass.install_action("session.new-secret-chat", None, move |widget, _, _| {
                chat_actions::pick_contact_and_open(widget, true);
            });
            klass.install_action("session.show-stories", None, move |widget, _, _| {
                if let Some(model) = widget.model() {
                    let parent = widget.root().and_downcast::<gtk::Window>();
                    stories_window::present_stories_viewer(parent.as_ref(), &model, None);
                }
            });
            klass.add_binding_action(
                gdk::Key::_0,
                gdk::ModifierType::CONTROL_MASK,
                "session.open-saved-messages",
            );
            klass.install_action("session.open-saved-messages", None, move |widget, _, _| {
                if let Some(model) = widget.model() {
                    let me_id = model.me_().id();
                    widget.select_chat(me_id);
                }
            });

            klass.add_binding_action(
                gdk::Key::comma,
                gdk::ModifierType::CONTROL_MASK,
                "session.show-preferences",
            );
            klass.add_binding_action(
                gdk::Key::p,
                gdk::ModifierType::CONTROL_MASK,
                "session.quick-switcher",
            );
            klass.install_action("session.quick-switcher", None, move |widget, _, _| {
                widget.show_quick_switcher();
            });
            klass.add_binding_action(
                gdk::Key::G,
                gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK,
                "session.toggle-ghost-mode",
            );
            klass.install_action("session.toggle-ghost-mode", None, move |widget, _, _| {
                widget.toggle_ghost_mode();
            });
            klass.add_binding_action(
                gdk::Key::F,
                gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK,
                "session.begin-chats-search",
            );
            klass.install_action("session.begin-chats-search", None, |widget, _, _| {
                widget.begin_chats_search();
            });

            klass.add_binding_action(
                gdk::Key::v,
                gdk::ModifierType::CONTROL_MASK,
                "session.paste",
            );
            klass.install_action("session.paste", None, move |widget, _, _| {
                widget.handle_paste_action();
            });
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for Session {
        fn properties() -> &'static [glib::ParamSpec] {
            static PROPERTIES: OnceLock<Vec<glib::ParamSpec>> = OnceLock::new();
            PROPERTIES.get_or_init(|| {
                vec![
                    glib::ParamSpecObject::builder::<model::ClientStateSession>("model")
                        .construct_only()
                        .build(),
                ]
            })
        }

        fn set_property(&self, _id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
            match pspec.name() {
                "model" => self.model.set(value.get().unwrap()),
                _ => unimplemented!(),
            }
        }

        fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            match pspec.name() {
                "model" => self.obj().model().to_value(),
                _ => unimplemented!(),
            }
        }

        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();

            let settings = utils::ApsisSettings::default();
            obj.apply_sidebar_width(utils::setting_int("sidebar-width", 320));
            if utils::has_setting_key(&settings, "sidebar-width") {
                settings.connect_changed(
                    Some("sidebar-width"),
                    clone!(#[weak] obj, move |s, _| {
                        obj.apply_sidebar_width(s.int("sidebar-width"));
                    }),
                );
            }
            let _ = self.settings.set(settings);

            // Mouse back button (button 8) navigates back to chat list in collapsed/mobile view (#290)
            let back_click = gtk::GestureClick::builder().button(8).build();
            back_click.connect_pressed(clone!(#[weak] obj, move |gesture, _, _, _| {
                let split = &obj.imp().split_view;
                if split.is_collapsed() && split.shows_content() {
                    split.set_show_content(false);
                    gesture.set_state(gtk::EventSequenceState::Claimed);
                }
            }));
            obj.add_controller(back_click);

            self.call_decline_button
                .connect_clicked(clone!(#[weak] obj, move |_| {
                    obj.discard_active_call();
                }));
            self.call_handoff_button
                .connect_clicked(clone!(#[weak] obj, move |_| {
                    obj.open_active_call_window();
                }));
            if let Some(model) = obj.model() {
                model.connect_call_changed(clone!(#[weak] obj, move |_| {
                    obj.sync_call_banner();
                }));
                obj.sync_call_banner();
            }
        }
    }

    impl WidgetImpl for Session {}
    impl BinImpl for Session {}
}

glib::wrapper! {
    pub(crate) struct Session(ObjectSubclass<imp::Session>)
        @extends adw::Bin, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl From<&model::ClientStateSession> for Session {
    fn from(model: &model::ClientStateSession) -> Self {
        glib::Object::builder().property("model", model).build()
    }
}

impl Session {
    pub(crate) fn model(&self) -> Option<model::ClientStateSession> {
        self.imp().model.upgrade()
    }

    pub(crate) fn apply_sidebar_width(&self, width: i32) {
        let clamped = width.clamp(260, 480) as f64;
        let min_w = clamped.min(280.0);
        self.imp().split_view.set_min_sidebar_width(min_w);
        self.imp().split_view.set_max_sidebar_width(clamped);
    }

    pub(crate) fn toggle_ghost_mode(&self) {
        let settings = utils::ApsisSettings::default();
        if utils::has_setting_key(&settings, "ghost-mode") {
            let next = !settings.boolean("ghost-mode");
            let _ = settings.set_boolean("ghost-mode", next);
            let msg = if next {
                gettext("Ghost Mode enabled — read receipts & typing hidden")
            } else {
                gettext("Ghost Mode disabled")
            };
            utils::show_toast(self, msg);
        }
    }

    fn sync_call_banner(&self) {
        let imp = self.imp();
        let Some(model) = self.model() else {
            imp.call_banner_revealer.set_reveal_child(false);
            return;
        };
        let Some(call) = model.active_call() else {
            imp.call_banner_revealer.set_reveal_child(false);
            return;
        };

        let peer = model
            .try_user(call.user_id)
            .map(|u| crate::strings::user_display_name(&u, true))
            .unwrap_or_else(|| format!("User #{}", call.user_id));
        let kind = if call.is_video {
            gettext("Video Call")
        } else {
            gettext("Voice Call")
        };
        let status = match call.state {
            tdlib::enums::CallState::Pending(_) => {
                if call.is_outgoing {
                    gettext("Ringing…")
                } else {
                    gettext("Incoming")
                }
            }
            tdlib::enums::CallState::ExchangingKeys => gettext("Securing keys…"),
            tdlib::enums::CallState::Ready(_) => gettext("Connected"),
            _ => String::new(),
        };

        imp.call_banner_label
            .set_label(&format!("{kind} — {peer} ({status})"));
        imp.call_handoff_button.set_visible(true);
        imp.call_banner_revealer.set_reveal_child(true);

        let existing = imp.call_window.borrow().upgrade();
        // Another call (1-on-1 or group) is running in a window: this incoming
        // one is turned away instead of taking the window over.
        let window_busy = existing
            .as_ref()
            .is_some_and(|cw| cw.is_in_use() && cw.active_call_id() != Some(call.id));
        if window_busy
            && !call.is_outgoing
            && matches!(call.state, tdlib::enums::CallState::Pending(_))
        {
            self.discard_active_call();
            return;
        }
        let already_showing = existing
            .as_ref()
            .is_some_and(|cw| cw.active_call_id() == Some(call.id));
        if !already_showing
            && existing.as_ref().map_or(true, |cw| !cw.is_in_use())
            && !call.is_outgoing
            && matches!(
                call.state,
                tdlib::enums::CallState::Pending(_)
                    | tdlib::enums::CallState::ExchangingKeys
                    | tdlib::enums::CallState::Ready(_)
            )
        {
            self.open_active_call_window();
        }
    }

    fn attach_call_window(&self, cw: &ui::CallWindow) {
        self.imp().call_window.borrow_mut().set(Some(cw));
        // Over the lock the window would show who is calling; it rings unseen and comes up
        // on unlock (the notification says a call is waiting).
        if crate::ui::app_is_locked() {
            if let Some(window) = self.root().and_downcast::<gtk::Window>().and_downcast::<ui::Window>() {
                window.hold_until_unlock(cw.upcast_ref());
                return;
            }
        }
        cw.present();
    }

    pub(crate) fn start_p2p_call(&self, user_id: i64, is_video: bool) {
        let Some(model) = self.model() else {
            return;
        };
        if let Some(existing) = self.imp().call_window.borrow().upgrade().filter(|cw| cw.is_in_use()) {
            existing.present();
            return;
        }
        let parent = self.root().and_downcast::<gtk::Window>();
        let cw = ui::CallWindow::start_outgoing(parent.as_ref(), &model, user_id, is_video);
        self.attach_call_window(&cw);
    }

    fn open_active_call_window(&self) {
        if let Some(existing) = self.imp().call_window.borrow().upgrade().filter(|cw| cw.is_in_use()) {
            existing.present();
            return;
        }
        let Some(model) = self.model() else {
            return;
        };
        let Some(call) = model.active_call() else {
            return;
        };
        let parent = self.root().and_downcast::<gtk::Window>();
        let cw = ui::CallWindow::new_p2p(parent.as_ref(), &model, &call);
        self.attach_call_window(&cw);
    }

    pub(crate) fn open_or_start_group_call(&self, chat_id: i64) {
        let Some(model) = self.model() else {
            return;
        };
        // One call at a time: a running call's window is shown instead.
        if let Some(existing) = self.imp().call_window.borrow().upgrade() {
            if existing.is_in_use() {
                existing.present();
                return;
            }
        }
        let client_id = model.client_().id();
        let fallback_title = model
            .try_chat(chat_id)
            .map(|c| c.title())
            .unwrap_or_else(|| gettext("Video Chat"));

        utils::spawn(clone!(#[weak(rename_to = obj)] self, #[weak] model, async move {
            let existing_group_call_id = match tdlib::functions::get_chat(chat_id, client_id).await {
                Ok(tdlib::enums::Chat::Chat(chat)) => chat.video_chat.group_call_id,
                Err(_) => 0,
            };

            let group_call_id = if existing_group_call_id != 0 {
                existing_group_call_id
            } else {
                match tdlib::functions::create_video_chat(
                    chat_id,
                    fallback_title.clone(),
                    0,
                    false,
                    client_id,
                )
                .await
                {
                    Ok(tdlib::enums::GroupCallId::GroupCallId(gcid)) => gcid.id,
                    Err(e) => {
                        utils::show_toast(
                            &obj,
                            gettext_f("Unable to open video chat: {error}", &[("error", &e.message)]),
                        );
                        return;
                    }
                }
            };

            let parent = obj.root().and_downcast::<gtk::Window>();
            let cw = ui::CallWindow::new_group_call(
                parent.as_ref(),
                &model,
                chat_id,
                group_call_id,
                fallback_title,
            );
            obj.attach_call_window(&cw);
        }));
    }

    fn discard_active_call(&self) {
        let Some(model) = self.model() else {
            return;
        };
        let Some(call) = model.active_call() else {
            self.imp().call_banner_revealer.set_reveal_child(false);
            return;
        };
        let client_id = model.client_().id();
        let call_id = call.id;
        let is_video = call.is_video;
        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            let _ = tdlib::functions::discard_call(call_id, false, String::new(), 0, is_video, 0, client_id).await;
            obj.imp().call_banner_revealer.set_reveal_child(false);
        }));
    }

    pub(crate) fn show_quick_switcher(&self) {
        let Some(window) = self.root().and_downcast::<gtk::Window>() else {
            return;
        };
        let Some(model) = self.model() else {
            return;
        };

        let dialog = adw::Window::builder()
            .title(gettext("Quick Jump (Ctrl+P)"))
            .modal(true)
            .transient_for(&window)
            .default_width(480)
            .default_height(420)
            .build();
        crate::theme::mark_reading_surface(&dialog);

        let tv = adw::ToolbarView::new();
        tv.add_top_bar(&adw::HeaderBar::new());

        let vbox = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(8)
            .margin_top(8)
            .margin_bottom(12)
            .margin_start(12)
            .margin_end(12)
            .build();

        let search = gtk::SearchEntry::builder()
            .placeholder_text(gettext("Jump to chat, @username, Saved Messages, or command…"))
            .hexpand(true)
            .build();
        vbox.append(&search);

        let list_box = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::Single)
            .build();
        list_box.add_css_class("boxed-list");

        let sc = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&list_box)
            .build();
        vbox.append(&sc);
        tv.set_content(Some(&vbox));
        dialog.set_content(Some(&tv));

        // Gather all local chats once
        let mut all_chats: Vec<(i64, String, String)> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let me_id = model.me_().id();
        if seen.insert(me_id) {
            all_chats.push((me_id, gettext("Saved Messages"), gettext("Personal cloud notes and bookmarks")));
        }
        for cl in [model.main_chat_list(), model.archive_chat_list()] {
            for idx in 0..cl.n_items() {
                if let Some(item) = cl.item(idx).and_downcast::<model::ChatListItem>() {
                    if let Some(chat) = item.chat() {
                        if seen.insert(chat.id()) {
                            let sub = if chat.unread_count() > 0 {
                                format!("{} unread", chat.unread_count())
                            } else {
                                match chat.chat_type() {
                                    model::ChatType::Supergroup(sg) if !sg.username().is_empty() => format!("@{}", sg.username()),
                                    model::ChatType::Private(u) if !u.username().is_empty() => format!("@{}", u.username()),
                                    _ => String::new(),
                                }
                            };
                            all_chats.push((chat.id(), chat.title(), sub));
                        }
                    }
                }
            }
        }

        let current_targets: std::rc::Rc< std::cell::RefCell<Vec<i64>> > =
            std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));

        let targets_ref = current_targets.clone();
        let populate = clone!(#[weak(rename_to = obj)] self, #[weak] dialog, #[weak] list_box, move |query: String| {
            while let Some(c) = list_box.first_child() {
                list_box.remove(&c);
            }
            targets_ref.borrow_mut().clear();

            let q = query.trim().to_ascii_lowercase();

            // Fuzzy subsequence + substring score
            let mut scored: Vec<(i32, i64, String, String)> = Vec::new();
            for (cid, title, sub) in &all_chats {
                let tl = title.to_ascii_lowercase();
                let sl = sub.to_ascii_lowercase();
                let score = if q.is_empty() {
                    Some(10)
                } else if tl.starts_with(&q) || sl.trim_start_matches('@').starts_with(q.trim_start_matches('@')) {
                    Some(100)
                } else if tl.contains(&q) || sl.contains(&q) {
                    Some(60)
                } else {
                    // Subsequence match
                    let mut chars = tl.chars();
                    if q.chars().all(|qc| chars.any(|tc| tc == qc)) {
                        Some(25)
                    } else {
                        None
                    }
                };
                if let Some(sc_val) = score {
                    scored.push((sc_val, *cid, title.clone(), sub.clone()));
                }
            }
            scored.sort_by(|a, b| b.0.cmp(&a.0));

            for (_, cid, title, sub) in scored.into_iter().take(30) {
                let row = adw::ActionRow::builder()
                    .title(utils::escape(&title))
                    .subtitle(utils::escape(&sub))
                    .activatable(true)
                    .build();
                row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
                row.connect_activated(clone!(#[weak] obj, #[weak] dialog, move |_| {
                    dialog.close();
                    obj.select_chat(cid);
                }));
                list_box.append(&row);
                targets_ref.borrow_mut().push(cid);
            }

            if let Some(first_row) = list_box.row_at_index(0) {
                list_box.select_row(Some(&first_row));
            }
        });

        populate(String::new());
        let pop_change = populate;
        search.connect_search_changed(move |entry| {
            pop_change(entry.text().to_string());
        });

        let targets_enter = current_targets;
        search.connect_activate(clone!(#[weak(rename_to = obj)] self, #[weak] dialog, #[weak] list_box, move |_| {
            let idx = list_box
                .selected_row()
                .map(|r| r.index().max(0) as usize)
                .unwrap_or(0);
            let chosen = targets_enter.borrow().get(idx).copied();
            if let Some(cid) = chosen {
                dialog.close();
                obj.select_chat(cid);
            }
        }));

        let key_ctrl = gtk::EventControllerKey::new();
        key_ctrl.connect_key_pressed(clone!(#[weak] dialog, #[weak] list_box, #[upgrade_or] glib::Propagation::Proceed, move |_, key, _, _| {
            if key == gdk::Key::Escape {
                dialog.close();
                return glib::Propagation::Stop;
            }
            if key == gdk::Key::Down {
                let cur = list_box.selected_row().map(|r| r.index()).unwrap_or(-1);
                if let Some(next_r) = list_box.row_at_index(cur + 1) {
                    list_box.select_row(Some(&next_r));
                }
                return glib::Propagation::Stop;
            }
            if key == gdk::Key::Up {
                let cur = list_box.selected_row().map(|r| r.index()).unwrap_or(0);
                if cur > 0 {
                    if let Some(prev_r) = list_box.row_at_index(cur - 1) {
                        list_box.select_row(Some(&prev_r));
                    }
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        }));
        dialog.add_controller(key_ctrl);

        dialog.present();
        search.grab_focus();
    }

    pub(crate) fn select_chat(&self, id: ChatId) {
        self.select_chat_and_message(id, 0);
    }

    /// Closes the open chat when it is `id` (it is being deleted or left).
    pub(crate) fn unselect_chat_if(&self, id: ChatId) {
        let sidebar = &self.imp().sidebar;
        if sidebar.selected_chat().is_some_and(|c| c.id() == id) {
            sidebar.set_selected_chat(Option::<model::Chat>::None);
            self.imp().split_view.set_show_content(false);
        }
    }

    pub(crate) fn select_chat_and_message(&self, id: ChatId, message_id: i64) {
        let Some(model) = self.model() else {
            return;
        };

        if let Some(chat) = model.try_chat(id) {
            self.imp().sidebar.set_selected_chat(Some(&chat));
            self.imp().split_view.set_show_content(true);
            if message_id != 0 {
                self.imp().content.jump_to_message(message_id);
            }
        } else {
            utils::spawn(clone!(#[weak(rename_to = obj)] self, #[weak] model, async move {
                match model.fetch_chat(id).await {
                    Ok(chat) => {
                        obj.imp().sidebar.set_selected_chat(Some(&chat));
                        obj.imp().split_view.set_show_content(true);
                        if message_id != 0 {
                            obj.imp().content.jump_to_message(message_id);
                        }
                    }
                    Err(e) => log::warn!("Failed to select chat {id}: {e:?}"),
                }
            }));
        }
    }

    pub(crate) fn handle_paste_action(&self) {
        self.imp().content.handle_paste_action();
    }

    /// Global search with `query` prefilled (hashtag and cashtag links).
    pub(crate) fn begin_chats_search_for(&self, query: &str) {
        let imp = self.imp();
        imp.split_view.set_show_content(false);
        imp.sidebar.begin_chats_search_for(query);
    }

    /// Inserts a bot command (or other link text) into the open chat's composer.
    pub(crate) fn insert_composer_text(&self, text: &str) {
        if self.imp().content.chat().is_some() {
            self.imp().content.insert_composer_text(text);
        }
    }

    pub(crate) fn begin_chats_search(&self) {
        let imp = self.imp();
        imp.split_view.set_show_content(false);
        imp.sidebar.begin_chats_search();
    }

    pub(crate) fn open_uri(&self, raw_uri: &str) {
        self.open_uri_from(raw_uri, false);
    }

    /// A link in a message or on a bot's button. Its text may hide where it goes, and TDLib
    /// says skip_confirmation does not hold for hidden links, so a Mini App always asks first.
    pub(crate) fn open_message_uri(&self, raw_uri: &str) {
        self.open_uri_from(raw_uri, true);
    }

    fn open_uri_from(&self, raw_uri: &str, from_message: bool) {
        let uri = raw_uri.trim().to_string();
        if uri.is_empty() {
            return;
        }

        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            obj.resolve_uri(&uri, from_message).await;
        }));
    }

    async fn resolve_uri(&self, uri: &str, from_message: bool) {
        let Some(model) = self.model() else {
            return;
        };
        let client_id = model.client_().id();
        let uri = link_without_fragment(uri);

        if let Some(mini_app) = crate::mini_apps::parse_mini_app_uri(uri) {
            let parent = self.root().and_downcast::<gtk::Window>();
            crate::mini_apps::open_mini_app_deep_link(
                parent.as_ref(),
                mini_app,
                client_id,
                from_message,
            );
            return;
        }

        if let Some(set_name) = crate::sticker_sets::parse_sticker_set_uri(uri) {
            let parent = self.root().and_downcast::<gtk::Window>();
            crate::sticker_sets::show_sticker_set_window(
                parent.as_ref(),
                client_id,
                set_name,
                clone!(#[weak(rename_to = obj)] self, move |msg| {
                    utils::show_toast(&obj, msg);
                }),
            );
            return;
        }

        if let Some(proxy_link) = crate::proxy_links::parse_chat_proxy_link(uri) {
            let parent = self.root().and_downcast::<gtk::Window>();
            crate::proxy_links::show_import_proxy_dialog(
                parent.as_ref(),
                client_id,
                proxy_link,
                clone!(#[weak(rename_to = obj)] self, move |msg| {
                    obj.imp().sidebar.refresh_proxy_badge();
                    utils::show_toast(&obj, msg);
                }),
            );
            return;
        }

        if uri.to_ascii_lowercase().starts_with("tg:") {
            match parse_tg_link(uri) {
                Some(TgLink::Resolve {
                    domain,
                    post,
                    start,
                    add,
                }) => {
                    if let Some(post) = post {
                        let https = format!("https://t.me/{domain}/{post}");
                        if self.try_open_message_link(&https, client_id).await {
                            return;
                        }
                    }
                    self.open_username(&domain, start.as_deref(), add, client_id)
                        .await;
                }
                Some(TgLink::Phone(phone)) => self.open_phone_number(&phone, client_id).await,
                Some(TgLink::Join(invite)) => {
                    let https = format!("https://t.me/+{invite}");
                    self.open_invite_link(&https, client_id).await;
                }
                Some(TgLink::PrivatePost { channel, post }) => {
                    let https = format!("https://t.me/c/{channel}/{post}");
                    if !self.try_open_message_link(&https, client_id).await {
                        if let Some(chat_id) = private_channel_chat_id(channel) {
                            self.select_chat(chat_id);
                        }
                    }
                }
                Some(TgLink::User(id)) => {
                    if tdlib::functions::create_private_chat(id, false, client_id)
                        .await
                        .is_ok()
                    {
                        self.select_chat(id);
                    } else {
                        utils::show_toast(self, gettext("User not found"));
                    }
                }
                Some(TgLink::MsgUrl(inner)) => {
                    // One level only: a msg_url inside a msg_url is copied, not opened.
                    if utils::is_telegram_uri(&inner)
                        && !matches!(parse_tg_link(&inner), Some(TgLink::MsgUrl(_)))
                    {
                        Box::pin(self.resolve_uri(&inner, from_message)).await;
                    } else {
                        // The text comes from a link anyone can send: show it and ask
                        // before it replaces what is on the clipboard.
                        let preview: String = inner.chars().take(300).collect();
                        let confirmed = self
                            .confirm(
                                &gettext("Copy this text?"),
                                &gettext_f(
                                    "A link asks to copy this text to the clipboard:\n\n{text}",
                                    &[("text", &preview)],
                                ),
                                &gettext("_Copy"),
                            )
                            .await;
                        if confirmed {
                            self.clipboard().set_text(&inner);
                            utils::show_toast(self, gettext("Link copied to clipboard"));
                        }
                    }
                }
                Some(TgLink::Unsupported) => {
                    utils::show_toast(self, gettext("Unsupported Telegram link"));
                }
                None => utils::show_toast(self, gettext("Invalid Telegram link")),
            }
            return;
        }

        // Handle https://t.me/..., telegram.me/..., telegram.dog/...
        if !utils::is_telegram_uri(uri) {
            utils::show_toast(self, gettext("Unsupported Telegram link"));
            return;
        }
        let Some(after_scheme) = uri
            .split_once("://")
            .map(|(_, r)| r)
        else {
            return;
        };
        let Some((_, path_and_query)) = after_scheme.split_once('/') else {
            return;
        };
        let path = path_and_query
            .split('#')
            .next()
            .unwrap_or("")
            .split('?')
            .next()
            .unwrap_or("")
            .trim_matches('/');

        if path.is_empty() {
            utils::show_toast(self, gettext("Invalid Telegram link"));
            return;
        }

        if let Some(phone) = path.strip_prefix('+').and_then(phone_digits) {
            self.open_phone_number(phone, client_id).await;
            return;
        }
        if path.starts_with('+') || path.starts_with("joinchat/") {
            self.open_invite_link(uri, client_id).await;
            return;
        }

        let normalized_path = path.strip_prefix("s/").unwrap_or(path);
        if let Some(rest) = normalized_path.strip_prefix("c/") {
            if self.try_open_message_link(uri, client_id).await {
                return;
            }
            if let Some(chat_id) = rest
                .split('/')
                .next()
                .and_then(|s| s.parse::<i64>().ok())
                .and_then(private_channel_chat_id)
            {
                self.select_chat(chat_id);
                return;
            }
            utils::show_toast(self, gettext("Unable to open private channel link"));
            return;
        }

        let mut parts = normalized_path.split('/').filter(|s| !s.is_empty());
        let Some(first) = parts.next() else {
            return;
        };
        let reserved = [
            "share",
            "addtheme",
            "proxy",
            "socks",
            "bg",
            "setlanguage",
            "iv",
        ];
        if reserved.contains(&first.to_ascii_lowercase().as_str()) {
            utils::show_toast(self, gettext("Unsupported Telegram link"));
            return;
        }

        if parts.next().is_some() && self.try_open_message_link(uri, client_id).await {
            return;
        }

        let query = path_and_query
            .split_once('?')
            .map_or("", |(_, query)| query);
        let (start, add) = bot_start(&parse_query_params(query));
        self.open_username(
            first.trim_start_matches('@'),
            start.as_deref(),
            add,
            client_id,
        )
        .await;
    }

    /// Opens @username. A bot link's start payload then waits for the user's word.
    async fn open_username(
        &self,
        username: &str,
        start: Option<&str>,
        add: Option<BotAdd>,
        client_id: i32,
    ) {
        let Some(chat) = self.open_public_username(username, client_id).await else {
            return;
        };
        if start.is_none() && add.is_none() {
            return;
        }
        let Some(bot) = self.bot_user(&chat, client_id).await else {
            return;
        };
        match (add, start) {
            (Some(add), _) => self.offer_bot_add(&bot, username, add, client_id).await,
            (None, Some(start)) => {
                self.offer_bot_start(chat.id, &bot, username, start, client_id)
                    .await
            }
            (None, None) => {}
        }
    }

    /// A yes/no question; true when the user confirms.
    async fn confirm(&self, heading: &str, body: &str, confirm_label: &str) -> bool {
        let Some(window) = self.root().and_downcast::<gtk::Window>() else {
            return false;
        };
        let dialog = adw::MessageDialog::builder()
            .transient_for(&window)
            .heading(heading)
            .body(body)
            .build();
        dialog.add_responses(&[("cancel", &gettext("_Cancel")), ("confirm", confirm_label)]);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        dialog.set_response_appearance("confirm", adw::ResponseAppearance::Suggested);
        dialog.choose_future().await == "confirm" && !crate::ui::app_is_locked()
    }

    /// Groups (or channels) in the main chat list where the user may add bots.
    async fn bot_add_candidates(&self, channel: bool, client_id: i32) -> Vec<(i64, String)> {
        let Ok(tdlib::enums::Chats::Chats(chats)) =
            tdlib::functions::get_chats(Some(tdlib::enums::ChatList::Main), 300, client_id).await
        else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for chat_id in chats.chat_ids {
            let Ok(tdlib::enums::Chat::Chat(chat)) =
                tdlib::functions::get_chat(chat_id, client_id).await
            else {
                continue;
            };
            let status = match &chat.r#type {
                tdlib::enums::ChatType::BasicGroup(bg) if !channel => {
                    match tdlib::functions::get_basic_group(bg.basic_group_id, client_id).await {
                        Ok(tdlib::enums::BasicGroup::BasicGroup(group)) if group.is_active => {
                            group.status
                        }
                        _ => continue,
                    }
                }
                tdlib::enums::ChatType::Supergroup(sg) if sg.is_channel == channel => {
                    match tdlib::functions::get_supergroup(sg.supergroup_id, client_id).await {
                        Ok(tdlib::enums::Supergroup::Supergroup(group)) => group.status,
                        _ => continue,
                    }
                }
                _ => continue,
            };
            if can_add_bots(&status, chat.permissions.can_invite_users, channel) {
                out.push((chat.id, chat.title.clone()));
            }
        }
        out
    }

    /// TDLib's internalLinkTypeBotStartInGroup / internalLinkTypeBotAddToChannel: the user
    /// picks a group or channel where they may add bots, confirms, and the bot is added.
    async fn offer_bot_add(
        &self,
        bot: &tdlib::types::User,
        username: &str,
        add: BotAdd,
        client_id: i32,
    ) {
        let Some(window) = self.root().and_downcast::<gtk::Window>() else {
            return;
        };
        let candidates = self.bot_add_candidates(add.channel, client_id).await;
        if candidates.is_empty() {
            utils::show_toast(
                self,
                if add.channel {
                    gettext("You have no channel where you can add a bot")
                } else {
                    gettext("You have no group where you can add a bot")
                },
            );
            return;
        }
        let heading = if add.channel {
            gettext_f("Add @{bot} to a channel?", &[("bot", username)])
        } else {
            gettext_f("Add @{bot} to a group?", &[("bot", username)])
        };
        // The rights the link asks for, shown in full before anything is granted.
        let requested = match (&add.admin, add.channel) {
            (Some(names), _) => Some(parse_admin_rights(names)),
            (None, true) => Some(tdlib::types::ChatAdministratorRights {
                can_manage_chat: true,
                ..Default::default()
            }),
            (None, false) => None,
        };
        let rights_list = requested
            .as_ref()
            .map(|r| describe_admin_rights(r).join("\n"))
            .unwrap_or_default();
        let body = match (&requested, add.channel) {
            (Some(_), true) => gettext_f(
                "Choose the channel. The bot becomes an administrator with these rights:\n{rights}\nRights it already has are kept.",
                &[("rights", &rights_list)],
            ),
            (Some(_), false) => gettext_f(
                "Choose the group. The bot can read the messages it is allowed to see there, and becomes an administrator with these rights:\n{rights}\nRights it already has are kept.",
                &[("rights", &rights_list)],
            ),
            (None, _) => gettext("Choose the group. The bot can read the messages it is allowed to see there."),
        };
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::Single)
            .css_classes(["boxed-list"])
            .build();
        for (_, title) in &candidates {
            list.append(&adw::ActionRow::builder().title(utils::escape(title)).build());
        }
        if let Some(first) = list.row_at_index(0) {
            list.select_row(Some(&first));
        }
        let scrolled = gtk::ScrolledWindow::builder()
            .min_content_height(120)
            .max_content_height(280)
            .propagate_natural_height(true)
            .child(&list)
            .build();
        let dialog = adw::MessageDialog::builder()
            .transient_for(&window)
            .heading(heading)
            .body(body)
            .extra_child(&scrolled)
            .build();
        dialog.add_responses(&[
            ("cancel", &gettext("_Cancel")),
            (
                "add",
                &if requested.is_some() {
                    gettext("_Add Bot as Administrator")
                } else {
                    gettext("_Add Bot")
                },
            ),
        ]);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        dialog.set_response_appearance("add", adw::ResponseAppearance::Suggested);
        if dialog.choose_future().await != "add" {
            return;
        }
        let Some((chat_id, _)) = list
            .selected_row()
            .and_then(|row| candidates.get(row.index().max(0) as usize))
        else {
            return;
        };
        let chat_id = *chat_id;
        // Exactly the rights that were shown in the dialog.
        let rights = requested;
        let result: Result<(), String> = async {
            if add.channel {
                let rights = rights.unwrap_or(tdlib::types::ChatAdministratorRights {
                    can_manage_chat: true,
                    ..Default::default()
                });
                promote_bot(chat_id, bot.id, rights, client_id).await
            } else {
                match add.parameter.as_deref() {
                    Some(parameter) => {
                        tdlib::functions::send_bot_start_message(
                            bot.id,
                            chat_id,
                            parameter.to_string(),
                            client_id,
                        )
                        .await
                        .map(|_| ())
                        .map_err(|e| e.message)?;
                    }
                    None => {
                        let tdlib::enums::FailedToAddMembers::FailedToAddMembers(failed) =
                            tdlib::functions::add_chat_member(chat_id, bot.id, 0, client_id)
                                .await
                                .map_err(|e| e.message)?;
                        if !failed.failed_to_add_members.is_empty() {
                            return Err(gettext("The bot could not be added to this group"));
                        }
                    }
                }
                match rights {
                    Some(rights) => promote_bot(chat_id, bot.id, rights, client_id).await,
                    None => Ok(()),
                }
            }
        }
        .await;
        match result {
            Ok(()) => {
                self.select_chat(chat_id);
                utils::show_toast(
                    self,
                    gettext_f("@{bot} was added", &[("bot", username)]),
                );
            }
            Err(error) => {
                log::warn!("Adding a bot from a link failed: {error}");
                utils::show_toast(
                    self,
                    gettext_f("Could not add the bot: {error}", &[("error", &error)]),
                );
            }
        }
    }

    async fn bot_user(
        &self,
        chat: &tdlib::types::Chat,
        client_id: i32,
    ) -> Option<tdlib::types::User> {
        let tdlib::enums::ChatType::Private(private) = &chat.r#type else {
            return None;
        };
        match tdlib::functions::get_user(private.user_id, client_id).await {
            Ok(tdlib::enums::User::User(user))
                if matches!(user.r#type, tdlib::enums::UserType::Bot(_)) =>
            {
                Some(user)
            }
            _ => None,
        }
    }

    async fn try_open_message_link(&self, url: &str, client_id: i32) -> bool {
        if let Ok(tdlib::enums::MessageLinkInfo::MessageLinkInfo(info)) =
            tdlib::functions::get_message_link_info(url.to_string(), client_id).await
        {
            if info.chat_id != 0 {
                let target_msg_id = info.message.map(|m| m.id).unwrap_or(0);
                self.select_chat_and_message(info.chat_id, target_msg_id);
                return true;
            }
        }
        false
    }

    async fn open_public_username(
        &self,
        username: &str,
        client_id: i32,
    ) -> Option<tdlib::types::Chat> {
        if username.is_empty() {
            return None;
        }
        match tdlib::functions::search_public_chat(username.to_string(), client_id).await {
            Ok(tdlib::enums::Chat::Chat(chat)) => {
                self.select_chat(chat.id);
                Some(chat)
            }
            Err(e) => {
                log::warn!("Failed to resolve public chat @{username}: {e:?}");
                utils::show_toast(
                    self,
                    gettext_f("Chat @{username} not found", &[("username", username)]),
                );
                None
            }
        }
    }

    /// TDLib's internalLinkTypeBotStart: the bot's chat is open, and /start with the link's
    /// payload goes out only once the user says so (TDLib's START button; a dialog here).
    async fn offer_bot_start(
        &self,
        chat_id: i64,
        bot: &tdlib::types::User,
        username: &str,
        parameter: &str,
        client_id: i32,
    ) {
        let Some(window) = self.root().and_downcast::<gtk::Window>() else {
            return;
        };
        let dialog = adw::MessageDialog::builder()
            .transient_for(&window)
            .heading(gettext_f("Start @{bot}?", &[("bot", username)]))
            .body(gettext(
                "The link starts the bot with a code of its own, which the bot receives with /start.",
            ))
            .build();
        dialog.add_responses(&[
            ("cancel", &gettext("_Cancel")),
            ("start", &gettext("_Start")),
        ]);
        dialog.set_close_response("cancel");
        dialog.set_response_appearance("start", adw::ResponseAppearance::Suggested);
        if dialog.choose_future().await != "start" {
            return;
        }
        if let Err(e) = tdlib::functions::send_bot_start_message(
            bot.id,
            chat_id,
            parameter.to_string(),
            client_id,
        )
        .await
        {
            log::warn!("sendBotStartMessage failed: {}", e.message);
            utils::show_toast(
                self,
                gettext_f("Could not start the bot: {error}", &[("error", &e.message)]),
            );
        }
    }

    /// `resolve?phone=`: the account with that number, if its owner lets others find it.
    async fn open_phone_number(&self, phone: &str, client_id: i32) {
        match tdlib::functions::search_user_by_phone_number(phone.to_string(), false, client_id)
            .await
        {
            Ok(tdlib::enums::User::User(user)) => {
                let _ = tdlib::functions::create_private_chat(user.id, false, client_id).await;
                self.select_chat(user.id);
            }
            Err(e) => {
                // The number stays out of the log.
                log::warn!("searchUserByPhoneNumber failed: {}", e.message);
                utils::show_toast(self, gettext("No Telegram account has this phone number"));
            }
        }
    }

    async fn open_invite_link(&self, invite_link: &str, client_id: i32) {
        match tdlib::functions::check_chat_invite_link(invite_link.to_string(), client_id).await {
            Ok(tdlib::enums::ChatInviteLinkInfo::ChatInviteLinkInfo(info)) => {
                if info.chat_id != 0 {
                    self.select_chat(info.chat_id);
                    return;
                }

                let Some(window) = self.root().and_downcast::<gtk::Window>() else {
                    return;
                };

                let heading = gettext_f("Join “{title}”?", &[("title", &info.title)]);
                let body = if info.description.trim().is_empty() {
                    gettext_f(
                        "{count} members",
                        &[("count", &info.member_count.to_string())],
                    )
                } else {
                    format!(
                        "{}\n\n{}",
                        info.description.trim(),
                        gettext_f(
                            "{count} members",
                            &[("count", &info.member_count.to_string())],
                        )
                    )
                };

                let dialog = adw::MessageDialog::builder()
                    .transient_for(&window)
                    .heading(heading)
                    .body(body)
                    .build();
                dialog.add_responses(&[
                    ("cancel", &gettext("_Cancel")),
                    ("join", &gettext("_Join")),
                ]);
                // The dialog can appear while the user is typing: Enter must not join.
                dialog.set_default_response(Some("cancel"));
                dialog.set_close_response("cancel");
                dialog.set_response_appearance("join", adw::ResponseAppearance::Suggested);

                if dialog.choose_future().await == "join" {
                    match tdlib::functions::join_chat_by_invite_link(
                        invite_link.to_string(),
                        client_id,
                    )
                    .await
                    {
                        Ok(tdlib::enums::ChatJoinResult::Success(joined)) => {
                            self.select_chat(joined.chat_id);
                        }
                        Ok(tdlib::enums::ChatJoinResult::RequestSent) => {
                            utils::show_toast(self, gettext("Join request sent"));
                        }
                        Err(e) if e.message == "INVITE_REQUEST_SENT" => {
                            utils::show_toast(self, gettext("Join request sent"));
                        }
                        Ok(result) => {
                            log::warn!("Invite link join not completed: {result:?}");
                            utils::show_toast(self, gettext("Could not join this chat"));
                        }
                        Err(e) => {
                            log::warn!("Failed to join by invite link: {e:?}");
                            utils::show_toast(
                                self,
                                gettext_f(
                                    "Failed to join chat: {error}",
                                    &[("error", &e.message)],
                                ),
                            );
                        }
                    }
                }
            }
            Err(e) => {
                log::warn!("Invalid invite link {invite_link}: {e:?}");
                utils::show_toast(
                    self,
                    gettext_f("Invalid invite link: {error}", &[("error", &e.message)]),
                );
            }
        }
    }
}

/// What a `tg:` link asks for, before anything is looked up.
#[derive(Debug, PartialEq, Eq)]
enum TgLink {
    /// `resolve?domain=`, with a post, or a bot's `start=` payload, when the link has one.
    Resolve {
        domain: String,
        post: Option<String>,
        start: Option<String>,
        /// `startgroup=` or `startchannel=`: add the bot to a chat.
        add: Option<BotAdd>,
    },
    /// `resolve?phone=`, digits only.
    Phone(String),
    /// `join?invite=`
    Join(String),
    /// `privatepost?channel=&post=`
    PrivatePost { channel: i64, post: String },
    /// `user?id=`
    User(i64),
    /// `msg_url?url=`
    MsgUrl(String),
    /// A kind of link this client does not open yet.
    Unsupported,
}

/// Parses a link that starts with `tg:`. `None` when a link of a known kind lacks what
/// it needs, so the caller can say the link is invalid rather than do nothing.
fn parse_tg_link(uri: &str) -> Option<TgLink> {
    let uri = link_without_fragment(uri);
    let scheme_len = if uri.get(..5)?.eq_ignore_ascii_case("tg://") {
        5
    } else {
        3
    };
    let rest = uri[scheme_len..].trim_start_matches('/');
    let (action, query) = rest.split_once('?').unwrap_or((rest, ""));
    let params = parse_query_params(query);
    let param = |name: &str| {
        params
            .get(name)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
    };
    let positive_id = |name: &str| param(name)?.parse::<i64>().ok().filter(|id| *id > 0);

    let link = match action.trim_end_matches('/').to_ascii_lowercase().as_str() {
        "resolve" => match param("domain") {
            Some(domain) => {
                let (start, add) = bot_start(&params);
                TgLink::Resolve {
                    domain: Some(domain.trim_start_matches('@'))
                        .filter(|domain| !domain.is_empty())?
                        .to_string(),
                    post: param("post").map(str::to_string),
                    start,
                    add,
                }
            }
            None => TgLink::Phone(phone_digits(param("phone")?)?.to_string()),
        },
        "join" => TgLink::Join(param("invite")?.to_string()),
        "privatepost" => TgLink::PrivatePost {
            channel: positive_id("channel").filter(|id| private_channel_chat_id(*id).is_some())?,
            post: param("post").unwrap_or("1").to_string(),
        },
        "user" => TgLink::User(positive_id("id")?),
        "msg_url" => TgLink::MsgUrl(param("url")?.to_string()),
        _ => TgLink::Unsupported,
    };
    Some(link)
}

/// A bot link that asks to add the bot to a group or channel.
#[derive(Debug, Clone, PartialEq, Eq)]
struct BotAdd {
    /// `startchannel=` (the bot becomes an administrator) rather than `startgroup=`.
    channel: bool,
    /// The link's start payload, sent with /start once the bot joined a group.
    parameter: Option<String>,
    /// `admin=`: the rights the bot asks for, as `+`/`,`-separated names.
    admin: Option<String>,
}

/// The start payload and the add-to-chat request of a bot link's query.
fn bot_start(params: &std::collections::HashMap<String, String>) -> (Option<String>, Option<BotAdd>) {
    let non_empty = |value: &String| Some(value.trim().to_string()).filter(|v| !v.is_empty());
    let start = params.get("start").and_then(non_empty);
    let admin = params.get("admin").and_then(non_empty);
    let add = if let Some(value) = params.get("startchannel") {
        Some(BotAdd { channel: true, parameter: non_empty(value), admin })
    } else {
        params
            .get("startgroup")
            .map(|value| BotAdd { channel: false, parameter: non_empty(value), admin })
    };
    (start, add)
}

/// Administrator rights named in a link's `admin=` parameter; unknown names are ignored.
fn parse_admin_rights(names: &str) -> tdlib::types::ChatAdministratorRights {
    let mut rights = tdlib::types::ChatAdministratorRights::default();
    for name in names.split(['+', ',', ' ']).map(str::trim) {
        match name {
            "manage_chat" => rights.can_manage_chat = true,
            "change_info" => rights.can_change_info = true,
            "post_messages" => rights.can_post_messages = true,
            "edit_messages" => rights.can_edit_messages = true,
            "delete_messages" => rights.can_delete_messages = true,
            "invite_users" => rights.can_invite_users = true,
            "restrict_members" => rights.can_restrict_members = true,
            "pin_messages" => rights.can_pin_messages = true,
            "manage_topics" => rights.can_manage_topics = true,
            "promote_members" => rights.can_promote_members = true,
            "manage_video_chats" => rights.can_manage_video_chats = true,
            "post_stories" => rights.can_post_stories = true,
            "edit_stories" => rights.can_edit_stories = true,
            "delete_stories" => rights.can_delete_stories = true,
            "anonymous" => rights.is_anonymous = true,
            _ => {}
        }
    }
    // Any privilege implies the basic one.
    rights.can_manage_chat = true;
    rights
}

/// Human-readable names of the rights that are set, for the confirmation dialog.
fn describe_admin_rights(rights: &tdlib::types::ChatAdministratorRights) -> Vec<String> {
    let all = [
        (rights.can_manage_chat, gettext("Manage the chat")),
        (rights.can_change_info, gettext("Change chat info")),
        (rights.can_post_messages, gettext("Post messages")),
        (rights.can_edit_messages, gettext("Edit messages of others")),
        (rights.can_delete_messages, gettext("Delete messages")),
        (rights.can_invite_users, gettext("Invite users")),
        (rights.can_restrict_members, gettext("Restrict and ban members")),
        (rights.can_pin_messages, gettext("Pin messages")),
        (rights.can_manage_topics, gettext("Manage topics")),
        (rights.can_promote_members, gettext("Add new administrators")),
        (rights.can_manage_video_chats, gettext("Manage video chats")),
        (rights.can_post_stories, gettext("Post stories")),
        (rights.can_edit_stories, gettext("Edit stories of others")),
        (rights.can_delete_stories, gettext("Delete stories")),
        (rights.can_manage_direct_messages, gettext("Manage direct messages")),
        (rights.can_manage_tags, gettext("Manage tags")),
        (rights.can_send_welcome_messages, gettext("Send welcome messages")),
        (rights.is_anonymous, gettext("Remain anonymous")),
    ];
    all.into_iter().filter(|(set, _)| *set).map(|(_, name)| name).collect()
}

/// The union of two sets of administrator rights: nothing already granted is removed.
fn merge_admin_rights(
    existing: &tdlib::types::ChatAdministratorRights,
    requested: &tdlib::types::ChatAdministratorRights,
) -> tdlib::types::ChatAdministratorRights {
    let (a, b) = (existing, requested);
    tdlib::types::ChatAdministratorRights {
        can_manage_chat: a.can_manage_chat || b.can_manage_chat,
        can_change_info: a.can_change_info || b.can_change_info,
        can_post_messages: a.can_post_messages || b.can_post_messages,
        can_edit_messages: a.can_edit_messages || b.can_edit_messages,
        can_delete_messages: a.can_delete_messages || b.can_delete_messages,
        can_invite_users: a.can_invite_users || b.can_invite_users,
        can_restrict_members: a.can_restrict_members || b.can_restrict_members,
        can_pin_messages: a.can_pin_messages || b.can_pin_messages,
        can_manage_topics: a.can_manage_topics || b.can_manage_topics,
        can_promote_members: a.can_promote_members || b.can_promote_members,
        can_manage_video_chats: a.can_manage_video_chats || b.can_manage_video_chats,
        can_post_stories: a.can_post_stories || b.can_post_stories,
        can_edit_stories: a.can_edit_stories || b.can_edit_stories,
        can_delete_stories: a.can_delete_stories || b.can_delete_stories,
        can_manage_direct_messages: a.can_manage_direct_messages || b.can_manage_direct_messages,
        can_manage_tags: a.can_manage_tags || b.can_manage_tags,
        can_send_welcome_messages: a.can_send_welcome_messages || b.can_send_welcome_messages,
        is_anonymous: a.is_anonymous || b.is_anonymous,
    }
}

/// Whether the user may add a bot to a chat with this membership status.
fn can_add_bots(
    status: &tdlib::enums::ChatMemberStatus,
    members_can_invite: bool,
    channel: bool,
) -> bool {
    use tdlib::enums::ChatMemberStatus::*;
    match status {
        Creator(_) => true,
        Administrator(admin) if channel => admin.rights.can_promote_members,
        Administrator(admin) => admin.rights.can_invite_users || admin.rights.can_promote_members,
        Member(_) if !channel => members_can_invite,
        Restricted(r) if !channel => r.is_member && r.permissions.can_invite_users,
        _ => false,
    }
}

async fn promote_bot(
    chat_id: i64,
    bot_id: i64,
    rights: tdlib::types::ChatAdministratorRights,
    client_id: i32,
) -> Result<(), String> {
    let member = || tdlib::enums::MessageSender::User(tdlib::types::MessageSenderUser { user_id: bot_id });
    // Keep whatever the bot already has: the new rights are added to the
    // current ones, never swapped in. A bot that is not a member yet has none.
    let rights = match tdlib::functions::get_chat_member(chat_id, member(), client_id).await {
        Ok(tdlib::enums::ChatMember::ChatMember(info)) => match info.status {
            tdlib::enums::ChatMemberStatus::Administrator(admin) => {
                if !admin.can_be_edited {
                    return Err(gettext("You cannot change this bot's administrator rights"));
                }
                merge_admin_rights(&admin.rights, &rights)
            }
            tdlib::enums::ChatMemberStatus::Creator(_) => {
                return Err(gettext("You cannot change this bot's administrator rights"));
            }
            _ => rights,
        },
        // Telegram answers "not a participant" for a bot that is not in the chat yet, so it
        // has no rights to keep. Any other failure leaves its rights unknown: adding them
        // now could drop rights it already has.
        Err(e) if e.code == 400 && e.message.contains("PARTICIPANT") => rights,
        Err(e) => {
            log::warn!("Could not read a bot's current rights: {}", e.message);
            return Err(gettext("Could not check the bot's current rights. Try again."));
        }
    };
    tdlib::functions::set_chat_member_status(
        chat_id,
        member(),
        tdlib::enums::ChatMemberStatus::Administrator(tdlib::types::ChatMemberStatusAdministrator {
            can_be_edited: true,
            rights,
        }),
        client_id,
    )
    .await
    .map_err(|e| e.message)
}

/// A phone number in a link, `+` optional, digits only.
fn phone_digits(value: &str) -> Option<&str> {
    let digits = value.trim_start_matches('+');
    (!digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())).then_some(digits)
}

/// The chat id of the private channel a link's channel id names, if it can be one.
fn private_channel_chat_id(channel: i64) -> Option<i64> {
    (1..1_000_000_000_000)
        .contains(&channel)
        .then(|| -1_000_000_000_000 - channel)
}

fn link_without_fragment(uri: &str) -> &str {
    uri.split_once('#').map_or(uri, |(link, _)| link)
}

fn parse_query_params(query: &str) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        map.insert(percent_decode(k).to_ascii_lowercase(), percent_decode(v));
    }
    map
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        bot_start, link_without_fragment, parse_query_params, parse_tg_link, phone_digits,
        private_channel_chat_id, BotAdd, TgLink,
    };

    #[test]
    fn merging_admin_rights_never_removes_any() {
        let existing = tdlib::types::ChatAdministratorRights {
            can_post_messages: true,
            can_delete_messages: true,
            can_manage_chat: true,
            ..Default::default()
        };
        let requested = super::parse_admin_rights("post_messages");
        let merged = super::merge_admin_rights(&existing, &requested);
        assert!(merged.can_delete_messages && merged.can_post_messages && merged.can_manage_chat);
        let none = super::merge_admin_rights(&existing, &Default::default());
        assert_eq!(none, existing);
        let more = super::merge_admin_rights(&existing, &super::parse_admin_rights("pin_messages"));
        assert!(more.can_pin_messages && more.can_delete_messages);
    }

    #[test]
    fn requested_admin_rights_are_described() {
        let rights = super::parse_admin_rights("delete_messages+promote_members");
        let names = super::describe_admin_rights(&rights);
        assert_eq!(names.len(), 3, "delete, promote and the implied manage-chat right: {names:?}");
        assert!(super::describe_admin_rights(&Default::default()).is_empty());
    }

    #[test]
    fn admin_rights_and_eligibility() {
        let rights = super::parse_admin_rights("post_messages+edit_messages,bogus");
        assert!(rights.can_post_messages && rights.can_edit_messages && rights.can_manage_chat);
        assert!(!rights.can_delete_messages);

        use tdlib::enums::ChatMemberStatus as S;
        let creator = S::Creator(Default::default());
        assert!(super::can_add_bots(&creator, false, true));
        assert!(super::can_add_bots(&S::Member(Default::default()), true, false));
        assert!(!super::can_add_bots(&S::Member(Default::default()), true, true));
        assert!(!super::can_add_bots(&S::Left, true, false));
        let mut admin = tdlib::types::ChatMemberStatusAdministrator::default();
        admin.rights.can_invite_users = true;
        assert!(super::can_add_bots(&S::Administrator(admin.clone()), false, false));
        assert!(!super::can_add_bots(&S::Administrator(admin), false, true));
    }

    fn resolve(domain: &str, start: Option<&str>, add: Option<BotAdd>) -> Option<TgLink> {
        Some(TgLink::Resolve {
            domain: domain.to_string(),
            post: None,
            start: start.map(str::to_string),
            add,
        })
    }

    #[test]
    fn keeps_plus_in_link_values() {
        // `+` is not a space in a link, as in Telegram Desktop (QUrl::fromPercentEncoding).
        let invite = Some(TgLink::MsgUrl("https://t.me/+AbC_d-1".to_string()));
        assert_eq!(
            parse_tg_link("tg://msg_url?url=https://t.me/+AbC_d-1"),
            invite
        );
        assert_eq!(
            parse_tg_link("tg://msg_url?url=https%3A%2F%2Ft.me%2F%2BAbC_d-1"),
            invite
        );
    }

    #[test]
    fn drops_the_fragment() {
        assert_eq!(
            parse_tg_link("tg://resolve?domain=norvi#section"),
            resolve("norvi", None, None)
        );
        assert_eq!(
            link_without_fragment("https://t.me/norvi#section"),
            "https://t.me/norvi"
        );
        assert_eq!(
            link_without_fragment("https://t.me/norvi"),
            "https://t.me/norvi"
        );
    }

    #[test]
    fn parses_phone_and_bot_payloads() {
        assert_eq!(
            parse_tg_link("tg://resolve?phone=+15551234567"),
            Some(TgLink::Phone("15551234567".to_string()))
        );
        assert_eq!(
            parse_tg_link("TG://Resolve?domain=@Qa_Bot&start=ref-42"),
            resolve("Qa_Bot", Some("ref-42"), None)
        );
        assert_eq!(
            parse_tg_link("tg:resolve?domain=qa_bot&startgroup=x"),
            resolve(
                "qa_bot",
                None,
                Some(BotAdd { channel: false, parameter: Some("x".to_string()), admin: None })
            )
        );
        assert_eq!(
            parse_tg_link("tg://privatepost?channel=123&post=7"),
            Some(TgLink::PrivatePost {
                channel: 123,
                post: "7".to_string()
            })
        );
        assert_eq!(parse_tg_link("tg://user?id=42"), Some(TgLink::User(42)));
        assert_eq!(
            parse_tg_link("tg://join?invite=AbC"),
            Some(TgLink::Join("AbC".to_string()))
        );
        // Parameter names are not case-sensitive, as in Telegram Desktop.
        assert_eq!(
            parse_tg_link("tg://resolve?Domain=norvi&START=x"),
            resolve("norvi", Some("x"), None)
        );
    }

    #[test]
    fn https_links_carry_phone_and_bot_payloads() {
        // t.me/+<digits> is a phone number, anything else after + an invite.
        assert_eq!(phone_digits("15551234567"), Some("15551234567"));
        assert_eq!(phone_digits("+1"), Some("1"));
        for not_phone in ["", "+", "AbC_d-1", "12a"] {
            assert_eq!(phone_digits(not_phone), None, "{not_phone}");
        }
        assert_eq!(
            bot_start(&parse_query_params("start=ref-42&x=1")),
            (Some("ref-42".to_string()), None)
        );
        assert_eq!(
            bot_start(&parse_query_params("startchannel&admin=post_messages+edit_messages")),
            (
                None,
                Some(BotAdd {
                    channel: true,
                    parameter: None,
                    admin: Some("post_messages+edit_messages".to_string())
                })
            )
        );
        assert_eq!(bot_start(&parse_query_params("start=%20")), (None, None));
    }

    #[test]
    fn private_channel_ids_stay_in_range() {
        assert_eq!(private_channel_chat_id(1), Some(-1_000_000_000_001));
        assert_eq!(
            private_channel_chat_id(999_999_999_999),
            Some(-1_999_999_999_999)
        );
        for bad in [0, -5, 1_000_000_000_000, i64::MAX] {
            assert_eq!(private_channel_chat_id(bad), None, "{bad}");
        }
    }

    #[test]
    fn malformed_and_unknown_links_are_told_apart() {
        for bad in [
            "tg://resolve",
            "tg://resolve?domain=@",
            "tg://resolve?phone=12ab",
            "tg://resolve?phone=+",
            "tg://join",
            "tg://join?invite=",
            "tg://privatepost?channel=abc&post=1",
            "tg://privatepost?channel=9223372036854775807&post=1",
            "tg://msg_url?url=",
            "tg://user?id=-5",
            "tg://user?id=x",
            "tg://msg_url",
            "tg:",
        ] {
            assert_eq!(parse_tg_link(bad), None, "{bad}");
        }
        assert_eq!(
            parse_tg_link("tg://openmessage?user_id=1"),
            Some(TgLink::Unsupported)
        );
        assert_eq!(parse_tg_link("tg://"), Some(TgLink::Unsupported));
    }
}
