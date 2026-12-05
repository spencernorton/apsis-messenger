//! Chat management shared by the chat list's right-click menu and the chat's own menu:
//! clear history, delete a chat, leave a group or channel, and delete a group or channel
//! for everyone. The choices follow Telegram's clients: what TDLib reports in
//! `chat.can_be_deleted_only_for_self` / `chat.can_be_deleted_for_all_users` (read fresh
//! with `getChat` when the dialog opens, since TDLib sends no update for them) decides
//! whether "also for <name>" or "delete for everyone" is offered.

use adw::prelude::*;
use gettextrs::gettext;
use gtk::glib;

use crate::i18n::gettext_f;
use crate::model;
use crate::ui;
use crate::utils;

/// What a chat is, as far as removing it goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChatKind {
    Saved,
    Private,
    Secret,
    Group,
    Channel,
}

/// The removal entry a chat offers in menus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Removal {
    /// Saved Messages, private and secret chats, and groups or channels already left.
    DeleteChat,
    LeaveGroup,
    LeaveChannel,
}

pub(crate) fn chat_kind(chat: &model::Chat) -> ChatKind {
    if chat.is_own_chat() {
        return ChatKind::Saved;
    }
    match chat.chat_type() {
        model::ChatType::Private(_) => ChatKind::Private,
        model::ChatType::Secret(_) => ChatKind::Secret,
        model::ChatType::BasicGroup(_) => ChatKind::Group,
        model::ChatType::Supergroup(sg) => {
            if sg.is_channel() {
                ChatKind::Channel
            } else {
                ChatKind::Group
            }
        }
    }
}

/// Whether the account is still in a group or channel (always true for one-to-one chats).
pub(crate) fn is_member(chat: &model::Chat) -> bool {
    let status = match chat.chat_type() {
        model::ChatType::BasicGroup(bg) => bg.status().0,
        model::ChatType::Supergroup(sg) => sg.status().0,
        _ => return true,
    };
    member_status_is_member(&status)
}

fn member_status_is_member(status: &tdlib::enums::ChatMemberStatus) -> bool {
    use tdlib::enums::ChatMemberStatus::*;
    match status {
        Creator(c) => c.is_member,
        Administrator(_) | Member(_) => true,
        Restricted(r) => r.is_member,
        Left | Banned(_) => false,
    }
}

pub(crate) fn removal_for(chat: &model::Chat) -> Removal {
    removal_for_kind(chat_kind(chat), is_member(chat))
}

pub(crate) fn removal_for_kind(kind: ChatKind, member: bool) -> Removal {
    match kind {
        ChatKind::Group if member => Removal::LeaveGroup,
        ChatKind::Channel if member => Removal::LeaveChannel,
        _ => Removal::DeleteChat,
    }
}

/// TDLib's deletion flags for a chat, read fresh (the model's copy when that fails).
/// `(only_for_self, for_all_users)`.
async fn deletion_flags(chat: &model::Chat) -> (bool, bool) {
    let client_id = chat.session_().client_().id();
    match tdlib::functions::get_chat(chat.id(), client_id).await {
        Ok(tdlib::enums::Chat::Chat(td)) => {
            let flags = (td.can_be_deleted_only_for_self, td.can_be_deleted_for_all_users);
            chat.set_deletion_flags(flags);
            flags
        }
        Err(e) => {
            log::warn!("getChat {} for deletion flags failed: {}", chat.id(), e.message);
            chat.deletion_flags()
        }
    }
}

fn peer_name(chat: &model::Chat) -> String {
    match chat.chat_type() {
        model::ChatType::Private(user) => user.first_name(),
        model::ChatType::Secret(secret) => secret
            .user()
            .map(|u| u.first_name())
            .unwrap_or_else(|| chat.title()),
        _ => chat.title(),
    }
}

/// Clears the chat's selection when the chat being removed is open, so the content pane
/// does not keep showing a chat that left the list.
fn unselect_if_open(widget: &gtk::Widget, chat: &model::Chat) {
    if let Some(session) = widget
        .ancestor(ui::Session::static_type())
        .and_downcast::<ui::Session>()
    {
        session.unselect_chat_if(chat.id());
    } else if let Some(sidebar) = widget
        .ancestor(ui::Sidebar::static_type())
        .and_downcast::<ui::Sidebar>()
    {
        if sidebar.selected_chat().is_some_and(|c| c.id() == chat.id()) {
            sidebar.set_selected_chat(Option::<model::Chat>::None);
        }
    }
}

fn also_check(label: &str) -> gtk::CheckButton {
    let check = gtk::CheckButton::with_label(label);
    check.set_halign(gtk::Align::Center);
    check.add_css_class("chat-action-also");
    check
}

/// Whether TDLib lets the chat's history be deleted at all (by the flags last known).
/// Clearing and deleting a one-to-one chat (or a left basic group) both need it.
pub(crate) fn can_clear_history(chat: &model::Chat) -> bool {
    let (only_for_self, for_all) = chat.deletion_flags();
    only_for_self || for_all
}

/// Re-reads TDLib's deletion flags (TDLib sends no update for them); the chat emits
/// `deletion-flags-changed` when they differ, and the menus recompute.
pub(crate) fn refresh_deletion_flags(chat: &model::Chat) {
    let chat = chat.clone();
    utils::spawn(async move {
        let client_id = chat.session_().client_().id();
        if let Ok(tdlib::enums::Chat::Chat(td)) = tdlib::functions::get_chat(chat.id(), client_id).await {
            chat.set_deletion_flags((td.can_be_deleted_only_for_self, td.can_be_deleted_for_all_users));
        }
    });
}

/// Whether the chat's removal entry can be carried out: leaving always can; deleting
/// needs TDLib's leave to delete the history.
pub(crate) fn can_remove(chat: &model::Chat) -> bool {
    removal_for(chat) != Removal::DeleteChat || can_clear_history(chat)
}

/// How a history deletion must be sent, from TDLib's two flags.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Revoke {
    /// Only for this account.
    Never,
    /// For this account, or for everyone if the user asks.
    Optional,
    /// Only possible for everyone (an active secret chat, for example).
    Always,
}

pub(crate) fn revoke_rule(only_for_self: bool, for_all: bool) -> Option<Revoke> {
    match (only_for_self, for_all) {
        (true, true) => Some(Revoke::Optional),
        (true, false) => Some(Revoke::Never),
        (false, true) => Some(Revoke::Always),
        (false, false) => None,
    }
}

/// "Clear History…": removes every message but keeps the chat in the list.
pub(crate) async fn confirm_clear_history(widget: &gtk::Widget, chat: &model::Chat) {
    let (only_for_self, for_all) = deletion_flags(chat).await;
    let Some(rule) = revoke_rule(only_for_self, for_all) else {
        utils::show_toast(widget, gettext("This chat's history can't be cleared"));
        return;
    };
    let kind = chat_kind(chat);
    let one_to_one = matches!(kind, ChatKind::Private | ChatKind::Secret);
    let body = match (kind, rule) {
        (ChatKind::Saved, _) => {
            gettext("All messages in Saved Messages will be deleted. This cannot be undone.")
        }
        (_, Revoke::Always) if one_to_one => gettext_f(
            "All messages in “{chat}” will be deleted for you and {name}. This cannot be undone.",
            &[("chat", &chat.title()), ("name", &peer_name(chat))],
        ),
        (_, Revoke::Always) => gettext_f(
            "All messages in “{chat}” will be deleted for everyone. This cannot be undone.",
            &[("chat", &chat.title())],
        ),
        _ => gettext_f(
            "All messages in “{chat}” will be deleted for you. This cannot be undone.",
            &[("chat", &chat.title())],
        ),
    };
    let dialog = adw::AlertDialog::new(Some(&gettext("Clear History?")), Some(&body));
    dialog.add_responses(&[("cancel", &gettext("_Cancel")), ("clear", &gettext("C_lear History"))]);
    dialog.set_response_appearance("clear", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");

    let revoke_check = (rule == Revoke::Optional && one_to_one)
        .then(|| also_check(&gettext_f("Also clear for {name}", &[("name", &peer_name(chat))])));
    if let Some(check) = &revoke_check {
        dialog.set_extra_child(Some(check));
    }

    if dialog.choose_future(widget).await != "clear" || crate::ui::app_is_locked() {
        return;
    }
    let revoke = rule == Revoke::Always || revoke_check.is_some_and(|c| c.is_active());
    let client_id = chat.session_().client_().id();
    match tdlib::functions::delete_chat_history(chat.id(), false, revoke, client_id).await {
        Ok(()) => utils::show_toast(widget, gettext("History cleared")),
        Err(e) => {
            log::warn!("deleteChatHistory {} failed: {}", chat.id(), e.message);
            utils::show_toast(
                widget,
                gettext_f("Could not clear history: {error}", &[("error", &e.message)]),
            );
        }
    }
}

/// "Delete Chat…", "Leave Group…" or "Leave Channel…", as `removal_for` names it.
pub(crate) async fn confirm_remove_chat(widget: &gtk::Widget, chat: &model::Chat) {
    let (only_for_self, for_all) = deletion_flags(chat).await;
    let rule = revoke_rule(only_for_self, for_all);
    let kind = chat_kind(chat);
    let member = is_member(chat);
    let removal = removal_for_kind(kind, member);
    if removal == Removal::DeleteChat && rule.is_none() {
        utils::show_toast(widget, gettext("This chat can't be deleted"));
        return;
    }
    let title = chat.title();

    let (heading, body, confirm) = match (removal, kind) {
        (Removal::LeaveGroup, _) => (
            gettext("Leave Group?"),
            gettext_f(
                "You will leave “{chat}” and it will be removed from your chat list.",
                &[("chat", &title)],
            ),
            gettext("_Leave Group"),
        ),
        (Removal::LeaveChannel, _) => (
            gettext("Leave Channel?"),
            gettext_f(
                "You will leave “{chat}” and it will be removed from your chat list.",
                &[("chat", &title)],
            ),
            gettext("_Leave Channel"),
        ),
        (Removal::DeleteChat, ChatKind::Secret) => (
            gettext("Delete Secret Chat?"),
            gettext_f(
                "The secret chat with {name} will be closed and its messages deleted on this device. This cannot be undone.",
                &[("name", &peer_name(chat))],
            ),
            gettext("_Delete Chat"),
        ),
        (Removal::DeleteChat, ChatKind::Saved) => (
            gettext("Delete Saved Messages?"),
            gettext("Every saved message will be deleted and the chat removed from your list. This cannot be undone."),
            gettext("_Delete Chat"),
        ),
        (Removal::DeleteChat, _) => (
            gettext("Delete Chat?"),
            gettext_f(
                "The chat with “{chat}” will be deleted from your chat list along with its history. This cannot be undone.",
                &[("chat", &title)],
            ),
            gettext("_Delete Chat"),
        ),
    };

    let dialog = adw::AlertDialog::new(Some(&heading), Some(&body));
    dialog.add_responses(&[("cancel", &gettext("_Cancel")), ("remove", &confirm)]);
    dialog.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
    // Owners of a group or channel may delete it for every member, as Telegram offers.
    let can_delete_for_everyone =
        for_all && member && matches!(kind, ChatKind::Group | ChatKind::Channel);
    if can_delete_for_everyone {
        dialog.add_response("everyone", &gettext("Delete for _Everyone"));
        dialog.set_response_appearance("everyone", adw::ResponseAppearance::Destructive);
    }
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");

    let revoke_check = (rule == Some(Revoke::Optional) && kind == ChatKind::Private)
        .then(|| also_check(&gettext_f("Also delete for {name}", &[("name", &peer_name(chat))])));
    if let Some(check) = &revoke_check {
        dialog.set_extra_child(Some(check));
    }

    let response = dialog.choose_future(widget).await;
    if (response != "remove" && response != "everyone") || crate::ui::app_is_locked() {
        return;
    }
    // When TDLib allows deleting this history only for everyone, it is sent that way.
    let revoke = rule == Some(Revoke::Always) || revoke_check.is_some_and(|c| c.is_active());
    let client_id = chat.session_().client_().id();
    let chat_id = chat.id();

    let result = if response == "everyone" {
        tdlib::functions::delete_chat(chat_id, client_id).await
    } else {
        match removal {
            Removal::LeaveGroup | Removal::LeaveChannel => {
                let left = tdlib::functions::leave_chat(chat_id, client_id).await;
                // A basic group stays listed after leaving; Telegram's "Delete and leave"
                // also removes it (best effort: the leave is what matters). Supergroups
                // and channels leave the list on their own.
                if left.is_ok() && matches!(chat.chat_type(), model::ChatType::BasicGroup(_)) {
                    if let Err(e) =
                        tdlib::functions::delete_chat_history(chat_id, true, false, client_id).await
                    {
                        log::warn!("removing left group {chat_id} from the list failed: {}", e.message);
                    }
                }
                left
            }
            Removal::DeleteChat => {
                if let model::ChatType::Secret(secret) = chat.chat_type() {
                    if !matches!(secret.state(), model::SecretChatState::Closed) {
                        if let Err(e) =
                            tdlib::functions::close_secret_chat(secret.id(), client_id).await
                        {
                            log::warn!("closeSecretChat {} failed: {}", secret.id(), e.message);
                        }
                    }
                }
                tdlib::functions::delete_chat_history(chat_id, true, revoke, client_id).await
            }
        }
    };

    match result {
        Ok(()) => {
            unselect_if_open(widget, chat);
            utils::show_toast(
                widget,
                match removal {
                    _ if response == "everyone" => gettext("Deleted for everyone"),
                    Removal::LeaveGroup => gettext("Left the group"),
                    Removal::LeaveChannel => gettext("Left the channel"),
                    Removal::DeleteChat => gettext("Chat deleted"),
                },
            );
        }
        Err(e) => {
            log::warn!("removing chat {chat_id} failed: {}", e.message);
            utils::show_toast(
                widget,
                gettext_f("Could not remove the chat: {error}", &[("error", &e.message)]),
            );
        }
    }
}

/// "New Message" and "New Secret Chat": picks a contact, then opens (or starts) the chat.
pub(crate) fn pick_contact_and_open(session: &ui::Session, secret: bool) {
    let contacts = ui::ContactsWindow::new(session.clone());
    contacts.set_picker(&if secret {
        gettext("New Secret Chat")
    } else {
        gettext("New Message")
    });
    contacts.connect_contact_activated(glib::clone!(#[weak] session, move |_, user_id| {
        if secret {
            start_secret_chat(&session, user_id);
        } else {
            session.select_chat(user_id);
        }
    }));
    contacts.present(Some(session));
}

pub(crate) fn start_secret_chat(session: &ui::Session, user_id: i64) {
    let Some(model) = session.model() else {
        return;
    };
    let client_id = model.client_().id();
    utils::spawn(glib::clone!(#[weak] session, async move {
        match tdlib::functions::create_new_secret_chat(user_id, client_id).await {
            Ok(tdlib::enums::Chat::Chat(chat)) => session.select_chat(chat.id),
            Err(e) => {
                log::warn!("createNewSecretChat for {user_id} failed: {}", e.message);
                utils::show_toast(
                    &session,
                    gettext_f("Could not start secret chat: {error}", &[("error", &e.message)]),
                );
            }
        }
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removal_follows_membership() {
        assert_eq!(removal_for_kind(ChatKind::Private, true), Removal::DeleteChat);
        assert_eq!(removal_for_kind(ChatKind::Secret, true), Removal::DeleteChat);
        assert_eq!(removal_for_kind(ChatKind::Saved, true), Removal::DeleteChat);
        assert_eq!(removal_for_kind(ChatKind::Group, true), Removal::LeaveGroup);
        assert_eq!(removal_for_kind(ChatKind::Channel, true), Removal::LeaveChannel);
        // A group or channel already left can only be deleted from the list.
        assert_eq!(removal_for_kind(ChatKind::Group, false), Removal::DeleteChat);
        assert_eq!(removal_for_kind(ChatKind::Channel, false), Removal::DeleteChat);
    }

    #[test]
    fn revoke_follows_tdlib_flags() {
        assert_eq!(revoke_rule(true, true), Some(Revoke::Optional));
        assert_eq!(revoke_rule(true, false), Some(Revoke::Never));
        // An active secret chat: history goes for both sides or not at all.
        assert_eq!(revoke_rule(false, true), Some(Revoke::Always));
        assert_eq!(revoke_rule(false, false), None);
    }

    #[test]
    fn member_status_matches_telegram() {
        use tdlib::enums::ChatMemberStatus;
        use tdlib::types::*;
        assert!(!member_status_is_member(&ChatMemberStatus::Left));
        assert!(member_status_is_member(&ChatMemberStatus::Member(
            ChatMemberStatusMember { member_until_date: 0 }
        )));
        assert!(!member_status_is_member(&ChatMemberStatus::Creator(
            ChatMemberStatusCreator { is_anonymous: false, is_member: false }
        )));
    }
}
