use std::cell::RefCell;

use adw::prelude::*;
use adw::subclass::prelude::*;
use base64::Engine;
use glib::clone;
use gtk::gdk;
use gtk::glib;
use gtk::pango;

use crate::model;
use crate::utils;

/// Extracted cover-image descriptor for a TDLib `LinkPreview`.
#[derive(Clone, Debug)]
pub(crate) struct LinkPreviewCover {
    pub(crate) minithumbnail_jpeg: Option<Vec<u8>>,
    pub(crate) file: Option<tdlib::types::File>,
    pub(crate) width: i32,
    pub(crate) height: i32,
}

/// Picks a clean site label: explicit `site_name` if provided, otherwise the
/// bare host from `display_url` / `url` (without `www.`).
pub(crate) fn display_site_name(site_name: &str, display_url: &str, url: &str) -> String {
    let trimmed = site_name.trim();
    if !trimmed.is_empty() {
        return trimmed.to_string();
    }
    let candidate = if !display_url.trim().is_empty() {
        display_url.trim()
    } else {
        url.trim()
    };
    let without_scheme = candidate
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(candidate);
    let host = without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .trim_start_matches("www.");
    if !host.is_empty() {
        host.to_string()
    } else {
        candidate.to_string()
    }
}

/// Decides whether to show a full-width article cover banner vs a compact 64 px
/// right-hand thumbnail.
pub(crate) fn should_use_large_cover(show_large_media: bool, width: i32, height: i32) -> bool {
    if width <= 0 || height <= 0 {
        return false;
    }
    if show_large_media {
        return width >= 220;
    }
    width >= 360 && f64::from(width) / f64::from(height) >= 1.15
}

fn decode_minithumbnail(mini: Option<&tdlib::types::Minithumbnail>) -> Option<Vec<u8>> {
    mini.and_then(|m| base64::engine::general_purpose::STANDARD.decode(&m.data).ok())
}

fn cover_from_photo(photo: &tdlib::types::Photo) -> Option<LinkPreviewCover> {
    // Prefer a desktop-crisp ~480–800 px cover size (smallest >= 480 px, else largest).
    let best = photo
        .sizes
        .iter()
        .filter(|s| s.width >= 480)
        .min_by_key(|s| s.width)
        .or_else(|| photo.sizes.iter().max_by_key(|s| s.width));
    let (file, width, height) = match best {
        Some(sz) => (Some(sz.photo.clone()), sz.width, sz.height),
        None => (None, 0, 0),
    };
    let minithumbnail_jpeg = decode_minithumbnail(photo.minithumbnail.as_ref());
    if file.is_none() && minithumbnail_jpeg.is_none() {
        return None;
    }
    Some(LinkPreviewCover {
        minithumbnail_jpeg,
        file,
        width,
        height,
    })
}

fn cover_from_chat_photo(photo: &tdlib::types::ChatPhoto) -> Option<LinkPreviewCover> {
    let best = photo
        .sizes
        .iter()
        .filter(|s| s.width >= 160)
        .min_by_key(|s| s.width)
        .or_else(|| photo.sizes.iter().max_by_key(|s| s.width));
    let (file, width, height) = match best {
        Some(sz) => (Some(sz.photo.clone()), sz.width, sz.height),
        None => (None, 0, 0),
    };
    let minithumbnail_jpeg = decode_minithumbnail(photo.minithumbnail.as_ref());
    if file.is_none() && minithumbnail_jpeg.is_none() {
        return None;
    }
    Some(LinkPreviewCover {
        minithumbnail_jpeg,
        file,
        width,
        height,
    })
}

fn cover_from_thumbnail(
    thumb: Option<&tdlib::types::Thumbnail>,
    mini: Option<&tdlib::types::Minithumbnail>,
) -> Option<LinkPreviewCover> {
    let minithumbnail_jpeg = decode_minithumbnail(mini);
    let (file, width, height) = match thumb {
        Some(t) if matches!(t.format, tdlib::enums::ThumbnailFormat::Jpeg | tdlib::enums::ThumbnailFormat::Png | tdlib::enums::ThumbnailFormat::Webp) => {
            (Some(t.file.clone()), t.width, t.height)
        }
        _ => (None, 0, 0),
    };
    if file.is_none() && minithumbnail_jpeg.is_none() {
        return None;
    }
    Some(LinkPreviewCover {
        minithumbnail_jpeg,
        file,
        width,
        height,
    })
}

/// Extracts the best cover image (minithumbnail + full file) from a TDLib `LinkPreview`.
pub(crate) fn extract_link_preview_cover(
    preview: &tdlib::types::LinkPreview,
) -> Option<LinkPreviewCover> {
    use tdlib::enums::LinkPreviewType::*;
    match &preview.r#type {
        Article(a) => a.photo.as_ref().and_then(cover_from_photo),
        Photo(p) => cover_from_photo(&p.photo),
        App(a) => cover_from_photo(&a.photo),
        WebApp(w) => w.photo.as_ref().and_then(cover_from_photo),
        Video(v) => v
            .cover
            .as_ref()
            .and_then(cover_from_photo)
            .or_else(|| {
                cover_from_thumbnail(
                    v.video.thumbnail.as_ref(),
                    v.video.minithumbnail.as_ref(),
                )
            }),
        EmbeddedVideoPlayer(v) => v.thumbnail.as_ref().and_then(cover_from_photo).or_else(|| {
            v.video.as_ref().and_then(|vid| {
                cover_from_thumbnail(vid.thumbnail.as_ref(), vid.minithumbnail.as_ref())
            })
        }),
        EmbeddedAnimationPlayer(a) => a.thumbnail.as_ref().and_then(cover_from_photo).or_else(|| {
            a.animation.as_ref().and_then(|anim| {
                cover_from_thumbnail(anim.thumbnail.as_ref(), anim.minithumbnail.as_ref())
            })
        }),
        Album(al) => al.media.first().and_then(|item| match item {
            tdlib::enums::LinkPreviewAlbumMedia::Photo(p) => cover_from_photo(&p.photo),
            tdlib::enums::LinkPreviewAlbumMedia::Video(v) => cover_from_thumbnail(
                v.video.thumbnail.as_ref(),
                v.video.minithumbnail.as_ref(),
            ),
        }),
        Chat(c) => c.photo.as_ref().and_then(cover_from_chat_photo),
        DirectMessagesChat(c) => c.photo.as_ref().and_then(cover_from_chat_photo),
        User(u) => u.photo.as_ref().and_then(cover_from_chat_photo),
        Document(d) => cover_from_thumbnail(
            d.document.thumbnail.as_ref(),
            d.document.minithumbnail.as_ref(),
        ),
        _ => None,
    }
}

/// Paints a `LinkPreviewCover` onto `picture` (immediate minithumbnail + async full download).
pub(crate) fn load_cover_into_picture(
    picture: &gtk::Picture,
    cover: &LinkPreviewCover,
    session: Option<&model::ClientStateSession>,
) {
    if let Some(ref mini) = cover.minithumbnail_jpeg {
        if let Ok(tex) = gdk::Texture::from_bytes(&glib::Bytes::from(mini)) {
            picture.set_paintable(Some(&tex));
            picture.set_visible(true);
        }
    }
    let Some(ref file) = cover.file else {
        return;
    };
    if file.local.is_downloading_completed && !file.local.path.is_empty() {
        if let Ok(tex) = gdk::Texture::from_filename(&file.local.path) {
            picture.set_paintable(Some(&tex));
            picture.set_visible(true);
            return;
        }
    }
    let Some(session) = session else {
        return;
    };
    let file_id = file.id;
    let weak_pic = picture.downgrade();
    let sess = session.clone();
    utils::spawn(async move {
        if let Ok(downloaded) = sess.download_file(file_id).await {
            if !downloaded.local.path.is_empty() {
                if let (Some(pic), Ok(tex)) = (
                    weak_pic.upgrade(),
                    gdk::Texture::from_filename(&downloaded.local.path),
                ) {
                    pic.set_paintable(Some(&tex));
                    pic.set_visible(true);
                }
            }
        }
    });
}

mod imp {
    use super::*;

    #[derive(Debug, Default)]
    pub(crate) struct LinkPreview {
        pub(super) url: RefCell<String>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for LinkPreview {
        const NAME: &'static str = "ApsisLinkPreview";
        type Type = super::LinkPreview;
        type ParentType = adw::Bin;
    }

    impl ObjectImpl for LinkPreview {}
    impl WidgetImpl for LinkPreview {}
    impl BinImpl for LinkPreview {}
}

glib::wrapper! {
    pub(crate) struct LinkPreview(ObjectSubclass<imp::LinkPreview>)
        @extends gtk::Widget, adw::Bin;
}

impl LinkPreview {
    pub(crate) fn new_from_tdlib(
        preview: &tdlib::types::LinkPreview,
        session: &model::ClientStateSession,
    ) -> Self {
        let site = display_site_name(&preview.site_name, &preview.display_url, &preview.url);
        let title = preview.title.trim().to_string();
        let description = preview
            .description
            .text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let cover = extract_link_preview_cover(preview);
        let large_cover = cover
            .as_ref()
            .is_some_and(|c| should_use_large_cover(preview.show_large_media, c.width, c.height));

        Self::build_card(
            &preview.url,
            &site,
            &title,
            &description,
            cover.as_ref(),
            large_cover,
            Some(session),
            None,
        )
    }

    /// Headless QA / preview constructor with a local `gdk::Texture` cover image.
    #[cfg(feature = "qa")]
    pub(crate) fn new_qa_preview(
        url: &str,
        site_name: &str,
        title: &str,
        description: &str,
        cover_texture: Option<&gdk::Texture>,
        large_cover: bool,
    ) -> Self {
        Self::build_card(
            url,
            site_name,
            title,
            description,
            None,
            large_cover,
            None,
            cover_texture,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn build_card(
        url: &str,
        site: &str,
        title: &str,
        description: &str,
        cover: Option<&LinkPreviewCover>,
        large_cover: bool,
        session: Option<&model::ClientStateSession>,
        qa_texture: Option<&gdk::Texture>,
    ) -> Self {
        let obj: Self = glib::Object::new();
        obj.imp().url.replace(url.to_string());
        obj.add_css_class("link-preview-card");
        obj.set_cursor_from_name(Some("pointer"));
        if !url.is_empty() {
            obj.set_tooltip_text(Some(url));
        }

        let outer = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(0)
            .overflow(gtk::Overflow::Hidden)
            .build();

        let accent_bar = gtk::Box::builder()
            .width_request(3)
            .vexpand(true)
            .build();
        accent_bar.add_css_class("link-preview-accent-bar");
        outer.append(&accent_bar);

        let body = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(4)
            .hexpand(true)
            .margin_top(7)
            .margin_bottom(7)
            .margin_start(9)
            .margin_end(9)
            .build();

        let has_cover = cover.is_some() || qa_texture.is_some();

        let text_col = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .hexpand(true)
            .build();

        if !site.is_empty() {
            let site_lbl = gtk::Label::builder()
                .label(site)
                .xalign(0.0)
                .ellipsize(pango::EllipsizeMode::End)
                .single_line_mode(true)
                .build();
            site_lbl.add_css_class("link-preview-site");
            text_col.append(&site_lbl);
        }

        if !title.is_empty() {
            let title_lbl = gtk::Label::builder()
                .label(title)
                .xalign(0.0)
                .wrap(true)
                .wrap_mode(pango::WrapMode::WordChar)
                .lines(2)
                .ellipsize(pango::EllipsizeMode::End)
                .build();
            title_lbl.add_css_class("link-preview-title");
            text_col.append(&title_lbl);
        }

        if !description.is_empty() {
            let desc_lbl = gtk::Label::builder()
                .label(description)
                .xalign(0.0)
                .wrap(true)
                .wrap_mode(pango::WrapMode::WordChar)
                .lines(if large_cover { 2 } else { 3 })
                .ellipsize(pango::EllipsizeMode::End)
                .build();
            desc_lbl.add_css_class("link-preview-desc");
            text_col.append(&desc_lbl);
        }

        if has_cover && large_cover {
            let pic = gtk::Picture::builder()
                .content_fit(gtk::ContentFit::Cover)
                .can_shrink(true)
                .hexpand(true)
                .height_request(164)
                .overflow(gtk::Overflow::Hidden)
                .visible(false)
                .build();
            pic.add_css_class("link-preview-cover-banner");
            if let Some(tex) = qa_texture {
                pic.set_paintable(Some(tex));
                pic.set_visible(true);
            } else if let Some(cov) = cover {
                load_cover_into_picture(&pic, cov, session);
            }
            body.append(&text_col);
            body.append(&pic);
        } else if has_cover {
            let row = gtk::Box::builder()
                .orientation(gtk::Orientation::Horizontal)
                .spacing(10)
                .hexpand(true)
                .build();
            row.append(&text_col);
            let pic = gtk::Picture::builder()
                .content_fit(gtk::ContentFit::Cover)
                .can_shrink(true)
                .width_request(60)
                .height_request(60)
                .valign(gtk::Align::Center)
                .overflow(gtk::Overflow::Hidden)
                .visible(false)
                .build();
            pic.add_css_class("link-preview-cover-thumb");
            if let Some(tex) = qa_texture {
                pic.set_paintable(Some(tex));
                pic.set_visible(true);
            } else if let Some(cov) = cover {
                load_cover_into_picture(&pic, cov, session);
            }
            row.append(&pic);
            body.append(&row);
        } else {
            body.append(&text_col);
        }

        outer.append(&body);
        obj.set_child(Some(&outer));

        let click = gtk::GestureClick::builder().button(1).build();
        click.connect_released(clone!(#[weak] obj, move |gesture, n_press, _, _| {
            if n_press == 1 {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                let url = obj.imp().url.borrow().clone();
                if !url.is_empty() {
                    utils::open_external_uri(&obj, &url);
                }
            }
        }));
        obj.add_controller(click);

        obj
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn site_name_prefers_explicit_or_strips_www_domain() {
        assert_eq!(
            display_site_name("GitHub", "github.com/rust-lang/rust", "https://github.com/rust-lang/rust"),
            "GitHub"
        );
        assert_eq!(
            display_site_name("", "https://www.nytimes.com/2026/11/story", "https://www.nytimes.com/2026/11/story"),
            "nytimes.com"
        );
        assert_eq!(
            display_site_name("", "", "https://docs.example.com/guide?p=1"),
            "docs.example.com"
        );
    }

    #[test]
    fn large_cover_selection_respects_flag_and_aspect() {
        assert!(should_use_large_cover(true, 400, 220));
        assert!(!should_use_large_cover(true, 120, 120));
        assert!(should_use_large_cover(false, 640, 360));
        assert!(!should_use_large_cover(false, 256, 256));
        assert!(!should_use_large_cover(false, 0, 0));
    }
}
