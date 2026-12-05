use std::cell::Cell;
use std::cell::OnceCell;
use std::cell::RefCell;
use std::collections::HashSet;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::gettext;
use glib::clone;
use gtk::gdk;
use gtk::gio;
use gtk::glib;
use gtk::pango;
use gtk::CompositeTemplate;

use crate::i18n::gettext_f;
use crate::model;
use crate::ui;
use crate::utils;

mod imp {
    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/norvitech/apsis-messenger/ui/session/content/forward_window.ui")]
    pub(crate) struct ForwardWindow {
        pub(super) session: glib::WeakRef<model::ClientStateSession>,
        pub(super) from_chat_id: Cell<i64>,
        pub(super) message_ids: RefCell<Vec<i64>>,
        pub(super) filter: OnceCell<gtk::CustomFilter>,
        pub(super) filter_model: OnceCell<gtk::FilterListModel>,
        pub(super) forwarding: Cell<bool>,
        pub(super) store: OnceCell<gio::ListStore>,
        pub(super) contact_search_seq: Cell<u64>,
        #[template_child]
        pub(super) search_entry: TemplateChild<gtk::SearchEntry>,
        #[template_child]
        pub(super) list_view: TemplateChild<gtk::ListView>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ForwardWindow {
        const NAME: &'static str = "ApsisForwardWindow";
        type Type = super::ForwardWindow;
        type ParentType = adw::Window;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
            klass.add_binding_action(
                gdk::Key::Escape,
                gdk::ModifierType::empty(),
                "window.close",
            );
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for ForwardWindow {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            crate::theme::mark_reading_surface(&*obj);

            let factory = gtk::SignalListItemFactory::new();
            factory.connect_setup(|_, item| {
                let Some(list_item) = item.downcast_ref::<gtk::ListItem>() else {
                    return;
                };
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
                row.set_margin_start(8);
                row.set_margin_end(8);
                row.set_margin_top(6);
                row.set_margin_bottom(6);

                let avatar = ui::Avatar::new();
                avatar.set_size(40);

                let label = gtk::Label::new(None);
                label.set_hexpand(true);
                label.set_xalign(0.0);
                label.set_ellipsize(pango::EllipsizeMode::End);

                row.append(&avatar);
                row.append(&label);
                list_item.set_child(Some(&row));
            });

            factory.connect_bind(|_, item| {
                let Some(list_item) = item.downcast_ref::<gtk::ListItem>() else {
                    return;
                };
                let Some(chat) = list_item.item().and_downcast::<model::Chat>() else {
                    return;
                };
                let Some(row) = list_item.child().and_downcast::<gtk::Box>() else {
                    return;
                };
                if let Some(avatar) = row.first_child().and_downcast::<ui::Avatar>() {
                    if chat.is_own_chat() {
                        avatar.set_item(None);
                        avatar.set_custom_text(Some(&gettext("Saved Messages")));
                    } else {
                        avatar.set_custom_text(None);
                        avatar.set_item(Some(chat.clone().upcast()));
                    }
                }
                if let Some(label) = row.last_child().and_downcast::<gtk::Label>() {
                    let title = if chat.is_own_chat() {
                        gettext("Saved Messages")
                    } else {
                        chat.title()
                    };
                    label.set_label(&title);
                }
            });

            self.list_view.set_factory(Some(&factory));

            self.list_view
                .connect_activate(clone!(#[weak] obj, move |list_view, pos| {
                    if let Some(chat) = list_view
                        .model()
                        .and_then(|m| m.item(pos))
                        .and_downcast::<model::Chat>()
                    {
                        obj.forward_to(&chat);
                    }
                }));

            self.search_entry
                .connect_search_changed(clone!(#[weak] obj, move |_| {
                    if let Some(filter) = obj.imp().filter.get() {
                        filter.changed(gtk::FilterChange::Different);
                    }
                    obj.search_more_targets();
                }));

            self.search_entry
                .connect_activate(clone!(#[weak] obj, move |_| {
                    if let Some(chat) = obj
                        .imp()
                        .filter_model
                        .get()
                        .and_then(|m| m.item(0))
                        .and_downcast::<model::Chat>()
                    {
                        obj.forward_to(&chat);
                    }
                }));
        }
    }

    impl WidgetImpl for ForwardWindow {}
    impl WindowImpl for ForwardWindow {}
    impl AdwWindowImpl for ForwardWindow {}
}

glib::wrapper! {
    pub(crate) struct ForwardWindow(ObjectSubclass<imp::ForwardWindow>)
        @extends gtk::Widget, gtk::Window, adw::Window;
}

impl ForwardWindow {
    pub(crate) fn new_batch(
        parent: &gtk::Window,
        session: &model::ClientStateSession,
        from_chat_id: i64,
        message_ids: Vec<i64>,
    ) -> Self {
        let obj: Self = glib::Object::builder()
            .property("transient-for", parent)
            .build();

        let imp = obj.imp();
        imp.session.set(Some(session));
        imp.from_chat_id.set(from_chat_id);
        imp.message_ids.replace(message_ids);

        let store = gio::ListStore::new::<model::Chat>();
        let mut seen = HashSet::new();

        let me_id = session.me_().id();
        if let Some(saved_chat) = session.try_chat(me_id) {
            if seen.insert(saved_chat.id()) {
                store.append(&saved_chat);
            }
        }

        for list in [session.main_chat_list(), session.archive_chat_list()] {
            for idx in 0..list.n_items() {
                if let Some(item) = list.item(idx).and_downcast::<model::ChatListItem>() {
                    if let Some(chat) = item.chat() {
                        if can_forward_to_chat(&chat) && seen.insert(chat.id()) {
                            store.append(&chat);
                        }
                    }
                }
            }
        }

        let search_entry = imp.search_entry.clone();
        let filter = gtk::CustomFilter::new(move |item| {
            let query = search_entry.text();
            let q = query.trim().to_lowercase();
            if q.is_empty() {
                return true;
            }
            let Some(chat) = item.downcast_ref::<model::Chat>() else {
                return false;
            };
            let title = if chat.is_own_chat() {
                gettext("Saved Messages")
            } else {
                chat.title()
            };
            title.to_lowercase().contains(&q)
        });

        let filter_model = gtk::FilterListModel::new(Some(store.clone()), Some(filter.clone()));
        let selection = gtk::NoSelection::new(Some(filter_model.clone()));
        imp.list_view.set_model(Some(&selection));
        let _ = imp.filter.set(filter);
        let _ = imp.filter_model.set(filter_model);
        let _ = imp.store.set(store);

        imp.search_entry.grab_focus();

        obj
    }

    /// Adds contacts matching the search that have no chat in the lists yet (they get a private
    /// chat on demand), so a message can be forwarded to anyone in the address book.
    fn search_more_targets(&self) {
        let imp = self.imp();
        let seq = imp.contact_search_seq.get().wrapping_add(1);
        imp.contact_search_seq.set(seq);
        let query = imp.search_entry.text().trim().to_string();
        if query.chars().count() < 2 {
            return;
        }
        let (Some(session), Some(store)) = (imp.session.upgrade(), imp.store.get().cloned()) else {
            return;
        };
        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            let found = tdlib::functions::search_contacts(query, 20, session.client_().id()).await;
            if obj.imp().contact_search_seq.get() != seq {
                return;
            }
            let Ok(tdlib::enums::Users::Users(users)) = found else {
                return;
            };
            for user_id in users.user_ids {
                let known = (0..store.n_items()).any(|i| {
                    store
                        .item(i)
                        .and_downcast::<model::Chat>()
                        .is_some_and(|c| c.id() == user_id)
                });
                if known {
                    continue;
                }
                match session.fetch_chat(user_id).await {
                    Ok(chat) => {
                        if obj.imp().contact_search_seq.get() != seq {
                            return;
                        }
                        if can_forward_to_chat(&chat) {
                            store.append(&chat);
                        }
                    }
                    Err(e) => log::warn!("No chat for contact {user_id}: {e:?}"),
                }
            }
        }));
    }

    fn forward_to(&self, target_chat: &model::Chat) {
        let imp = self.imp();
        if imp.forwarding.get() {
            return;
        }
        let mut ids = imp.message_ids.borrow().clone();
        ids.sort_unstable();
        ids.dedup();
        if ids.is_empty() {
            self.close();
            return;
        }

        imp.forwarding.set(true);
        imp.list_view.set_sensitive(false);
        imp.search_entry.set_sensitive(false);

        let from_chat_id = imp.from_chat_id.get();
        let target_chat_id = target_chat.id();
        let send_copy = matches!(target_chat.chat_type(), model::ChatType::Secret(_));
        let client_id = target_chat.session_().client_().id();
        let parent_win = self.transient_for();
        let count = ids.len();

        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            let res = tdlib::functions::forward_messages(
                target_chat_id,
                None,
                from_chat_id,
                ids,
                None,
                send_copy,
                false,
                client_id,
            )
            .await;

            match res {
                Ok(tdlib::enums::Messages::Messages(data))
                    if data.messages.iter().any(Option::is_some) =>
                {
                    let sent = data.messages.iter().filter(|m| m.is_some()).count();
                    if let Some(ref win) = parent_win {
                        if let Some(app_win) = win.downcast_ref::<ui::Window>() {
                            if let Some(session_widget) = find_session_widget(app_win.upcast_ref()) {
                                session_widget.select_chat(target_chat_id);
                            }
                        }
                        let toast_msg = if sent < count {
                            gettext_f(
                                "Only {sent} of {total} messages could be forwarded",
                                &[("sent", &sent.to_string()), ("total", &count.to_string())],
                            )
                        } else if count > 1 {
                            gettext_f("{count} messages forwarded", &[("count", &count.to_string())])
                        } else {
                            gettext("Message forwarded")
                        };
                        utils::show_toast(win, toast_msg);
                    }
                    obj.close();
                }
                Ok(_) => {
                    obj.imp().forwarding.set(false);
                    obj.imp().list_view.set_sensitive(true);
                    obj.imp().search_entry.set_sensitive(true);
                    utils::show_toast(
                        &obj,
                        gettext("Selected message(s) cannot be forwarded to this chat"),
                    );
                }
                Err(e) => {
                    obj.imp().forwarding.set(false);
                    obj.imp().list_view.set_sensitive(true);
                    obj.imp().search_entry.set_sensitive(true);
                    utils::show_toast(
                        &obj,
                        gettext_f(
                            "Failed to forward: {error}",
                            &[("error", &e.message)],
                        ),
                    );
                }
            }
        }));
    }
}

fn find_session_widget(widget: &gtk::Widget) -> Option<ui::Session> {
    if let Some(session) = widget.downcast_ref::<ui::Session>() {
        return Some(session.clone());
    }
    let mut child = widget.first_child();
    while let Some(c) = child {
        if let Some(found) = find_session_widget(&c) {
            return Some(found);
        }
        child = c.next_sibling();
    }
    None
}

pub(crate) fn can_forward_to_chat(chat: &model::Chat) -> bool {
    use tdlib::enums::ChatMemberStatus::*;
    match chat.chat_type() {
        model::ChatType::Supergroup(sg) => match sg.status().0 {
            Creator(_) => true,
            Administrator(admin) => {
                if sg.is_channel() {
                    admin.rights.can_post_messages
                } else {
                    true
                }
            }
            Member(_) => !sg.is_channel() && chat.permissions().0.can_send_basic_messages,
            Restricted(r) => {
                !sg.is_channel()
                    && chat.permissions().0.can_send_basic_messages
                    && r.permissions.can_send_basic_messages
            }
            Left | Banned(_) => false,
        },
        model::ChatType::BasicGroup(bg) => match bg.status().0 {
            Creator(_) | Administrator(_) => true,
            Member(_) => chat.permissions().0.can_send_basic_messages,
            Restricted(r) => {
                chat.permissions().0.can_send_basic_messages
                    && r.permissions.can_send_basic_messages
            }
            Left | Banned(_) => false,
        },
        model::ChatType::Private(_) => !chat.is_blocked(),
        model::ChatType::Secret(sc) => matches!(sc.state(), model::SecretChatState::Ready),
    }
}
