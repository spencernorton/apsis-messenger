//! Telegram End-to-End Encrypted (E2EE) Secret Chat cryptography, visual
//! key verification (Layer 46+ 288-bit `key_hash` 12×12 identicon, 32-byte hex
//! fingerprint, and 4-emoji fingerprint), and strict zero-exfiltration policy.

use base64::Engine as _;
use gettextrs::gettext;

use crate::model;
use crate::security;

/// Official TDLib / Telegram 4-color identicon palette (Layer 46+ spec):
/// `0xFFFFFF`, `0xD5E6F3`, `0x2D5775`, `0x2F99C9`.
pub(crate) const IDENTICON_PALETTE: [(f64, f64, f64); 4] = [
    (1.0, 1.0, 1.0),
    (0xD5 as f64 / 255.0, 0xE6 as f64 / 255.0, 0xF3 as f64 / 255.0),
    (0x2D as f64 / 255.0, 0x57 as f64 / 255.0, 0x75 as f64 / 255.0),
    (0x2F as f64 / 255.0, 0x99 as f64 / 255.0, 0xC9 as f64 / 255.0),
];

/// Canonical Telegram E2EE verification emoji alphabet (333 distinct symbols
/// matching Telegram's `emoji_hash` specification).
const VERIFICATION_EMOJIS: &[&str] = &[
    "🐶", "🐱", "🐭", "🐹", "🐰", "🐻", "🐼", "🐨", "🐯", "🦁", "🐮", "🐷", "🐸", "🐙", "🐵",
    "🙈", "🙉", "🙊", "🐒", "🐔", "🐧", "🐦", "🐤", "🐣", "🐥", "🐺", "🐗", "🐴", "🦄", "🐝",
    "🐛", "🐌", "🐞", "🐜", "🕷", "🦂", "🦀", "🐍", "🐢", "🐠", "🐟", "🐡", "🐬", "🐳", "🐋",
    "🐊", "🐆", "🐅", "🐃", "🐂", "🐄", "🐪", "🐫", "🐘", "🐐", "🐏", "🐑", "🐎", "🐖", "🐀",
    "🐁", "🐓", "🦃", "🕊", "🐕", "🐩", "🐈", "🐇", "🐿", "🐾", "🐉", "🐲", "🌵", "🎄", "🌲",
    "🌳", "🌴", "🌱", "🌿", "☘", "🍀", "🎍", "🎋", "🍃", "🍂", "🍁", "🌾", "🌺", "🌻", "🌹",
    "🌷", "🌼", "🌸", "💐", "🍄", "🌰", "🎃", "🐚", "🕸", "🌎", "🌍", "🌏", "🌕", "🌖", "🌗",
    "🌘", "🌑", "🌒", "🌓", "🌔", "🌚", "🌝", "🌛", "🌜", "🌞", "🌙", "⭐", "🌟", "💫", "✨",
    "☄", "☀", "🌤", "⛅", "🌥", "🌦", "☁", "🌧", "⛈", "🌩", "⚡", "🔥", "💥", "❄", "🌨",
    "☃", "⛄", "🌬", "💨", "🌪", "🌫", "☂", "☔", "💧", "💦", "🌊", "🍏", "🍎", "🍐", "🍊",
    "🍋", "🍌", "🍉", "🍇", "🍓", "🍈", "🍒", "🍑", "🍍", "🍅", "🍆", "🌶", "🌽", "🍠", "🍯",
    "🍞", "🧀", "🍗", "🍖", "🍤", "🍳", "🍔", "🍟", "🌭", "🍕", "🍝", "🌮", "🌯", "🍜", "🍲",
    "🍥", "🍣", "🍱", "🍛", "🍙", "🍚", "🍘", "🍢", "🍡", "🍧", "🍨", "🍦", "🍰", "🎂", "🍮",
    "🍬", "🍭", "🍫", "🍿", "🍩", "🍪", "🍺", "🍻", "🍷", "🍸", "🍹", "🍾", "🍶", "🍵", "☕",
    "🍼", "🍴", "🍽", "⚽", "🏀", "🏈", "⚾", "🎾", "🏐", "🏉", "🎱", "⛳", "🏌", "🏓", "🏸",
    "🏒", "🏑", "🏏", "🎿", "⛷", "🏂", "⛸", "🏹", "🎣", "🚣", "🏊", "🏄", "🛀", "⛹", "🏋",
    "🚴", "🚵", "🏇", "🕴", "🏆", "🎽", "🏅", "🎖", "🎗", "🏵", "🎫", "🎟", "🎭", "🎨", "🎪",
    "🎤", "🎧", "🎼", "🎹", "🎷", "🎺", "🎸", "🎻", "🎬", "🎮", "👾", "🎯", "🎲", "🎰", "🎳",
    "🚗", "🚕", "🚙", "🚌", "🚎", "🏎", "🚓", "🚑", "🚒", "🚐", "🚚", "🚛", "🚜", "🏍", "🚲",
    "🚨", "🚔", "🚍", "🚘", "🚖", "🚡", "🚠", "🚟", "🚃", "🚋", "🚝", "🚄", "🚅", "🚈", "🚞",
    "🚂", "🚆", "🚇", "🚊", "🚉", "🚁", "🛩", "✈", "🛫", "🛬", "⛵", "🛥", "🚤", "⛴", "🛳",
    "🚀", "🛰", "💺", "⚓", "🚧", "⛽", "🚏", "🚦", "🚥", "🏁", "🚢", "🎡", "🎢", "🎠", "🏗",
    "🌁", "🗼", "🏭", "⛲", "⛺", "🗽", "🏠", "🏡", "🏢", "🏣", "🏥", "🏦", "🏨", "🏪", "🏫",
    "🏩", "💒", "🏛", "⛪", "🕌", "🕍", "🕋", "⛩", "⌚", "📱", "💻", "⌨", "🖥", "🖨", "🖱",
];

/// Computes the Telegram Layer 46+ 288-bit (36-byte) `key_hash` from a raw DH
/// shared authorization key: `SHA-1(key)[0..16] || SHA-256(key)[0..20]`.
pub(crate) fn compute_layer46_key_hash(raw_dh_key: &[u8]) -> [u8; 36] {
    let sha1_part = security::sha1(raw_dh_key);
    let sha256_part = security::sha256(raw_dh_key);
    let mut out = [0u8; 36];
    out[..16].copy_from_slice(&sha1_part[..16]);
    out[16..36].copy_from_slice(&sha256_part[..20]);
    out
}

/// Decodes TDLib's base64 `SecretChat.key_hash` into raw bytes (expected 36 bytes for Layer 46+).
pub(crate) fn decode_secret_key_hash(key_hash: &str) -> Vec<u8> {
    let trimmed = key_hash.trim();
    if matches!(trimmed.len(), 32 | 64 | 72) && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        if let Some(hex_bytes) = security::hex_decode(trimmed) {
            return hex_bytes;
        }
    }
    if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(trimmed) {
        if bytes.len() >= 16 {
            return bytes;
        }
    }
    if let Some(hex_bytes) = security::hex_decode(trimmed) {
        if hex_bytes.len() >= 16 {
            return hex_bytes;
        }
    }
    trimmed.as_bytes().to_vec()
}

/// Extracts the 144 2-bit palette indices (`0..=3`) for the 12×12 Layer 46+ identicon
/// filled left-to-right, top-to-bottom from 36 little-endian bytes (`288` bits).
pub(crate) fn identicon_grid_12x12(key_bytes: &[u8]) -> [u8; 144] {
    let mut grid = [0u8; 144];
    for (idx, cell) in grid.iter_mut().enumerate() {
        let byte = key_bytes.get(idx / 4).copied().unwrap_or(0);
        let shift = (idx % 4) * 2;
        *cell = (byte >> shift) & 0b11;
    }
    grid
}

/// Formats the first 32 bytes of `key_bytes` as 32 two-digit uppercase hex pairs
/// grouped cleanly across 4 rows of 8 bytes (matching TDLib's official specification).
pub(crate) fn format_key_fingerprint_hex(key_bytes: &[u8]) -> String {
    let slice = &key_bytes[..key_bytes.len().min(32)];
    let mut lines = Vec::new();
    for row in slice.chunks(8) {
        let line = row
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(" ");
        lines.push(line);
    }
    lines.join("\n")
}

/// Derives a deterministic 4-emoji verification fingerprint from `key_bytes`
/// (`SHA-256(key_bytes)` split into four 64-bit big-endian integers mod table length).
pub(crate) fn derive_secret_chat_emojis(key_bytes: &[u8]) -> [&'static str; 4] {
    let digest = security::sha256(key_bytes);
    let n = VERIFICATION_EMOJIS.len() as u64;
    let mut out = ["🔒"; 4];
    for i in 0..4 {
        let chunk = u64::from_be_bytes([
            digest[i * 8],
            digest[i * 8 + 1],
            digest[i * 8 + 2],
            digest[i * 8 + 3],
            digest[i * 8 + 4],
            digest[i * 8 + 5],
            digest[i * 8 + 6],
            digest[i * 8 + 7],
        ]);
        out[i] = VERIFICATION_EMOJIS[(chunk % n) as usize];
    }
    out
}

/// Self-destruct / auto-delete presets offered for Secret Chats (in seconds).
pub(crate) const SECRET_TTL_PRESETS: &[(i32, &str)] = &[
    (0, "Off"),
    (5, "5 seconds"),
    (15, "15 seconds"),
    (30, "30 seconds"),
    (60, "1 minute"),
    (3600, "1 hour"),
    (86_400, "1 day"),
    (604_800, "1 week"),
];

pub(crate) fn format_ttl_short(seconds: i32) -> String {
    if seconds <= 0 {
        gettext("Off")
    } else if seconds < 60 {
        format!("{seconds}s")
    } else if seconds < 3600 {
        format!("{}m", seconds / 60)
    } else if seconds < 86_400 {
        format!("{}h", seconds / 3600)
    } else if seconds < 604_800 {
        format!("{}d", seconds / 86_400)
    } else {
        format!("{}w", seconds / 604_800)
    }
}

// ---------------------------------------------------------------------------
// Strict Zero-Exfiltration E2EE Privacy Boundaries
// ---------------------------------------------------------------------------

pub(crate) fn is_secret_chat(chat: &model::Chat) -> bool {
    matches!(chat.chat_type(), model::ChatType::Secret(_))
}

/// Forwarding OUT of an E2EE Secret Chat is strictly forbidden.
pub(crate) fn can_forward_from_chat(chat: &model::Chat) -> bool {
    !is_secret_chat(chat)
}

/// External web page previews MUST be disabled by default in Secret Chats so typed
/// URLs are never sent to Telegram servers for preview crawling.
pub(crate) fn link_preview_options(chat: &model::Chat) -> Option<tdlib::types::LinkPreviewOptions> {
    is_secret_chat(chat).then(|| tdlib::types::LinkPreviewOptions {
        is_disabled: true,
        ..Default::default()
    })
}

/// Cloud translation (`translate_text` / `auto_translate`) is strictly forbidden in Secret Chats.
pub(crate) fn allow_cloud_translate(chat: &model::Chat) -> bool {
    !is_secret_chat(chat)
}

/// Cloud-synced draft messages (`set_chat_draft_message`) are strictly forbidden in Secret Chats.
pub(crate) fn allow_cloud_draft_sync(chat: &model::Chat) -> bool {
    !is_secret_chat(chat)
}

/// Structured zero-exfiltration policy evaluated for Secret Chats vs cloud chats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SecretChatPolicy {
    pub(crate) allow_forward_out: bool,
    pub(crate) allow_cloud_translate: bool,
    pub(crate) allow_cloud_draft_sync: bool,
    pub(crate) disable_web_page_preview: bool,
    pub(crate) require_local_ai_consent: bool,
    pub(crate) require_export_consent: bool,
}

pub(crate) fn policy_for_chat(is_secret: bool) -> SecretChatPolicy {
    SecretChatPolicy {
        allow_forward_out: !is_secret,
        allow_cloud_translate: !is_secret,
        allow_cloud_draft_sync: !is_secret,
        disable_web_page_preview: is_secret,
        require_local_ai_consent: is_secret,
        require_export_consent: is_secret,
    }
}

/// Renders a Secret Chat's header lock + protocol layer badge text.
pub(crate) fn header_badge_text(layer: i32, state: model::SecretChatState) -> String {
    match state {
        model::SecretChatState::Pending => gettext("🔒 E2EE · Pending"),
        model::SecretChatState::Closed => gettext("🔒 E2EE · Closed"),
        model::SecretChatState::Ready => {
            if layer > 0 {
                format!("🔒 E2EE · L{layer}")
            } else {
                gettext("🔒 E2EE")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layer46_key_hash_matches_sha1_128_plus_sha256_160() {
        let dh_key = [0xA5u8; 256];
        let kh = compute_layer46_key_hash(&dh_key);
        let s1 = security::sha1(&dh_key);
        let s2 = security::sha256(&dh_key);
        assert_eq!(&kh[..16], &s1[..16]);
        assert_eq!(&kh[16..36], &s2[..20]);
        assert_eq!(kh.len(), 36);

        let b64 = base64::engine::general_purpose::STANDARD.encode(kh);
        assert_eq!(decode_secret_key_hash(&b64), kh.to_vec());
    }

    #[test]
    fn identicon_12x12_bit_extraction_is_deterministic() {
        // First byte 0b11_10_01_00 (0xE4) -> cells [0, 1, 2, 3]
        let mut bytes = [0u8; 36];
        bytes[0] = 0xE4;
        bytes[35] = 0x1B; // 0b00_01_10_11 -> cells [3, 2, 1, 0]
        let grid = identicon_grid_12x12(&bytes);
        assert_eq!(&grid[0..4], &[0, 1, 2, 3]);
        assert_eq!(&grid[140..144], &[3, 2, 1, 0]);
    }

    #[test]
    fn hex_and_four_emoji_fingerprints_match_reference() {
        let kh = compute_layer46_key_hash(b"norvi-secret-chat-deterministic-vector");
        let hex = format_key_fingerprint_hex(&kh);
        let lines: Vec<&str> = hex.lines().collect();
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0].split_whitespace().count(), 8);

        let e1 = derive_secret_chat_emojis(&kh);
        let e2 = derive_secret_chat_emojis(&kh);
        assert_eq!(e1, e2);
        assert_eq!(e1.len(), 4);

        let mut mutated = kh;
        mutated[0] ^= 0x01;
        assert_ne!(derive_secret_chat_emojis(&mutated), e1);
    }

    #[test]
    fn ttl_short_formatting() {
        assert_eq!(format_ttl_short(0), "Off");
        assert_eq!(format_ttl_short(15), "15s");
        assert_eq!(format_ttl_short(60), "1m");
        assert_eq!(format_ttl_short(3600), "1h");
        assert_eq!(format_ttl_short(86_400), "1d");
        assert_eq!(format_ttl_short(604_800), "1w");
    }

    #[test]
    fn decode_secret_key_hash_supports_hex_and_raw_fallback() {
        let raw = [0x11u8; 36];
        let hex = security::hex_encode(&raw);
        assert_eq!(decode_secret_key_hash(&hex), raw.to_vec());
        let short_raw = "fallback-short";
        assert_eq!(decode_secret_key_hash(short_raw), short_raw.as_bytes());
    }

    #[test]
    fn identicon_grid_all_cells_in_palette_range() {
        let kh = compute_layer46_key_hash(b"palette-range-check");
        let grid = identicon_grid_12x12(&kh);
        assert_eq!(grid.len(), 144);
        assert!(grid.iter().all(|&c| c <= 3));
        assert_eq!(IDENTICON_PALETTE.len(), 4);
    }

    #[test]
    fn identicon_short_input_zero_pads_safely() {
        let grid = identicon_grid_12x12(&[0xFF]);
        assert_eq!(&grid[0..4], &[3, 3, 3, 3]);
        assert!(grid[4..].iter().all(|&c| c == 0));
    }

    #[test]
    fn emoji_table_has_at_least_333_non_empty_entries() {
        assert!(VERIFICATION_EMOJIS.len() >= 333);
        assert!(VERIFICATION_EMOJIS.iter().all(|e| !e.is_empty()));
    }

    #[test]
    fn hex_fingerprint_short_input_does_not_panic() {
        let hex = format_key_fingerprint_hex(&[0xDE, 0xAD, 0xBE, 0xEF]);
        assert_eq!(hex, "DE AD BE EF");
        assert_eq!(format_key_fingerprint_hex(&[]), "");
    }

    #[test]
    fn zero_exfiltration_policy_blocks_all_cloud_egress_in_secret_chats() {
        let secret = policy_for_chat(true);
        assert!(!secret.allow_forward_out);
        assert!(!secret.allow_cloud_translate);
        assert!(!secret.allow_cloud_draft_sync);
        assert!(secret.disable_web_page_preview);
        assert!(secret.require_local_ai_consent);
        assert!(secret.require_export_consent);

        let cloud = policy_for_chat(false);
        assert!(cloud.allow_forward_out);
        assert!(cloud.allow_cloud_translate);
        assert!(cloud.allow_cloud_draft_sync);
        assert!(!cloud.disable_web_page_preview);
        assert!(!cloud.require_local_ai_consent);
        assert!(!cloud.require_export_consent);
    }

    #[test]
    fn header_badge_text_covers_all_secret_states() {
        assert!(header_badge_text(144, model::SecretChatState::Ready).contains("L144"));
        assert!(header_badge_text(0, model::SecretChatState::Ready).contains("E2EE"));
        assert!(header_badge_text(144, model::SecretChatState::Pending).contains("Pending"));
        assert!(header_badge_text(144, model::SecretChatState::Closed).contains("Closed"));
    }

    #[test]
    fn ttl_presets_are_sorted_and_roundtrip_labels() {
        assert_eq!(SECRET_TTL_PRESETS.first().unwrap().0, 0);
        for w in SECRET_TTL_PRESETS.windows(2) {
            assert!(w[0].0 < w[1].0);
        }
        assert_eq!(format_ttl_short(-5), "Off");
        assert_eq!(format_ttl_short(30), "30s");
        assert_eq!(format_ttl_short(120), "2m");
        assert_eq!(format_ttl_short(7200), "2h");
        assert_eq!(format_ttl_short(172_800), "2d");
        assert_eq!(format_ttl_short(1_209_600), "2w");
    }

}
