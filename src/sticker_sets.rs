use adw::prelude::*;
use gettextrs::gettext;
use glib::clone;
use gtk::glib;

use crate::i18n::gettext_f;
use crate::utils;

pub(crate) fn parse_sticker_set_uri(uri: &str) -> Option<String> {
    let trimmed = uri.trim();
    let lower = trimmed.to_ascii_lowercase();

    let name = if lower.starts_with("tg://addstickers")
        || lower.starts_with("tg://addemoji")
        || lower.starts_with("tg:addstickers")
        || lower.starts_with("tg:addemoji")
    {
        let (_, query) = trimmed.split_once('?')?;
        query.split('&').find_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            if k.eq_ignore_ascii_case("set") {
                Some(v.to_string())
            } else {
                None
            }
        })?
    } else if lower.starts_with("https://t.me/")
        || lower.starts_with("http://t.me/")
        || lower.starts_with("https://telegram.me/")
        || lower.starts_with("http://telegram.me/")
        || lower.starts_with("https://telegram.dog/")
        || lower.starts_with("http://telegram.dog/")
    {
        let after_scheme = trimmed.split_once("://")?.1;
        let path_part = after_scheme.split_once('/')?.1;
        let path_clean = path_part
            .split('#')
            .next()
            .unwrap_or("")
            .split('?')
            .next()
            .unwrap_or("")
            .trim_matches('/');
        let mut segs = path_clean.split('/');
        let first = segs.next()?.to_ascii_lowercase();
        if first != "addstickers" && first != "addemoji" {
            return None;
        }
        segs.next()?.to_string()
    } else {
        return None;
    };

    let clean = name.trim();
    if clean.is_empty()
        || clean.len() > 64
        || !clean
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return None;
    }
    Some(clean.to_string())
}

pub(crate) fn show_sticker_set_window(
    parent: Option<&gtk::Window>,
    client_id: i32,
    set_name: String,
    on_toast: impl Fn(String) + 'static,
) {
    let mut builder = adw::Window::builder()
        .title(gettext_f("Sticker Pack — {name}", &[("name", &set_name)]))
        .modal(true)
        .default_width(480)
        .default_height(520);
    if let Some(parent) = parent {
        builder = builder.transient_for(parent);
    }
    let dialog = builder.build();

    let tv = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    let action_btn = gtk::Button::builder()
        .label(gettext("Loading…"))
        .sensitive(false)
        .build();
    action_btn.add_css_class("suggested-action");
    header.pack_end(&action_btn);
    tv.add_top_bar(&header);

    let root_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(10)
        .margin_top(12)
        .margin_bottom(12)
        .margin_start(14)
        .margin_end(14)
        .build();

    let subtitle_label = gtk::Label::builder()
        .label(gettext("Fetching sticker pack from Telegram…"))
        .xalign(0.0)
        .wrap(true)
        .build();
    subtitle_label.add_css_class("dim-label");
    root_box.append(&subtitle_label);

    let flow = gtk::FlowBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .min_children_per_line(4)
        .max_children_per_line(6)
        .column_spacing(8)
        .row_spacing(8)
        .valign(gtk::Align::Start)
        .build();

    let sc = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(&flow)
        .build();
    root_box.append(&sc);

    tv.set_content(Some(&root_box));
    dialog.set_content(Some(&tv));
    dialog.present();

    let on_toast = std::rc::Rc::new(on_toast);
    utils::spawn(clone!(#[weak] dialog, #[weak] action_btn, #[weak] subtitle_label, #[weak] flow, async move {
        let set = match tdlib::functions::search_sticker_set(set_name.clone(), false, client_id).await {
            Ok(tdlib::enums::StickerSet::StickerSet(s)) => s,
            Err(e) => {
                subtitle_label.set_label(&gettext_f(
                    "Sticker pack not found: {error}",
                    &[("error", &e.message)],
                ));
                action_btn.set_label(&gettext("Unavailable"));
                return;
            }
        };

        dialog.set_title(Some(&set.title));
        let count_str = set.stickers.len().to_string();
        let official_tag = if set.is_official { " · Official" } else { "" };
        subtitle_label.set_label(&format!(
            "{} stickers · @{}{}",
            count_str, set.name, official_tag
        ));

        let installed = std::rc::Rc::new(std::cell::Cell::new(set.is_installed));
        let set_id = set.id;
        let set_title = set.title.clone();
        let sync_btn = |btn: &gtk::Button, is_inst: bool| {
            btn.set_sensitive(true);
            if is_inst {
                btn.set_label(&gettext("Remove Pack"));
                btn.remove_css_class("suggested-action");
                btn.add_css_class("destructive-action");
            } else {
                btn.set_label(&gettext("Install Sticker Pack"));
                btn.remove_css_class("destructive-action");
                btn.add_css_class("suggested-action");
            }
        };
        sync_btn(&action_btn, set.is_installed);

        let toast_cb = on_toast.clone();
        action_btn.connect_clicked(clone!(#[weak] action_btn, #[strong] installed, move |_| {
            let target_install = !installed.get();
            action_btn.set_sensitive(false);
            let title_clone = set_title.clone();
            let toast_inner = toast_cb.clone();
            utils::spawn(clone!(#[weak] action_btn, #[strong] installed, async move {
                match tdlib::functions::change_sticker_set(set_id, target_install, false, client_id).await {
                    Ok(()) => {
                        installed.set(target_install);
                        sync_btn(&action_btn, target_install);
                        let msg = if target_install {
                            gettext_f("Installed sticker pack “{title}”", &[("title", &title_clone)])
                        } else {
                            gettext_f("Removed sticker pack “{title}”", &[("title", &title_clone)])
                        };
                        toast_inner(msg);
                    }
                    Err(e) => {
                        action_btn.set_sensitive(true);
                        toast_inner(gettext_f(
                            "Sticker pack update failed: {error}",
                            &[("error", &e.message)],
                        ));
                    }
                }
            }));
        }));

        for sticker in set.stickers.into_iter().take(60) {
            let tile = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(4)
                .halign(gtk::Align::Center)
                .valign(gtk::Align::Center)
                .width_request(72)
                .height_request(72)
                .build();
            tile.add_css_class("card");

            let pic = gtk::Picture::builder()
                .width_request(56)
                .height_request(56)
                .visible(false)
                .build();
            let emoji_lbl = gtk::Label::builder()
                .label(if sticker.emoji.is_empty() { "✨" } else { &sticker.emoji })
                .build();
            emoji_lbl.add_css_class("title-2");
            tile.append(&pic);
            tile.append(&emoji_lbl);
            flow.insert(&tile, -1);

            let thumb_file = sticker
                .thumbnail
                .as_ref()
                .map(|t| t.file.clone())
                .unwrap_or_else(|| sticker.sticker.clone());
            if thumb_file.local.is_downloading_completed && !thumb_file.local.path.is_empty() {
                if let Ok(tex) = utils::decode_image_from_path(&thumb_file.local.path) {
                    pic.set_paintable(Some(&tex));
                    pic.set_visible(true);
                    emoji_lbl.set_visible(false);
                }
            } else {
                let fid = thumb_file.id;
                utils::spawn(clone!(#[weak] pic, #[weak] emoji_lbl, async move {
                    if let Ok(tdlib::enums::File::File(f)) =
                        tdlib::functions::download_file(fid, 10, 0, 0, true, client_id).await
                    {
                        if !f.local.path.is_empty() {
                            if let Ok(tex) = utils::decode_image_from_path(&f.local.path) {
                                pic.set_paintable(Some(&tex));
                                pic.set_visible(true);
                                emoji_lbl.set_visible(false);
                            }
                        }
                    }
                }));
            }
        }
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_sticker_and_emoji_links() {
        assert_eq!(
            parse_sticker_set_uri("tg://addstickers?set=Animals"),
            Some("Animals".to_string())
        );
        assert_eq!(
            parse_sticker_set_uri("https://t.me/addstickers/Cat_Pack_01"),
            Some("Cat_Pack_01".to_string())
        );
        assert_eq!(
            parse_sticker_set_uri("https://telegram.me/addemoji/CustomIcons?ref=1"),
            Some("CustomIcons".to_string())
        );
        assert_eq!(parse_sticker_set_uri("https://t.me/username"), None);
        assert_eq!(parse_sticker_set_uri("tg://addstickers?set=bad/name"), None);
    }
}
