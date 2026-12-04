//! Cached Telegram Lottie reaction & animated-emoji asset loader.
//!
//! Fetches official Telegram reaction animations (`select_animation`,
//! `center_animation`, `around_animation`, `activate_animation`,
//! `effect_animation`) via TDLib's `getEmojiReaction`, generic burst animations
//! via `getCustomEmojiReactionAnimations`, and animated emoji stickers via
//! `getAnimatedEmoji`. Results are cached per `(client_id, normalized_emoji)`
//! on the GTK main thread so repeated hovers and reactions replay instantly.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use crate::model;
use crate::utils;

const PREWARM_REACTIONS: &[&str] = &["👍", "❤", "🔥", "🥰", "👏", "😁", "🎉"];

thread_local! {
    static REACTION_CACHE: RefCell<HashMap<(i32, String), Option<tdlib::types::EmojiReaction>>> =
        RefCell::default();
    static ANIMATED_EMOJI_CACHE: RefCell<HashMap<(i32, String), Option<tdlib::types::Sticker>>> =
        RefCell::default();
    static CUSTOM_REACTION_EFFECTS: RefCell<HashMap<i32, Vec<tdlib::types::Sticker>>> =
        RefCell::default();
    static PREWARMED_CLIENTS: RefCell<HashSet<i32>> = RefCell::default();
}

/// Strips variation selector-16 (`U+FE0F`) when normalizing simple emoji keys
/// (e.g. `"❤️"` -> `"❤"`), matching TDLib's canonical reaction strings while
/// preserving ZWJ sequences like `"❤️‍🔥"`.
pub(crate) fn strip_vs16(emoji: &str) -> String {
    emoji.chars().filter(|&c| c != '\u{fe0f}').collect()
}

/// Picks `(center_sticker, around_sticker)` for a reaction burst overlay.
pub(crate) fn select_burst_stickers(
    rx: &tdlib::types::EmojiReaction,
) -> (Option<tdlib::types::Sticker>, Option<tdlib::types::Sticker>) {
    let center = rx
        .center_animation
        .clone()
        .or_else(|| Some(rx.activate_animation.clone()));
    let around = rx
        .around_animation
        .clone()
        .or_else(|| Some(rx.effect_animation.clone()));
    (center, around)
}

/// Returns a cached `EmojiReaction` immediately if already fetched.
pub(crate) fn cached_emoji_reaction(
    client_id: i32,
    emoji: &str,
) -> Option<tdlib::types::EmojiReaction> {
    let key = strip_vs16(emoji);
    REACTION_CACHE.with_borrow(|map| {
        map.get(&(client_id, emoji.to_string()))
            .or_else(|| map.get(&(client_id, key)))
            .and_then(Clone::clone)
    })
}

/// True for TDLib's "not found" style answers (as opposed to transport errors,
/// flood waits or server failures, which say nothing about the emoji).
fn is_definitive_miss(error: &tdlib::types::Error) -> bool {
    matches!(error.code, 400 | 404)
}

/// Fetches (and caches) Telegram's official `EmojiReaction` Lottie animations.
pub(crate) async fn fetch_emoji_reaction(
    client_id: i32,
    emoji: &str,
) -> Option<tdlib::types::EmojiReaction> {
    let stripped = strip_vs16(emoji);
    let cached = REACTION_CACHE.with_borrow(|map| {
        map.get(&(client_id, stripped.clone())).cloned()
    });
    if let Some(hit) = cached {
        return hit;
    }

    // Only an authoritative "no such reaction" answer may be remembered as a
    // miss; transport errors, flood waits and server errors are retried later.
    let mut definitive_miss = true;
    let mut fetched = None;
    match tdlib::functions::get_emoji_reaction(emoji.to_string(), client_id).await {
        Ok(tdlib::enums::EmojiReaction::EmojiReaction(rx)) => fetched = Some(rx),
        Err(e) => definitive_miss &= is_definitive_miss(&e),
    }

    if fetched.is_none() && stripped != emoji {
        match tdlib::functions::get_emoji_reaction(stripped.clone(), client_id).await {
            Ok(tdlib::enums::EmojiReaction::EmojiReaction(rx)) => fetched = Some(rx),
            Err(e) => definitive_miss &= is_definitive_miss(&e),
        }
    }

    if fetched.is_some() || definitive_miss {
        REACTION_CACHE.with_borrow_mut(|map| {
            map.insert((client_id, stripped), fetched.clone());
        });
    }
    fetched
}

/// Fetches (and caches) a Telegram animated emoji sticker (`getAnimatedEmoji`).
pub(crate) async fn fetch_animated_emoji_sticker(
    client_id: i32,
    emoji: &str,
) -> Option<tdlib::types::Sticker> {
    let stripped = strip_vs16(emoji);
    let cached = ANIMATED_EMOJI_CACHE.with_borrow(|map| {
        map.get(&(client_id, stripped.clone())).cloned()
    });
    if let Some(hit) = cached {
        return hit;
    }

    let mut definitive_miss = true;
    let mut sticker = None;
    match tdlib::functions::get_animated_emoji(emoji.to_string(), client_id).await {
        Ok(tdlib::enums::AnimatedEmoji::AnimatedEmoji(ae)) => sticker = ae.sticker,
        Err(e) => definitive_miss &= is_definitive_miss(&e),
    }

    if sticker.is_none() && stripped != emoji {
        match tdlib::functions::get_animated_emoji(stripped.clone(), client_id).await {
            Ok(tdlib::enums::AnimatedEmoji::AnimatedEmoji(ae)) => sticker = ae.sticker,
            Err(e) => definitive_miss &= is_definitive_miss(&e),
        }
    }

    if sticker.is_some() || definitive_miss {
        ANIMATED_EMOJI_CACHE.with_borrow_mut(|map| {
            map.insert((client_id, stripped), sticker.clone());
        });
    }
    sticker
}

/// Fetches (and caches) a generic burst animation sticker for custom emoji reactions.
pub(crate) async fn fetch_custom_reaction_around(
    client_id: i32,
    seed: i64,
) -> Option<tdlib::types::Sticker> {
    let cached = CUSTOM_REACTION_EFFECTS.with_borrow(|map| map.get(&client_id).cloned());
    let stickers = if let Some(list) = cached {
        list
    } else {
        match tdlib::functions::get_custom_emoji_reaction_animations(client_id).await {
            Ok(tdlib::enums::Stickers::Stickers(s)) => {
                CUSTOM_REACTION_EFFECTS.with_borrow_mut(|map| {
                    map.insert(client_id, s.stickers.clone());
                });
                s.stickers
            }
            // Not cached: a transport error must not hide the effects forever.
            Err(_) => Vec::new(),
        }
    };
    if stickers.is_empty() {
        return None;
    }
    let idx = (seed.unsigned_abs() as usize) % stickers.len();
    stickers.get(idx).cloned()
}

/// Lazily pre-fetches & downloads the quick-reaction animations once per client
/// so the first reaction menu hover and click burst play with zero delay.
pub(crate) fn prewarm_default_reactions(session: &model::ClientStateSession) {
    let client_id = session.client_().id();
    let should_run = PREWARMED_CLIENTS.with_borrow_mut(|set| set.insert(client_id));
    if !should_run {
        return;
    }

    let session = session.clone();
    utils::spawn(async move {
        for &emoji in PREWARM_REACTIONS {
            if let Some(rx) = fetch_emoji_reaction(client_id, emoji).await {
                let select_id = rx.select_animation.sticker.id;
                let (center, around) = select_burst_stickers(&rx);
                let _ = session.download_file(select_id).await;
                if let Some(c) = center {
                    let _ = session.download_file(c.sticker.id).await;
                }
                if let Some(a) = around {
                    let _ = session.download_file(a.sticker.id).await;
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_sticker(id: i32) -> tdlib::types::Sticker {
        tdlib::types::Sticker {
            id: i64::from(id),
            set_id: 0,
            width: 512,
            height: 512,
            emoji: "🔥".into(),
            format: tdlib::enums::StickerFormat::Tgs,
            full_type: tdlib::enums::StickerFullType::Regular(
                tdlib::types::StickerFullTypeRegular {
                    premium_animation: None,
                },
            ),
            thumbnail: None,
            sticker: tdlib::types::File {
                id,
                ..Default::default()
            },
        }
    }

    #[test]
    fn strip_vs16_normalizes_heart_and_preserves_zwj() {
        assert_eq!(strip_vs16("❤️"), "❤");
        assert_eq!(strip_vs16("❤"), "❤");
        assert_eq!(strip_vs16("👍"), "👍");
        assert_eq!(strip_vs16("❤️‍🔥"), "❤\u{200d}🔥");
    }

    #[test]
    fn select_burst_stickers_prefers_center_and_around_with_fallbacks() {
        let mut rx = tdlib::types::EmojiReaction {
            emoji: "🔥".into(),
            title: "Fire".into(),
            is_active: true,
            static_icon: dummy_sticker(1),
            appear_animation: dummy_sticker(2),
            select_animation: dummy_sticker(3),
            activate_animation: dummy_sticker(4),
            effect_animation: dummy_sticker(5),
            around_animation: Some(dummy_sticker(6)),
            center_animation: Some(dummy_sticker(7)),
        };
        let (c, a) = select_burst_stickers(&rx);
        assert_eq!(c.unwrap().sticker.id, 7);
        assert_eq!(a.unwrap().sticker.id, 6);

        rx.center_animation = None;
        rx.around_animation = None;
        let (c2, a2) = select_burst_stickers(&rx);
        assert_eq!(c2.unwrap().sticker.id, 4);
        assert_eq!(a2.unwrap().sticker.id, 5);
    }
}
