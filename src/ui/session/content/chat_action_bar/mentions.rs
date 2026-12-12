//! `@` mentions in the composer: while the word at the cursor starts with `@` in a group,
//! the members it matches are listed above the entry (TDLib `searchChatMembers`). Up and
//! Down move through them, Enter or Tab inserts one, Escape closes the list.

use gtk::gdk;
use gtk::glib::translate::FromGlib;

use super::*;

/// A member offered for the `@` word being typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MentionCandidate {
    pub(crate) user_id: i64,
    pub(crate) name: String,
    pub(crate) username: String,
}

/// How long typing must pause before the members are searched.
const MENTION_SEARCH_DELAY: std::time::Duration = std::time::Duration::from_millis(120);
const MENTION_LIMIT: i32 = 20;

impl ChatActionBar {
    pub(super) fn setup_mentions(&self) {
        let entry = self.imp().message_entry.get();
        entry.connect_closure(
            "mention-query-changed",
            false,
            glib::closure_local!(#[watch(rename_to = obj)] self, move |_: ui::MessageEntry, active: bool, query: String| {
                obj.on_mention_query(active.then_some(query));
            }),
        );
        entry.connect_closure(
            "completion-key",
            false,
            glib::closure_local!(#[watch(rename_to = obj)] self, move |_: ui::MessageEntry, keyval: u32| -> bool {
                // SAFETY: the keyval comes from a GDK key event.
                obj.mention_key(unsafe { gdk::Key::from_glib(keyval) })
            }),
        );
    }

    /// Groups list their members; other chats have no one to mention.
    fn chat_has_members(chat: &model::Chat) -> bool {
        match chat.chat_type() {
            model::ChatType::BasicGroup(_) => true,
            model::ChatType::Supergroup(sg) => !sg.is_channel(),
            _ => false,
        }
    }

    /// After a chat switch: nothing of the last chat's list stays, and the new chat's draft
    /// is searched in the new chat.
    pub(super) fn reset_mentions(&self) {
        self.hide_mentions();
        self.on_mention_query(self.imp().message_entry.current_mention_query());
    }

    fn on_mention_query(&self, query: Option<String>) {
        let imp = self.imp();
        let seq = imp.mention_seq.get().wrapping_add(1);
        imp.mention_seq.set(seq);
        // Until the new query's members arrive the shown ones are stale: dimmed, and not picked.
        imp.mention_ready.set(false);
        if let Some((_, list)) = imp.mention_popover.borrow().as_ref() {
            list.set_sensitive(false);
        }
        let chat = self.chat();
        // The QA sandbox has no chat; it stands in for a group and supplies the members itself.
        let group = chat.as_ref().is_some_and(Self::chat_has_members) || imp.mention_qa_group.get();
        let (Some(query), true) = (query, group) else {
            self.hide_mentions();
            return;
        };
        let Some(chat) = chat else {
            return;
        };
        glib::timeout_add_local_once(
            MENTION_SEARCH_DELAY,
            clone!(#[weak(rename_to = obj)] self, #[weak] chat, move || {
                if obj.imp().mention_seq.get() != seq {
                    return;
                }
                utils::spawn(clone!(#[weak] obj, #[weak] chat, async move {
                    let candidates = search_members(&chat, query).await;
                    if obj.imp().mention_seq.get() == seq && obj.chat().as_ref() == Some(&chat) {
                        obj.show_mentions(candidates);
                    }
                }));
            }),
        );
    }

    /// Lists `candidates` above the entry, the first selected; none hides the list.
    pub(crate) fn show_mentions(&self, candidates: Vec<MentionCandidate>) {
        let imp = self.imp();
        if candidates.is_empty() {
            self.hide_mentions();
            return;
        }
        let entry = imp.message_entry.get();
        // Cloned out first: building the list stores it in the same cell.
        let existing = imp.mention_popover.borrow().clone();
        let (popover, list) = existing.unwrap_or_else(|| {
            let list = gtk::ListBox::builder()
                .selection_mode(gtk::SelectionMode::Single)
                .css_classes(["navigation-sidebar", "mention-list"])
                .build();
            let scroller = gtk::ScrolledWindow::builder()
                .hscrollbar_policy(gtk::PolicyType::Never)
                .propagate_natural_height(true)
                .max_content_height(280)
                .child(&list)
                .build();
            // Not focusable and not closing on outside clicks: typing goes on in the entry,
            // which hands the picking keys over (see `mention_key`).
            let popover = gtk::Popover::builder()
                .has_arrow(false)
                .autohide(false)
                .can_focus(false)
                .position(gtk::PositionType::Top)
                .halign(gtk::Align::Start)
                .child(&scroller)
                .css_classes(["mention-popover"])
                .build();
            popover.set_parent(&entry);
            list.connect_row_activated(clone!(#[weak(rename_to = obj)] self, move |_, row| {
                obj.insert_mention(row.index());
            }));
            imp.mention_popover
                .replace(Some((popover.clone(), list.clone())));
            (popover, list)
        });

        while let Some(row) = list.first_child() {
            list.remove(&row);
        }
        for candidate in &candidates {
            let name = gtk::Label::builder()
                .label(&candidate.name)
                .xalign(0.0)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .css_classes(["heading"])
                .build();
            let row_box = gtk::Box::builder().spacing(8).build();
            row_box.append(&name);
            if !candidate.username.is_empty() {
                row_box.append(
                    &gtk::Label::builder()
                        .label(format!("@{}", candidate.username))
                        .xalign(0.0)
                        .ellipsize(gtk::pango::EllipsizeMode::End)
                        .css_classes(["dim-label"])
                        .build(),
                );
            }
            list.append(&row_box);
        }
        list.select_row(list.row_at_index(0).as_ref());
        list.set_sensitive(true);
        imp.mention_candidates.replace(candidates);
        imp.mention_ready.set(true);

        let width = entry.width().clamp(240, 380);
        popover.set_size_request(width, -1);
        popover.set_pointing_to(Some(&gdk::Rectangle::new(0, 0, width, 1)));
        if !popover.is_visible() {
            popover.popup();
        }
    }

    pub(super) fn hide_mentions(&self) {
        let imp = self.imp();
        imp.mention_ready.set(false);
        imp.mention_candidates.borrow_mut().clear();
        if let Some((popover, _)) = imp.mention_popover.borrow().as_ref() {
            popover.popdown();
        }
    }

    fn mentions_shown(&self) -> bool {
        self.imp()
            .mention_popover
            .borrow()
            .as_ref()
            .is_some_and(|(popover, _)| popover.is_visible())
            && !self.imp().mention_candidates.borrow().is_empty()
    }

    /// The picking keys while the list is shown; false lets the entry handle the key.
    pub(crate) fn mention_key(&self, key: gdk::Key) -> bool {
        if !self.mentions_shown() {
            return false;
        }
        let Some(list) = self.imp().mention_popover.borrow().as_ref().map(|(_, l)| l.clone())
        else {
            return false;
        };
        if !self.imp().mention_ready.get() {
            // A stale list: Escape closes it; the picking keys do nothing (Enter does not send).
            if key == gdk::Key::Escape {
                self.imp().mention_seq.set(self.imp().mention_seq.get().wrapping_add(1));
                self.hide_mentions();
            }
            return true;
        }
        let count = self.imp().mention_candidates.borrow().len() as i32;
        let current = list.selected_row().map_or(0, |r| r.index());
        match key {
            gdk::Key::Up | gdk::Key::Down => {
                let step = if key == gdk::Key::Up { -1 } else { 1 };
                let next = (current + step).rem_euclid(count);
                if let Some(row) = list.row_at_index(next) {
                    list.select_row(Some(&row));
                    scroll_into_view(&list, &row);
                }
                true
            }
            gdk::Key::Return | gdk::Key::KP_Enter | gdk::Key::Tab => {
                self.insert_mention(current);
                true
            }
            gdk::Key::Escape => {
                self.imp().mention_seq.set(self.imp().mention_seq.get().wrapping_add(1));
                self.hide_mentions();
                true
            }
            _ => false,
        }
    }

    fn insert_mention(&self, index: i32) {
        if !self.imp().mention_ready.get() {
            return;
        }
        let candidate = usize::try_from(index)
            .ok()
            .and_then(|i| self.imp().mention_candidates.borrow().get(i).cloned());
        self.hide_mentions();
        if let Some(c) = candidate {
            let entry = self.imp().message_entry.get();
            entry.complete_mention(c.user_id, &c.username, &c.name);
            entry.grab_focus();
        }
    }

    /// Lets the chatless QA composer behave as in a group (no search is made).
    #[cfg(feature = "qa")]
    pub(crate) fn qa_mentions_as_group(&self) {
        self.imp().mention_qa_group.set(true);
    }

    /// The message entry and the suggestion list, for the QA sandbox.
    #[cfg(feature = "qa")]
    pub(crate) fn qa_mention_widgets(&self) -> (ui::MessageEntry, Option<gtk::Popover>) {
        let imp = self.imp();
        (
            imp.message_entry.get(),
            imp.mention_popover.borrow().as_ref().map(|(p, _)| p.clone()),
        )
    }

    /// The suggestion list as the QA sandbox sees it.
    #[cfg(feature = "qa")]
    pub(crate) fn qa_mention_state(&self) -> serde_json::Value {
        let imp = self.imp();
        let entry = imp.message_entry.get();
        let popover = imp.mention_popover.borrow().as_ref().map(|(p, _)| p.clone());
        let selected = imp
            .mention_popover
            .borrow()
            .as_ref()
            .and_then(|(_, l)| l.selected_row())
            .map_or(-1, |r| r.index());
        // The anchor GDK placed the list with: North of the entry unless it had to flip below.
        let above_entry = popover
            .as_ref()
            .and_then(|p| p.surface())
            .and_then(|s| s.downcast::<gdk::Popup>().ok())
            .is_some_and(|popup| {
                matches!(
                    popup.rect_anchor(),
                    gdk::Gravity::North | gdk::Gravity::NorthWest | gdk::Gravity::NorthEast
                ) && matches!(
                    popup.surface_anchor(),
                    gdk::Gravity::South | gdk::Gravity::SouthWest | gdk::Gravity::SouthEast
                )
            });
        serde_json::json!({
            "shown": self.mentions_shown(),
            "mapped": popover.as_ref().is_some_and(|p| p.is_mapped()),
            "above_entry": above_entry,
            "entry_has_focus": entry.has_focus() || entry.focus_child().is_some(),
            "candidates": imp.mention_candidates.borrow().iter().map(|c| c.name.clone()).collect::<Vec<_>>(),
            "selected": selected,
            "ready": imp.mention_ready.get(),
        })
    }
}

/// Scrolls the list so that `row` is in view, without taking the focus from the entry.
fn scroll_into_view(list: &gtk::ListBox, row: &gtk::ListBoxRow) {
    let Some(scroller) = list.ancestor(gtk::ScrolledWindow::static_type()).and_downcast::<gtk::ScrolledWindow>()
    else {
        return;
    };
    let Some(bounds) = row.compute_bounds(list) else {
        return;
    };
    let adj = scroller.vadjustment();
    let (top, bottom) = (f64::from(bounds.y()), f64::from(bounds.y() + bounds.height()));
    if top < adj.value() {
        adj.set_value(top);
    } else if bottom > adj.value() + adj.page_size() {
        adj.set_value(bottom - adj.page_size());
    }
}

/// The group's members matching `query` (first name, last name or username), without the
/// account itself and deleted accounts.
async fn search_members(chat: &model::Chat, query: String) -> Vec<MentionCandidate> {
    let session = chat.session_();
    let client_id = session.client_().id();
    let me = session.me_().id();
    let Ok(tdlib::enums::ChatMembers::ChatMembers(members)) =
        tdlib::functions::search_chat_members(chat.id(), query, MENTION_LIMIT, None, client_id)
            .await
    else {
        return Vec::new();
    };
    members
        .members
        .into_iter()
        .filter_map(|member| match member.member_id {
            tdlib::enums::MessageSender::User(u) if u.user_id != me => session.try_user(u.user_id),
            _ => None,
        })
        .filter(|user| !matches!(user.user_type().0, tdlib::enums::UserType::Deleted))
        .map(|user| MentionCandidate {
            user_id: user.id(),
            name: strings::user_display_name(&user, true),
            username: user.username(),
        })
        .collect()
}
