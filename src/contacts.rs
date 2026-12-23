//! Contact sharing: RFC 6350 (vCard 3.0 / 4.0) parsing and export, the
//! rich "Share Contact" picker dialog, and a reusable contact card widget.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::gettext;
use glib::clone;
use gtk::gio;
use gtk::glib;
use gtk::pango;

use crate::i18n::gettext_f;
use crate::model;
use crate::utils;

/// A contact parsed from a vCard (`.vcf`) payload.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct ParsedVCard {
    pub first_name: String,
    pub last_name: String,
    pub full_name: String,
    pub phone: String,
    pub email: String,
    pub org: String,
    pub note: String,
}

fn unescape_vcard_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') | Some('N') => out.push('\n'),
                Some(other) => out.push(other),
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn escape_vcard_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' | '\r' => out.push_str("\\n"),
            ',' => out.push_str("\\,"),
            ';' => out.push_str("\\;"),
            _ => out.push(c),
        }
    }
    out
}

/// Splits a structured vCard value on unescaped `;` separators.
fn split_vcard_value(value: &str, separator: char) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut chars = value.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            current.push(c);
            if let Some(next) = chars.next() {
                current.push(next);
            }
        } else if c == separator {
            parts.push(current);
            current = String::new();
        } else {
            current.push(c);
        }
    }
    parts.push(current);
    parts
}

/// Parses an RFC 6350 vCard (3.0 or 4.0) into a [`ParsedVCard`].
///
/// Handles CRLF/LF line endings, folded continuation lines
/// (`\r\n ` / `\n\t`), `N`, `FN`, `TEL` (preferring `TYPE=CELL`),
/// `EMAIL`, `ORG` and `NOTE` properties, including grouped property
/// names such as `item1.EMAIL`. When `N` is missing, the first and
/// last names are derived from `FN`.
pub(crate) fn parse_vcard(raw: &str) -> Result<ParsedVCard, String> {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");

    // Unfold continuation lines (a line starting with space or tab
    // continues the previous property).
    let mut logical_lines: Vec<String> = Vec::new();
    for line in normalized.lines() {
        if (line.starts_with(' ') || line.starts_with('\t')) && !logical_lines.is_empty() {
            let last = logical_lines.last_mut().expect("non-empty lines");
            last.push_str(&line[1..]);
        } else {
            logical_lines.push(line.to_string());
        }
    }

    let mut parsed = ParsedVCard::default();
    let mut has_n = false;
    let mut saw_begin = false;
    let mut phone_is_cell = false;
    let mut saw_end = false;

    for line in &logical_lines {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Some(colon) = line.find(':') else {
            continue;
        };
        let (name_part, value) = line.split_at(colon);
        let value = &value[1..];

        let mut name_segments = name_part.split(';');
        let raw_name = name_segments.next().unwrap_or("");
        // Strip an optional group prefix such as "item1.".
        let property = raw_name
            .rsplit('.')
            .next()
            .unwrap_or(raw_name)
            .to_ascii_uppercase();
        let params: Vec<String> = name_segments.map(|s| s.to_ascii_uppercase()).collect();

        match property.as_str() {
            "BEGIN" => {
                if value.trim().eq_ignore_ascii_case("VCARD") {
                    saw_begin = true;
                }
            }
            "END" => {
                if value.trim().eq_ignore_ascii_case("VCARD") {
                    saw_end = true;
                }
            }
            "N" => {
                let parts = split_vcard_value(value, ';');
                parsed.last_name =
                    unescape_vcard_value(parts.first().map(String::as_str).unwrap_or("")).trim().to_string();
                parsed.first_name =
                    unescape_vcard_value(parts.get(1).map(String::as_str).unwrap_or("")).trim().to_string();
                has_n = true;
            }
            "FN" => {
                if parsed.full_name.is_empty() {
                    parsed.full_name = unescape_vcard_value(value).trim().to_string();
                }
            }
            "TEL" => {
                let is_cell = params
                    .iter()
                    .any(|p| p == "TYPE=CELL" || p == "TYPE=\"CELL\"" || p.ends_with(",CELL") || p.contains("CELL"));
                let phone = unescape_vcard_value(value).trim().to_string();
                if parsed.phone.is_empty() || (is_cell && !phone_is_cell) {
                    parsed.phone = phone;
                    phone_is_cell = is_cell;
                }
            }
            "EMAIL" => {
                if parsed.email.is_empty() {
                    parsed.email = unescape_vcard_value(value).trim().to_string();
                }
            }
            "ORG" => {
                if parsed.org.is_empty() {
                    let parts = split_vcard_value(value, ';');
                    parsed.org = unescape_vcard_value(parts.first().map(String::as_str).unwrap_or(""))
                        .trim()
                        .to_string();
                }
            }
            "NOTE" => {
                if parsed.note.is_empty() {
                    parsed.note = unescape_vcard_value(value).trim().to_string();
                }
            }
            _ => {}
        }
    }

    if !saw_begin {
        return Err(gettext("Not a vCard: missing BEGIN:VCARD"));
    }
    let _ = saw_end;

    if parsed.full_name.is_empty() {
        parsed.full_name =
            format!("{} {}", parsed.first_name, parsed.last_name).trim().to_string();
    }
    if !has_n && parsed.first_name.is_empty() && parsed.last_name.is_empty() {
        let full = parsed.full_name.trim();
        if let Some((first, rest)) = full.split_once(char::is_whitespace) {
            parsed.first_name = first.trim().to_string();
            parsed.last_name = rest.trim().to_string();
        } else if !full.is_empty() {
            parsed.first_name = full.to_string();
        }
    }

    Ok(parsed)
}

/// Formats a contact as a valid vCard 3.0 string with CRLF line endings.
pub(crate) fn format_vcard(contact: &tdlib::types::Contact, email: &str, org: &str) -> String {
    let full_name = format!("{} {}", contact.first_name, contact.last_name)
        .trim()
        .to_string();

    let mut out = String::new();
    out.push_str("BEGIN:VCARD\r\n");
    out.push_str("VERSION:3.0\r\n");
    out.push_str(&format!(
        "N:{};{};;;\r\n",
        escape_vcard_value(&contact.last_name),
        escape_vcard_value(&contact.first_name)
    ));
    out.push_str(&format!("FN:{}\r\n", escape_vcard_value(&full_name)));
    out.push_str(&format!(
        "TEL;TYPE=CELL:{}\r\n",
        escape_vcard_value(contact.phone_number.trim())
    ));
    if !email.trim().is_empty() {
        out.push_str(&format!("EMAIL:{}\r\n", escape_vcard_value(email.trim())));
    }
    if !org.trim().is_empty() {
        out.push_str(&format!("ORG:{}\r\n", escape_vcard_value(org.trim())));
    }
    out.push_str("END:VCARD\r\n");
    out
}

/// Formats a raw phone number for display, preserving an international `+`.
///
/// NANP numbers become `+1 555 123 4567`; other international numbers are
/// grouped readably; values containing letters (e.g. extensions) are
/// returned trimmed and unchanged.
pub(crate) fn format_phone_display(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if trimmed.chars().any(|c| c.is_ascii_alphabetic()) {
        return trimmed.to_string();
    }

    let has_plus = trimmed.starts_with('+');
    let digits: String = trimmed.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return trimmed.to_string();
    }

    // North American Numbering Plan: country code 1 + 10 digits.
    if digits.len() == 11 && digits.starts_with('1') {
        return format!(
            "+1 {} {} {}",
            &digits[1..4],
            &digits[4..7],
            &digits[7..11]
        );
    }
    if !has_plus && digits.len() == 10 {
        return format!("{} {} {}", &digits[0..3], &digits[3..6], &digits[6..10]);
    }
    if !has_plus && digits.len() == 7 {
        return format!("{} {}", &digits[0..3], &digits[3..7]);
    }

    // Generic international grouping: chunks of three from the left,
    // with a two- or four-digit tail kept together for readability.
    let grouped = group_digits(&digits);
    if has_plus {
        format!("+{grouped}")
    } else {
        grouped
    }
}

fn group_digits(digits: &str) -> String {
    if digits.len() <= 4 {
        return digits.to_string();
    }
    let mut groups: Vec<String> = Vec::new();
    let bytes = digits.as_bytes();
    let mut i = 0;
    while bytes.len() - i > 4 {
        groups.push(digits[i..i + 3].to_string());
        i += 3;
    }
    groups.push(digits[i..].to_string());
    groups.join(" ")
}

pub(crate) fn contact_full_name(contact: &tdlib::types::Contact) -> String {
    let name = format!("{} {}", contact.first_name, contact.last_name)
        .trim()
        .to_string();
    if name.is_empty() {
        gettext("Contact")
    } else {
        name
    }
}

fn icon_label_button(icon_name: &str, label: &str) -> gtk::Button {
    let content = adw::ButtonContent::builder()
        .icon_name(icon_name)
        .label(label)
        .build();
    gtk::Button::builder().child(&content).build()
}

fn avatar_for_contact(contact: &tdlib::types::Contact, size: i32) -> adw::Avatar {
    let name = contact_full_name(contact);
    let avatar = adw::Avatar::builder()
        .size(size)
        .text(name)
        .show_initials(true)
        .build();
    avatar.set_valign(gtk::Align::Center);
    avatar
}

fn contact_to_vcard_text(contact: &tdlib::types::Contact) -> String {
    if !contact.vcard.trim().is_empty() {
        if let Ok(parsed) = parse_vcard(&contact.vcard) {
            return format_vcard(contact, &parsed.email, &parsed.org);
        }
        return contact.vcard.clone();
    }
    format_vcard(contact, "", "")
}

fn save_contact_vcf(
    widget: &gtk::Widget,
    contact: tdlib::types::Contact,
    may_leave_app: std::rc::Rc<dyn Fn() -> bool>,
) {
    let Some(window) = widget.root().and_downcast::<gtk::Window>() else {
        return;
    };
    let vcard_text = contact_to_vcard_text(&contact);
    let safe_name: String = contact_full_name(&contact)
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect::<String>()
        .trim_matches('_')
        .to_string();
    let initial_name = format!("{}.vcf", if safe_name.is_empty() { "contact" } else { &safe_name });

    utils::spawn(clone!(#[weak] widget, async move {
        let dialog = gtk::FileDialog::builder()
            .title(gettext("Save Contact (.vcf)"))
            .initial_name(initial_name)
            .modal(true)
            .build();
        if let Ok(dest) = dialog.save_future(Some(&window)).await {
            // The portal dialog outlives the lock screen; don't act on its result. The
            // chat may also have started restricting saving content meanwhile.
            if crate::ui::app_is_locked() || !may_leave_app() {
                return;
            }
            if let Some(path) = dest.path() {
                match utils::write_private_file(&path, vcard_text.as_bytes()) {
                    Ok(()) => utils::show_toast(&widget, gettext("Contact saved")),
                    Err(e) => utils::show_toast(
                        &widget,
                        gettext_f("Could not save contact: {error}", &[("error", &e.to_string())]),
                    ),
                }
            }
        }
    }));
}

/// Builds a rich, reusable contact card with Message / Add Contact /
/// Copy Phone / Save `.vcf` actions.
///
/// `on_open_chat` is called with the contact's user id when the
/// Message button is activated (only shown when `user_id != 0`).
/// `may_leave_app`, asked on each click, says whether the card's details may be copied or
/// saved: not when it was shared in a chat that restricts saving content.
pub(crate) fn build_contact_card_widget(
    contact: &tdlib::types::Contact,
    client_id: Option<i32>,
    on_open_chat: Option<Box<dyn Fn(i64)>>,
    may_leave_app: Option<std::rc::Rc<dyn Fn() -> bool>>,
) -> gtk::Box {
    let may_leave_app: std::rc::Rc<dyn Fn() -> bool> =
        may_leave_app.unwrap_or_else(|| std::rc::Rc::new(|| true));
    // Selecting text is copying it: a card from a chat that restricts saving content shows
    // its details without selection.
    let selectable = may_leave_app();
    let card = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(8)
        .margin_top(10)
        .margin_bottom(10)
        .margin_start(12)
        .margin_end(12)
        .build();
    card.add_css_class("card");
    card.add_css_class("contact-card");

    let full_name = contact_full_name(contact);
    let parsed = if contact.vcard.trim().is_empty() {
        ParsedVCard::default()
    } else {
        parse_vcard(&contact.vcard).unwrap_or_default()
    };

    let header = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(10)
        .build();
    header.append(&avatar_for_contact(contact, 48));

    let text_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(2)
        .hexpand(true)
        .valign(gtk::Align::Center)
        .build();

    let name_label = gtk::Label::builder()
        .xalign(0.0)
        .use_markup(true)
        .label(format!("<b>{}</b>", utils::escape(&full_name)))
        .wrap(true)
        .wrap_mode(pango::WrapMode::WordChar)
        .build();
    text_box.append(&name_label);

    let display_phone = format_phone_display(&contact.phone_number);
    if !display_phone.is_empty() {
        let phone_label = gtk::Label::builder()
            .xalign(0.0)
            .label(display_phone)
            .selectable(selectable)
            .wrap(true)
            .wrap_mode(pango::WrapMode::WordChar)
            .build();
        phone_label.add_css_class("body");
        text_box.append(&phone_label);
    }

    let mut details: Vec<String> = Vec::new();
    if !parsed.org.is_empty() {
        details.push(parsed.org.clone());
    }
    if !parsed.email.is_empty() {
        details.push(parsed.email.clone());
    }
    if !details.is_empty() {
        let details_label = gtk::Label::builder()
            .xalign(0.0)
            .label(utils::escape(&details.join(" · ")))
            .use_markup(true)
            .selectable(selectable)
            .wrap(true)
            .wrap_mode(pango::WrapMode::Char)
            .build();
        details_label.add_css_class("caption");
        details_label.add_css_class("dim-label");
        text_box.append(&details_label);
    }

    header.append(&text_box);
    card.append(&header);

    let separator = gtk::Separator::new(gtk::Orientation::Horizontal);
    card.append(&separator);

    let actions = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(6)
        .halign(gtk::Align::End)
        .build();

    let contact_owned = contact.clone();

    if contact.user_id != 0 {
        let message_button = icon_label_button("mail-send-symbolic", &gettext("Message"));
        message_button.add_css_class("flat");
        message_button.add_css_class("pill");
        let user_id = contact.user_id;
        let on_open = on_open_chat;
        message_button.connect_clicked(clone!(#[weak] card, move |_| {
            if let Some(callback) = &on_open {
                callback(user_id);
            } else if let Some(cid) = client_id {
                utils::spawn(clone!(#[weak] card, async move {
                    match tdlib::functions::create_private_chat(user_id, false, cid).await {
                        Ok(_) => utils::show_toast(&card, gettext("Chat opened")),
                        Err(e) => utils::show_toast(
                            &card,
                            gettext_f("Could not open chat: {error}", &[("error", &e.message)]),
                        ),
                    }
                }));
            }
        }));
        actions.append(&message_button);
    }

    if let Some(cid) = client_id {
        let add_button = icon_label_button("contact-new-symbolic", &gettext("Add Contact"));
        add_button.add_css_class("flat");
        add_button.add_css_class("pill");
        let contact_for_add = contact_owned.clone();
        add_button.connect_clicked(clone!(#[weak] card, move |_| {
            let contact = contact_for_add.clone();
            utils::spawn(clone!(#[weak] card, async move {
                match add_contact(contact, cid).await {
                    Ok(_) => utils::show_toast(&card, gettext("Contact added")),
                    Err(e) => utils::show_toast(
                        &card,
                        gettext_f("Could not add contact: {error}", &[("error", &e.message)]),
                    ),
                }
            }));
        }));
        actions.append(&add_button);
    }

    if !contact.phone_number.trim().is_empty() {
        let copy_button = icon_label_button("edit-copy-symbolic", &gettext("Copy Phone"));
        copy_button.add_css_class("flat");
        copy_button.add_css_class("pill");
        let phone_raw = contact.phone_number.clone();
        copy_button.connect_clicked(clone!(#[weak] card, #[strong] may_leave_app, move |button| {
            if !may_leave_app() {
                utils::show_toast(&card, gettext("This chat does not allow copying its messages"));
                return;
            }
            button.clipboard().set_text(&phone_raw);
            utils::show_toast(&card, gettext("Phone number copied"));
        }));
        actions.append(&copy_button);
    }

    let save_button = icon_label_button("document-save-symbolic", &gettext("Save .vcf"));
    save_button.add_css_class("flat");
    save_button.add_css_class("pill");
    save_button.connect_clicked(clone!(#[weak] card, #[strong] may_leave_app, move |_| {
        if !may_leave_app() {
            utils::show_toast(&card, gettext("This chat does not allow saving its messages"));
            return;
        }
        save_contact_vcf(card.upcast_ref(), contact_owned.clone(), may_leave_app.clone());
    }));
    actions.append(&save_button);

    card.append(&actions);
    card
}

fn contact_matches_query(contact: &tdlib::types::Contact, query: &str) -> bool {
    let query = query.trim().to_ascii_lowercase();
    if query.is_empty() {
        return true;
    }
    let name = contact_full_name(contact).to_ascii_lowercase();
    let phone_digits: String = contact
        .phone_number
        .chars()
        .filter(|c| c.is_ascii_digit())
        .collect();
    let query_digits: String = query.chars().filter(|c| c.is_ascii_digit()).collect();
    name.contains(&query)
        || contact.phone_number.to_ascii_lowercase().contains(&query)
        || (!query_digits.is_empty() && phone_digits.contains(&query_digits))
        || format_phone_display(&contact.phone_number)
            .to_ascii_lowercase()
            .contains(&query)
}

fn populate_contacts_list(
    list: &gtk::ListBox,
    contacts: &[tdlib::types::Contact],
    query: &str,
    on_send: &Rc<dyn Fn(tdlib::types::Contact)>,
    dialog: &adw::Window,
) {
    while let Some(child) = list.first_child() {
        if let Some(row) = child.downcast_ref::<gtk::ListBoxRow>() {
            list.remove(row);
        } else {
            break;
        }
    }

    let mut shown = 0usize;
    for contact in contacts {
        if !contact_matches_query(contact, query) {
            continue;
        }
        shown += 1;

        let full_name = contact_full_name(contact);
        let subtitle = {
            let phone = format_phone_display(&contact.phone_number);
            if phone.is_empty() {
                gettext("No phone number")
            } else {
                phone
            }
        };

        let row = adw::ActionRow::builder()
            .title(utils::escape(&full_name))
            .subtitle(utils::escape(&subtitle))
            .activatable(true)
            .build();
        row.add_prefix(&avatar_for_contact(contact, 32));

        let send_button = gtk::Button::with_label(&gettext("Send"));
        send_button.add_css_class("pill");
        send_button.add_css_class("suggested-action");
        send_button.set_valign(gtk::Align::Center);

        let contact_for_send = contact.clone();
        let on_send_button = on_send.clone();
        send_button.connect_clicked(clone!(#[weak] dialog, move |_| {
            on_send_button(contact_for_send.clone());
            dialog.close();
        }));
        row.add_suffix(&send_button);
        row.set_activatable_widget(Some(&send_button));

        let contact_for_row = contact.clone();
        let on_send_row = on_send.clone();
        row.connect_activated(clone!(#[weak] dialog, move |_| {
            on_send_row(contact_for_row.clone());
            dialog.close();
        }));

        list.append(&row);
    }

    if shown == 0 {
        let empty_row = adw::ActionRow::builder()
            .title(utils::escape(&gettext("No contacts found")))
            .sensitive(false)
            .build();
        list.append(&empty_row);
    }
}

/// Adds the user `contact.user_id` to the contact list, or whoever has the contact's phone number
/// when that is 0. They do not get to see the own number.
pub(crate) async fn add_contact(
    contact: tdlib::types::Contact,
    client_id: i32,
) -> Result<(), tdlib::types::Error> {
    // TDLib keeps the user's note only for a null note, which the generated type can't send,
    // so pass the current note back: an empty one would clear an existing contact's note.
    let note = if contact.user_id == 0 {
        tdlib::types::FormattedText::default()
    } else {
        let tdlib::enums::UserFullInfo::UserFullInfo(info) =
            tdlib::functions::get_user_full_info(contact.user_id, client_id).await?;
        info.note.unwrap_or_default()
    };
    let imported = tdlib::types::ImportedContact {
        phone_number: contact.phone_number,
        first_name: contact.first_name,
        last_name: contact.last_name,
        note,
    };
    if contact.user_id != 0 {
        return tdlib::functions::add_contact(contact.user_id, imported, false, client_id).await;
    }
    let tdlib::enums::ImportedContacts::ImportedContacts(result) =
        tdlib::functions::import_contacts(vec![imported], client_id).await?;
    if result.user_ids.first().is_some_and(|&id| id != 0) {
        Ok(())
    } else {
        Err(tdlib::types::Error {
            code: 404,
            message: gettext("no Telegram account was found for this phone number"),
        })
    }
}

fn user_to_contact(user: &model::User) -> tdlib::types::Contact {
    tdlib::types::Contact {
        phone_number: user.phone_number(),
        first_name: user.first_name(),
        last_name: user.last_name(),
        vcard: String::new(),
        user_id: user.id(),
    }
}

fn build_share_contact_dialog(
    parent: Option<&gtk::Window>,
    session: Option<model::ClientStateSession>,
    demo_contacts: Option<Vec<tdlib::types::Contact>>,
    on_send: Rc<dyn Fn(tdlib::types::Contact)>,
) -> adw::Window {
    let dialog = adw::Window::builder()
        .title(gettext("Share Contact"))
        .modal(true)
        .default_width(460)
        .default_height(560)
        .build();
    if let Some(parent) = parent {
        dialog.set_transient_for(Some(parent));
    }

    let toast_overlay = adw::ToastOverlay::new();
    let toolbar_view = adw::ToolbarView::new();

    let stack = adw::ViewStack::new();
    stack.set_hexpand(true);
    stack.set_vexpand(true);

    let switcher = adw::ViewSwitcher::builder()
        .stack(&stack)
        .policy(adw::ViewSwitcherPolicy::Wide)
        .build();

    let header = adw::HeaderBar::new();
    header.set_title_widget(Some(&switcher));
    toolbar_view.add_top_bar(&header);

    // Page 1: Telegram Contacts
    let contacts_page = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(10)
        .margin_top(12)
        .margin_bottom(12)
        .margin_start(12)
        .margin_end(12)
        .build();

    let search_entry = gtk::SearchEntry::builder()
        .placeholder_text(gettext("Search contacts…"))
        .build();
    contacts_page.append(&search_entry);

    if let Some(session) = &session {
        let my_button = icon_label_button("avatar-default-symbolic", &gettext("Share My Contact"));
        my_button.add_css_class("pill");
        my_button.add_css_class("suggested-action");
        my_button.set_halign(gtk::Align::Start);
        let my_contact = user_to_contact(&session.me_());
        let on_send_my = on_send.clone();
        my_button.connect_clicked(clone!(#[weak] dialog, move |_| {
            on_send_my(my_contact.clone());
            dialog.close();
        }));
        contacts_page.append(&my_button);
    }

    let contacts_list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .build();
    contacts_list.add_css_class("boxed-list");

    let scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&contacts_list)
        .build();
    contacts_page.append(&scrolled);

    // Page 2: Custom / vCard
    let custom_page = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(10)
        .margin_top(12)
        .margin_bottom(12)
        .margin_start(12)
        .margin_end(12)
        .build();

    let custom_group = adw::PreferencesGroup::new();
    let first_row = adw::EntryRow::builder().title(gettext("First Name")).build();
    let last_row = adw::EntryRow::builder().title(gettext("Last Name")).build();
    let phone_row = adw::EntryRow::builder().title(gettext("Phone Number")).build();
    let email_row = adw::EntryRow::builder().title(gettext("Email (optional)")).build();
    let org_row = adw::EntryRow::builder().title(gettext("Organization (optional)")).build();
    custom_group.add(&first_row);
    custom_group.add(&last_row);
    custom_group.add(&phone_row);
    custom_group.add(&email_row);
    custom_group.add(&org_row);
    custom_page.append(&custom_group);

    let import_button = icon_label_button("document-open-symbolic", &gettext("Import .vcf File…"));
    import_button.add_css_class("pill");
    import_button.set_halign(gtk::Align::Start);
    custom_page.append(&import_button);

    let send_contact_button = icon_label_button("send-to-symbolic", &gettext("Send Contact"));
    send_contact_button.add_css_class("suggested-action");
    send_contact_button.add_css_class("pill");
    send_contact_button.set_halign(gtk::Align::End);
    custom_page.append(&send_contact_button);

    stack.add_titled_with_icon(
        &contacts_page,
        Some("contacts"),
        &gettext("Telegram Contacts"),
        "system-users-symbolic",
    );
    stack.add_titled_with_icon(
        &custom_page,
        Some("custom"),
        &gettext("Custom / vCard"),
        "contact-new-symbolic",
    );

    toolbar_view.set_content(Some(&stack));
    toast_overlay.set_child(Some(&toolbar_view));
    dialog.set_content(Some(&toast_overlay));

    // Contacts data + live search filtering
    let contacts_store: Rc<RefCell<Vec<tdlib::types::Contact>>> =
        Rc::new(RefCell::new(demo_contacts.clone().unwrap_or_default()));

    populate_contacts_list(&contacts_list, &contacts_store.borrow(), "", &on_send, &dialog);

    search_entry.connect_search_changed(clone!(#[weak] contacts_list, #[weak] dialog, #[strong] contacts_store, #[strong] on_send, move |entry| {
            populate_contacts_list(
                &contacts_list,
                &contacts_store.borrow(),
                &entry.text(),
                &on_send,
                &dialog,
            );
        }
    ));

    if demo_contacts.is_none() {
        if let Some(session) = session.clone() {
            utils::spawn(clone!(#[weak] contacts_list, #[weak] dialog, #[weak] search_entry, #[strong] contacts_store, #[strong] on_send, async move {
                    match session.fetch_contacts().await {
                        Ok(users) => {
                            let contacts: Vec<tdlib::types::Contact> =
                                users.iter().map(user_to_contact).collect();
                            *contacts_store.borrow_mut() = contacts;
                            populate_contacts_list(
                                &contacts_list,
                                &contacts_store.borrow(),
                                &search_entry.text(),
                                &on_send,
                                &dialog,
                            );
                        }
                        Err(e) => {
                            log::warn!("Failed to fetch contacts for share picker: {e:?}");
                        }
                    }
                }
            ));
        }
    }

    // Import .vcf -> fill the custom fields
    import_button.connect_clicked(clone!(#[weak] dialog, #[weak] toast_overlay, #[weak] first_row, #[weak] last_row, #[weak] phone_row, #[weak] email_row, #[weak] org_row, move |_| {
            utils::spawn(clone!(#[weak] dialog, #[weak] toast_overlay, #[weak] first_row, #[weak] last_row, #[weak] phone_row, #[weak] email_row, #[weak] org_row, async move {
                    let file_dialog = gtk::FileDialog::builder()
                        .title(gettext("Import Contact (.vcf)"))
                        .modal(true)
                        .build();
                    let filter = gtk::FileFilter::new();
                    filter.set_name(Some(&gettext("vCard Files")));
                    filter.add_pattern("*.vcf");
                    filter.add_mime_type("text/vcard");
                    filter.add_mime_type("text/x-vcard");
                    let filters = gio::ListStore::new::<gtk::FileFilter>();
                    filters.append(&filter);
                    file_dialog.set_filters(Some(&filters));
                    file_dialog.set_default_filter(Some(&filter));

                    let Ok(file) = file_dialog.open_future(Some(&dialog)).await else {
                        return;
                    };
                    if crate::ui::app_is_locked() {
                        return;
                    }
                    let Some(path) = file.path() else {
                        return;
                    };
                    match std::fs::read_to_string(&path)
                        .map_err(|e| e.to_string())
                        .and_then(|text| parse_vcard(&text))
                    {
                        Ok(parsed) => {
                            first_row.set_text(&parsed.first_name);
                            last_row.set_text(&parsed.last_name);
                            phone_row.set_text(&parsed.phone);
                            email_row.set_text(&parsed.email);
                            org_row.set_text(&parsed.org);
                            toast_overlay.add_toast(utils::toast(&gettext("Contact imported")));
                        }
                        Err(error) => {
                            toast_overlay.add_toast(utils::toast(&gettext_f(
                                "Could not import contact: {error}",
                                &[("error", &error)],
                            )));
                        }
                    }
                }
            ));
        }
    ));

    // Send the custom contact
    send_contact_button.connect_clicked(clone!(#[weak] dialog, #[weak] toast_overlay, #[weak] first_row, #[weak] last_row, #[weak] phone_row, #[weak] email_row, #[weak] org_row, #[strong] on_send, move |_| {
            let first_name = first_row.text().trim().to_string();
            let last_name = last_row.text().trim().to_string();
            let phone_number = phone_row.text().trim().to_string();
            let email = email_row.text().trim().to_string();
            let org = org_row.text().trim().to_string();

            if first_name.is_empty() || phone_number.is_empty() {
                toast_overlay.add_toast(utils::toast(&gettext(
                    "First name and phone number are required",
                )));
                return;
            }

            let mut contact = tdlib::types::Contact {
                phone_number,
                first_name,
                last_name,
                vcard: String::new(),
                user_id: 0,
            };
            if !email.is_empty() || !org.is_empty() {
                contact.vcard = format_vcard(&contact, &email, &org);
            }
            on_send(contact);
            dialog.close();
        }
    ));

    let key_controller = gtk::EventControllerKey::new();
    key_controller.connect_key_pressed(clone!(#[weak] dialog, #[upgrade_or] glib::Propagation::Proceed,
        move |_, key, _, _| {
            if key == gtk::gdk::Key::Escape {
                dialog.close();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        }
    ));
    dialog.add_controller(key_controller);

    dialog.present();
    dialog
}

/// Shows the rich Share Contact picker backed by the live session.
#[allow(dead_code)]
pub(crate) fn show_share_contact_picker_dialog(
    parent: Option<&gtk::Window>,
    session: Option<model::ClientStateSession>,
    on_send: impl Fn(tdlib::types::Contact) + 'static,
) -> adw::Window {
    build_share_contact_dialog(parent, session, None, Rc::new(on_send))
}

/// Shows the Share Contact picker with demo contacts (QA sandbox).
#[allow(dead_code)]
pub(crate) fn show_share_contact_sandbox_dialog(
    parent: Option<&gtk::Window>,
    demo_contacts: Vec<tdlib::types::Contact>,
    on_send: impl Fn(tdlib::types::Contact) + 'static,
) -> adw::Window {
    build_share_contact_dialog(parent, None, Some(demo_contacts), Rc::new(on_send))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_contact() -> tdlib::types::Contact {
        tdlib::types::Contact {
            phone_number: "+15551234567".to_string(),
            first_name: "Ada".to_string(),
            last_name: "Lovelace".to_string(),
            vcard: String::new(),
            user_id: 42,
        }
    }

    #[test]
    fn parse_vcard_v3_full() {
        let raw = "BEGIN:VCARD\r\nVERSION:3.0\r\nN:Lovelace;Ada;;;\r\nFN:Ada Lovelace\r\nTEL;TYPE=CELL:+15551234567\r\nEMAIL:ada@example.com\r\nORG:Analytical Engines Ltd\r\nNOTE:First programmer\r\nEND:VCARD\r\n";
        let parsed = parse_vcard(raw).expect("valid v3 card");
        assert_eq!(parsed.first_name, "Ada");
        assert_eq!(parsed.last_name, "Lovelace");
        assert_eq!(parsed.full_name, "Ada Lovelace");
        assert_eq!(parsed.phone, "+15551234567");
        assert_eq!(parsed.email, "ada@example.com");
        assert_eq!(parsed.org, "Analytical Engines Ltd");
        assert_eq!(parsed.note, "First programmer");
    }

    #[test]
    fn parse_vcard_v4_lf_only() {
        let raw = "BEGIN:VCARD\nVERSION:4.0\nFN:Grace Hopper\nTEL;TYPE=cell;VALUE=uri:tel:+1-555-010-2030\nEMAIL:grace@navy.example\nEND:VCARD\n";
        let parsed = parse_vcard(raw).expect("valid v4 card");
        assert_eq!(parsed.full_name, "Grace Hopper");
        assert_eq!(parsed.first_name, "Grace");
        assert_eq!(parsed.last_name, "Hopper");
        assert_eq!(parsed.email, "grace@navy.example");
        assert!(parsed.phone.contains("555"));
    }

    #[test]
    fn parse_vcard_folded_lines() {
        let raw = "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Katherine\r\n Johnson\r\nTEL;TYPE=CELL:+1555\r\n\t1234567\r\nEND:VCARD\r\n";
        let parsed = parse_vcard(raw).expect("folded card");
        assert_eq!(parsed.full_name, "KatherineJohnson");
        assert_eq!(parsed.phone, "+15551234567");
    }

    #[test]
    fn parse_vcard_missing_n_derives_names() {
        let raw = "BEGIN:VCARD\nVERSION:3.0\nFN:Marie Skłodowska Curie\nTEL:+33612345678\nEND:VCARD\n";
        let parsed = parse_vcard(raw).expect("card without N");
        assert_eq!(parsed.first_name, "Marie");
        assert_eq!(parsed.last_name, "Skłodowska Curie");
        assert_eq!(parsed.phone, "+33612345678");
    }

    #[test]
    fn parse_vcard_single_name_without_n() {
        let raw = "BEGIN:VCARD\nVERSION:4.0\nFN:Cher\nEND:VCARD\n";
        let parsed = parse_vcard(raw).expect("single name card");
        assert_eq!(parsed.first_name, "Cher");
        assert_eq!(parsed.last_name, "");
        assert_eq!(parsed.full_name, "Cher");
    }

    #[test]
    fn parse_vcard_invalid_input_errors() {
        assert!(parse_vcard("").is_err());
        assert!(parse_vcard("not a vcard at all").is_err());
        assert!(parse_vcard("FN:No Begin\nTEL:+1555\n").is_err());
    }

    #[test]
    fn parse_vcard_prefers_cell_phone() {
        let raw = "BEGIN:VCARD\nVERSION:3.0\nFN:Test User\nTEL;TYPE=WORK:+15550001111\nTEL;TYPE=CELL:+15559998888\nEND:VCARD\n";
        let parsed = parse_vcard(raw).expect("card with two phones");
        assert_eq!(parsed.phone, "+15559998888");
    }

    #[test]
    fn format_vcard_roundtrip() {
        let contact = sample_contact();
        let text = format_vcard(&contact, "ada@example.com", "Analytical Engines Ltd");
        assert!(text.starts_with("BEGIN:VCARD\r\n"));
        assert!(text.contains("VERSION:3.0\r\n"));
        assert!(text.contains("TEL;TYPE=CELL:+15551234567\r\n"));
        assert!(text.ends_with("END:VCARD\r\n"));

        let parsed = parse_vcard(&text).expect("roundtrip parse");
        assert_eq!(parsed.first_name, contact.first_name);
        assert_eq!(parsed.last_name, contact.last_name);
        assert_eq!(parsed.full_name, "Ada Lovelace");
        assert_eq!(parsed.phone, contact.phone_number);
        assert_eq!(parsed.email, "ada@example.com");
        assert_eq!(parsed.org, "Analytical Engines Ltd");
    }

    #[test]
    fn format_vcard_omits_empty_email_org() {
        let text = format_vcard(&sample_contact(), "", "");
        assert!(!text.contains("EMAIL:"));
        assert!(!text.contains("ORG:"));
        let parsed = parse_vcard(&text).expect("parse minimal card");
        assert_eq!(parsed.email, "");
        assert_eq!(parsed.org, "");
    }

    #[test]
    fn format_vcard_escapes_special_chars() {
        let mut contact = sample_contact();
        contact.last_name = "Doe; Jr.".to_string();
        let text = format_vcard(&contact, "", "ACME, Inc.");
        let parsed = parse_vcard(&text).expect("parse escaped card");
        assert_eq!(parsed.last_name, "Doe; Jr.");
        assert_eq!(parsed.org, "ACME, Inc.");
    }

    #[test]
    fn format_phone_display_nanp() {
        assert_eq!(format_phone_display("+15551234567"), "+1 555 123 4567");
        assert_eq!(format_phone_display("15551234567"), "+1 555 123 4567");
        assert_eq!(format_phone_display("+1 (555) 123-4567"), "+1 555 123 4567");
    }

    #[test]
    fn format_phone_display_domestic_and_international() {
        assert_eq!(format_phone_display("5551234567"), "555 123 4567");
        assert_eq!(format_phone_display("1234567"), "123 4567");
        assert!(format_phone_display("+442071234567").starts_with('+'));
        assert!(format_phone_display("+442071234567").contains(' '));
    }

    #[test]
    fn format_phone_display_edge_cases() {
        assert_eq!(format_phone_display(""), "");
        assert_eq!(format_phone_display("   "), "");
        assert_eq!(format_phone_display("+1 555 CALL NOW"), "+1 555 CALL NOW");
    }

    #[test]
    fn parse_vcard_rejects_empty_and_malformed() {
        assert!(parse_vcard("").is_err());
        assert!(parse_vcard("not a vcard at all").is_err());
        let no_phone = parse_vcard("BEGIN:VCARD\nFN:No Phone\nEND:VCARD").expect("name-only vcard");
        assert!(no_phone.phone.is_empty());
    }

    #[test]
    fn format_and_parse_vcard_preserves_unicode_and_escaping() {
        let contact = tdlib::types::Contact {
            phone_number: "+1 (808) 555-0144".to_string(),
            first_name: "Renée".to_string(),
            last_name: "O'Connor".to_string(),
            vcard: String::new(),
            user_id: 99,
        };
        let built = format_vcard(&contact, "r@example.com", "Norvi, LLC");
        let parsed = parse_vcard(&built).expect("roundtrip");
        assert_eq!(parsed.first_name, "Renée");
        assert_eq!(parsed.last_name, "O'Connor");
        assert_eq!(parsed.org, "Norvi, LLC");
        assert_eq!(parsed.email, "r@example.com");
    }

    #[test]
    fn contact_to_vcard_text_produces_valid_rfc6350_payload() {
        let c = tdlib::types::Contact {
            phone_number: "+18085550100".to_string(),
            first_name: "Alex".to_string(),
            last_name: "Rivera".to_string(),
            vcard: String::new(),
            user_id: 1,
        };
        let text = contact_to_vcard_text(&c);
        assert!(text.starts_with("BEGIN:VCARD"));
        assert!(text.contains("TEL"));
        assert!(text.trim_end().ends_with("END:VCARD"));
    }

}
