//! One-time, strictly non-destructive migration from legacy Paper Plane / Messenger
//! user directories and GSettings into Apsis Messenger (`com.norvitech.ApsisMessenger`).

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use gtk::gio;
use gtk::glib;
use gtk::prelude::*;

use crate::config;

const LEGACY_APP_ID: &str = "app.drey.PaperPlane";
const DATA_MIGRATED_MARKER: &str = ".legacy-migrated-v1";

#[derive(Debug, Clone)]
struct MigrationPaths {
    legacy_data: PathBuf,
    new_data: PathBuf,
    legacy_config: PathBuf,
    new_config: PathBuf,
    legacy_api_env: PathBuf,
    legacy_cache: PathBuf,
    new_cache: PathBuf,
}

impl MigrationPaths {
    fn default_user() -> Self {
        let data = glib::user_data_dir();
        let cfg = glib::user_config_dir();
        let cache = glib::user_cache_dir();
        Self {
            legacy_data: data.join("paper-plane"),
            new_data: data.join("apsis-messenger"),
            legacy_config: cfg.join("paper-plane"),
            new_config: cfg.join("apsis-messenger"),
            legacy_api_env: cfg.join("messenger").join("api.env"),
            legacy_cache: cache.join("paper-plane"),
            new_cache: cache.join("apsis-messenger"),
        }
    }
}

/// Migrates user data, configuration, API credentials, cache, and GSettings
/// from earlier `paper-plane` / `messenger` installs into Apsis Messenger.
///
/// Strictly non-destructive and one-time: copies files without modifying or
/// removing legacy directories so upstream Paper Plane stays fully co-installable,
/// and never overwrites existing `apsis-messenger` files or settings.
pub(crate) fn migrate_legacy_state_if_needed() {
    let paths = MigrationPaths::default_user();
    migrate_filesystem(&paths);
    migrate_gsettings_if_needed(&paths.new_config);
}

fn migrate_filesystem(paths: &MigrationPaths) {
    let marker = paths.new_config.join(DATA_MIGRATED_MARKER);
    if marker.exists() {
        return;
    }

    let mut had_legacy = false;

    // 1. TDLib account databases, Tor state, call recordings (copy-only; never rename).
    if paths.legacy_data.is_dir() && !paths.new_data.exists() {
        had_legacy = true;
        if let Err(e) = copy_missing_tree(&paths.legacy_data, &paths.new_data) {
            log::warn!(
                "Could not copy legacy data dir {} -> {}: {e}",
                paths.legacy_data.display(),
                paths.new_data.display()
            );
        } else {
            log::info!(
                "Copied legacy data directory to {}",
                paths.new_data.display()
            );
        }
    }

    // 2. Per-app JSON configs (proxy_bridge, snippets, gif_repos, wallpapers, etc.).
    if paths.legacy_config.is_dir() {
        had_legacy = true;
        if let Err(e) = copy_missing_tree(&paths.legacy_config, &paths.new_config) {
            log::warn!(
                "Could not copy legacy config dir {} -> {}: {e}",
                paths.legacy_config.display(),
                paths.new_config.display()
            );
        }
    }

    // 3. Personal Telegram API credentials (`~/.config/messenger/api.env`).
    let new_api_env = paths.new_config.join("api.env");
    if paths.legacy_api_env.is_file() && !new_api_env.exists() {
        had_legacy = true;
        if let Some(parent) = new_api_env.parent() {
            let _ = fs::create_dir_all(parent);
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
        match fs::copy(&paths.legacy_api_env, &new_api_env) {
            Ok(_) => {
                let _ = fs::set_permissions(&new_api_env, fs::Permissions::from_mode(0o600));
                log::info!("Copied legacy api.env to {}", new_api_env.display());
            }
            Err(e) => {
                log::warn!(
                    "Could not copy {}: {e}",
                    paths.legacy_api_env.display()
                );
            }
        }
    }

    // 4. GIF & media caches (copy-only; never rename).
    if paths.legacy_cache.is_dir() && !paths.new_cache.exists() {
        had_legacy = true;
        let _ = copy_missing_tree(&paths.legacy_cache, &paths.new_cache);
    }

    // Record one-time marker so deleting or resetting Apsis later does not re-import legacy state.
    if had_legacy || paths.new_config.is_dir() || paths.new_data.is_dir() {
        let _ = fs::create_dir_all(&paths.new_config);
        let _ = fs::write(&marker, b"1\n");
    }
}

fn migrate_gsettings_if_needed(new_config_dir: &Path) {
    let marker = new_config_dir.join(".gsettings-migrated-v1");
    if marker.exists() {
        return;
    }

    let Some(source) = gio::SettingsSchemaSource::default() else {
        return;
    };
    let Some(old_schema) = source.lookup(LEGACY_APP_ID, true) else {
        return;
    };
    let Some(new_schema) = source.lookup(config::APP_ID, true) else {
        return;
    };

    let old_settings = gio::Settings::new_full(&old_schema, gio::SettingsBackend::NONE, None);
    let new_settings = gio::Settings::new_full(&new_schema, gio::SettingsBackend::NONE, None);

    let mut copied = 0usize;
    for key in old_schema.list_keys() {
        if !new_schema.has_key(&key) {
            continue;
        }
        // Only migrate keys explicitly changed by the user and not yet set in Apsis.
        if new_settings.user_value(&key).is_some() {
            continue;
        }
        let Some(val) = old_settings.user_value(&key) else {
            continue;
        };
        let new_key_spec = new_schema.key(&key);
        if new_key_spec.value_type() == val.type_() && new_key_spec.range_check(&val) {
            if new_settings.set_value(&key, &val).is_ok() {
                copied += 1;
            }
        }
    }

    if copied > 0 {
        gio::Settings::sync();
        log::info!(
            "Migrated {copied} GSettings preference(s) from {LEGACY_APP_ID} to {}",
            config::APP_ID
        );
    }

    let _ = fs::create_dir_all(new_config_dir);
    let _ = fs::write(&marker, b"1\n");
}

fn copy_missing_tree(src: &Path, dst: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dst)?;
    if let Ok(meta) = fs::metadata(src) {
        let _ = fs::set_permissions(dst, meta.permissions());
    }
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if file_type.is_dir() {
            copy_missing_tree(&src_path, &dst_path)?;
        } else if file_type.is_file() && !dst_path.exists() {
            fs::copy(&src_path, &dst_path)?;
            if let Ok(meta) = fs::metadata(&src_path) {
                let _ = fs::set_permissions(&dst_path, meta.permissions());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_non_destructively_and_only_once() {
        let root = std::env::temp_dir().join(format!(
            "apsis-migration-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);

        let paths = MigrationPaths {
            legacy_data: root.join("share/paper-plane"),
            new_data: root.join("share/apsis-messenger"),
            legacy_config: root.join("config/paper-plane"),
            new_config: root.join("config/apsis-messenger"),
            legacy_api_env: root.join("config/messenger/api.env"),
            legacy_cache: root.join("cache/paper-plane"),
            new_cache: root.join("cache/apsis-messenger"),
        };

        fs::create_dir_all(paths.legacy_data.join("db0")).unwrap();
        fs::write(paths.legacy_data.join("db0/td.binlog"), b"session-data").unwrap();
        fs::create_dir_all(&paths.legacy_config).unwrap();
        fs::write(paths.legacy_config.join("snippets.json"), b"[]").unwrap();
        fs::create_dir_all(paths.legacy_api_env.parent().unwrap()).unwrap();
        fs::write(&paths.legacy_api_env, b"TG_API_ID=12345\nTG_API_HASH=abc\n").unwrap();
        fs::create_dir_all(&paths.legacy_cache).unwrap();
        fs::write(paths.legacy_cache.join("cached.bin"), b"ok").unwrap();

        migrate_filesystem(&paths);

        // New directories received exact copies.
        assert_eq!(
            fs::read(paths.new_data.join("db0/td.binlog")).unwrap(),
            b"session-data"
        );
        assert_eq!(
            fs::read(paths.new_config.join("snippets.json")).unwrap(),
            b"[]"
        );
        let migrated_api = paths.new_config.join("api.env");
        assert!(migrated_api.is_file());
        assert_eq!(
            fs::metadata(&migrated_api).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(paths.new_cache.join("cached.bin").is_file());

        // Legacy directories MUST remain completely intact (non-destructive co-installability).
        assert_eq!(
            fs::read(paths.legacy_data.join("db0/td.binlog")).unwrap(),
            b"session-data"
        );
        assert!(paths.legacy_cache.join("cached.bin").is_file());
        assert!(paths.legacy_api_env.is_file());

        // Second run must never overwrite modified files OR re-import after reset.
        fs::write(&migrated_api, b"TG_API_ID=99999\nTG_API_HASH=xyz\n").unwrap();
        fs::write(paths.new_config.join("snippets.json"), b"[1]").unwrap();
        fs::remove_dir_all(&paths.new_data).unwrap();
        migrate_filesystem(&paths);
        assert_eq!(
            fs::read_to_string(&migrated_api).unwrap(),
            "TG_API_ID=99999\nTG_API_HASH=xyz\n"
        );
        assert_eq!(
            fs::read_to_string(paths.new_config.join("snippets.json")).unwrap(),
            "[1]"
        );
        assert!(!paths.new_data.exists());

        let _ = fs::remove_dir_all(&root);
    }
}
