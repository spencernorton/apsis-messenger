//! Messages that failed to send and wait for their composer, kept in a private file per
//! account (keyed by the account's TDLib database directory name) so a restart does not
//! lose them. Logging out of an account deletes its entries.

use std::path::PathBuf;

use gtk::glib;

use crate::utils;

fn path() -> PathBuf {
    glib::user_config_dir()
        .join("apsis-messenger")
        .join("failed_sends.json")
}

fn read_all() -> serde_json::Map<String, serde_json::Value> {
    std::fs::read(path())
        .ok()
        .and_then(|raw| serde_json::from_slice::<serde_json::Value>(&raw).ok())
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default()
}

fn write_all(all: serde_json::Map<String, serde_json::Value>) {
    let bytes = serde_json::to_vec(&serde_json::Value::Object(all)).unwrap_or_default();
    if let Err(e) = utils::write_private_file_atomic(&path(), &bytes) {
        log::warn!("Could not keep unsent messages: {e}");
    }
}

/// The account's kept entries, as written by [`save`].
pub(crate) fn load(account: &str) -> Option<serde_json::Value> {
    read_all().get(account).cloned()
}

/// Replaces the account's kept entries; `None` (or an empty array) removes them.
pub(crate) fn save(account: &str, entries: Option<serde_json::Value>) {
    let mut all = read_all();
    match entries.filter(|e| e.as_array().is_some_and(|a| !a.is_empty())) {
        Some(entries) => {
            all.insert(account.to_string(), entries);
        }
        None => {
            if all.remove(account).is_none() {
                return;
            }
        }
    }
    write_all(all);
}

/// Deletes everything kept for an account that logged out.
pub(crate) fn forget(account: &str) {
    save(account, None);
}
