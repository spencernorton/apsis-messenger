mod admin;
mod secret_inspector;

use std::cell::Cell;
use std::cell::OnceCell;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::OnceLock;

use adw::prelude::*;
use adw::subclass::prelude::*;
use gettextrs::gettext;
use glib::clone;
use glib::closure;
use gtk::gdk;
use gtk::glib;
use gtk::pango;
use gtk::CompositeTemplate;

use crate::expressions;
use crate::i18n::gettext_f;
use crate::i18n::ngettext_f;
use crate::model;
use crate::strings;
use crate::ui;
use crate::utils;

mod imp {
    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/norvitech/apsis-messenger/ui/session/content/chat_info_window.ui")]
    pub(crate) struct ChatInfoWindow {
        pub(super) chat: OnceCell<model::Chat>,
        pub(super) admin_section_added: Cell<bool>,
        pub(super) group_mgmt_added: Cell<bool>,
        pub(super) secret_section_added: Cell<bool>,
        pub(super) members: RefCell<MemberPager>,
        #[template_child]
        pub(super) toast_overlay: TemplateChild<adw::ToastOverlay>,
        #[template_child]
        pub(super) view_stack: TemplateChild<adw::ViewStack>,
        #[template_child]
        pub(super) name_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub(super) subtitle_label: TemplateChild<gtk::Inscription>,
        #[template_child]
        pub(super) info_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub(super) members_group: TemplateChild<adw::PreferencesGroup>,
        #[template_child]
        pub(super) members_search_entry: TemplateChild<gtk::SearchEntry>,
        #[template_child]
        pub(super) members_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub(super) members_more_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub(super) shared_media_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub(super) shared_files_list: TemplateChild<gtk::ListBox>,
        #[template_child]
        pub(super) shared_links_list: TemplateChild<gtk::ListBox>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ChatInfoWindow {
        const NAME: &'static str = "ApsisChatInfoWindow";
        type Type = super::ChatInfoWindow;
        type ParentType = adw::Window;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
            klass.bind_template_callbacks();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for ChatInfoWindow {
        fn properties() -> &'static [glib::ParamSpec] {
            static PROPERTIES: OnceLock<Vec<glib::ParamSpec>> = OnceLock::new();
            PROPERTIES.get_or_init(|| {
                vec![glib::ParamSpecObject::builder::<model::Chat>("chat")
                    .construct_only()
                    .build()]
            })
        }

        fn set_property(&self, _id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
            match pspec.name() {
                "chat" => self.chat.set(value.get().unwrap()).unwrap(),
                _ => unimplemented!(),
            }
        }

        fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            let obj = self.obj();

            match pspec.name() {
                "chat" => obj.chat().to_value(),
                _ => unimplemented!(),
            }
        }

        fn constructed(&self) {
            self.parent_constructed();
            crate::theme::mark_reading_surface(&*self.obj());
            self.obj().setup_window();
        }
    }

    impl WidgetImpl for ChatInfoWindow {}
    impl WindowImpl for ChatInfoWindow {}
    impl AdwWindowImpl for ChatInfoWindow {}

    #[gtk::template_callbacks]
    impl ChatInfoWindow {
        #[template_callback]
        fn on_key_pressed(
            &self,
            key: gdk::Key,
            _: u32,
            modifier: gdk::ModifierType,
            _: &gtk::EventControllerKey,
        ) -> glib::Propagation {
            let mods = modifier & gtk::accelerator_get_default_mod_mask();
            if (key == gdk::Key::Escape && mods.is_empty())
                || ((key == gdk::Key::w || key == gdk::Key::W)
                    && mods == gdk::ModifierType::CONTROL_MASK)
            {
                self.obj().close();
                return glib::Propagation::Stop;
            }

            glib::Propagation::Proceed
        }
    }
}

glib::wrapper! {
    pub(crate) struct ChatInfoWindow(ObjectSubclass<imp::ChatInfoWindow>)
        @extends gtk::Widget, gtk::Window, adw::Window;
}

impl ChatInfoWindow {
    pub(crate) fn new(parent_window: &Option<gtk::Window>, chat: &model::Chat) -> Self {
        glib::Object::builder()
            .property("transient-for", parent_window)
            .property("chat", chat)
            .build()
    }

    /// Opens the opaque profile/info window for any message sender (user or chat),
    /// resolving a private `Chat` for group members on demand via TDLib.
    pub(crate) fn open_sender_profile(
        anchor: &impl IsA<gtk::Widget>,
        session: &model::ClientStateSession,
        sender: &model::MessageSender,
    ) {
        let parent = anchor.root().and_downcast::<gtk::Window>();
        match sender {
            model::MessageSender::Chat(chat) => {
                Self::new(&parent, chat).present();
            }
            model::MessageSender::User(user) => {
                let user_id = user.id();
                let client_id = session.client_().id();
                let session_weak = session.downgrade();
                let parent_weak = parent.as_ref().map(|w| w.downgrade());
                utils::spawn(async move {
                    let chat_id = match tdlib::functions::create_private_chat(
                        user_id, false, client_id,
                    )
                    .await
                    {
                        Ok(tdlib::enums::Chat::Chat(c)) => c.id,
                        Err(_) => user_id,
                    };
                    let Some(session) = session_weak.upgrade() else {
                        return;
                    };
                    if let Ok(chat) = session.fetch_chat(chat_id).await {
                        let parent_win = parent_weak.and_then(|w| w.upgrade());
                        Self::new(&parent_win, &chat).present();
                    }
                });
            }
        }
    }

    /// Cursor-anchored right-click context menu for clicking on a person's avatar or name.
    pub(crate) fn show_sender_context_menu(
        anchor: &impl IsA<gtk::Widget>,
        x: f64,
        y: f64,
        session: &model::ClientStateSession,
        sender: &model::MessageSender,
    ) {
        let popover = gtk::Popover::builder()
            .has_arrow(false)
            .autohide(true)
            .css_classes(["menu"])
            .build();
        let menu_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .margin_top(4)
            .margin_bottom(4)
            .margin_start(4)
            .margin_end(4)
            .build();

        let make_item = |label: &str| {
            let btn = gtk::Button::builder().halign(gtk::Align::Fill).build();
            btn.add_css_class("flat");
            let lbl = gtk::Label::builder().label(label).xalign(0.0).build();
            btn.set_child(Some(&lbl));
            btn
        };

        let view_btn = make_item(&gettext("View Profile"));
        {
            let anchor_w = anchor.as_ref().downgrade();
            let sess_w = session.downgrade();
            let sender_c = sender.clone();
            let pop_w = popover.downgrade();
            view_btn.connect_clicked(move |_| {
                if let Some(p) = pop_w.upgrade() {
                    p.popdown();
                }
                if let (Some(a), Some(s)) = (anchor_w.upgrade(), sess_w.upgrade()) {
                    Self::open_sender_profile(&a, &s, &sender_c);
                }
            });
        }
        menu_box.append(&view_btn);

        if let model::MessageSender::User(user) = sender {
            let user_id = user.id();
            let client_id = session.client_().id();
            let msg_btn = make_item(&gettext("Send Message"));
            {
                let anchor_w = anchor.as_ref().downgrade();
                let pop_w = popover.downgrade();
                msg_btn.connect_clicked(move |_| {
                    if let Some(p) = pop_w.upgrade() {
                        p.popdown();
                    }
                    let Some(win) = anchor_w
                        .upgrade()
                        .and_then(|a| a.root())
                        .and_downcast::<gtk::Window>()
                        .and_then(|w| w.downcast::<ui::Window>().ok())
                    else {
                        return;
                    };
                    utils::spawn(clone!(#[weak] win, async move {
                        let _ = tdlib::functions::create_private_chat(
                            user_id, false, client_id,
                        )
                        .await;
                        win.select_chat(client_id, user_id);
                    }));
                });
            }
            menu_box.append(&msg_btn);

            let username = user.username();
            if !username.is_empty() {
                let handle = format!("@{username}");
                let copy_btn = make_item(&gettext_f("Copy {handle}", &[("handle", &handle)]));
                let pop_w = popover.downgrade();
                let anchor_w = anchor.as_ref().downgrade();
                copy_btn.connect_clicked(move |_| {
                    if let Some(p) = pop_w.upgrade() {
                        p.popdown();
                    }
                    if let Some(a) = anchor_w.upgrade() {
                        a.display().clipboard().set_text(&handle);
                        utils::show_toast(&a, gettext("Username copied"));
                    }
                });
                menu_box.append(&copy_btn);
            }
        }

        popover.set_child(Some(&menu_box));
        popover.set_parent(anchor);
        popover.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        popover.connect_closed(|p| {
            p.unparent();
        });
        popover.popup();
    }

    pub(super) fn setup_window(&self) {
        let imp = self.imp();
        let chat_expression = Self::this_expression("chat");

        expressions::chat_display_name(&chat_expression).bind(
            &*imp.name_label,
            "label",
            Some(self),
        );

        let Some(chat) = self.chat() else {
            return;
        };

        match chat.chat_type() {
            model::ChatType::Private(user) => {
                self.setup_user_info(&user);
            }
            model::ChatType::BasicGroup(basic_group) => {
                self.setup_basic_group_info(&basic_group);
            }
            model::ChatType::Supergroup(supergroup) => {
                self.setup_supergroup_info(&supergroup);
            }
            model::ChatType::Secret(secret) => {
                self.setup_user_info(&secret.user_());
                self.setup_secret_inspector(&secret);
            }
        }

        self.check_and_append_stories_row(&chat);
        self.populate_shared_lists();
    }


    pub(super) fn check_and_append_stories_row(&self, chat: &model::Chat) {
        let chat_id = chat.id();
        let session = chat.session_();
        let client_id = session.client_().id();
        utils::spawn(clone!(#[weak(rename_to = obj)] self, #[weak] session, async move {
            if let Ok(tdlib::enums::ChatActiveStories::ChatActiveStories(active)) =
                tdlib::functions::get_chat_active_stories(chat_id, client_id).await
            {
                if !active.stories.is_empty() {
                    let count = active.stories.len();
                    let row = adw::ActionRow::builder()
                        .title(gettext("Active Stories"))
                        .subtitle(format!("{count} active 24-hour stories"))
                        .activatable(true)
                        .build();
                    let btn = gtk::Button::builder()
                        .label(gettext("View Stories…"))
                        .valign(gtk::Align::Center)
                        .build();
                    btn.add_css_class("suggested-action");
                    btn.add_css_class("pill");
                    btn.connect_clicked(clone!(#[weak] obj, #[weak] session, move |_| {
                        let parent = obj.upcast_ref::<gtk::Window>();
                        ui::stories_window::present_stories_viewer(Some(parent), &session, Some(chat_id));
                    }));
                    row.add_suffix(&btn);
                    row.set_activatable_widget(Some(&btn));
                    obj.imp().info_list.append(&row);
                    obj.update_info_list_visibility();
                }
            }
        }));
    }

    pub(super) fn setup_user_info(&self, user: &model::User) {
        let imp = self.imp();

        if let tdlib::enums::UserType::Bot(_) = user.user_type().0 {
            imp.subtitle_label.set_text(Some(&gettext("bot")));
        } else {
            model::User::this_expression("status")
                .chain_closure::<String>(closure!(
                    |_: glib::Object, status: model::BoxedUserStatus| {
                        strings::user_status(&status.0)
                    }
                ))
                .bind(&*imp.subtitle_label, "text", Some(user));
        }

        if !user.phone_number().is_empty() {
            let val = format!("+{}", user.phone_number());
            let row = new_property_row(&gettext("Mobile"), &val);
            self.make_row_copyable(&row, &val);
            imp.info_list.append(&row);
        }

        if !user.username().is_empty() {
            let val = format!("@{}", user.username());
            let row = new_property_row(&gettext("Username"), &val);
            self.make_row_copyable(&row, &val);
            imp.info_list.append(&row);
            self.append_qr_code_row(&format!("https://t.me/{}", user.username()));
        }
        if !matches!(user.user_type().0, tdlib::enums::UserType::Bot(_))
            && self.chat().is_some_and(|c| !c.is_own_chat())
        {
            self.append_send_message_row(user.id());
            self.append_call_user_row(user.id());
            self.append_video_call_row(user.id());
            let in_secret_chat = self
                .chat()
                .is_some_and(|c| matches!(c.chat_type(), model::ChatType::Secret(_)));
            if !in_secret_chat {
                self.append_secret_chat_row(user.id());
            }
        } else if self.chat().is_some_and(|c| !c.is_own_chat()) {
            self.append_send_message_row(user.id());
        }

        self.update_info_list_visibility();

        if let Some(chat) = self.chat() {
            let client_id = chat.session_().client_().id();
            let user_id = user.id();
            utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
                if let Ok(tdlib::enums::UserFullInfo::UserFullInfo(full)) =
                    tdlib::functions::get_user_full_info(user_id, client_id).await
                {
                    if let Some(bio) = full.bio.filter(|b| !b.text.trim().is_empty()) {
                        let val = bio.text.trim();
                        let row = new_property_row(&gettext("Bio"), val);
                        obj.make_row_copyable(&row, val);
                        obj.imp().info_list.append(&row);
                    }
                    if full.group_in_common_count > 0 {
                        let row = new_property_row(
                            &gettext("Groups in Common"),
                            &full.group_in_common_count.to_string(),
                        );
                        obj.imp().info_list.append(&row);
                    }
                    obj.update_info_list_visibility();
                }
            }));
        }
    }

    pub(super) fn setup_basic_group_info(&self, basic_group: &model::BasicGroup) {
        let client_id = self.chat().unwrap().session_().client_().id();
        let basic_group_id = basic_group.id();
        let imp = self.imp();

        model::BasicGroup::this_expression("member-count")
            .chain_closure::<String>(closure!(|_: glib::Object, member_count: i32| {
                ngettext_f(
                    "{num} member",
                    "{num} members",
                    member_count as u32,
                    &[("num", &member_count.to_string())],
                )
            }))
            .bind(&*imp.subtitle_label, "text", Some(basic_group));

        self.update_info_list_visibility();

        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            let result = tdlib::functions::get_basic_group_full_info(basic_group_id, client_id).await;
            match result {
                Ok(tdlib::enums::BasicGroupFullInfo::BasicGroupFullInfo(full_info)) => {
                    obj.setup_basic_group_full_info(basic_group_id, full_info);
                }
                Err(e) => {
                    log::warn!("Failed to get basic group full info: {e:?}");
                }
            }
        }));
    }

    pub(super) fn setup_basic_group_full_info(
        &self,
        basic_group_id: i64,
        basic_group_full_info: tdlib::types::BasicGroupFullInfo,
    ) {
        let imp = self.imp();
        let description = basic_group_full_info.description.clone();

        if !basic_group_full_info.description.is_empty() {
            let val = &basic_group_full_info.description;
            let row = new_property_row(&gettext("Description"), val);
            self.make_row_copyable(&row, val);
            imp.info_list.append(&row);
        }

        self.append_group_admin_section(description);
        self.append_group_management_rows(None);
        self.start_member_browser(MemberSource::BasicGroup(basic_group_id));
        self.update_info_list_visibility();
    }

    pub(super) fn setup_supergroup_info(&self, supergroup: &model::Supergroup) {
        let client_id = self.chat().unwrap().session_().client_().id();
        let supergroup_id = supergroup.id();
        let is_channel = supergroup.is_channel();
        let imp = self.imp();

        model::Supergroup::this_expression("member-count")
            .chain_closure::<String>(closure!(|_: glib::Object, member_count: i32| {
                ngettext_f(
                    "{num} member",
                    "{num} members",
                    member_count as u32,
                    &[("num", &member_count.to_string())],
                )
            }))
            .bind(&*imp.subtitle_label, "text", Some(supergroup));

        if !supergroup.username().is_empty() {
            let val = format!("https://t.me/{}", supergroup.username());
            let row = new_property_row(&gettext("Link"), &val);
            self.make_row_copyable(&row, &val);
            imp.info_list.append(&row);
            self.append_qr_code_row(&val);
        }

        self.update_info_list_visibility();

        utils::spawn(clone!(#[weak(rename_to = obj)] self, async move {
            if let Ok(tdlib::enums::SupergroupFullInfo::SupergroupFullInfo(full_info)) =
                tdlib::functions::get_supergroup_full_info(supergroup_id, client_id).await
            {
                obj.setup_supergroup_full_info(full_info);
            }
            // Channels only list their members to administrators.
            if !is_channel || obj.current_user_can_admin() {
                obj.start_member_browser(MemberSource::Supergroup(supergroup_id));
            }
        }));
    }

    pub(super) fn setup_supergroup_full_info(&self, supergroup_full_info: tdlib::types::SupergroupFullInfo) {
        let imp = self.imp();
        let description = supergroup_full_info.description.clone();
        let slow_mode_delay = supergroup_full_info.slow_mode_delay;

        if !supergroup_full_info.description.is_empty() {
            let val = &supergroup_full_info.description;
            let row = new_property_row(&gettext("Description"), val);
            self.make_row_copyable(&row, val);
            imp.info_list.append(&row);
        }

        self.append_group_admin_section(description);
        self.append_group_management_rows(Some(slow_mode_delay));
        self.update_info_list_visibility();
    }

    /// Starts listing the members of the chat: a first page, then more on demand and a search.
    pub(super) fn start_member_browser(&self, source: MemberSource) {
        let imp = self.imp();
        imp.members.borrow_mut().source = Some(source);
        if !imp.members.borrow().wired {
            imp.members.borrow_mut().wired = true;
            imp.members_search_entry
                .connect_search_changed(clone!(#[weak(rename_to = obj)] self, move |entry| {
                    obj.imp().members.borrow_mut().query = entry.text().trim().to_string();
                    obj.reload_members();
                }));
            imp.members_more_button
                .connect_clicked(clone!(#[weak(rename_to = obj)] self, move |_| {
                    obj.load_more_members();
                }));
        }
        self.reload_members();
    }

    /// Lists the members again from the start (after a search or a role change).
    pub(super) fn reload_members(&self) {
        let imp = self.imp();
        {
            let mut pager = imp.members.borrow_mut();
            pager.offset = 0;
            pager.seq = pager.seq.wrapping_add(1);
            pager.loading = false;
        }
        imp.members_more_button.set_visible(false);
        self.load_more_members();
    }

    fn load_more_members(&self) {
        let Some(chat) = self.chat().cloned() else {
            return;
        };
        let imp = self.imp();
        let (source, offset, query, seq) = {
            let mut pager = imp.members.borrow_mut();
            if pager.loading {
                return;
            }
            let Some(source) = pager.source else {
                return;
            };
            pager.loading = true;
            (source, pager.offset, pager.query.clone(), pager.seq)
        };
        let client_id = chat.session_().client_().id();
        imp.members_more_button.set_sensitive(false);

        utils::spawn(clone!(#[weak(rename_to = obj)] self, #[weak] chat, async move {
            let page: Result<Vec<tdlib::types::ChatMember>, String> = match source {
                MemberSource::BasicGroup(basic_group_id) => {
                    let session = chat.session_();
                    let q = query.to_lowercase();
                    let matches = |m: &tdlib::types::ChatMember| {
                        q.is_empty()
                            || match &m.member_id {
                                tdlib::enums::MessageSender::User(u) => {
                                    session.try_user(u.user_id).is_some_and(|user| {
                                        strings::user_display_name(&user, true)
                                            .to_lowercase()
                                            .contains(&q)
                                    })
                                }
                                _ => false,
                            }
                    };
                    tdlib::functions::get_basic_group_full_info(basic_group_id, client_id)
                        .await
                        .map(|tdlib::enums::BasicGroupFullInfo::BasicGroupFullInfo(info)| {
                            info.members
                                .into_iter()
                                .filter(matches)
                                .skip(offset as usize)
                                .take(MEMBER_PAGE_SIZE as usize)
                                .collect()
                        })
                        .map_err(|e| e.message)
                }
                MemberSource::Supergroup(supergroup_id) => {
                    let filter = if query.is_empty() {
                        tdlib::enums::SupergroupMembersFilter::Recent
                    } else {
                        tdlib::enums::SupergroupMembersFilter::Search(
                            tdlib::types::SupergroupMembersFilterSearch { query },
                        )
                    };
                    tdlib::functions::get_supergroup_members(
                        supergroup_id,
                        Some(filter),
                        offset,
                        MEMBER_PAGE_SIZE,
                        client_id,
                    )
                    .await
                    .map(|tdlib::enums::ChatMembers::ChatMembers(m)| m.members)
                    .map_err(|e| e.message)
                }
            };

            let imp = obj.imp();
            if imp.members.borrow().seq != seq {
                // A newer search or reload took over.
                return;
            }
            imp.members.borrow_mut().loading = false;
            imp.members_more_button.set_sensitive(true);
            match page {
                Ok(members) => {
                    let fetched = members.len() as i32;
                    if offset == 0 {
                        while let Some(child) = imp.members_list.first_child() {
                            imp.members_list.remove(&child);
                        }
                    }
                    obj.append_member_rows(members);
                    imp.members.borrow_mut().offset = offset + fetched;
                    imp.members_more_button
                        .set_visible(fetched >= MEMBER_PAGE_SIZE);
                    let searching = !imp.members.borrow().query.is_empty();
                    imp.members_group
                        .set_visible(imp.members_list.first_child().is_some() || searching);
                }
                Err(message) => {
                    log::warn!("Could not load chat members: {message}");
                    imp.members_more_button.set_visible(offset > 0);
                    obj.imp()
                        .toast_overlay
                        .add_toast(utils::toast(&message));
                }
            }
        }));
    }

    fn append_member_rows(&self, members: Vec<tdlib::types::ChatMember>) {
        let Some(chat) = self.chat() else {
            return;
        };
        let session = chat.session_();
        let imp = self.imp();
        let own_status = self.own_member_status();
        let own_user_id = session.me_().id();

        for member in members {
            let tdlib::enums::MessageSender::User(u) = member.member_id else {
                continue;
            };
            let Some(user) = session.try_user(u.user_id) else {
                continue;
            };
            let name = strings::user_display_name(&user, true);
            // An admin's custom title is the member's tag now.
            let tag = member.tag.trim();
            let role = match &member.status {
                tdlib::enums::ChatMemberStatus::Creator(_) if tag.is_empty() => gettext("Owner"),
                tdlib::enums::ChatMemberStatus::Creator(_) => format!("{} · {tag}", gettext("Owner")),
                tdlib::enums::ChatMemberStatus::Administrator(_) if tag.is_empty() => {
                    gettext("Admin")
                }
                tdlib::enums::ChatMemberStatus::Administrator(_) => {
                    format!("{} · {tag}", gettext("Admin"))
                }
                _ => strings::user_status(&user.status().0),
            };

            let row = adw::ActionRow::builder()
                .title(utils::escape(&name))
                .subtitle(utils::escape(&role))
                .activatable(true)
                .build();
            let user_id = u.user_id;
            let client_id = session.client_().id();
            row.connect_activated(clone!(#[weak(rename_to = obj)] self, move |_| {
                let parent_win = obj.transient_for();
                obj.close();
                if let Some(win) = parent_win.and_downcast::<ui::Window>() {
                    utils::spawn(clone!(#[weak] win, async move {
                        let _ = tdlib::functions::create_private_chat(user_id, false, client_id).await;
                        win.select_chat(client_id, user_id);
                    }));
                }
            }));
            if user_id != own_user_id {
                let actions = own_status
                    .as_ref()
                    .map(|own| admin::member_actions(own, &member.status))
                    .unwrap_or_default();
                if actions.any() {
                    let admin_button = self.build_member_admin_button(&row, user_id, &name, actions, &member.status);
                    row.add_suffix(&admin_button);
                }
            }
            imp.members_list.append(&row);
        }
    }

    pub(super) fn append_qr_code_row(&self, link_url: &str) {
        let row = adw::ActionRow::builder()
            .title(gettext("Share QR Code"))
            .subtitle(utils::escape(link_url))
            .activatable(true)
            .build();
        row.add_suffix(&gtk::Image::from_icon_name("view-grid-symbolic"));
        let url_owned = link_url.to_string();
        row.connect_activated(clone!(#[weak(rename_to = obj)] self, move |_| {
            obj.show_qr_dialog(&url_owned);
        }));
        self.imp().info_list.append(&row);
    }

    pub(super) fn show_qr_dialog(&self, url: &str) {
        let parent: gtk::Window = self.clone().upcast();
        ui::helpers::show_qr_modal(Some(&parent), &gettext("Share QR Code"), url, "telegram_qr.png");
    }

    pub(super) fn append_send_message_row(&self, user_id: i64) {
        let row = adw::ActionRow::builder()
            .title(gettext("Send Message"))
            .subtitle(gettext("Open direct conversation"))
            .activatable(true)
            .build();
        row.add_suffix(&gtk::Image::from_icon_name("mail-send-symbolic"));
        row.connect_activated(clone!(#[weak(rename_to = obj)] self, move |_| {
            let Some(chat) = obj.chat() else {
                return;
            };
            let client_id = chat.session_().client_().id();
            let parent_win = obj.transient_for();
            obj.close();
            if let Some(win) = parent_win.and_downcast::<ui::Window>() {
                utils::spawn(clone!(#[weak] win, async move {
                    let _ = tdlib::functions::create_private_chat(user_id, false, client_id).await;
                    win.select_chat(client_id, user_id);
                }));
            }
        }));
        self.imp().info_list.append(&row);
    }

    fn start_call(&self, user_id: i64, is_video: bool) {
        if let Some(chat) = self.chat() {
            let parent = self.transient_for();
            ui::CallWindow::start_outgoing(parent.as_ref(), &chat.session_(), user_id, is_video);
            self.close();
        }
    }

    pub(super) fn append_call_user_row(&self, user_id: i64) {
        let row = adw::ActionRow::builder()
            .title(gettext("Start Voice Call"))
            .subtitle(gettext("Start native encrypted voice call"))
            .activatable(true)
            .build();
        row.add_suffix(&gtk::Image::from_icon_name("call-start-symbolic"));
        row.connect_activated(clone!(#[weak(rename_to = obj)] self, move |_| {
            obj.start_call(user_id, false);
        }));
        self.imp().info_list.append(&row);
    }

    pub(super) fn append_video_call_row(&self, user_id: i64) {
        let row = adw::ActionRow::builder()
            .title(gettext("Start Video Call"))
            .subtitle(gettext("Start native encrypted video call with camera and screen sharing"))
            .activatable(true)
            .build();
        row.add_suffix(&gtk::Image::from_icon_name("camera-video-symbolic"));
        row.connect_activated(clone!(#[weak(rename_to = obj)] self, move |_| {
            obj.start_call(user_id, true);
        }));
        self.imp().info_list.append(&row);
    }

    pub(super) fn append_secret_chat_row(&self, user_id: i64) {
        let row = adw::ActionRow::builder()
            .title(gettext("Start Secret Chat"))
            .subtitle(gettext("End-to-end encrypted, device-bound conversation"))
            .activatable(true)
            .build();
        row.add_suffix(&gtk::Image::from_icon_name("dialog-password-symbolic"));
        row.connect_activated(clone!(#[weak(rename_to = obj)] self, move |_| {
            let Some(chat) = obj.chat().cloned() else {
                return;
            };
            let client_id = chat.session_().client_().id();
            let parent_win = obj.transient_for();
            utils::spawn(clone!(#[weak] obj, async move {
                match tdlib::functions::create_new_secret_chat(user_id, client_id).await {
                    Ok(tdlib::enums::Chat::Chat(new_chat)) => {
                        let new_chat_id = new_chat.id;
                        obj.close();
                        if let Some(win) = parent_win.and_downcast::<ui::Window>() {
                            win.select_chat(client_id, new_chat_id);
                        }
                    }
                    Err(e) => {
                        obj.imp().toast_overlay.add_toast(utils::toast(
                            &gettext_f(
                                "Could not start secret chat: {error}",
                                &[("error", &e.message)],
                            ),
                        ));
                    }
                }
            }));
        }));
        self.imp().info_list.append(&row);
    }

    pub(super) fn populate_shared_lists(&self) {
        let Some(chat) = self.chat() else {
            return;
        };
        let chat_id = chat.id();
        let client_id = chat.session_().client_().id();

        self.load_filtered_messages(
            chat_id,
            client_id,
            tdlib::enums::SearchMessagesFilter::PhotoAndVideo,
            0,
            &self.imp().shared_media_list,
            &gettext("No shared photos or videos"),
        );
        self.load_filtered_messages(
            chat_id,
            client_id,
            tdlib::enums::SearchMessagesFilter::Document,
            0,
            &self.imp().shared_files_list,
            &gettext("No shared documents"),
        );
        self.load_filtered_messages(
            chat_id,
            client_id,
            tdlib::enums::SearchMessagesFilter::Url,
            0,
            &self.imp().shared_links_list,
            &gettext("No shared links"),
        );
    }

    pub(super) fn load_filtered_messages(
        &self,
        chat_id: i64,
        client_id: i32,
        filter: tdlib::enums::SearchMessagesFilter,
        from_message_id: i64,
        list_box: &gtk::ListBox,
        empty_text: &str,
    ) {
        let empty_str = empty_text.to_string();
        utils::spawn(clone!(#[weak(rename_to = obj)] self, #[weak] list_box, async move {
            let Ok(tdlib::enums::FoundChatMessages::FoundChatMessages(found)) =
                tdlib::functions::search_chat_messages(
                    chat_id,
                    None,
                    String::new(),
                    None,
                    from_message_id,
                    0,
                    40,
                    Some(filter.clone()),
                    client_id,
                )
                .await
            else {
                return;
            };

            if found.messages.is_empty() && from_message_id == 0 {
                let row = adw::ActionRow::builder()
                    .title(utils::escape(&empty_str))
                    .sensitive(false)
                    .build();
                list_box.append(&row);
                return;
            }

            let Some(chat) = obj.chat().cloned() else {
                return;
            };

            for raw_msg in found.messages {
                let msg_id = raw_msg.id;
                let ts = glib::DateTime::from_unix_utc(raw_msg.date.into())
                    .and_then(|t| t.to_local())
                    .and_then(|t| t.format("%Y-%m-%d %H:%M"))
                    .map(|s| s.to_string())
                    .unwrap_or_default();

                let (title, sub_detail, icon_name) = summarize_shared_item(&raw_msg.content, &ts);
                let row = adw::ActionRow::builder()
                    .title(utils::escape(&title))
                    .subtitle(utils::escape(&sub_detail))
                    .activatable(true)
                    .build();
                row.add_prefix(&gtk::Image::from_icon_name(icon_name));
                row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));

                let chat_clone = chat.clone();
                row.connect_activated(clone!(#[weak] obj, move |_| {
                    let parent_win = obj.transient_for();
                    obj.close();
                    if let Some(win) = parent_win.and_downcast::<ui::Window>() {
                        if let Some(session_ui) = find_active_session(&win) {
                            session_ui.select_chat_and_message(chat_clone.id(), msg_id);
                        }
                    }
                }));
                list_box.append(&row);
            }

            // More results exist: offer the next page below the last row.
            if found.next_from_message_id != 0 {
                let next_from = found.next_from_message_id;
                let more_row = adw::ActionRow::builder()
                    .title(gettext("Show More"))
                    .activatable(true)
                    .build();
                more_row.add_suffix(&gtk::Image::from_icon_name("view-more-symbolic"));
                let empty_for_next = empty_str.clone();
                more_row.connect_activated(clone!(#[weak] obj, #[weak] list_box, move |row| {
                    list_box.remove(row);
                    obj.load_filtered_messages(
                        chat_id,
                        client_id,
                        filter.clone(),
                        next_from,
                        &list_box,
                        &empty_for_next,
                    );
                }));
                list_box.append(&more_row);
            }
        }));
    }

    pub(super) fn update_info_list_visibility(&self) {
        let info_list = &self.imp().info_list;
        info_list.set_visible(info_list.first_child().is_some());
    }

    pub(super) fn make_row_copyable(&self, action_row: &adw::ActionRow, raw_value: &str) {
        let copy_val = raw_value.to_string();
        action_row.set_activatable(true);
        action_row.add_suffix(&gtk::Image::from_icon_name("edit-copy-symbolic"));
        action_row.connect_activated(clone!(#[weak(rename_to = obj)] self, move |action_row| {
            action_row.clipboard().set_text(&copy_val);

            let toast = utils::toast(&gettext("Copied to clipboard"));
            obj.imp().toast_overlay.add_toast(toast);
        }));
    }

    pub(crate) fn chat(&self) -> Option<&model::Chat> {
        self.imp().chat.get()
    }
}

pub(super) fn summarize_shared_item(content: &tdlib::enums::MessageContent, ts: &str) -> (String, String, &'static str) {
    use tdlib::enums::MessageContent::*;
    match content {
        MessagePhoto(p) => {
            let cap = p.caption.text.lines().next().unwrap_or("").trim();
            let title = if cap.is_empty() { gettext("Photo") } else { cap.to_string() };
            (title, ts.to_string(), "image-x-generic-symbolic")
        }
        MessageVideo(v) => {
            let cap = v.caption.text.lines().next().unwrap_or("").trim();
            let title = if !v.video.file_name.is_empty() {
                crate::utils::sanitize_file_name_for_display(&v.video.file_name)
            } else if !cap.is_empty() {
                cap.to_string()
            } else {
                gettext("Video")
            };
            let size = glib::format_size(v.video.video.size.max(v.video.video.expected_size).max(0) as u64);
            (title, format!("{size} · {ts}"), "video-x-generic-symbolic")
        }
        MessageDocument(d) => {
            let name = if d.document.file_name.is_empty() {
                gettext("Document")
            } else {
                crate::utils::sanitize_file_name_for_display(&d.document.file_name)
            };
            let size = glib::format_size(
                d.document.document.size.max(d.document.document.expected_size).max(0) as u64,
            );
            (name, format!("{size} · {ts}"), "x-office-document-symbolic")
        }
        MessageText(t) => {
            let first_line = t.text.text.lines().next().unwrap_or("").trim().to_string();
            let url = t
                .text
                .entities
                .iter()
                .find_map(|e| match &e.r#type {
                    tdlib::enums::TextEntityType::TextUrl(u) => Some(u.url.clone()),
                    _ => None,
                })
                .unwrap_or_else(|| ts.to_string());
            (
                if first_line.is_empty() { gettext("Link") } else { first_line },
                if url == ts { ts.to_string() } else { format!("{url} · {ts}") },
                "insert-link-symbolic",
            )
        }
        _ => (gettext("Shared item"), ts.to_string(), "mail-attachment-symbolic"),
    }
}

pub(super) fn find_active_session(win: &ui::Window) -> Option<ui::Session> {
    pub(super) fn walk(w: &gtk::Widget) -> Option<ui::Session> {
        for child in utils::ChildIter::from(w) {
            if let Some(s) = child.downcast_ref::<ui::Session>() {
                return Some(s.clone());
            }
            if let Some(s) = walk(&child) {
                return Some(s);
            }
        }
        None
    }
    walk(win.upcast_ref())
}

pub(super) fn new_property_row(title: &str, subtitle: &str) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(utils::escape(title))
        .subtitle(utils::escape(subtitle))
        .build();
    row.add_css_class("property");
    row
}

#[allow(clippy::needless_update)]
pub(super) fn administrator_status() -> tdlib::enums::ChatMemberStatus {
    tdlib::enums::ChatMemberStatus::Administrator(tdlib::types::ChatMemberStatusAdministrator {
        can_be_edited: true,
        rights: tdlib::types::ChatAdministratorRights {
            can_manage_chat: true,
            can_change_info: true,
            can_post_messages: true,
            can_edit_messages: true,
            can_delete_messages: true,
            can_invite_users: true,
            can_restrict_members: true,
            can_pin_messages: true,
            can_manage_topics: true,
            can_promote_members: false,
            can_manage_video_chats: true,
            is_anonymous: false,
            ..Default::default()
        },
    })
}

const SLOW_MODE_SECONDS: [i32; 7] = [0, 10, 30, 60, 300, 900, 3600];
const INVITE_EXPIRY_SECONDS: [i32; 5] = [0, 3600, 86_400, 604_800, 2_592_000];

use crate::ui::helpers::icon_only_button;

pub(super) fn append_join_request_row(
    obj: &ChatInfoWindow,
    list: &gtk::ListBox,
    session: &model::ClientStateSession,
    request: tdlib::types::ChatJoinRequest,
    chat_id: i64,
    client_id: i32,
    toast_overlay: &adw::ToastOverlay,
) {
    let user_id = request.user_id;
    let (name, subtitle) = if let Some(user) = session.try_user(user_id) {
        let display_name = strings::user_display_name(&user, true);
        let mut parts: Vec<String> = Vec::new();
        if !user.username().is_empty() {
            parts.push(format!("@{}", user.username()));
        }
        if !request.bio.trim().is_empty() {
            parts.push(request.bio.trim().to_string());
        }
        let subtitle = if parts.is_empty() {
            gettext("Wants to join")
        } else {
            parts.join(" · ")
        };
        (display_name, subtitle)
    } else {
        let subtitle = if request.bio.trim().is_empty() {
            gettext("Wants to join")
        } else {
            request.bio.trim().to_string()
        };
        (format!("User #{user_id}"), subtitle)
    };

    let row = adw::ActionRow::builder()
        .title(utils::escape(&name))
        .subtitle(utils::escape(&subtitle))
        .build();
    row.set_subtitle_lines(2);

    for (label, approve) in [(gettext("Approve"), true), (gettext("Decline"), false)] {
        let button = gtk::Button::with_label(&label);
        button.add_css_class("pill");
        if approve {
            button.add_css_class("suggested-action");
        } else {
            button.add_css_class("destructive-action");
        }
        button.set_valign(gtk::Align::Center);
        button.connect_clicked(clone!(#[weak] obj, #[weak] list, #[weak] toast_overlay, #[weak] row, move |_| {
                utils::spawn(clone!(#[weak] obj, #[weak] list, #[weak] toast_overlay, #[weak] row, async move {
                        match tdlib::functions::process_chat_join_request(
                            chat_id,
                            user_id,
                            approve,
                            client_id,
                        )
                        .await
                        {
                            Ok(()) => {
                                list.remove(&row);
                                toast_overlay.add_toast(utils::toast(&if approve {
                                    gettext("Join request approved")
                                } else {
                                    gettext("Join request declined")
                                }));
                                if approve {
                                    obj.reload_members();
                                }
                            }
                            Err(e) => {
                                toast_overlay.add_toast(utils::toast(&gettext_f(
                                    "Could not process join request: {error}",
                                    &[("error", &e.message)],
                                )));
                            }
                        }
                    }
                ));
            }
        ));
        row.add_suffix(&button);
    }

    list.append(&row);
}

#[cfg(feature = "qa")]
pub(super) fn show_demo_qr_dialog(parent: &gtk::Window, url: &str, _toast_overlay: &adw::ToastOverlay) {
    ui::helpers::show_qr_modal(Some(parent), &gettext("Invite Link QR Code"), url, "invite_qr.png");
}


const MEMBER_PAGE_SIZE: i32 = 40;

/// Where the member list comes from: a basic group sends them all with its full info, which
/// TDLib keeps up to date; a supergroup is paged from the server.
#[derive(Clone, Copy, Debug)]
pub(super) enum MemberSource {
    BasicGroup(i64),
    Supergroup(i64),
}

/// State of the paged, searchable member list.
#[derive(Debug, Default)]
pub(super) struct MemberPager {
    source: Option<MemberSource>,
    offset: i32,
    query: String,
    /// Bumped by every reload so an older answer is dropped.
    seq: u64,
    loading: bool,
    wired: bool,
}
