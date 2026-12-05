use std::cell::Cell;
use std::cell::RefCell;
use std::path::Path;
use std::sync::OnceLock;

use gettextrs::gettext;
use glib::clone;
use gtk::gdk;
use gtk::gio;
use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;
use gtk::CompositeTemplate;

use crate::model;
use crate::ui;
use crate::ui::MessageBaseExt;
use crate::utils;

mod imp {
    use super::*;

    #[derive(Debug, Default, CompositeTemplate)]
    #[template(resource = "/com/norvitech/apsis-messenger/ui/session/content/message_row/album.ui")]
    pub(crate) struct MessageAlbum {
        pub(super) item: RefCell<Option<model::ChatHistoryItem>>,
        pub(super) handlers: RefCell<Vec<(glib::WeakRef<model::Message>, glib::SignalHandlerId)>>,
        pub(super) load_seq: Cell<u64>,
        /// Spoiler tiles the user tapped open (by message id); reset for another album.
        pub(super) revealed: RefCell<std::collections::HashSet<i64>>,
        /// Follows the chat's bubble width, so an album scales with the window.
        pub(super) width_handler: RefCell<Option<(glib::WeakRef<ui::ChatHistory>, glib::SignalHandlerId)>>,
        #[template_child]
        pub(super) message_bubble: TemplateChild<ui::MessageBubble>,
        #[template_child]
        pub(super) mosaic_grid: TemplateChild<gtk::Grid>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for MessageAlbum {
        const NAME: &'static str = "ApsisMessageAlbum";
        type Type = super::MessageAlbum;
        type ParentType = ui::MessageBase;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for MessageAlbum {
        fn properties() -> &'static [glib::ParamSpec] {
            static PROPERTIES: OnceLock<Vec<glib::ParamSpec>> = OnceLock::new();
            PROPERTIES.get_or_init(|| {
                vec![
                    glib::ParamSpecObject::builder::<model::ChatHistoryItem>("message")
                        .explicit_notify()
                        .build(),
                ]
            })
        }

        fn set_property(&self, _id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
            match pspec.name() {
                "message" => self.obj().set_message(value.get().unwrap()),
                _ => unimplemented!(),
            }
        }

        fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            match pspec.name() {
                "message" => self.item.borrow().to_value(),
                _ => unimplemented!(),
            }
        }

        fn dispose(&self) {
            self.obj().disconnect_handlers();
        }
    }

    impl WidgetImpl for MessageAlbum {
        fn root(&self) {
            self.parent_root();
            let obj = self.obj();
            obj.unbind_history_width();
            if let Some(history) = obj
                .ancestor(ui::ChatHistory::static_type())
                .and_downcast::<ui::ChatHistory>()
            {
                obj.apply_album_width(history.bubble_max_width());
                let handler = history.connect_notify_local(
                    Some("bubble-max-width"),
                    glib::clone!(#[weak] obj, move |history, _| {
                        obj.apply_album_width(history.bubble_max_width());
                    }),
                );
                self.width_handler.replace(Some((history.downgrade(), handler)));
            }
        }

        fn unroot(&self) {
            self.obj().unbind_history_width();
            self.parent_unroot();
        }
    }
    impl ui::MessageBaseImpl for MessageAlbum {}
}

glib::wrapper! {
    pub(crate) struct MessageAlbum(ObjectSubclass<imp::MessageAlbum>)
        @extends gtk::Widget, ui::MessageBase;
}

impl ui::MessageBaseExt for MessageAlbum {
    type Message = model::ChatHistoryItem;

    fn set_message(&self, item: &Self::Message) {
        let imp = self.imp();
        if imp.item.borrow().as_ref() == Some(item) {
            return;
        }

        self.disconnect_handlers();
        imp.item.replace(Some(item.clone()));
        imp.revealed.borrow_mut().clear();

        if let Some(messages) = item.album_messages() {
            if let Some(lead) = messages.first() {
                imp.message_bubble.update_from_message(lead, false);
            }
            let mut handlers = Vec::with_capacity(messages.len());
            for msg in messages {
                let hid = msg.connect_content_notify(clone!(#[weak(rename_to = obj)] self, move |_| {
                    obj.rebuild_mosaic();
                }));
                handlers.push((msg.downgrade(), hid));
            }
            imp.handlers.replace(handlers);
            self.rebuild_mosaic();
        }

        self.notify("message");
    }
}

/// An album's width: 420 px where the chat has room, otherwise the chat's bubble width
/// (a fixed 420 px kept narrow windows from fitting the chat).
const ALBUM_WIDTH: i32 = 420;

impl MessageAlbum {
    fn album_width(&self) -> i32 {
        self.ancestor(ui::ChatHistory::static_type())
            .and_downcast::<ui::ChatHistory>()
            .map_or(ALBUM_WIDTH, |h| h.bubble_max_width().min(ALBUM_WIDTH))
    }

    fn apply_album_width(&self, bubble_max_width: i32) {
        let width = bubble_max_width.min(ALBUM_WIDTH);
        if self.imp().mosaic_grid.width_request() != width {
            self.imp().mosaic_grid.set_width_request(width);
        }
    }

    fn unbind_history_width(&self) {
        if let Some((history, handler)) = self.imp().width_handler.take() {
            if let Some(history) = history.upgrade() {
                history.disconnect(handler);
            }
        }
    }

    fn disconnect_handlers(&self) {
        for (weak_msg, hid) in self.imp().handlers.take() {
            if let Some(msg) = weak_msg.upgrade() {
                msg.disconnect(hid);
            }
        }
    }

    fn clear_grid(&self) {
        let grid = &*self.imp().mosaic_grid;
        while let Some(child) = grid.first_child() {
            grid.remove(&child);
        }
    }

    fn rebuild_mosaic(&self) {
        self.clear_grid();
        let imp = self.imp();
        let seq = imp.load_seq.get().wrapping_add(1);
        imp.load_seq.set(seq);

        let item_opt = imp.item.borrow().clone();
        let Some(item) = item_opt else {
            return;
        };
        let Some(messages) = item.album_messages() else {
            return;
        };
        if messages.is_empty() {
            return;
        }

        // First non-empty caption in the album becomes the unified album caption
        let mut unified_caption = String::new();
        for m in messages {
            let cap = match m.content().0 {
                tdlib::enums::MessageContent::MessagePhoto(p) => utils::parse_formatted_text(p.caption),
                tdlib::enums::MessageContent::MessageVideo(v) => utils::parse_formatted_text(v.caption),
                _ => String::new(),
            };
            if !cap.trim().is_empty() {
                unified_caption = cap;
                break;
            }
        }
        imp.message_bubble.set_label(unified_caption);

        let count = messages.len();
        let cols: i32 = if count <= 4 { 2 } else { 3 };
        let cell_h: i32 = match count {
            2 => 210,
            3 | 4 => 160,
            _ => 128,
        };
        let total_w = self.album_width();
        imp.mosaic_grid.set_width_request(total_w);
        imp.mosaic_grid.set_hexpand(true);

        for (idx, msg) in messages.iter().enumerate() {
            let tile = self.build_tile(msg, cell_h, seq);

            // Layout geometry: for 3 items, item 0 spans 2 rows on left, items 1..2 stack on right!
            if count == 3 {
                match idx {
                    0 => {
                        tile.set_height_request(cell_h * 2 + 3);
                        imp.mosaic_grid.attach(&tile, 0, 0, 1, 2);
                    }
                    1 => imp.mosaic_grid.attach(&tile, 1, 0, 1, 1),
                    _ => imp.mosaic_grid.attach(&tile, 1, 1, 1, 1),
                }
            } else {
                let col = (idx as i32) % cols;
                let row = (idx as i32) / cols;
                // If odd trailing tile on 2-col layout (e.g., 5th item on 3-col or odd item), span remaining columns cleanly
                let is_last = idx + 1 == count;
                let span = if is_last && col < cols - 1 {
                    cols - col
                } else {
                    1
                };
                imp.mosaic_grid.attach(&tile, col, row, span, 1);
            }
        }
    }

    fn build_tile(&self, msg: &model::Message, cell_h: i32, expected_seq: u64) -> gtk::Overlay {
        let overlay = gtk::Overlay::new();
        overlay.set_hexpand(true);
        overlay.set_vexpand(true);
        overlay.set_height_request(cell_h);
        overlay.set_overflow(gtk::Overflow::Hidden);
        overlay.add_css_class("album-tile");

        let picture = gtk::Picture::new();
        picture.set_content_fit(gtk::ContentFit::Cover);
        picture.set_can_shrink(true);
        picture.set_hexpand(true);
        picture.set_vexpand(true);
        overlay.set_child(Some(&picture));

        let mut file_to_download: Option<i32> = None;
        let mut ready_path: Option<String> = None;

        // Spoiler, view-once and timed media stay behind a blurred minithumbnail: nothing is
        // downloaded or shown in the clear until the user opens it.
        let concealment = match utils::media_concealment(msg) {
            Some(utils::MediaConcealment::Spoiler)
                if self.imp().revealed.borrow().contains(&msg.id()) =>
            {
                None
            }
            other => other,
        };
        let user_opened = self.imp().revealed.borrow().contains(&msg.id());

        match msg.content().0 {
            tdlib::enums::MessageContent::MessagePhoto(mut p) => {
                if let Some(mini) = p.photo.minithumbnail {
                    if let Ok(tex) = gdk::Texture::from_bytes(&glib::Bytes::from_owned(
                        glib::base64_decode(&mini.data),
                    )) {
                        picture.set_paintable(Some(&tex));
                    }
                }
                if let Some(sz) = p.photo.sizes.pop() {
                    if sz.photo.local.is_downloading_completed
                        && !sz.photo.local.path.is_empty()
                        && Path::new(&sz.photo.local.path).exists()
                    {
                        ready_path = Some(sz.photo.local.path);
                    } else if user_opened
                        || utils::should_auto_download_photo(sz.photo.size.max(sz.photo.expected_size))
                    {
                        // Otherwise the minithumbnail stays and a tap opens the viewer, which
                        // downloads the photo.
                        file_to_download = Some(sz.photo.id);
                    }
                }
            }
            tdlib::enums::MessageContent::MessageVideo(v) => {
                if let Some(mini) = v.video.minithumbnail {
                    if let Ok(tex) = gdk::Texture::from_bytes(&glib::Bytes::from_owned(
                        glib::base64_decode(&mini.data),
                    )) {
                        picture.set_paintable(Some(&tex));
                    }
                }
                if let Some(thumb) = v.video.thumbnail {
                    if matches!(thumb.format, tdlib::enums::ThumbnailFormat::Jpeg | tdlib::enums::ThumbnailFormat::Png | tdlib::enums::ThumbnailFormat::Webp) {
                        if thumb.file.local.is_downloading_completed
                            && !thumb.file.local.path.is_empty()
                            && Path::new(&thumb.file.local.path).exists()
                        {
                            ready_path = Some(thumb.file.local.path);
                        } else {
                            file_to_download = Some(thumb.file.id);
                        }
                    }
                }
                let badge = gtk::Label::new(Some(&format!(
                    "▶ {}",
                    ui::message_row_audio_format_duration(i64::from(v.video.duration))
                )));
                badge.add_css_class("album-video-badge");
                badge.set_halign(gtk::Align::Start);
                badge.set_valign(gtk::Align::End);
                badge.set_margin_start(6);
                badge.set_margin_bottom(6);
                overlay.add_overlay(&badge);
            }
            _ => {}
        }

        if let Some(concealment) = concealment {
            ready_path = None;
            file_to_download = None;
            picture.add_css_class("concealed");
            let hint = gtk::Label::builder()
                .label(match concealment {
                    utils::MediaConcealment::Spoiler => gettext("Spoiler — tap to reveal"),
                    utils::MediaConcealment::SelfDestruct => gettext("Tap to view"),
                })
                .halign(gtk::Align::Center)
                .valign(gtk::Align::Center)
                .can_target(false)
                .css_classes(["conceal-hint"])
                .build();
            overlay.add_overlay(&hint);
        }

        if let Some(path) = ready_path {
            utils::spawn(clone!(#[weak(rename_to = obj)] self, #[weak] picture, async move {
                if let Ok(Ok(tex)) = gio::spawn_blocking(move || utils::decode_image_from_path(&path)).await {
                    if obj.imp().load_seq.get() == expected_seq {
                        picture.set_paintable(Some(&tex));
                    }
                }
            }));
        } else if let Some(fid) = file_to_download {
            let session = msg.chat_().session_();
            utils::spawn(clone!(#[weak(rename_to = obj)] self, #[weak] picture, #[weak] session, async move {
                if let Ok(file) = session.download_file(fid).await {
                    let p = file.local.path;
                    if !p.is_empty() {
                        if let Ok(Ok(tex)) = gio::spawn_blocking(move || utils::decode_image_from_path(&p)).await {
                            if obj.imp().load_seq.get() == expected_seq {
                                picture.set_paintable(Some(&tex));
                            }
                        }
                    }
                }
            }));
        }

        let click = gtk::GestureClick::builder().button(1).build();
        let target_msg = msg.clone();
        click.connect_released(clone!(#[weak(rename_to = obj)] self, move |gesture, n_press, _, _| {
            if n_press == 1 {
                if let Some(history) = obj
                    .ancestor(ui::ChatHistory::static_type())
                    .and_downcast::<ui::ChatHistory>()
                {
                    if history.is_selection_mode() {
                        history.toggle_message_selected(target_msg.id());
                        gesture.set_state(gtk::EventSequenceState::Claimed);
                        return;
                    }
                }
                gesture.set_state(gtk::EventSequenceState::Claimed);
                // A spoiler first unveils in place; everything else opens the viewer.
                if utils::media_concealment(&target_msg) == Some(utils::MediaConcealment::Spoiler)
                    && obj.imp().revealed.borrow_mut().insert(target_msg.id())
                {
                    obj.rebuild_mosaic();
                    return;
                }
                if let Some(window) = obj.root().and_downcast::<gtk::Window>() {
                    ui::MediaViewerWindow::new(&window, &target_msg).present();
                }
            }
        }));
        overlay.add_controller(click);

        overlay
    }
}
