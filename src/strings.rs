use gettextrs::gettext;
use gettextrs::ngettext;
use gtk::glib;

use crate::i18n::gettext_f;
use crate::i18n::ngettext_count;
use crate::i18n::ngettext_f;
use crate::model;
use crate::types::MessageId;
use crate::utils;

pub(crate) fn chat_action(action: &model::ChatAction) -> String {
    use tdlib::enums::ChatAction::*;

    let chat = action.chat_();

    let show_sender = matches!(
        chat.chat_type(),
        model::ChatType::BasicGroup(_) | model::ChatType::Supergroup(_)
    );

    let td_action = &action.action_type().0;

    let action_group = chat.actions().group(td_action);

    match td_action {
        ChoosingContact => {
            if show_sender {
                match action_group.len() {
                    1 => gettext_f(
                        "{sender} is choosing a contact",
                        &[("sender", &message_sender(&action_group[0].sender(), false))],
                    ),
                    2 => gettext_f(
                        "{sender1} and {sender2} are choosing contacts",
                        &[
                            ("sender1", &message_sender(&action_group[0].sender(), false)),
                            ("sender2", &message_sender(&action_group[1].sender(), false)),
                        ],
                    ),
                    len => gettext_f(
                        "{num} people are choosing contacts",
                        &[("num", &len.to_string())],
                    ),
                }
            } else {
                gettext("choosing a contact")
            }
        }
        ChoosingLocation => {
            if show_sender {
                match action_group.len() {
                    1 => gettext_f(
                        "{sender} is choosing a location",
                        &[("sender", &message_sender(&action_group[0].sender(), false))],
                    ),
                    2 => gettext_f(
                        "{sender1} and {sender2} are choosing locations",
                        &[
                            ("sender1", &message_sender(&action_group[0].sender(), false)),
                            ("sender2", &message_sender(&action_group[1].sender(), false)),
                        ],
                    ),
                    len => gettext_f(
                        "{num} people are choosing locations",
                        &[("num", &len.to_string())],
                    ),
                }
            } else {
                gettext("choosing a location")
            }
        }
        ChoosingSticker => {
            if show_sender {
                match action_group.len() {
                    1 => gettext_f(
                        "{sender} is choosing a sticker",
                        &[("sender", &message_sender(&action_group[0].sender(), false))],
                    ),
                    2 => gettext_f(
                        "{sender1} and {sender2} are choosing stickers",
                        &[
                            ("sender1", &message_sender(&action_group[0].sender(), false)),
                            ("sender2", &message_sender(&action_group[1].sender(), false)),
                        ],
                    ),
                    len => gettext_f(
                        "{num} people are choosing stickers",
                        &[("num", &len.to_string())],
                    ),
                }
            } else {
                gettext("choosing a sticker")
            }
        }
        RecordingVideo => {
            if show_sender {
                match action_group.len() {
                    1 => gettext_f(
                        "{sender} is recording a video",
                        &[("sender", &message_sender(&action_group[0].sender(), false))],
                    ),
                    2 => gettext_f(
                        "{sender1} and {sender2} are recording videos",
                        &[
                            ("sender1", &message_sender(&action_group[0].sender(), false)),
                            ("sender2", &message_sender(&action_group[1].sender(), false)),
                        ],
                    ),
                    len => gettext_f(
                        "{num} people are recording videos",
                        &[("num", &len.to_string())],
                    ),
                }
            } else {
                gettext("recording a video")
            }
        }
        RecordingVideoNote => {
            if show_sender {
                match action_group.len() {
                    1 => gettext_f(
                        "{sender} is recording a video note",
                        &[("sender", &message_sender(&action_group[0].sender(), false))],
                    ),
                    2 => gettext_f(
                        "{sender1} and {sender2} are recording video notes",
                        &[
                            ("sender1", &message_sender(&action_group[0].sender(), false)),
                            ("sender2", &message_sender(&action_group[1].sender(), false)),
                        ],
                    ),
                    len => gettext_f(
                        "{num} people are recording video notes",
                        &[("num", &len.to_string())],
                    ),
                }
            } else {
                gettext("recording a video note")
            }
        }
        RecordingVoiceNote => {
            if show_sender {
                match action_group.len() {
                    1 => gettext_f(
                        "{sender} is recording a voice note",
                        &[("sender", &message_sender(&action_group[0].sender(), false))],
                    ),
                    2 => gettext_f(
                        "{sender1} and {sender2} are recording voice notes",
                        &[
                            ("sender1", &message_sender(&action_group[0].sender(), false)),
                            ("sender2", &message_sender(&action_group[1].sender(), false)),
                        ],
                    ),
                    len => gettext_f(
                        "{num} people are recording voice notes",
                        &[("num", &len.to_string())],
                    ),
                }
            } else {
                gettext("recording a voice note")
            }
        }
        StartPlayingGame => {
            if show_sender {
                match action_group.len() {
                    1 => gettext_f(
                        "{sender} is playing a game",
                        &[("sender", &message_sender(&action_group[0].sender(), false))],
                    ),
                    2 => gettext_f(
                        "{sender1} and {sender2} are playing games",
                        &[
                            ("sender1", &message_sender(&action_group[0].sender(), false)),
                            ("sender2", &message_sender(&action_group[1].sender(), false)),
                        ],
                    ),
                    len => gettext_f(
                        "{num} people are playing games",
                        &[("num", &len.to_string())],
                    ),
                }
            } else {
                gettext("playing a game")
            }
        }
        Typing => {
            if show_sender {
                match action_group.len() {
                    1 => gettext_f(
                        "{sender} is typing",
                        &[("sender", &message_sender(&action_group[0].sender(), false))],
                    ),
                    2 => gettext_f(
                        "{sender1} and {sender2} are typing",
                        &[
                            ("sender1", &message_sender(&action_group[0].sender(), false)),
                            ("sender2", &message_sender(&action_group[1].sender(), false)),
                        ],
                    ),
                    len => gettext_f("{num} people are typing", &[("num", &len.to_string())]),
                }
            } else {
                gettext("typing")
            }
        }
        UploadingDocument(action) => {
            if show_sender {
                match action_group.len() {
                    1 => gettext_f(
                        "{sender} is uploading a document ({progress}%)",
                        &[
                            ("sender", &message_sender(&action_group[0].sender(), false)),
                            ("progress", &action.progress.to_string()),
                        ],
                    ),
                    2 => gettext_f(
                        "{sender1} and {sender2} are uploading documents",
                        &[
                            ("sender1", &message_sender(&action_group[0].sender(), false)),
                            ("sender2", &message_sender(&action_group[1].sender(), false)),
                        ],
                    ),
                    len => gettext_f(
                        "{num} people are uploading documents",
                        &[("num", &len.to_string())],
                    ),
                }
            } else {
                gettext_f(
                    "uploading a document ({progress}%)",
                    &[("progress", &action.progress.to_string())],
                )
            }
        }
        UploadingPhoto(action) => {
            if show_sender {
                match action_group.len() {
                    1 => gettext_f(
                        "{sender} is uploading a photo ({progress}%)",
                        &[
                            ("sender", &message_sender(&action_group[0].sender(), false)),
                            ("progress", &action.progress.to_string()),
                        ],
                    ),
                    2 => gettext_f(
                        "{sender1} and {sender2} are uploading photos",
                        &[
                            ("sender1", &message_sender(&action_group[0].sender(), false)),
                            ("sender2", &message_sender(&action_group[1].sender(), false)),
                        ],
                    ),
                    len => gettext_f(
                        "{num} people are uploading photos",
                        &[("num", &len.to_string())],
                    ),
                }
            } else {
                gettext_f(
                    "uploading a photo ({progress}%)",
                    &[("progress", &action.progress.to_string())],
                )
            }
        }
        UploadingVideo(action) => {
            if show_sender {
                match action_group.len() {
                    1 => gettext_f(
                        "{sender} is uploading a video ({progress}%)",
                        &[
                            ("sender", &message_sender(&action_group[0].sender(), false)),
                            ("progress", &action.progress.to_string()),
                        ],
                    ),
                    2 => gettext_f(
                        "{sender1} and {sender2} are uploading videos",
                        &[
                            ("sender1", &message_sender(&action_group[0].sender(), false)),
                            ("sender2", &message_sender(&action_group[1].sender(), false)),
                        ],
                    ),
                    len => gettext_f(
                        "{num} people are uploading videos",
                        &[("num", &len.to_string())],
                    ),
                }
            } else {
                gettext_f(
                    "uploading a video ({progress}%)",
                    &[("progress", &action.progress.to_string())],
                )
            }
        }
        UploadingVideoNote(action) => {
            if show_sender {
                match action_group.len() {
                    1 => gettext_f(
                        "{sender} is uploading a video note ({progress}%)",
                        &[
                            ("sender", &message_sender(&action_group[0].sender(), false)),
                            ("progress", &action.progress.to_string()),
                        ],
                    ),
                    2 => gettext_f(
                        "{sender1} and {sender2} are uploading video notes",
                        &[
                            ("sender1", &message_sender(&action_group[0].sender(), false)),
                            ("sender2", &message_sender(&action_group[1].sender(), false)),
                        ],
                    ),
                    len => gettext_f(
                        "{num} people are uploading video notes",
                        &[("num", &len.to_string())],
                    ),
                }
            } else {
                gettext_f(
                    "uploading a video note ({progress}%)",
                    &[("progress", &action.progress.to_string())],
                )
            }
        }
        UploadingVoiceNote(action) => {
            if show_sender {
                match action_group.len() {
                    1 => gettext_f(
                        "{sender} is uploading a voice note ({progress}%)",
                        &[
                            ("sender", &message_sender(&action_group[0].sender(), false)),
                            ("progress", &action.progress.to_string()),
                        ],
                    ),
                    2 => gettext_f(
                        "{sender1} and {sender2} are uploading voice notes",
                        &[
                            ("sender1", &message_sender(&action_group[0].sender(), false)),
                            ("sender2", &message_sender(&action_group[1].sender(), false)),
                        ],
                    ),
                    len => gettext_f(
                        "{num} people are uploading voice notes",
                        &[("num", &len.to_string())],
                    ),
                }
            } else {
                gettext_f(
                    "uploading a voice note ({progress}%)",
                    &[("progress", &action.progress.to_string())],
                )
            }
        }
        WatchingAnimations(action) => {
            if show_sender {
                match action_group.len() {
                    1 => gettext_f(
                        "{sender} is watching an animation {emoji}",
                        &[
                            ("sender", &message_sender(&action_group[0].sender(), false)),
                            ("emoji", &action.emoji),
                        ],
                    ),
                    2 => gettext_f(
                        "{sender1} and {sender2} are watching animations {emoji}",
                        &[
                            ("sender1", &message_sender(&action_group[0].sender(), false)),
                            ("sender2", &message_sender(&action_group[1].sender(), false)),
                            ("emoji", &action.emoji),
                        ],
                    ),
                    len => gettext_f(
                        "{num} people are watching animations {emoji}",
                        &[("num", &len.to_string()), ("emoji", &action.emoji)],
                    ),
                }
            } else {
                gettext("watching an animation")
            }
        }
        // Never stored (the action list drops a cancelled action), but remote data must not abort us.
        Cancel => String::new(),
    }
}

pub(crate) fn user_display_name(user: &model::User, use_full_name: bool) -> String {
    if let tdlib::enums::UserType::Deleted = user.user_type().0 {
        gettext("Deleted Account")
    } else if user.last_name().is_empty() || !use_full_name {
        user.first_name()
    } else if user.first_name().is_empty() {
        user.last_name()
    } else {
        user.first_name() + " " + &user.last_name()
    }
}

pub(crate) fn user_status(status: &tdlib::enums::UserStatus) -> String {
    use tdlib::enums::UserStatus::*;

    match status {
        Empty => gettext("last seen a long time ago"),
        Online(_) => gettext("online"),
        Offline(data) => {
            let (Ok(now), Ok(was_online)) = (
                glib::DateTime::now_local(),
                glib::DateTime::from_unix_local(data.was_online as i64),
            ) else {
                return gettext("last seen recently");
            };
            let time_span = now.difference(&was_online);

            // TODO: Add a way to update the string when time passes
            if time_span.as_days() > 1 {
                // Translators: This is an online status with the date
                was_online
                    .format(&gettext("last seen %x"))
                    .map(Into::into)
                    .unwrap_or_else(|_| gettext("last seen recently"))
            } else if now.day_of_week() != was_online.day_of_week() && now.hour() >= 1 {
                // Translators: This is an online status with the last seen time, without seconds
                // Here you may want to change to a 24-hours representation, based on your locale.
                // You can use this site to learn more: https://www.strfti.me/
                let format = gettext("last seen yesterday at %l:%M %p");
                was_online
                    .format(&format)
                    .map(Into::into)
                    .unwrap_or_else(|_| gettext("last seen yesterday"))
            } else if time_span.as_hours() > 0 {
                ngettext_f(
                    "last seen {num} hour ago",
                    "last seen {num} hours ago",
                    time_span.as_hours() as u32,
                    &[("num", &time_span.as_hours().to_string())],
                )
            } else if time_span.as_minutes() > 0 {
                ngettext_f(
                    "last seen {num} minute ago",
                    "last seen {num} minutes ago",
                    time_span.as_minutes() as u32,
                    &[("num", &time_span.as_minutes().to_string())],
                )
            } else {
                gettext("last seen just now")
            }
        }
        Recently(_) => gettext("last seen recently"),
        LastWeek(_) => gettext("last seen within a week"),
        LastMonth(_) => gettext("last seen within a month"),
    }
}

pub(crate) fn message_sender(sender: &model::MessageSender, use_full_name: bool) -> String {
    match sender {
        model::MessageSender::Chat(chat) => chat.title(),
        model::MessageSender::User(user) => user_display_name(user, use_full_name),
    }
}

/// The text of `text` with the parts marked as spoilers masked with `▒`, for places that
/// show a message as plain text: notifications, the chat list, reply quotes.
pub(crate) fn text_concealing_spoilers(text: &tdlib::types::FormattedText) -> String {
    let ranges: Vec<(usize, usize)> = text
        .entities
        .iter()
        .filter(|entity| matches!(entity.r#type, tdlib::enums::TextEntityType::Spoiler))
        .filter_map(|entity| {
            let start = usize::try_from(entity.offset).ok()?;
            let length = usize::try_from(entity.length).ok()?;
            Some((start, start.saturating_add(length)))
        })
        .collect();
    if ranges.is_empty() {
        return text.text.clone();
    }
    // Entity offsets count UTF-16 code units.
    let mut out = String::with_capacity(text.text.len());
    let mut at = 0usize;
    for c in text.text.chars() {
        let hidden = ranges.iter().any(|&(start, end)| at >= start && at < end);
        out.push(if hidden && !c.is_whitespace() { '▒' } else { c });
        at += c.len_utf16();
    }
    out
}

pub(crate) fn message_content(message: &model::Message) -> String {
    use tdlib::enums::MessageContent::*;

    let sender = message.sender();
    let chat = message.chat_();
    let caption = |caption: &tdlib::types::FormattedText| text_concealing_spoilers(caption);

    match message.content().0 {
        MessageText(data) => text_concealing_spoilers(&data.text),
        MessageLocation(_) => gettext("Location"),
        MessageLiveLocation(_) => gettext("Live Location"),
        MessageAnimation(data) => message_animation(&caption(&data.caption)),
        MessageAudio(data) => message_audio(
            &data.audio.title,
            &data.audio.performer,
            &data.audio.file_name,
            &caption(&data.caption),
        ),
        MessageDocument(data) => message_document(&data.document.file_name, &caption(&data.caption)),
        MessagePhoto(data) => message_photo(&caption(&data.caption)),
        MessageExpiredPhoto => gettext("Photo has expired"),
        MessageSticker(data) => message_sticker(&data.sticker.emoji),
        MessageVideo(data) => message_video(&caption(&data.caption)),
        MessageExpiredVideo => gettext("Video has expired"),
        MessageVideoNote(_) => gettext("Video Message"),
        MessageVoiceNote(data) => message_voice_note(&caption(&data.caption)),
        MessageAnimatedEmoji(data) => data.emoji,
        MessageDice(data) => data.emoji,
        MessageCall(data) => message_call(
            &data.discard_reason,
            data.is_video,
            data.duration,
            message.is_outgoing(),
        ),
        MessageBasicGroupChatCreate(data) => message_basic_group_chat_create(&data.title, &sender),
        MessageSupergroupChatCreate(data) => {
            message_supergroup_chat_create(&data.title, &chat, &sender)
        }
        MessageChatChangeTitle(data) => message_chat_change_title(&data.title, &chat, &sender),
        MessageChatChangePhoto(_) => message_chat_change_photo(&chat, &sender),
        MessageChatDeletePhoto => message_chat_delete_photo(&chat, &sender),
        MessageChatAddMembers(data) => {
            let added_users = data
                .member_user_ids
                .into_iter()
                .map(|id| model::user_or_placeholder(&chat.session_(), id))
                .collect::<Vec<_>>();
            message_chat_add_members(&sender, &added_users)
        }
        MessageChatJoinByLink => message_chat_join_by_link(&sender),
        MessageChatJoinByRequest => message_chat_join_by_request(&sender),
        MessageChatDeleteMember(data) => {
            let deleted_user = model::user_or_placeholder(&chat.session_(), data.user_id);
            message_chat_delete_member(&deleted_user, &sender)
        }
        MessagePinMessage(data) => message_pin_message(data.message_id, &chat, &sender),
        MessageScreenshotTaken => gettext_f(
            "{sender} took a screenshot!",
            &[("sender", &message_sender(&sender, true))],
        ),
        MessageChatSetMessageAutoDeleteTime(data) => {
            message_auto_delete_time(data.message_auto_delete_time, &sender)
        }
        MessageGameScore(data) => message_game_score(&data, &chat, &sender),
        MessageContactRegistered => message_contact_registered(&sender),
        MessageContact(data) => {
            let full_name = format!("{} {}", data.contact.first_name, data.contact.last_name)
                .trim()
                .to_string();
            let label = if !full_name.is_empty() {
                full_name
            } else {
                data.contact.phone_number
            };
            if label.is_empty() {
                gettext("Contact")
            } else {
                gettext_f("Contact, {name}", &[("name", &label)])
            }
        }
        MessagePoll(data) => {
            if data.poll.question.text.is_empty() {
                gettext("Poll")
            } else {
                gettext_f("Poll, {question}", &[("question", &data.poll.question.text)])
            }
        }
        MessageVenue(data) => gettext_f("Location, {venue}", &[("venue", &data.venue.title)]),
        other => message_content_summary(&other).unwrap_or_else(|| gettext("Unsupported Message")),
    }
}

/// Short sender-free text for the content kinds `message_content` has no arm for.
/// `None` for `MessageUnsupported` and for kinds that have their own arm.
pub(crate) fn message_content_summary(content: &tdlib::enums::MessageContent) -> Option<String> {
    use tdlib::enums::MessageContent::*;

    let plain = text_concealing_spoilers;
    Some(match content {
        MessageStory(_) => gettext("Story"),
        MessageGame(data) if data.game.title.is_empty() => gettext("Game"),
        MessageGame(data) => gettext_f("Game, {title}", &[("title", &data.game.title)]),
        MessageInvoice(data) if data.product_info.title.is_empty() => gettext("Invoice"),
        MessageInvoice(data) => {
            gettext_f("Invoice, {title}", &[("title", &data.product_info.title)])
        }
        MessageRichMessage(_) => gettext("Rich message"),
        MessageWidget(data) if data.caption.text.is_empty() => gettext("Widget"),
        MessageWidget(data) => gettext_f("Widget, {caption}", &[("caption", &plain(&data.caption))]),
        MessagePaidMedia(data) if data.caption.text.is_empty() => gettext("Paid media"),
        MessagePaidMedia(data) => {
            gettext_f("Paid media, {caption}", &[("caption", &plain(&data.caption))])
        }
        MessageChecklist(data) if data.list.title.text.is_empty() => gettext("Checklist"),
        MessageChecklist(data) => {
            gettext_f("Checklist, {title}", &[("title", &plain(&data.list.title))])
        }
        MessageStakeDice(_) => gettext("Dice stake"),
        MessageGiveaway(data) => ngettext_count(
            "Giveaway, {count} winner",
            "Giveaway, {count} winners",
            data.winner_count.into(),
        ),
        MessageGiveawayWinners(data) => ngettext_count(
            "Giveaway results, {count} winner",
            "Giveaway results, {count} winners",
            data.winner_count.into(),
        ),
        MessageGroupCall(data) if data.is_active => gettext("Ongoing group call"),
        MessageGroupCall(data) if data.was_missed => gettext("Missed group call"),
        MessageGroupCall(data) if data.is_video => gettext("Video group call"),
        MessageGroupCall(_) => gettext("Group call"),
        MessageExpiredVideoNote => gettext("Video message has expired"),
        MessageExpiredVoiceNote => gettext("Voice message has expired"),
        MessageVideoChatScheduled(_) => gettext("Video chat scheduled"),
        MessageVideoChatStarted(_) => gettext("Video chat started"),
        MessageVideoChatEnded(_) => gettext("Video chat ended"),
        MessageInviteVideoChatParticipants(_) => gettext("Invitation to the video chat"),
        MessagePollOptionAdded(data) if data.text.text.is_empty() => gettext("Poll option added"),
        MessagePollOptionAdded(data) => {
            gettext_f("Poll option \"{option}\" added", &[("option", &data.text.text)])
        }
        MessagePollOptionDeleted(data) if data.text.text.is_empty() => {
            gettext("Poll option removed")
        }
        MessagePollOptionDeleted(data) => {
            gettext_f("Poll option \"{option}\" removed", &[("option", &data.text.text)])
        }
        MessageChatOwnerLeft(_) => gettext("The owner left"),
        MessageChatOwnerChanged(_) => gettext("Owner changed"),
        // The same old and new value: a request to allow saving was declined.
        MessageChatHasProtectedContentToggled(data)
            if data.old_has_protected_content == data.new_has_protected_content =>
        {
            gettext("Request to allow saving content declined")
        }
        MessageChatHasProtectedContentToggled(data) if data.new_has_protected_content => {
            gettext("Saving content restricted")
        }
        MessageChatHasProtectedContentToggled(_) => gettext("Saving content allowed"),
        MessageChatHasProtectedContentDisableRequested(data) if data.is_expired => {
            gettext("Request to allow saving content expired")
        }
        MessageChatHasProtectedContentDisableRequested(_) => {
            gettext("Request to allow saving content")
        }
        MessageChatAddedToCommunity(_) => gettext("Added to a community"),
        MessageChatRemovedFromCommunity => gettext("Removed from a community"),
        MessageChatJoinFromCommunity(_) => gettext("Joined from a community"),
        MessageChatUpgradeTo(_) | MessageChatUpgradeFrom(_) => {
            gettext("Group upgraded to a supergroup")
        }
        MessageChatSetBackground(_) => gettext("Chat wallpaper changed"),
        MessageChatSetTheme(data) if data.theme.is_none() => gettext("Chat theme disabled"),
        MessageChatSetTheme(_) => gettext("Chat theme changed"),
        MessageChatBoost(data) => ngettext_count(
            "Chat boosted {count} time",
            "Chat boosted {count} times",
            data.boost_count.into(),
        ),
        MessageForumTopicCreated(data) if data.name.is_empty() => gettext("Topic created"),
        MessageForumTopicCreated(data) => {
            gettext_f("Topic \"{name}\" created", &[("name", &data.name)])
        }
        MessageForumTopicEdited(data) if data.name.is_empty() => gettext("Topic edited"),
        MessageForumTopicEdited(data) => {
            gettext_f("Topic renamed to \"{name}\"", &[("name", &data.name)])
        }
        MessageForumTopicIsClosedToggled(data) if data.is_closed => gettext("Topic closed"),
        MessageForumTopicIsClosedToggled(_) => gettext("Topic reopened"),
        MessageForumTopicIsHiddenToggled(data) if data.is_hidden => gettext("Topic hidden"),
        MessageForumTopicIsHiddenToggled(_) => gettext("Topic unhidden"),
        MessageSuggestProfilePhoto(_) => gettext("Suggested profile photo"),
        MessageSuggestBirthdate(_) => gettext("Suggested birthday"),
        MessageCustomServiceAction(data) if !data.text.is_empty() => data.text.clone(),
        MessageCustomServiceAction(_) => gettext("Service message"),
        MessageManagedBotCreated(_) => gettext("Bot created"),
        MessageBotInvite(_) => gettext("Invited to the bot"),
        MessagePaymentSuccessful(_) => gettext("Payment successful"),
        MessagePaymentSuccessfulBot(_) => gettext("Payment received"),
        MessagePaymentRefunded(_) => gettext("Payment refunded"),
        // A gift's text is the sender's own note: nothing else shows it.
        MessageGiftedPremium(data) if data.text.text.is_empty() => gettext("Telegram Premium gift"),
        MessageGiftedPremium(data) => {
            gettext_f("Telegram Premium gift, {text}", &[("text", &plain(&data.text))])
        }
        MessagePremiumGiftCode(data) if data.text.text.is_empty() => {
            gettext("Telegram Premium gift code")
        }
        MessagePremiumGiftCode(data) => {
            gettext_f("Telegram Premium gift code, {text}", &[("text", &plain(&data.text))])
        }
        MessageGiveawayCreated(_) => gettext("Giveaway created"),
        MessageGiveawayCompleted(data) => ngettext_count(
            "Giveaway completed, {count} winner",
            "Giveaway completed, {count} winners",
            data.winner_count.into(),
        ),
        MessageGiftedStars(data) => {
            ngettext_count("Gift of {count} Star", "Gift of {count} Stars", data.star_count)
        }
        MessageGiftedGrams(_) => gettext("TON gift"),
        MessageTonWalletTransfer(data) if data.amount < 0 => gettext("TON sent"),
        MessageTonWalletTransfer(_) => gettext("TON received"),
        MessageTonConnectRequest(data) if data.dapp_name.is_empty() => {
            gettext("TON Connect request")
        }
        MessageTonConnectRequest(data) => {
            gettext_f("TON Connect request from {app}", &[("app", &data.dapp_name)])
        }
        MessageGiveawayPrizeStars(data) => ngettext_count(
            "{count} Star from a giveaway",
            "{count} Stars from a giveaway",
            data.star_count,
        ),
        MessageGift(data) if data.text.text.is_empty() => gettext("Gift"),
        MessageGift(data) => gettext_f("Gift, {text}", &[("text", &plain(&data.text))]),
        MessageUpgradedGift(data) if data.gift.title.is_empty() => gettext("Unique gift"),
        MessageUpgradedGift(data) => {
            gettext_f("Unique gift, {title}", &[("title", &data.gift.title)])
        }
        MessageRefundedUpgradedGift(_) => gettext("Gift refunded"),
        MessageUpgradedGiftPurchaseOffer(_) => gettext("Offer to buy a gift"),
        MessageUpgradedGiftPurchaseOfferRejected(data) if data.was_expired => {
            gettext("Offer to buy a gift expired")
        }
        MessageUpgradedGiftPurchaseOfferRejected(_) => gettext("Offer to buy a gift declined"),
        MessageUpgradedGiftOnChainPurchaseOffer(_) => gettext("Offer to buy a gift for TON"),
        MessagePaidMessagesRefunded(data) => ngettext_count(
            "{count} paid message refunded",
            "{count} paid messages refunded",
            data.message_count.into(),
        ),
        MessagePaidMessagePriceChanged(data) if data.paid_message_star_count == 0 => {
            gettext("Messages are free")
        }
        MessagePaidMessagePriceChanged(data) => ngettext_count(
            "Messages cost {count} Star",
            "Messages cost {count} Stars",
            data.paid_message_star_count,
        ),
        MessageDirectMessagePriceChanged(data) if !data.is_enabled => {
            gettext("Direct messages turned off")
        }
        MessageDirectMessagePriceChanged(data) if data.paid_message_star_count == 0 => {
            gettext("Direct messages are free")
        }
        MessageDirectMessagePriceChanged(data) => ngettext_count(
            "Direct messages cost {count} Star",
            "Direct messages cost {count} Stars",
            data.paid_message_star_count,
        ),
        MessageUnpaidMessagesAllowedByLink => gettext("Free message link used"),
        MessageChecklistTasksDone(data) if !data.marked_as_done_task_ids.is_empty() => ngettext_count(
            "{count} task done",
            "{count} tasks done",
            data.marked_as_done_task_ids.len() as i64,
        ),
        MessageChecklistTasksDone(data) => ngettext_count(
            "{count} task not done",
            "{count} tasks not done",
            data.marked_as_not_done_task_ids.len() as i64,
        ),
        MessageChecklistTasksAdded(data) => ngettext_count(
            "{count} task added",
            "{count} tasks added",
            data.tasks.len() as i64,
        ),
        MessageSuggestedPostApprovalFailed(_) => gettext("Suggested post not approved"),
        MessageSuggestedPostApproved(_) => gettext("Suggested post approved"),
        MessageSuggestedPostDeclined(data) if data.comment.is_empty() => {
            gettext("Suggested post declined")
        }
        MessageSuggestedPostDeclined(data) => {
            gettext_f("Suggested post declined, {comment}", &[("comment", &data.comment)])
        }
        MessageSuggestedPostPaid(_) => gettext("Suggested post paid"),
        MessageSuggestedPostRefunded(_) => gettext("Suggested post refunded"),
        MessageUsersShared(data) => {
            ngettext("User shared", "Users shared", data.users.len().try_into().unwrap_or(u32::MAX))
        }
        MessageChatShared(_) => gettext("Chat shared"),
        MessageBotWriteAccessAllowed(data) => match &data.reason {
            tdlib::enums::BotWriteAccessAllowReason::ConnectedWebsite(site)
                if !site.domain_name.is_empty() =>
            {
                gettext_f("Logged in on {domain}", &[("domain", &site.domain_name)])
            }
            _ => gettext("Bot allowed to send messages"),
        },
        MessageWebAppDataSent(_) => gettext("Data sent to the bot"),
        MessagePassportDataSent(_) => gettext("Telegram Passport data sent"),
        MessageProximityAlertTriggered(_) => gettext("Proximity alert"),
        _ => return None,
    })
}

fn message_animation(caption: &str) -> String {
    if caption.is_empty() {
        gettext("GIF")
    } else {
        gettext_f("GIF, {caption}", &[("caption", caption)])
    }
}

fn message_audio(title: &str, performer: &str, file_name: &str, caption: &str) -> String {
    let audio_title = match (!title.is_empty(), !performer.is_empty()) {
        (true, true) => gettext_f(
            "{title} – {performer}",
            &[("title", title), ("performer", performer)],
        ),
        (true, false) => title.to_string(),
        (false, true) => performer.to_string(),
        (false, false) if !file_name.is_empty() => file_name.to_string(),
        (false, false) => gettext("Audio"),
    };

    if caption.is_empty() {
        audio_title
    } else {
        gettext_f(
            "{audio}, {caption}",
            &[("audio", &audio_title), ("caption", caption)],
        )
    }
}

fn message_document(file_name: &str, caption: &str) -> String {
    if caption.is_empty() {
        file_name.into()
    } else {
        // Translators: This is a file with the caption
        gettext_f(
            "{file_name}, {caption}",
            &[("file_name", file_name), ("caption", caption)],
        )
    }
}

fn message_photo(caption: &str) -> String {
    if caption.is_empty() {
        gettext("Photo")
    } else {
        gettext_f("Photo, {caption}", &[("caption", caption)])
    }
}

fn message_sticker(emoji: &str) -> String {
    // Translators: This is a sticker with the associated emoji
    gettext_f("{emoji} Sticker", &[("emoji", emoji)])
}

fn message_video(caption: &str) -> String {
    if caption.is_empty() {
        gettext("Video")
    } else {
        gettext_f("Video, {caption}", &[("caption", caption)])
    }
}

fn message_voice_note(caption: &str) -> String {
    if caption.is_empty() {
        gettext("Voice Message")
    } else {
        gettext_f("Voice Message, {caption}", &[("caption", caption)])
    }
}

fn message_call(
    discard_reason: &tdlib::enums::CallDiscardReason,
    is_video: bool,
    duration: i32,
    is_outgoing: bool,
) -> String {
    use tdlib::enums::CallDiscardReason::*;

    match discard_reason {
        Declined => {
            if is_outgoing {
                // Telegram Desktop/Android labels declined outgoing calls just as
                // "Outgoing call" and puts a red arrow in the message bubble. We should be
                // more accurate here.
                if is_video {
                    gettext("Declined outgoing video call")
                } else {
                    gettext("Declined outgoing call")
                }
            // Telegram Android labels declined incoming calls as "Incoming call". Telegram
            // Desktop labels it as "Declined call" and is a bit inconsistent with outgoing
            // calls ^.
            } else if is_video {
                gettext("Declined incoming video call")
            } else {
                gettext("Declined incoming call")
            }
        }
        Disconnected | HungUp | Empty | UpgradeToGroupCall(_) => {
            made_message_call(is_outgoing, is_video, duration)
        }
        Missed => {
            if is_outgoing {
                gettext("Canceled call")
            } else {
                gettext("Missed call")
            }
        }
    }
}

/// This method returns the text for all calls that have actually been made.
/// This means that the called party has accepted the call.
fn made_message_call(is_outgoing: bool, is_video: bool, duration: i32) -> String {
    if is_outgoing {
        if duration > 0 {
            if is_video {
                gettext_f(
                    "Outgoing video call ({duration})",
                    &[("duration", &utils::human_friendly_duration(duration))],
                )
            } else {
                gettext_f(
                    "Outgoing call ({duration})",
                    &[("duration", &utils::human_friendly_duration(duration))],
                )
            }
        } else if is_video {
            gettext("Outgoing video call")
        } else {
            gettext("Outgoing call")
        }
    } else if duration > 0 {
        if is_video {
            gettext_f(
                "Incoming video call ({duration})",
                &[("duration", &utils::human_friendly_duration(duration))],
            )
        } else {
            gettext_f(
                "Incoming call ({duration})",
                &[("duration", &utils::human_friendly_duration(duration))],
            )
        }
    } else if is_video {
        gettext("Incoming video call")
    } else {
        gettext("Incoming call")
    }
}

fn message_basic_group_chat_create(title: &str, sender: &model::MessageSender) -> String {
    let sender = message_sender(sender, true);
    gettext_f(
        "{sender} created the group \"{title}\"",
        &[("sender", &sender), ("title", title)],
    )
}

fn message_supergroup_chat_create(
    title: &str,
    chat: &model::Chat,
    sender: &model::MessageSender,
) -> String {
    match chat.chat_type() {
        model::ChatType::Supergroup(supergroup) if supergroup.is_channel() => {
            gettext("Channel created")
        }
        _ => {
            let sender = message_sender(sender, true);
            gettext_f(
                "{sender} created the group \"{title}\"",
                &[("sender", &sender), ("title", title)],
            )
        }
    }
}

fn message_chat_change_title(
    title: &str,
    chat: &model::Chat,
    sender: &model::MessageSender,
) -> String {
    match chat.chat_type() {
        model::ChatType::Supergroup(supergroup) if supergroup.is_channel() => {
            gettext_f("Channel renamed to \"{title}\"", &[("title", title)])
        }
        _ => {
            let sender = message_sender(sender, true);
            gettext_f(
                "{sender} changed the group name to \"{title}\"",
                &[("sender", &sender), ("title", title)],
            )
        }
    }
}

fn message_chat_change_photo(chat: &model::Chat, sender: &model::MessageSender) -> String {
    match chat.chat_type() {
        model::ChatType::Supergroup(supergroup) if supergroup.is_channel() => {
            gettext("Channel photo changed")
        }
        _ => {
            let sender = message_sender(sender, true);
            gettext_f("{sender} changed the group photo", &[("sender", &sender)])
        }
    }
}

fn message_chat_delete_photo(chat: &model::Chat, sender: &model::MessageSender) -> String {
    match chat.chat_type() {
        model::ChatType::Supergroup(supergroup) if supergroup.is_channel() => {
            gettext("Channel photo removed")
        }
        _ => {
            let sender = message_sender(sender, true);
            gettext_f("{sender} removed the group photo", &[("sender", &sender)])
        }
    }
}

fn message_chat_add_members(sender: &model::MessageSender, added_users: &[model::User]) -> String {
    let sender_string = message_sender(sender, true);
    if sender.as_user().map(model::User::id) == added_users.first().map(model::User::id) {
        gettext_f("{sender} joined the group", &[("sender", &sender_string)])
    } else if added_users.len() == 2 {
        let first_user = user_display_name(added_users.first().unwrap(), true);
        let second_user = user_display_name(added_users.last().unwrap(), true);
        gettext_f(
            "{sender} added {first_user} and {second_user}",
            &[
                ("sender", &sender_string),
                ("first_user", &first_user),
                ("second_user", &second_user),
            ],
        )
    } else {
        let users = added_users
            .iter()
            .map(|u| user_display_name(u, true))
            .collect::<Vec<_>>()
            .join(", ");
        gettext_f(
            "{sender} added {users}",
            &[("sender", &sender_string), ("users", &users)],
        )
    }
}

fn message_chat_join_by_link(sender: &model::MessageSender) -> String {
    let sender = message_sender(sender, true);
    gettext_f(
        "{sender} joined the group via invite link",
        &[("sender", &sender)],
    )
}

fn message_chat_join_by_request(sender: &model::MessageSender) -> String {
    let sender = message_sender(sender, true);
    gettext_f("{sender} joined the group", &[("sender", &sender)])
}

fn message_chat_delete_member(deleted_user: &model::User, sender: &model::MessageSender) -> String {
    let sender_string = message_sender(sender, true);
    match sender {
        model::MessageSender::User(user) if user.id() == deleted_user.id() => {
            gettext_f("{sender} left the group", &[("sender", &sender_string)])
        }
        _ => {
            let deleted_user_name = user_display_name(deleted_user, true);
            gettext_f(
                "{sender} removed {user}",
                &[("sender", &sender_string), ("user", &deleted_user_name)],
            )
        }
    }
}

fn message_game_score(
    game: &tdlib::types::MessageGameScore,
    chat: &model::Chat,
    sender: &model::MessageSender,
) -> String {
    let sender_string = message_sender(sender, true);
    let game_title = match chat.message(game.game_message_id) {
        Some(message) => match message.content().0 {
            tdlib::enums::MessageContent::MessageGame(tdlib::types::MessageGame { game }) => {
                Some(game.title)
            }
            // The referenced message is not a game (or no longer is): no title.
            _ => None,
        },
        None => None,
    };

    if let Some(game_title) = game_title {
        gettext_f(
            "{sender} scored {points} in {game}",
            &[
                ("sender", &sender_string),
                ("points", &game.score.to_string()),
                ("game", &game_title),
            ],
        )
    } else {
        gettext_f(
            "{sender} scored {points}",
            &[
                ("sender", &sender_string),
                ("points", &game.score.to_string()),
            ],
        )
    }
}

fn message_pin_message(id: MessageId, chat: &model::Chat, sender: &model::MessageSender) -> String {
    use tdlib::enums::MessageContent::*;

    // TODO: Add a way to retrieve the message and update the string
    // in case we don't have the message stored locally.
    let string = match chat.message(id) {
        Some(message) => match message.content().0 {
            MessageText(data) => {
                const TEXT_LENGTH: usize = 32;
                let text = utils::truncate_with_ellipsis(&text_concealing_spoilers(&data.text), TEXT_LENGTH, "…");

                gettext_f("{sender} pinned \"{text}\"", &[("text", &text)])
            }
            MessageAnimatedEmoji(data) => {
                gettext_f("{sender} pinned \"{text}\"", &[("text", &data.emoji)])
            }
            MessageAnimation(_) => gettext("{sender} pinned a GIF"),
            MessageAudio(_) => gettext("{sender} pinned an audio file"),
            MessageDocument(_) => gettext("{sender} pinned a file"),
            MessagePhoto(_) | MessageExpiredPhoto => gettext("{sender} pinned a photo"),
            MessageSticker(_) => gettext("{sender} pinned a sticker"),
            MessageVideo(_) | MessageExpiredVideo => gettext("{sender} pinned a video"),
            MessageVideoNote(_) => gettext("{sender} pinned a video message"),
            MessageVoiceNote(_) => gettext("{sender} pinned a voice message"),
            _ => gettext("{sender} pinned a message"),
        },
        None => gettext("{sender} pinned a message"),
    };

    let sender = message_sender(sender, true);
    utils::freplace(string, &[("sender", &sender)])
}

fn message_contact_registered(sender: &model::MessageSender) -> String {
    let sender = message_sender(sender, true);
    gettext_f("{sender} joined Telegram", &[("sender", &sender)])
}

fn message_auto_delete_time(seconds: i32, sender: &model::MessageSender) -> String {
    let who = message_sender(sender, true);
    if seconds <= 0 {
        gettext_f("⏱ {sender} disabled the self-destruct timer", &[("sender", &who)])
    } else {
        let dur = crate::secret_chat::format_ttl_short(seconds);
        gettext_f(
            "⏱ {sender} set the self-destruct timer to {duration}",
            &[("sender", &who), ("duration", &dur)],
        )
    }
}

#[cfg(test)]
mod spoiler_tests {
    use super::text_concealing_spoilers;

    fn entity(offset: i32, length: i32, kind: tdlib::enums::TextEntityType) -> tdlib::types::TextEntity {
        tdlib::types::TextEntity { offset, length, r#type: kind }
    }

    #[test]
    fn spoilers_are_masked_in_plain_text() {
        let text = tdlib::types::FormattedText {
            text: "the butler did it 🎉 really".to_string(),
            entities: vec![
                entity(4, 13, tdlib::enums::TextEntityType::Spoiler),
                entity(0, 3, tdlib::enums::TextEntityType::Bold),
                // Offsets count UTF-16 units: the emoji is two of them.
                entity(18, 2, tdlib::enums::TextEntityType::Spoiler),
            ],
        };
        assert_eq!(text_concealing_spoilers(&text), "the ▒▒▒▒▒▒ ▒▒▒ ▒▒ ▒ really");
    }

    #[test]
    fn summaries_mask_spoilers() {
        let paid = tdlib::enums::MessageContent::MessagePaidMedia(tdlib::types::MessagePaidMedia {
            caption: tdlib::types::FormattedText {
                text: "the butler".to_string(),
                entities: vec![entity(4, 6, tdlib::enums::TextEntityType::Spoiler)],
            },
            ..Default::default()
        });
        assert_eq!(
            super::message_content_summary(&paid).as_deref(),
            Some("Paid media, the ▒▒▒▒▒▒")
        );
    }

    #[test]
    fn text_without_spoilers_and_bad_offsets_are_safe() {
        let plain = tdlib::types::FormattedText { text: "hello".to_string(), entities: vec![] };
        assert_eq!(text_concealing_spoilers(&plain), "hello");
        let odd = tdlib::types::FormattedText {
            text: "abc".to_string(),
            entities: vec![
                entity(-5, 2, tdlib::enums::TextEntityType::Spoiler),
                entity(1, i32::MAX, tdlib::enums::TextEntityType::Spoiler),
            ],
        };
        assert_eq!(text_concealing_spoilers(&odd), "a▒▒");
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use serde_json::Value;
    use tdlib::enums::MessageContent as C;
    use tdlib::types as t;

    use super::message_content_summary;

    /// The kinds `message_content` names itself.
    const NAMED: &[&str] = &[
        "messageText", "messageLocation", "messageLiveLocation", "messageAnimation",
        "messageAudio", "messageDocument", "messagePhoto", "messageExpiredPhoto",
        "messageSticker", "messageVideo", "messageExpiredVideo", "messageVideoNote",
        "messageVoiceNote", "messageAnimatedEmoji", "messageDice", "messageCall",
        "messageBasicGroupChatCreate", "messageSupergroupChatCreate", "messageChatChangeTitle",
        "messageChatChangePhoto", "messageChatDeletePhoto", "messageChatAddMembers",
        "messageChatJoinByLink", "messageChatJoinByRequest", "messageChatDeleteMember",
        "messagePinMessage", "messageScreenshotTaken", "messageChatSetMessageAutoDeleteTime",
        "messageGameScore", "messageContactRegistered", "messageContact", "messagePoll",
        "messageVenue",
    ];

    struct Def {
        name: String,
        ty: String,
        fields: Vec<(String, String)>,
        bots_only: bool,
    }

    /// The constructors of the TDLib schema the bindings are generated from.
    fn schema() -> Vec<Def> {
        let tl = include_str!("../vendor/tdlib-rs/tl/api.tl");
        let mut defs = Vec::new();
        let mut doc = String::new();
        for line in tl.split("---functions---").next().unwrap().lines() {
            if let Some(comment) = line.strip_prefix("//") {
                doc.push_str(comment);
                continue;
            }
            if let Some((head, ty)) = line.trim_end_matches(';').split_once(" = ") {
                let mut words = head.split_whitespace();
                let name = words.next().unwrap_or_default().to_string();
                let fields = words
                    .filter_map(|w| w.split_once(':'))
                    .map(|(f, ty)| (f.to_string(), ty.to_string()))
                    .collect();
                // As tdlib-rs-gen decides: the description says so.
                let description = doc.split('@').find(|p| p.starts_with("description "));
                let bots_only = description.is_some_and(|d| d.contains("; for bots only"));
                defs.push(Def { name, ty: ty.to_string(), fields, bots_only });
            }
            doc.clear();
        }
        defs
    }

    /// TDLib's JSON for a value of `ty` with every field empty.
    fn empty_value(ty: &str, defs: &[Def], depth: usize) -> Value {
        assert!(depth < 40, "no finite value for {ty}");
        match ty {
            "int32" | "int53" => json!(0),
            "int64" => json!("0"),
            "double" => json!(0.0),
            "string" | "bytes" => json!(""),
            "Bool" => json!(false),
            _ if ty.starts_with("vector<") => json!([]),
            _ => {
                let boxed = ty.starts_with(char::is_uppercase);
                // A boxed type takes its smallest constructor, which keeps recursive types finite.
                let def = defs
                    .iter()
                    .filter(|d| if boxed { d.ty == ty && !d.bots_only } else { d.name == ty })
                    .min_by_key(|d| d.fields.len())
                    .unwrap_or_else(|| panic!("no constructor for {ty}"));
                empty_object(def, boxed, defs, depth)
            }
        }
    }

    fn empty_object(def: &Def, tagged: bool, defs: &[Def], depth: usize) -> Value {
        let mut object = serde_json::Map::new();
        if tagged {
            object.insert("@type".into(), json!(def.name));
        }
        for (field, ty) in &def.fields {
            object.insert(field.clone(), empty_value(ty, defs, depth + 1));
        }
        Value::Object(object)
    }

    /// Every content kind of the schema, all fields empty, by constructor name.
    fn all_kinds() -> Vec<(String, C)> {
        let defs = schema();
        defs.iter()
            .filter(|d| d.ty == "MessageContent" && !d.bots_only)
            .map(|d| {
                let kind = serde_json::from_value(empty_object(d, true, &defs, 0))
                    .unwrap_or_else(|e| panic!("{}: {e}", d.name));
                (d.name.clone(), kind)
            })
            .collect()
    }

    #[test]
    fn every_unnamed_kind_has_a_summary() {
        let kinds = all_kinds();
        assert!(kinds.len() >= 100, "only {} kinds read from the schema", kinds.len());
        for named in NAMED {
            assert!(kinds.iter().any(|(name, _)| name == named), "{named} is not in the schema");
        }
        for (name, kind) in &kinds {
            let summary = message_content_summary(kind);
            if NAMED.contains(&name.as_str()) || name == "messageUnsupported" {
                assert_eq!(summary, None, "{name} has its own text");
            } else {
                let text = summary.unwrap_or_else(|| panic!("no summary for {name}"));
                assert!(!text.is_empty() && text != "Unsupported Message", "{name}");
            }
        }
    }

    #[test]
    fn summary_uses_values() {
        let topic = C::MessageForumTopicCreated(t::MessageForumTopicCreated {
            name: "Ideas".into(),
            ..Default::default()
        });
        assert_eq!(
            message_content_summary(&topic).as_deref(),
            Some("Topic \"Ideas\" created")
        );
        let closed = C::MessageForumTopicIsClosedToggled(t::MessageForumTopicIsClosedToggled {
            is_closed: true,
        });
        assert_eq!(message_content_summary(&closed).as_deref(), Some("Topic closed"));
        let boost = C::MessageChatBoost(t::MessageChatBoost { boost_count: 3 });
        assert_eq!(message_content_summary(&boost).as_deref(), Some("Chat boosted 3 times"));
        let site = C::MessageBotWriteAccessAllowed(t::MessageBotWriteAccessAllowed {
            reason: tdlib::enums::BotWriteAccessAllowReason::ConnectedWebsite(
                t::BotWriteAccessAllowReasonConnectedWebsite { domain_name: "example.org".into() },
            ),
        });
        assert_eq!(
            message_content_summary(&site).as_deref(),
            Some("Logged in on example.org")
        );
        let sent = C::MessageTonWalletTransfer(t::MessageTonWalletTransfer {
            amount: -5,
            ..Default::default()
        });
        assert_eq!(message_content_summary(&sent).as_deref(), Some("TON sent"));
        let (_, mut gift) = all_kinds().into_iter().find(|(name, _)| name == "messageGift").unwrap();
        if let C::MessageGift(data) = &mut gift {
            data.text.text = "Happy birthday!".into();
        }
        assert_eq!(message_content_summary(&gift).as_deref(), Some("Gift, Happy birthday!"));
        let declined = C::MessageSuggestedPostDeclined(t::MessageSuggestedPostDeclined {
            comment: "Off topic".into(),
            ..Default::default()
        });
        assert_eq!(
            message_content_summary(&declined).as_deref(),
            Some("Suggested post declined, Off topic")
        );
    }

    #[test]
    fn unsupported_has_no_summary() {
        assert_eq!(message_content_summary(&C::MessageUnsupported), None);
    }
}
