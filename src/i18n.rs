use gettextrs::gettext;
use gettextrs::ngettext;

use crate::utils;

// Module taken from Fractal: https://gitlab.gnome.org/GNOME/fractal/-/blob/main/src/i18n.rs

/// Like `gettext`, but replaces named variables with the given dictionary.
///
/// The expected format to replace is `{name}`, where `name` is the first string
/// in the dictionary entry tuple.
pub(crate) fn gettext_f(msgid: &str, args: &[(&str, &str)]) -> String {
    let s = gettext(msgid);
    utils::freplace(s, args)
}

/// Like `ngettext`, but replaces named variables with the given dictionary.
///
/// The expected format to replace is `{name}`, where `name` is the first string
/// in the dictionary entry tuple.
pub fn ngettext_f(msgid: &str, msgid_plural: &str, n: u32, args: &[(&str, &str)]) -> String {
    let s = ngettext(msgid, msgid_plural, n);
    utils::freplace(s, args)
}

/// `ngettext` for a count, with `{count}` replaced by it.
pub(crate) fn ngettext_count(msgid: &str, msgid_plural: &str, n: i64) -> String {
    let plural_n = n.clamp(0, u32::MAX.into()) as u32;
    ngettext_f(msgid, msgid_plural, plural_n, &[("count", &n.to_string())])
}
