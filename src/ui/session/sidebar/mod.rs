mod avatar;
mod chat_folder;
mod chat_list;
mod mini_thumbnail;
mod row;
mod search;
mod selection;

use std::cell::Cell;
use std::cell::OnceCell;

use gettextrs::gettext;
use glib::clone;
use glib::closure;
use glib::Properties;
use gtk::glib;
use adw::prelude::*;
use gtk::subclass::prelude::*;
use gtk::CompositeTemplate;

pub(crate) use self::avatar::Avatar;
pub(crate) use self::chat_folder::Bar as ChatFolderBar;
pub(crate) use self::chat_folder::Icon as ChatFolderIcon;
pub(crate) use self::chat_folder::Row as ChatFolderRow;
pub(crate) use self::chat_folder::Selection as ChatFolderSelection;
pub(crate) use self::chat_list::ChatList;
pub(crate) use self::mini_thumbnail::MiniThumbnail;
pub(crate) use self::row::is_chat_effectively_muted;
pub(crate) use self::row::Row;
pub(crate) use self::search::ItemRow as SearchItemRow;
pub(crate) use self::search::Row as SearchRow;
pub(crate) use self::search::Search;
pub(crate) use self::search::Section as SearchSection;
pub(crate) use self::search::SectionRow as SearchSectionRow;
pub(crate) use self::search::SectionType as SearchSectionType;
pub(crate) use self::selection::Selection;
use crate::i18n::gettext_f;
use crate::model;
use crate::ui;
use crate::utils;

mod imp {
    use super::*;

    #[derive(Debug, Default, Properties, CompositeTemplate)]
    #[properties(wrapper_type = super::Sidebar)]
    #[template(resource = "/com/norvitech/apsis-messenger/ui/session/sidebar/mod.ui")]
    pub(crate) struct Sidebar {
        #[property(get, set)]
        pub(super) compact: Cell<bool>,
        #[property(get, set, nullable)]
        pub(super) selected_chat: glib::WeakRef<model::Chat>,
        #[property(get, set = Self::set_session, explicit_notify)]
        pub(super) session: glib::WeakRef<model::ClientStateSession>,
        pub(super) row_menu: OnceCell<gtk::PopoverMenu>,
        pub(super) proxy_seq: Cell<u64>,
        /// The account whose connection this sidebar follows.
        pub(super) connection_client: Cell<Option<i32>>,
        pub(super) connection_listener: Cell<Option<u64>>,
        #[template_child]
        pub(super) navigation_view: TemplateChild<adw::NavigationView>,
        #[template_child]
        pub(super) main_view: TemplateChild<adw::ToolbarView>,
        #[template_child]
        pub(super) search: TemplateChild<Search>,
        #[template_child]
        pub(super) title_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub(super) archive_unread_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub(super) snow: TemplateChild<ui::Snow>,
        #[template_child]
        pub(super) proxy_badge_button: TemplateChild<gtk::MenuButton>,
        #[template_child]
        pub(super) ghost_mode_button: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub(super) folder_bar: TemplateChild<ui::SidebarChatFolderBar>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Sidebar {
        const NAME: &'static str = "ApsisSidebar";
        type Type = super::Sidebar;
        type ParentType = gtk::Widget;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
            klass.bind_template_callbacks();

            klass.install_action("sidebar.show-sessions", None, move |widget, _, _| {
                widget.show_sessions();
            });

            klass.install_action("sidebar.start-search", None, move |widget, _, _| {
                widget.begin_chats_search();
            });

            klass.install_action("sidebar.show-archived-chats", None, move |widget, _, _| {
                widget.show_archived_chats();
            });

            klass.install_action("sidebar.new-group-channel", None, move |widget, _, _| {
                widget.show_new_group_channel_dialog();
            });
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    #[gtk::template_callbacks]
    impl Sidebar {
        fn set_session(&self, session: Option<&model::ClientStateSession>) {
            let obj = &*self.obj();
            if obj.session().as_ref() == session {
                return;
            }

            if let Some(session) = session {
                session.archive_chat_list().connect_items_changed(
                    clone!(#[weak] obj, #[weak(rename_to = _session)] session, move |chat_list, _, _, _| {
                        if chat_list.n_items() == 0 {
                            obj.imp().navigation_view.pop_to_tag("chats");
                        }
                    }),
                );
            }

            self.session.set(session);
            obj.notify_session();
            obj.refresh_proxy_badge();
        }

        #[template_callback]
        fn close_search(&self) {
            self.navigation_view.pop_to_tag("chats");
        }
    }

    impl ObjectImpl for Sidebar {
        fn properties() -> &'static [glib::ParamSpec] {
            Self::derived_properties()
        }

        fn set_property(&self, id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
            self.derived_set_property(id, value, pspec)
        }

        fn property(&self, id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            self.derived_property(id, pspec)
        }

        fn constructed(&self) {
            self.parent_constructed();

            let obj = &*self.obj();

            let session_expr = Self::Type::this_expression("session");

            session_expr
                .chain_property::<model::ClientStateSession>("chat-folder-list")
                .chain_property::<model::ChatFolderList>("has-folders")
                .bind(&self.folder_bar.get(), "visible", Some(obj));

            let archive_chat_list_expr =
                session_expr.chain_property::<model::ClientStateSession>("archive-chat-list");

            let archive_chat_list_unread_count_expr =
                archive_chat_list_expr.chain_property::<model::ChatList>("unread-chat-count");

            archive_chat_list_expr
                .chain_property::<model::ChatList>("len")
                .chain_closure::<String>(closure!(|_: Self::Type, len: u32| {
                    if len > 0 {
                        "archive-button"
                    } else {
                        "chats-label"
                    }
                }))
                .bind(&self.title_stack.get(), "visible-child-name", Some(obj));

            archive_chat_list_unread_count_expr.bind(
                &self.archive_unread_label.get(),
                "label",
                Some(obj),
            );
            archive_chat_list_unread_count_expr.bind(
                &self.archive_unread_label.get(),
                "visible",
                Some(obj),
            );

            let settings = utils::ApsisSettings::default();
            if utils::has_setting_key(&settings, "ghost-mode") {
                settings
                    .bind("ghost-mode", &*self.ghost_mode_button, "active")
                    .build();
            }
            self.ghost_mode_button.connect_active_notify(|btn| {
                if btn.is_active() {
                    btn.add_css_class("ghost-mode-active");
                } else {
                    btn.remove_css_class("ghost-mode-active");
                }
            });
            if self.ghost_mode_button.is_active() {
                self.ghost_mode_button.add_css_class("ghost-mode-active");
            }
        }

        fn dispose(&self) {
            utils::unparent_children(&*self.obj());
        }
    }

    impl WidgetImpl for Sidebar {
        fn direction_changed(&self, previous_direction: gtk::TextDirection) {
            let obj = self.obj();

            if obj.direction() == previous_direction {
                return;
            }

            if let Some(menu) = self.row_menu.get() {
                menu.set_halign(if obj.direction() == gtk::TextDirection::Rtl {
                    gtk::Align::End
                } else {
                    gtk::Align::Start
                });
            }
        }
    }
}

glib::wrapper! {
    pub(crate) struct Sidebar(ObjectSubclass<imp::Sidebar>)
        @extends gtk::Widget;
}

impl Sidebar {
    pub(crate) fn row_menu(&self) -> &gtk::PopoverMenu {
        self.imp().row_menu.get_or_init(|| {
            let menu =
                gtk::Builder::from_resource("/com/norvitech/apsis-messenger/ui/session/sidebar/row_menu.ui")
                    .object::<gtk::PopoverMenu>("menu")
                    .unwrap();

            menu.set_halign(if self.direction() == gtk::TextDirection::Rtl {
                gtk::Align::End
            } else {
                gtk::Align::Start
            });

            menu
        })
    }

    pub(crate) fn show_sessions(&self) {
        self.imp().navigation_view.push_by_tag("sessions");
    }

    pub(crate) fn begin_chats_search(&self) {
        let imp = self.imp();
        imp.search.reset();
        imp.search.grab_focus();
        imp.navigation_view.push_by_tag("search");
    }

    /// Opens the search page with `query` already entered.
    pub(crate) fn begin_chats_search_for(&self, query: &str) {
        let imp = self.imp();
        imp.navigation_view.push_by_tag("search");
        imp.search.grab_focus();
        imp.search.set_query(query);
    }

    pub(crate) fn show_archived_chats(&self) {
        self.imp().navigation_view.push_by_tag("archived-chats");
    }

    fn parent_window(&self) -> Option<gtk::Window> {
        self.root()?.downcast().ok()
    }

    /// Once per session: bring back the bridge that was the route before a
    /// restart, apply the route, and follow connection changes.
    fn start_connection_watch(&self, client_id: i32) {
        let imp = self.imp();
        if imp.connection_client.get() == Some(client_id) {
            return;
        }
        imp.connection_client.set(Some(client_id));
        if imp.connection_listener.get().is_none() {
            let weak = self.downgrade();
            let id = crate::connection::subscribe(move |event| {
                let Some(obj) = weak.upgrade() else { return };
                match event {
                    crate::connection::Event::Changed => obj.refresh_proxy_badge(),
                    crate::connection::Event::Notice(for_client, text) => {
                        let mine = obj.session().map(|s| s.client_().id());
                        if for_client.is_none() || *for_client == mine {
                            utils::show_toast(&obj, text.clone());
                        }
                    }
                }
            });
            imp.connection_listener.set(Some(id));
            self.connect_destroy(|obj| {
                if let Some(id) = obj.imp().connection_listener.take() {
                    crate::connection::unsubscribe(id);
                }
            });
        }
        utils::spawn(async move {
            crate::connection::restore_after_restart(client_id).await;
        });
    }

    /// The shield badge: how Messenger is connected, and a quick switcher.
    pub(crate) fn refresh_proxy_badge(&self) {
        let imp = self.imp();
        let seq = imp.proxy_seq.get().wrapping_add(1);
        imp.proxy_seq.set(seq);

        let Some(session) = self.session() else {
            imp.proxy_badge_button.set_visible(false);
            return;
        };
        let client_id = session.client_().id();
        self.start_connection_watch(client_id);

        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            let snap = match crate::connection::snapshot(client_id).await {
                Ok(snap) => snap,
                Err(e) => {
                    log::warn!("Failed to load connections for the sidebar badge: {e}");
                    return;
                }
            };
            if obj.imp().proxy_seq.get() != seq {
                return;
            }
            let imp = obj.imp();
            let worth_showing = snap.active != crate::connection::EntryId::Direct
                || snap.saved().next().is_some()
                || snap.tor_installed
                || snap.kill_switch;
            if !worth_showing {
                imp.proxy_badge_button.set_popover(gtk::Popover::NONE);
                imp.proxy_badge_button.set_visible(false);
                return;
            }
            if snap.gated {
                imp.proxy_badge_button.add_css_class("proxy-killswitch-active");
            } else {
                imp.proxy_badge_button.remove_css_class("proxy-killswitch-active");
            }
            let (title, subtitle) = crate::connection::summary(&snap);
            imp.proxy_badge_button.set_tooltip_text(Some(&format!("{title} · {subtitle}")));
            // Keep an open switcher as it is; it is rebuilt when next opened.
            let open = imp
                .proxy_badge_button
                .popover()
                .is_some_and(|p| p.is_visible());
            if !open {
                obj.rebuild_proxy_popover(&snap, client_id);
            }
            imp.proxy_badge_button.set_visible(true);
        }));
    }

    fn rebuild_proxy_popover(&self, snap: &crate::connection::Snapshot, client_id: i32) {
        use crate::connection::EntryId;
        use crate::connection::Ping;
        use std::cell::{Cell, RefCell};
        use std::collections::HashMap;
        use std::rc::Rc;

        let popover = gtk::Popover::new();
        let box_ = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .margin_top(8)
            .margin_bottom(8)
            .margin_start(8)
            .margin_end(8)
            .build();
        box_.set_size_request(320, -1);

        let title = gtk::Label::builder()
            .label(gettext("Connection"))
            .xalign(0.0)
            .margin_start(4)
            .build();
        title.add_css_class("heading");
        box_.append(&title);
        let status = gtk::Label::builder()
            .label(crate::connection::status_words(snap))
            .xalign(0.0)
            .wrap(true)
            .margin_start(4)
            .build();
        status.add_css_class("caption");
        status.add_css_class("dim-label");
        box_.append(&status);

        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .build();
        list.add_css_class("boxed-list");

        let snap_rc = Rc::new(snap.clone());
        let ping_map: Rc<RefCell<HashMap<EntryId, Ping>>> =
            Rc::new(RefCell::new(crate::connection::cached_pings()));
        let total_saved = snap.saved().count();

        let populate_list = {
            let weak_self = self.downgrade();
            let weak_pop = popover.downgrade();
            let snap_rc = snap_rc.clone();
            let ping_map = ping_map.clone();
            let list = list.clone();
            Rc::new(move |measuring: bool| {
                let Some(obj) = weak_self.upgrade() else {
                    return;
                };
                let Some(pop) = weak_pop.upgrade() else {
                    return;
                };
                while let Some(child) = list.first_child() {
                    list.remove(&child);
                }
                let pings = ping_map.borrow();
                let (entries, _) = crate::connection::select_quick_switcher_entries(
                    &snap_rc,
                    &pings,
                    crate::connection::QUICK_SWITCHER_MAX_SAVED,
                );
                let group = gtk::CheckButton::new();
                let chosen = snap_rc.chosen(None);
                for entry in entries {
                    let row = adw::ActionRow::builder()
                        .title(utils::escape(&entry.title))
                        .build();
                    let radio = gtk::CheckButton::builder()
                        .active(entry.id == chosen)
                        .can_target(false)
                        .can_focus(false)
                        .valign(gtk::Align::Center)
                        .build();
                    radio.set_group(Some(&group));
                    row.add_prefix(&radio);
                    if entry.id == EntryId::Tor {
                        if let crate::connection::TorStatus::Starting { percent, .. } =
                            crate::connection::tor_status()
                        {
                            row.set_subtitle(&gettext_f(
                                "Connecting · {percent}%",
                                &[("percent", &percent.to_string())],
                            ));
                        }
                    } else if !entry.kind_label.is_empty() {
                        row.set_subtitle(&utils::escape(&entry.kind_label));
                    }
                    let ping_lbl = gtk::Label::builder().valign(gtk::Align::Center).build();
                    ping_lbl.add_css_class("dim-label");
                    ping_lbl.add_css_class("numeric");
                    match pings.get(&entry.id) {
                        Some(Ping::Ms(ms)) => ping_lbl.set_label(&format!("{ms} ms")),
                        Some(Ping::Unreachable) => {
                            ping_lbl.set_label(&gettext("Unreachable"));
                            ping_lbl.add_css_class("error");
                        }
                        Some(Ping::NotRunning | Ping::Blocked) => ping_lbl.set_label(""),
                        None if measuring => ping_lbl.set_label("…"),
                        None => ping_lbl.set_label(""),
                    }
                    row.add_suffix(&ping_lbl);
                    if entry.id == EntryId::Direct
                        && snap_rc.kill_switch
                        && snap_rc.active != EntryId::Direct
                    {
                        row.set_sensitive(false);
                        row.set_subtitle(&gettext(
                            "Not allowed while Never connect directly is on",
                        ));
                    } else if entry.id != chosen {
                        row.set_activatable(true);
                        let id = entry.id.clone();
                        row.connect_activated(clone!(#[weak] obj, #[weak] pop, move |_| {
                            pop.popdown();
                            let id = id.clone();
                            utils::spawn(clone!(#[weak] obj, async move {
                                match crate::connection::select(&id, client_id).await {
                                    Ok(message) => utils::show_toast(&obj, message),
                                    Err(e) if crate::proxy_manager::is_superseded(&e) => {}
                                    Err(e) => utils::show_toast(&obj, e),
                                }
                            }));
                        }));
                    }
                    list.append(&row);
                }
            })
        };

        populate_list(false);
        box_.append(&list);

        let settings_label = if total_saved > crate::connection::QUICK_SWITCHER_MAX_SAVED {
            gettext_f(
                "All Proxies & Bridges ({count})…",
                &[("count", &total_saved.to_string())],
            )
        } else {
            gettext("All Proxies & Bridges…")
        };
        let settings_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(6)
            .build();
        let settings_text = gtk::Label::builder()
            .label(&settings_label)
            .xalign(0.0)
            .hexpand(true)
            .build();
        let settings_chevron = gtk::Image::from_icon_name("go-next-symbolic");
        settings_chevron.add_css_class("dim-label");
        settings_box.append(&settings_text);
        settings_box.append(&settings_chevron);

        let settings_button = gtk::Button::builder()
            .child(&settings_box)
            .hexpand(true)
            .build();
        settings_button.add_css_class("flat");
        settings_button.connect_clicked(clone!(#[weak(rename_to = obj)] self, #[weak] popover, move |_| {
            popover.popdown();
            let _ = obj.activate_action("session.show-connection-settings", None);
        }));
        box_.append(&settings_button);

        // Measure all saved connections when opened, live-updating the top 5 lowest-ping rows.
        let all_pingable: Vec<_> = snap
            .entries
            .iter()
            .filter(|e| !(e.id == EntryId::Tor && !snap.tor_installed))
            .cloned()
            .collect();
        let td = snap.td_proxies.clone();
        let refresh_scheduled = Rc::new(Cell::new(false));
        let populate_on_show = populate_list.clone();
        popover.connect_show(move |_| {
            populate_on_show(true);
            let ping_map = ping_map.clone();
            let populate = populate_on_show.clone();
            let scheduled = refresh_scheduled.clone();
            crate::connection::ping_all(
                all_pingable.clone(),
                td.clone(),
                client_id,
                move |id, ping| {
                    ping_map.borrow_mut().insert(id, ping);
                    if !scheduled.replace(true) {
                        let populate = populate.clone();
                        let scheduled = scheduled.clone();
                        glib::timeout_add_local_once(
                            std::time::Duration::from_millis(220),
                            move || {
                                scheduled.set(false);
                                populate(false);
                            },
                        );
                    }
                },
            );
        });

        popover.set_child(Some(&box_));
        self.imp().proxy_badge_button.set_popover(Some(&popover));
    }

    fn show_new_group_channel_dialog(&self) {
        let Some(window) = self.parent_window() else {
            return;
        };
        let Some(session) = self.session() else {
            return;
        };
        let client_id = session.client_().id();

        let dialog = adw::Window::builder()
            .title(gettext("New Group / Channel"))
            .modal(true)
            .transient_for(&window)
            .default_width(440)
            .build();
        crate::theme::mark_reading_surface(&dialog);

        let toolbar_view = adw::ToolbarView::new();
        let header = adw::HeaderBar::new();
        let create_button = gtk::Button::builder()
            .label(gettext("_Create"))
            .use_underline(true)
            .build();
        create_button.add_css_class("suggested-action");
        header.pack_end(&create_button);
        toolbar_view.add_top_bar(&header);

        let form = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .margin_top(12)
            .margin_bottom(16)
            .margin_start(16)
            .margin_end(16)
            .build();

        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .build();
        list.add_css_class("boxed-list");

        let type_model = gtk::StringList::new(&[
            &gettext("Basic Group"),
            &gettext("Supergroup"),
            &gettext("Broadcast Channel"),
        ]);
        let type_row = adw::ComboRow::builder()
            .title(gettext("Type"))
            .model(&type_model)
            .selected(1)
            .build();
        let title_row = adw::EntryRow::builder()
            .title(gettext("Title"))
            .build();
        let description_row = adw::EntryRow::builder()
            .title(gettext("Description (optional)"))
            .build();
        // Members of a basic group are picked from the contacts.
        let members: std::rc::Rc<std::cell::RefCell<Vec<i64>>> = Default::default();
        let members_row = adw::ActionRow::builder()
            .title(gettext("Members (basic group)"))
            .subtitle(gettext("No members added"))
            .sensitive(false)
            .build();
        let add_member_button = gtk::Button::builder()
            .label(gettext("Add…"))
            .valign(gtk::Align::Center)
            .build();
        add_member_button.add_css_class("flat");
        members_row.add_suffix(&add_member_button);
        add_member_button.connect_clicked(clone!(#[weak(rename_to = obj)] self, #[weak] members_row, #[strong] members, move |_| {
            let Some(ui_session) = obj.ancestor(ui::Session::static_type()).and_downcast::<ui::Session>() else {
                return;
            };
            let contacts = ui::ContactsWindow::new(ui_session.clone());
            contacts.set_picker(&gettext("Add Member"));
            contacts.connect_contact_activated(clone!(#[weak] members_row, #[strong] members, move |_, user_id| {
                let mut list = members.borrow_mut();
                if !list.contains(&user_id) {
                    list.push(user_id);
                }
                members_row.set_subtitle(&gettext_f(
                    "{count} members added",
                    &[("count", &list.len().to_string())],
                ));
            }));
            contacts.present(Some(&ui_session));
        }));
        let auto_delete_model = gtk::StringList::new(&[
            &gettext("Off"),
            &gettext("1 Day"),
            &gettext("1 Week"),
            &gettext("1 Month"),
            &gettext("1 Year"),
        ]);
        let auto_delete_row = adw::ComboRow::builder()
            .title(gettext("Auto-Delete Messages"))
            .model(&auto_delete_model)
            .selected(0)
            .build();
        let forum_switch = gtk::Switch::builder()
            .valign(gtk::Align::Center)
            .build();
        let forum_row = adw::ActionRow::builder()
            .title(gettext("Enable Forum Topics"))
            .subtitle(gettext("Supergroups only. Topics can be managed from the chat header."))
            .activatable_widget(&forum_switch)
            .build();
        forum_row.add_suffix(&forum_switch);

        list.append(&type_row);
        list.append(&title_row);
        list.append(&description_row);
        list.append(&members_row);
        list.append(&auto_delete_row);
        list.append(&forum_row);
        form.append(&list);
        toolbar_view.set_content(Some(&form));
        dialog.set_content(Some(&toolbar_view));

        type_row.connect_notify_local(
            Some("selected"),
            clone!(#[weak(rename_to = combo)] type_row, #[weak] forum_row, #[weak] members_row, move |_, _| {
                let selected = combo.selected();
                forum_row.set_sensitive(selected == 1);
                members_row.set_sensitive(selected == 0);
            }),
        );
        forum_row.set_sensitive(true);

        create_button.connect_clicked(clone!(#[weak(rename_to = obj)] self, #[weak] dialog, #[weak] type_row, #[weak] title_row, #[weak] description_row, #[strong] members, #[weak] auto_delete_row, #[weak] forum_switch, #[weak] session, move |_| {
                let title = title_row.text().trim().to_string();
                if title.is_empty() {
                    utils::show_toast(&obj, gettext("Enter a title first"));
                    return;
                }
                let description = description_row.text().trim().to_string();
                let kind = type_row.selected();
                let is_forum = kind == 1 && forum_switch.is_active();
                let auto_delete = [0, 86_400, 604_800, 2_592_000, 31_536_000]
                    .get(auto_delete_row.selected() as usize)
                    .copied()
                    .unwrap_or(0);
                let member_ids: Vec<i64> = members.borrow().clone();
                dialog.close();
                utils::spawn(clone!(#[weak] obj, #[weak] session, async move {
                    let created = match kind {
                        0 => {
                            tdlib::functions::create_new_basic_group_chat(
                                member_ids,
                                title.clone(),
                                auto_delete,
                                client_id,
                            )
                            .await
                            .map(|tdlib::enums::CreatedBasicGroupChat::CreatedBasicGroupChat(c)| c.chat_id)
                        }
                        2 => {
                            tdlib::functions::create_new_supergroup_chat(
                                title.clone(),
                                false,
                                true,
                                description.clone(),
                                None,
                                auto_delete,
                                false,
                                client_id,
                            )
                            .await
                            .map(|tdlib::enums::Chat::Chat(c)| c.id)
                        }
                        _ => {
                            tdlib::functions::create_new_supergroup_chat(
                                title.clone(),
                                is_forum,
                                false,
                                description.clone(),
                                None,
                                auto_delete,
                                false,
                                client_id,
                            )
                            .await
                            .map(|tdlib::enums::Chat::Chat(c)| c.id)
                        }
                    };
                    match created {
                        Ok(new_chat_id) => {
                            if kind == 0 && !description.is_empty() {
                                let _ = tdlib::functions::set_chat_description(
                                    new_chat_id,
                                    description,
                                    client_id,
                                )
                                .await;
                            }
                            match session.fetch_chat(new_chat_id).await {
                                Ok(chat) => obj.set_selected_chat(Some(&chat)),
                                Err(e) => log::warn!("Created chat could not be selected: {e:?}"),
                            }
                            utils::show_toast(
                                &obj,
                                gettext_f("Created “{title}”", &[("title", &title)]),
                            );
                        }
                        Err(e) => {
                            utils::show_toast(
                                &obj,
                                gettext_f(
                                    "Could not create chat: {error}",
                                    &[("error", &e.message)],
                                ),
                            );
                        }
                    }
                }));
            }
        ));

        let key_ctrl = gtk::EventControllerKey::new();
        key_ctrl.connect_key_pressed(clone!(#[weak] dialog, #[upgrade_or] glib::Propagation::Proceed, move |_, key, _, _| {
            if key == gtk::gdk::Key::Escape {
                dialog.close();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        }));
        dialog.add_controller(key_ctrl);
        dialog.present();
        title_row.grab_focus();
    }
}
