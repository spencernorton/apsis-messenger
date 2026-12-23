use std::cell::Cell;
use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use adw::prelude::*;
use gettextrs::gettext;
use glib::clone;
use gtk::gdk;
use gtk::gio;
use gtk::glib;

use crate::model;
use crate::utils;

#[derive(Clone, Debug)]
struct ChatStoryBundle {
    chat_id: i64,
    title: String,
    story_ids: Vec<i32>,
    max_read_id: i32,
}

pub(crate) fn build_stories_shell(transient_for: Option<&gtk::Window>) -> adw::Window {
    let win = adw::Window::builder()
        .title(gettext("Active Stories"))
        .modal(true)
        .default_width(820)
        .default_height(600)
        .build();
    if let Some(parent) = transient_for {
        win.set_transient_for(Some(parent));
    }
    crate::theme::mark_reading_surface(&win);
    win
}

pub(crate) fn present_stories_viewer(
    parent: Option<&gtk::Window>,
    session: &model::ClientStateSession,
    initial_chat_id: Option<i64>,
) {
    let win = build_stories_shell(parent);
    let toast_overlay = adw::ToastOverlay::new();
    let tv = adw::ToolbarView::new();
    let hb = adw::HeaderBar::new();

    let title_label = gtk::Label::builder()
        .label(gettext("Active Stories"))
        .build();
    title_label.add_css_class("title");
    hb.set_title_widget(Some(&title_label));
    tv.add_top_bar(&hb);

    let root_paned = gtk::Paned::builder()
        .orientation(gtk::Orientation::Horizontal)
        .position(240)
        .shrink_start_child(false)
        .shrink_end_child(false)
        .build();

    // Left list of chats with active stories
    let left_list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::Single)
        .vexpand(true)
        .build();
    left_list.add_css_class("navigation-sidebar");
    let left_scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .min_content_width(210)
        .child(&left_list)
        .build();
    root_paned.set_start_child(Some(&left_scroll));

    // Right story stage
    let stage_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(8)
        .margin_top(10)
        .margin_bottom(12)
        .margin_start(14)
        .margin_end(14)
        .hexpand(true)
        .vexpand(true)
        .build();

    let top_meta_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(8)
        .build();
    let author_label = gtk::Label::builder()
        .xalign(0.0)
        .hexpand(true)
        .ellipsize(gtk::pango::EllipsizeMode::End)
        .label(gettext("Loading active stories…"))
        .build();
    author_label.add_css_class("heading");
    let counter_label = gtk::Label::builder().label("").build();
    counter_label.add_css_class("caption");
    counter_label.add_css_class("dim-label");
    counter_label.add_css_class("numeric");
    top_meta_box.append(&author_label);
    top_meta_box.append(&counter_label);
    stage_box.append(&top_meta_box);

    let media_overlay = gtk::Overlay::builder()
        .vexpand(true)
        .hexpand(true)
        .build();
    let picture = gtk::Picture::builder()
        .can_shrink(true)
        .vexpand(true)
        .hexpand(true)
        .build();
    picture.add_css_class("story-stage-surface");
    media_overlay.set_child(Some(&picture));

    let prev_btn = gtk::Button::builder()
        .icon_name("go-previous-symbolic")
        .valign(gtk::Align::Center)
        .halign(gtk::Align::Start)
        .margin_start(8)
        .tooltip_text(gettext("Previous Story (Left Arrow)"))
        .sensitive(false)
        .build();
    prev_btn.add_css_class("circular");
    prev_btn.add_css_class("osd");

    let next_btn = gtk::Button::builder()
        .icon_name("go-next-symbolic")
        .valign(gtk::Align::Center)
        .halign(gtk::Align::End)
        .margin_end(8)
        .tooltip_text(gettext("Next Story (Right Arrow)"))
        .sensitive(false)
        .build();
    next_btn.add_css_class("circular");
    next_btn.add_css_class("osd");

    media_overlay.add_overlay(&prev_btn);
    media_overlay.add_overlay(&next_btn);
    stage_box.append(&media_overlay);

    let caption_label = gtk::Label::builder()
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .xalign(0.0)
        .use_markup(true)
        .visible(false)
        .build();
    // Caption links go through the app's checks (schemes, hidden-link confirmation), never
    // GTK's default handler, which hands any URI to the desktop.
    caption_label.connect_activate_link(|label, uri| {
        crate::utils::open_external_uri(label, uri);
        glib::Propagation::Stop
    });
    stage_box.append(&caption_label);

    let reply_box = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(6)
        .visible(false)
        .build();
    let reply_entry = gtk::Entry::builder().hexpand(true).build();
    let reply_btn = gtk::Button::builder()
        .icon_name("go-up-symbolic")
        .tooltip_text(gettext("Send Story Reply"))
        .build();
    reply_btn.add_css_class("circular");
    reply_btn.add_css_class("suggested-action");
    reply_box.append(&reply_entry);
    reply_box.append(&reply_btn);
    stage_box.append(&reply_box);

    root_paned.set_end_child(Some(&stage_box));
    tv.set_content(Some(&root_paned));
    toast_overlay.set_child(Some(&tv));
    win.set_content(Some(&toast_overlay));

    // State shared across closures
    let bundles: Rc<RefCell<Vec<ChatStoryBundle>>> = Rc::new(RefCell::new(Vec::new()));
    let cur_bundle_idx = Rc::new(Cell::new(0usize));
    let cur_story_idx = Rc::new(Cell::new(0usize));
    let active_media: Rc<RefCell<Option<gtk::MediaFile>>> = Rc::new(RefCell::new(None));
    let last_opened: Rc<Cell<Option<(i64, i32)>>> = Rc::new(Cell::new(None));
    let load_seq = Rc::new(Cell::new(0u64));
    // Set when the window closes: nothing may render, download or play after that.
    let closed = Rc::new(Cell::new(false));

    let session_weak = session.downgrade();
    let render_current: Rc<dyn Fn()> = {
        let bundles = bundles.clone();
        let cur_bundle_idx = cur_bundle_idx.clone();
        let cur_story_idx = cur_story_idx.clone();
        let active_media = active_media.clone();
        let last_opened = last_opened.clone();
        let load_seq = load_seq.clone();
        let closed = closed.clone();
        let session_weak = session_weak.clone();

        // The widgets weakly: their handlers own this, and a circle would keep the window's
        // content, the last picture included, after it closed.
        Rc::new(clone!(#[weak] picture, #[weak] author_label, #[weak] counter_label, #[weak] caption_label, #[weak] prev_btn, #[weak] next_btn, #[weak] reply_box, #[weak] reply_entry, move || {
            if let Some(old_m) = active_media.borrow_mut().take() {
                old_m.pause();
                old_m.clear();
            }
            if closed.get() {
                return;
            }
            picture.set_paintable(gdk::Paintable::NONE);
            reply_box.set_visible(false);

            let Some(sess) = session_weak.upgrade() else {
                return;
            };
            let client_id = sess.client_().id();

            if let Some((prev_cid, prev_sid)) = last_opened.take() {
                utils::spawn(async move {
                    let _ = tdlib::functions::close_story(prev_cid, prev_sid, client_id).await;
                });
            }

            let list = bundles.borrow();
            let Some(bundle) = list.get(cur_bundle_idx.get()).cloned() else {
                author_label.set_label(&gettext("No active stories right now"));
                counter_label.set_label("");
                caption_label.set_visible(false);
                prev_btn.set_sensitive(false);
                next_btn.set_sensitive(false);
                return;
            };
            drop(list);

            let total = bundle.story_ids.len();
            let s_idx = cur_story_idx.get().min(total.saturating_sub(1));
            cur_story_idx.set(s_idx);
            let Some(&story_id) = bundle.story_ids.get(s_idx) else {
                return;
            };

            author_label.set_label(&bundle.title);
            counter_label.set_label(&format!("{} / {}", s_idx + 1, total));
            prev_btn.set_sensitive(s_idx > 0 || cur_bundle_idx.get() > 0);
            let total_bundles = bundles.borrow().len();
            next_btn.set_sensitive(s_idx + 1 < total || cur_bundle_idx.get() + 1 < total_bundles);

            let seq = load_seq.get().wrapping_add(1);
            load_seq.set(seq);

            last_opened.set(Some((bundle.chat_id, story_id)));
            let cid = bundle.chat_id;
            utils::spawn(async move {
                let _ = tdlib::functions::open_story(cid, story_id, client_id).await;
            });

            let picture_c = picture.clone();
            let caption_c = caption_label.clone();
            let author_c = author_label.clone();
            let active_media_c = active_media.clone();
            let load_seq_c = load_seq.clone();
            let reply_box_c = reply_box.clone();
            let reply_entry_c = reply_entry.clone();
            let title_base = bundle.title.clone();
            let chat_id = bundle.chat_id;

            utils::spawn(async move {
                let Ok(tdlib::enums::Story::Story(story)) =
                    tdlib::functions::get_story(chat_id, story_id, false, client_id).await
                else {
                    return;
                };
                if load_seq_c.get() != seq {
                    return;
                }

                if let Some(dt) = glib::DateTime::from_unix_utc(i64::from(story.date))
                    .ok()
                    .and_then(|d| d.to_local().ok())
                    .and_then(|d| d.format("%b %d, %H:%M").ok())
                {
                    author_c.set_label(&format!("{title_base} · {dt}"));
                }

                // Only a person's story is answered in private.
                let hint = if chat_id > 0 {
                    gettext("Reply privately to story…")
                } else {
                    gettext("Reply to story in the group…")
                };
                reply_entry_c.set_placeholder_text(Some(&hint));
                reply_entry_c.update_property(&[gtk::accessible::Property::Label(&hint)]);
                reply_box_c.set_visible(story.can_be_replied);

                let cap_markup = utils::parse_formatted_text(story.caption);
                caption_c.set_visible(!cap_markup.trim().is_empty());
                caption_c.set_markup(&cap_markup);

                match story.content {
                    tdlib::enums::StoryContent::Photo(mut p) => {
                        if let Some(sz) = p.photo.sizes.pop() {
                            let path = if sz.photo.local.is_downloading_completed
                                && !sz.photo.local.path.is_empty()
                                && Path::new(&sz.photo.local.path).exists()
                            {
                                Some(sz.photo.local.path)
                            } else {
                                sess.download_file(sz.photo.id)
                                    .await
                                    .ok()
                                    .map(|f| f.local.path)
                            };
                            if let Some(path) = path {
                                if let Ok(Ok(tex)) =
                                    gio::spawn_blocking(move || utils::decode_image_shared(&path))
                                        .await
                                {
                                    if load_seq_c.get() == seq {
                                        picture_c.set_paintable(Some(&tex));
                                    }
                                }
                            }
                        }
                    }
                    tdlib::enums::StoryContent::Video(v) => {
                        let f = v.video.video;
                        let path = if f.local.is_downloading_completed
                            && !f.local.path.is_empty()
                            && Path::new(&f.local.path).exists()
                        {
                            Some(f.local.path)
                        } else {
                            sess.download_file(f.id).await.ok().map(|d| d.local.path)
                        };
                        if let Some(path) = path {
                            if load_seq_c.get() == seq {
                                let mf = utils::new_audible_media_file(&path);
                                // GTK's own loop stops on the last frame here (see loop_media).
                                utils::loop_media(&mf);
                                mf.play();
                                picture_c.set_paintable(Some(&mf));
                                active_media_c.replace(Some(mf));
                            }
                        }
                    }
                    tdlib::enums::StoryContent::Live(_) => {
                        caption_c.set_text(&gettext(
                            "This story is a live video stream, which this app can't play yet. Open it in another Telegram app to watch it.",
                        ));
                        caption_c.set_visible(true);
                    }
                    tdlib::enums::StoryContent::Unsupported => {
                        caption_c.set_text(&gettext("Unsupported story media format"));
                        caption_c.set_visible(true);
                    }
                }
            });
        }))
    };

    // Prev / Next handlers
    {
        let bundles = bundles.clone();
        let cur_bundle_idx = cur_bundle_idx.clone();
        let cur_story_idx = cur_story_idx.clone();
        let left_list = left_list.clone();
        let render = render_current.clone();
        prev_btn.connect_clicked(move |_| {
            let s_idx = cur_story_idx.get();
            if s_idx > 0 {
                cur_story_idx.set(s_idx - 1);
                render();
            } else if cur_bundle_idx.get() > 0 {
                let nb = cur_bundle_idx.get() - 1;
                cur_bundle_idx.set(nb);
                let prev_len = bundles
                    .borrow()
                    .get(nb)
                    .map(|b| b.story_ids.len())
                    .unwrap_or(1);
                cur_story_idx.set(prev_len.saturating_sub(1));
                if let Some(row) = left_list.row_at_index(nb as i32) {
                    left_list.select_row(Some(&row));
                }
                render();
            }
        });
    }
    {
        let bundles = bundles.clone();
        let cur_bundle_idx = cur_bundle_idx.clone();
        let cur_story_idx = cur_story_idx.clone();
        let left_list = left_list.clone();
        let render = render_current.clone();
        next_btn.connect_clicked(move |_| {
            let cur_len = bundles
                .borrow()
                .get(cur_bundle_idx.get())
                .map(|b| b.story_ids.len())
                .unwrap_or(0);
            let s_idx = cur_story_idx.get();
            if s_idx + 1 < cur_len {
                cur_story_idx.set(s_idx + 1);
                render();
            } else if cur_bundle_idx.get() + 1 < bundles.borrow().len() {
                let nb = cur_bundle_idx.get() + 1;
                cur_bundle_idx.set(nb);
                cur_story_idx.set(0);
                if let Some(row) = left_list.row_at_index(nb as i32) {
                    left_list.select_row(Some(&row));
                }
                render();
            }
        });
    }

    {
        let cur_bundle_idx = cur_bundle_idx.clone();
        let cur_story_idx = cur_story_idx.clone();
        let render = render_current.clone();
        left_list.connect_row_selected(move |_, row_opt| {
            if let Some(row) = row_opt {
                let idx = row.index().max(0) as usize;
                if cur_bundle_idx.replace(idx) != idx {
                    cur_story_idx.set(0);
                    render();
                }
            }
        });
    }

    // Story quick-reply handler
    let send_reply = {
        let last_opened = last_opened.clone();
        let session_weak = session.downgrade();
        Rc::new(clone!(#[weak] reply_entry, #[weak] toast_overlay, move || {
            let text = reply_entry.text().trim().to_string();
            if text.is_empty() {
                return;
            }
            let Some(sess) = session_weak.upgrade() else {
                return;
            };
            let Some((chat_id, story_id)) = last_opened.get() else {
                return;
            };
            reply_entry.set_text("");
            let cid = sess.client_().id();
            let toast_c = toast_overlay.clone();
            utils::spawn(async move {
                let content = tdlib::enums::InputMessageContent::InputMessageText(
                    tdlib::types::InputMessageText {
                        text: tdlib::types::FormattedText {
                            text,
                            entities: vec![],
                        },
                        link_preview_options: None,
                        clear_draft: false,
                    },
                );
                let story = tdlib::enums::InputMessageReplyTo::Story(
                    tdlib::types::InputMessageReplyToStory {
                        story_poster_chat_id: chat_id,
                        story_id,
                    },
                );
                match tdlib::functions::send_message(chat_id, None, Some(story), None, content, cid).await {
                    Ok(_) => toast_c.add_toast(utils::toast(&gettext("Sent story reply"))),
                    Err(e) => toast_c.add_toast(utils::toast(&e.message)),
                }
            });
        }))
    };
    {
        let sr = send_reply.clone();
        reply_btn.connect_clicked(move |_| sr());
    }
    {
        let sr = send_reply.clone();
        reply_entry.connect_activate(move |_| sr());
    }

    // Clean teardown of video pipeline & open_story on window close
    {
        let active_media = active_media.clone();
        let last_opened = last_opened.clone();
        let load_seq = load_seq.clone();
        let closed = closed.clone();
        let session_weak = session.downgrade();
        win.connect_close_request(move |_| {
            closed.set(true);
            // Loads still in flight must not start a player (and its sound) in a closed window.
            load_seq.set(load_seq.get().wrapping_add(1));
            if let Some(m) = active_media.borrow_mut().take() {
                m.pause();
                m.clear();
            }
            if let (Some((cid, sid)), Some(sess)) = (last_opened.take(), session_weak.upgrade()) {
                let client_id = sess.client_().id();
                utils::spawn(async move {
                    let _ = tdlib::functions::close_story(cid, sid, client_id).await;
                });
            }
            glib::Propagation::Proceed
        });
    }

    // Keyboard shortcuts: Escape closes, Left/Right steps when reply entry isn't focused
    let key_ctrl = gtk::EventControllerKey::new();
    key_ctrl.connect_key_pressed(clone!(#[weak] win, #[weak] prev_btn, #[weak] next_btn, #[weak] reply_entry, #[upgrade_or] glib::Propagation::Proceed,
        move |_, key, _, _| {
            if key == gdk::Key::Escape {
                win.close();
                return glib::Propagation::Stop;
            }
            if !reply_entry.has_focus() {
                if key == gdk::Key::Left && prev_btn.is_sensitive() {
                    prev_btn.emit_clicked();
                    return glib::Propagation::Stop;
                }
                if key == gdk::Key::Right && next_btn.is_sensitive() {
                    next_btn.emit_clicked();
                    return glib::Propagation::Stop;
                }
            }
            glib::Propagation::Proceed
        }
    ));
    win.add_controller(key_ctrl);

    // Fetch active stories asynchronously
    let sess_for_load = session.clone();
    let left_list_load = left_list.clone();
    let bundles_load = bundles.clone();
    let cur_bundle_load = cur_bundle_idx.clone();
    let render_load = render_current.clone();
    utils::spawn(async move {
        let client_id = sess_for_load.client_().id();
        let _ = tdlib::functions::load_active_stories(tdlib::enums::StoryList::Main, client_id).await;

        let mut candidate_chats: Vec<(i64, String)> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        if let Some(init_id) = initial_chat_id {
            let title = sess_for_load
                .try_chat(init_id)
                .map(|c| c.title())
                .unwrap_or_else(|| format!("Chat {init_id}"));
            if seen.insert(init_id) {
                candidate_chats.push((init_id, title));
            }
        }
        let me_id = sess_for_load.me_().id();
        if seen.insert(me_id) {
            candidate_chats.push((me_id, gettext("My Stories")));
        }

        let main_list = sess_for_load.main_chat_list();
        let n = main_list.n_items().min(45);
        for pos in 0..n {
            if let Some(item) = main_list.item(pos).and_downcast::<model::ChatListItem>() {
                let chat = item.chat_();
                if seen.insert(chat.id()) {
                    candidate_chats.push((chat.id(), chat.title()));
                }
            }
        }

        let mut found = Vec::new();
        for (cid, title) in candidate_chats {
            if let Ok(tdlib::enums::ChatActiveStories::ChatActiveStories(active)) =
                tdlib::functions::get_chat_active_stories(cid, client_id).await
            {
                if !active.stories.is_empty() {
                    let story_ids: Vec<i32> = active.stories.into_iter().map(|s| s.story_id).collect();
                    found.push(ChatStoryBundle {
                        chat_id: cid,
                        title,
                        story_ids,
                        max_read_id: active.max_read_story_id,
                    });
                }
            }
        }

        while let Some(c) = left_list_load.first_child() {
            left_list_load.remove(&c);
        }

        if found.is_empty() {
            let empty = adw::ActionRow::builder()
                .title(gettext("No Active Stories"))
                .subtitle(gettext("Contacts and channels with active 24h stories appear here"))
                .sensitive(false)
                .build();
            left_list_load.append(&empty);
            bundles_load.replace(found);
            render_load();
            return;
        }

        let mut start_idx = 0usize;
        for (idx, b) in found.iter().enumerate() {
            if Some(b.chat_id) == initial_chat_id {
                start_idx = idx;
            }
            let unread = b.story_ids.iter().filter(|&&id| id > b.max_read_id).count();
            let sub = if unread > 0 {
                format!("{unread} new · {} total", b.story_ids.len())
            } else {
                format!("{} stories", b.story_ids.len())
            };
            let row = adw::ActionRow::builder()
                .title(utils::escape(&b.title))
                .subtitle(sub)
                .build();
            left_list_load.append(&row);
        }

        bundles_load.replace(found);
        cur_bundle_load.set(start_idx);
        if let Some(row) = left_list_load.row_at_index(start_idx as i32) {
            left_list_load.select_row(Some(&row));
        }
        render_load();
    });

    win.present();
}
