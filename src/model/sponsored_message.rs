use std::cell::OnceCell;
use std::path::Path;

use glib::Properties;
use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;

use crate::model;
use crate::types::MessageId;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SponsoredMediaKind {
    Photo,
    Video,
    Animation,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SponsoredMedia {
    pub(crate) kind: SponsoredMediaKind,
    pub(crate) path: String,
    pub(crate) thumbnail_path: Option<String>,
    pub(crate) width: i32,
    pub(crate) height: i32,
    pub(crate) duration_secs: i32,
}

#[derive(Debug, Clone)]
struct MediaSpec {
    kind: SponsoredMediaKind,
    file: tdlib::types::File,
    thumbnail_file: Option<tdlib::types::File>,
    width: i32,
    height: i32,
    duration_secs: i32,
}

fn static_thumbnail_file(thumbnail: Option<&tdlib::types::Thumbnail>) -> Option<tdlib::types::File> {
    let thumb = thumbnail?;
    if matches!(
        thumb.format,
        tdlib::enums::ThumbnailFormat::Jpeg
            | tdlib::enums::ThumbnailFormat::Png
            | tdlib::enums::ThumbnailFormat::Webp
    ) {
        Some(thumb.file.clone())
    } else {
        None
    }
}

fn select_photo_size(sizes: &[tdlib::types::PhotoSize]) -> Option<&tdlib::types::PhotoSize> {
    sizes
        .iter()
        .find(|s| s.r#type == "y")
        .or_else(|| sizes.iter().find(|s| s.r#type == "w"))
        .or_else(|| sizes.iter().find(|s| s.r#type == "x"))
        .or_else(|| sizes.last())
}

fn extract_media_spec(content: &tdlib::enums::MessageContent) -> Option<MediaSpec> {
    use tdlib::enums::MessageContent::*;
    match content {
        MessagePhoto(data) => {
            let size = select_photo_size(&data.photo.sizes)?;
            Some(MediaSpec {
                kind: SponsoredMediaKind::Photo,
                file: size.photo.clone(),
                thumbnail_file: None,
                width: size.width,
                height: size.height,
                duration_secs: 0,
            })
        }
        MessageVideo(data) => Some(MediaSpec {
            kind: SponsoredMediaKind::Video,
            file: data.video.video.clone(),
            thumbnail_file: static_thumbnail_file(data.video.thumbnail.as_ref()),
            width: data.video.width,
            height: data.video.height,
            duration_secs: data.video.duration,
        }),
        MessageAnimation(data) => Some(MediaSpec {
            kind: SponsoredMediaKind::Animation,
            file: data.animation.animation.clone(),
            thumbnail_file: static_thumbnail_file(data.animation.thumbnail.as_ref()),
            width: data.animation.width,
            height: data.animation.height,
            duration_secs: data.animation.duration,
        }),
        _ => None,
    }
}

async fn ensure_downloaded(
    session: &model::ClientStateSession,
    file: &tdlib::types::File,
) -> Option<String> {
    if file.local.is_downloading_completed
        && !file.local.path.is_empty()
        && Path::new(&file.local.path).exists()
    {
        return Some(file.local.path.clone());
    }
    match session.download_file(file.id).await {
        Ok(downloaded)
            if downloaded.local.is_downloading_completed
                && !downloaded.local.path.is_empty()
                && Path::new(&downloaded.local.path).exists() =>
        {
            Some(downloaded.local.path)
        }
        Ok(_) => None,
        Err(e) => {
            log::warn!("Failed to download sponsored media file {}: {:?}", file.id, e);
            None
        }
    }
}

fn collect_disclosure_lines(sponsor_info: &str, additional_info: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let s = sponsor_info.trim();
    if !s.is_empty() {
        lines.push(s.to_string());
    }
    let a = additional_info.trim();
    if !a.is_empty() && a != s {
        lines.push(a.to_string());
    }
    lines
}

mod imp {
    use super::*;

    #[derive(Debug, Properties, Default)]
    #[properties(wrapper_type = super::SponsoredMessage)]
    pub(crate) struct SponsoredMessage {
        #[property(get, set, construct_only)]
        pub(super) chat: OnceCell<model::Chat>,
        #[property(get, set, construct_only)]
        pub(super) message_id: OnceCell<MessageId>,
        #[property(get, set, construct_only)]
        pub(super) content: OnceCell<model::BoxedMessageContent>,
        #[property(get, set, construct_only)]
        pub(super) sponsor_label: OnceCell<String>,
        #[property(get, set, construct_only)]
        pub(super) is_recommended: OnceCell<bool>,
        #[property(get, set, construct_only)]
        pub(super) button_text: OnceCell<String>,
        #[property(get, set, construct_only)]
        pub(super) sponsor_url: OnceCell<String>,
        #[property(get, set, construct_only)]
        pub(super) sponsor_info: OnceCell<String>,
        #[property(get, set, construct_only)]
        pub(super) additional_info: OnceCell<String>,
        pub(super) media: OnceCell<Option<SponsoredMedia>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for SponsoredMessage {
        const NAME: &'static str = "SponsoredMessage";
        type Type = super::SponsoredMessage;
    }

    impl ObjectImpl for SponsoredMessage {
        fn properties() -> &'static [glib::ParamSpec] {
            Self::derived_properties()
        }

        fn set_property(&self, id: usize, value: &glib::Value, pspec: &glib::ParamSpec) {
            self.derived_set_property(id, value, pspec)
        }

        fn property(&self, id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            self.derived_property(id, pspec)
        }
    }
}

glib::wrapper! {
    pub(crate) struct SponsoredMessage(ObjectSubclass<imp::SponsoredMessage>);
}

impl SponsoredMessage {
    fn new(
        chat: &model::Chat,
        sponsored_message: tdlib::types::SponsoredMessage,
        media: Option<SponsoredMedia>,
    ) -> Self {
        let sponsor_url = sponsored_message.sponsor.url.clone();
        let sponsor_info = sponsored_message.sponsor.info.clone();
        let additional_info = sponsored_message.additional_info.clone();
        let obj: Self = glib::Object::builder()
            .property("chat", chat)
            .property("message-id", sponsored_message.message_id)
            .property(
                "content",
                model::BoxedMessageContent(sponsored_message.content),
            )
            .property("sponsor-label", sponsored_message.title)
            .property("is-recommended", sponsored_message.is_recommended)
            .property("button-text", sponsored_message.button_text)
            .property("sponsor-url", sponsor_url)
            .property("sponsor-info", sponsor_info)
            .property("additional-info", additional_info)
            .build();
        let _ = obj.imp().media.set(media);
        obj
    }

    pub(crate) fn media(&self) -> Option<&SponsoredMedia> {
        self.imp().media.get().and_then(Option::as_ref)
    }

    pub(crate) fn disclosure_lines(&self) -> Vec<String> {
        collect_disclosure_lines(&self.sponsor_info(), &self.additional_info())
    }

    /// Requests the next official sponsored message for a channel and ensures any
    /// required media attachment is fully downloaded before returning it, matching
    /// TDLib's `SponsoredMessage` display contract.
    pub(crate) async fn request(chat: &model::Chat) -> Result<Option<Self>, tdlib::types::Error> {
        let session = chat.session_();
        let client_id = session.client_().id();
        let tdlib::enums::SponsoredMessages::SponsoredMessages(sponsored_messages) =
            tdlib::functions::get_chat_sponsored_messages(chat.id(), client_id).await?;

        for sponsored_message in sponsored_messages.messages {
            let media = if let Some(spec) = extract_media_spec(&sponsored_message.content) {
                let Some(path) = ensure_downloaded(&session, &spec.file).await else {
                    log::warn!(
                        "Skipping sponsored message {} until required media finishes downloading",
                        sponsored_message.message_id
                    );
                    continue;
                };
                let thumbnail_path = match spec.thumbnail_file.as_ref() {
                    Some(thumb) => ensure_downloaded(&session, thumb).await,
                    None => None,
                };
                Some(SponsoredMedia {
                    kind: spec.kind,
                    path,
                    thumbnail_path,
                    width: spec.width,
                    height: spec.height,
                    duration_secs: spec.duration_secs,
                })
            } else {
                None
            };
            return Ok(Some(Self::new(chat, sponsored_message, media)));
        }

        Ok(None)
    }

    pub(crate) async fn click(&self, is_media_click: bool, from_fullscreen: bool) {
        let chat = self.chat();
        let client_id = chat.session_().client_().id();
        let _ = tdlib::functions::click_chat_sponsored_message(
            chat.id(),
            self.message_id(),
            is_media_click,
            from_fullscreen,
            client_id,
        )
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_file(id: i32) -> tdlib::types::File {
        tdlib::types::File {
            id,
            size: 1024,
            expected_size: 1024,
            local: tdlib::types::LocalFile::default(),
            remote: tdlib::types::RemoteFile::default(),
        }
    }

    #[test]
    fn extract_media_spec_handles_text_and_media_variants() {
        let text = tdlib::enums::MessageContent::MessageText(tdlib::types::MessageText {
            text: tdlib::types::FormattedText {
                text: "Hello".into(),
                entities: vec![],
            },
            link_preview: None,
            link_preview_options: None,
        });
        assert!(extract_media_spec(&text).is_none());

        let photo = tdlib::enums::MessageContent::MessagePhoto(tdlib::types::MessagePhoto {
            photo: tdlib::types::Photo {
                has_stickers: false,
                minithumbnail: None,
                sizes: vec![
                    tdlib::types::PhotoSize {
                        r#type: "s".into(),
                        photo: dummy_file(10),
                        width: 100,
                        height: 80,
                        progressive_sizes: vec![],
                    },
                    tdlib::types::PhotoSize {
                        r#type: "y".into(),
                        photo: dummy_file(11),
                        width: 1280,
                        height: 720,
                        progressive_sizes: vec![],
                    },
                ],
            },
            caption: tdlib::types::FormattedText::default(),
            show_caption_above_media: false,
            has_spoiler: false,
            is_secret: false,
            video: None,
        });
        let spec = extract_media_spec(&photo).expect("photo spec");
        assert_eq!(spec.kind, SponsoredMediaKind::Photo);
        assert_eq!(spec.file.id, 11);
        assert_eq!((spec.width, spec.height), (1280, 720));

        let video = tdlib::enums::MessageContent::MessageVideo(tdlib::types::MessageVideo {
            video: tdlib::types::Video {
                duration: 15,
                width: 640,
                height: 360,
                file_name: "ad.mp4".into(),
                mime_type: "video/mp4".into(),
                has_stickers: false,
                supports_streaming: true,
                minithumbnail: None,
                thumbnail: None,
                video: dummy_file(22),
            },
            alternative_videos: vec![],
            storyboards: vec![],
            cover: None,
            start_timestamp: 0,
            caption: tdlib::types::FormattedText::default(),
            show_caption_above_media: false,
            has_spoiler: false,
            is_secret: false,
        });
        let vspec = extract_media_spec(&video).expect("video spec");
        assert_eq!(vspec.kind, SponsoredMediaKind::Video);
        assert_eq!(vspec.file.id, 22);
        assert_eq!(vspec.duration_secs, 15);
    }

    #[test]
    fn disclosure_lines_preserve_both_sponsor_and_additional_info() {
        assert_eq!(
            collect_disclosure_lines("Sponsor LLC", "Paid partnership"),
            vec!["Sponsor LLC".to_string(), "Paid partnership".to_string()]
        );
        assert_eq!(
            collect_disclosure_lines("Same text", "Same text"),
            vec!["Same text".to_string()]
        );
        assert_eq!(
            collect_disclosure_lines("", "Only additional"),
            vec!["Only additional".to_string()]
        );
        assert!(collect_disclosure_lines("  ", "").is_empty());
    }
}
