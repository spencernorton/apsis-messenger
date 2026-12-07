use std::fs;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{OnceLock, RwLock};

use gtk::glib;

use crate::config;

/// Runtime Telegram API credentials (user-supplied, env, CLI, or build-time).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ApiCredentials {
    pub(crate) id: i32,
    pub(crate) hash: String,
    pub(crate) source: &'static str,
}

static CREDENTIALS: OnceLock<RwLock<Option<ApiCredentials>>> = OnceLock::new();

fn slot() -> &'static RwLock<Option<ApiCredentials>> {
    CREDENTIALS.get_or_init(|| RwLock::new(None))
}

pub(crate) fn current() -> Option<ApiCredentials> {
    slot().read().ok().and_then(|g| g.clone())
}

pub(crate) fn is_configured() -> bool {
    current().is_some()
}

pub(crate) fn set(creds: Option<ApiCredentials>) {
    if let Ok(mut guard) = slot().write() {
        *guard = creds;
    }
}

/// Offline-only placeholder credentials for `--smoke-test` / `--qa-sandbox`
/// when running on a machine with no user `api.env`. Never used for real logins.
pub(crate) fn ensure_sandbox_credentials() {
    if !is_configured() {
        set(Some(ApiCredentials {
            id: 1,
            hash: "00000000000000000000000000000000".to_string(),
            source: "offline sandbox placeholder",
        }));
    }
}

pub(crate) fn user_api_env_path() -> PathBuf {
    glib::user_config_dir()
        .join("apsis-messenger")
        .join("api.env")
}

pub(crate) fn system_api_env_path() -> PathBuf {
    PathBuf::from("/etc/apsis-messenger/api.env")
}

/// Validates user-entered Telegram API ID and 32-char hexadecimal API hash.
pub(crate) fn validate_credentials(id_raw: &str, hash_raw: &str) -> Result<(i32, String), String> {
    let id_trimmed = id_raw.trim();
    if id_trimmed.is_empty() {
        return Err("Enter your numeric API ID from my.telegram.org.".to_string());
    }
    let id = id_trimmed
        .parse::<i32>()
        .ok()
        .filter(|&n| n > 0)
        .ok_or_else(|| "API ID must be a positive number.".to_string())?;

    let hash_trimmed = hash_raw.trim();
    if hash_trimmed.len() != 32 || !hash_trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(
            "API hash must be the 32-character hexadecimal string from my.telegram.org."
                .to_string(),
        );
    }

    Ok((id, hash_trimmed.to_ascii_lowercase()))
}

/// Parses `TG_API_ID` and `TG_API_HASH` from a dotenv-style file (`KEY=VALUE`,
/// optional `export ` prefix, optional single/double quotes, `#` comments).
pub(crate) fn parse_api_env_str(contents: &str) -> Result<Option<(i32, String)>, String> {
    let mut id: Option<String> = None;
    let mut hash: Option<String> = None;

    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").map(str::trim).unwrap_or(line);
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let mut val = v.trim();
        if (val.starts_with('"') && val.ends_with('"') && val.len() >= 2)
            || (val.starts_with('\'') && val.ends_with('\'') && val.len() >= 2)
        {
            val = &val[1..val.len() - 1];
        }
        if val.is_empty() {
            continue;
        }
        match key {
            "TG_API_ID" => id = Some(val.to_string()),
            "TG_API_HASH" => hash = Some(val.to_string()),
            _ => {}
        }
    }

    match (id, hash) {
        (Some(id_s), Some(hash_s)) => {
            let (parsed_id, parsed_hash) = validate_credentials(&id_s, &hash_s)?;
            Ok(Some((parsed_id, parsed_hash)))
        }
        (None, None) => Ok(None),
        _ => Err("api.env must set both TG_API_ID and TG_API_HASH".to_string()),
    }
}

pub(crate) fn load_api_env_file(path: &Path) -> Result<Option<(i32, String)>, String> {
    if !path.is_file() {
        return Ok(None);
    }
    let contents = fs::read_to_string(path)
        .map_err(|e| format!("Could not read {}: {e}", path.display()))?;
    parse_api_env_str(&contents)
}

fn parse_compile_time_env_credentials(
    raw_id: Option<&str>,
    raw_hash: Option<&str>,
) -> Result<Option<(i32, String)>, String> {
    let raw_id = raw_id.map(str::trim).filter(|s| !s.is_empty());
    let raw_hash = raw_hash.map(str::trim).filter(|s| !s.is_empty());
    match (raw_id, raw_hash) {
        (Some(id_s), Some(hash_s)) => validate_credentials(id_s, hash_s).map(Some),
        (None, None) => Ok(None),
        _ => Err(
            "Build-time APSIS_BUILD_TG_API_ID and APSIS_BUILD_TG_API_HASH must be set together"
                .to_string(),
        ),
    }
}

/// Resolves initial Telegram API credentials from:
/// 1. CLI `--client-id` / `--client-secret`
/// 2. Environment `TG_API_ID` / `TG_API_HASH`
/// 3. User config `~/.config/apsis-messenger/api.env`
/// 4. System config `/etc/apsis-messenger/api.env`
/// 5. Compile-time `config::TG_API_ID`/`TG_API_HASH` or `APSIS_BUILD_TG_API_ID`/`APSIS_BUILD_TG_API_HASH`
/// 6. `Ok(None)` — app launches cleanly into the guided first-run API setup screen.
pub(crate) fn resolve_initial(
    cli: (Option<i32>, Option<String>),
    env: (Option<String>, Option<String>),
) -> Result<Option<ApiCredentials>, String> {
    resolve_initial_with_sources(
        cli,
        env,
        &user_api_env_path(),
        &system_api_env_path(),
        (config::TG_API_ID, config::TG_API_HASH),
        (
            option_env!("APSIS_BUILD_TG_API_ID"),
            option_env!("APSIS_BUILD_TG_API_HASH"),
        ),
    )
}

#[cfg(test)]
pub(crate) fn resolve_initial_with_paths(
    cli: (Option<i32>, Option<String>),
    env: (Option<String>, Option<String>),
    user_env_path: &Path,
    system_env_path: &Path,
    builtin: (i32, &str),
) -> Result<Option<ApiCredentials>, String> {
    resolve_initial_with_sources(
        cli,
        env,
        user_env_path,
        system_env_path,
        builtin,
        (None, None),
    )
}

fn resolve_initial_with_sources(
    cli: (Option<i32>, Option<String>),
    env: (Option<String>, Option<String>),
    user_env_path: &Path,
    system_env_path: &Path,
    builtin: (i32, &str),
    build_env: (Option<&str>, Option<&str>),
) -> Result<Option<ApiCredentials>, String> {
    match cli {
        (Some(id), Some(hash)) => {
            let (valid_id, valid_hash) = validate_credentials(&id.to_string(), &hash)?;
            return Ok(Some(ApiCredentials {
                id: valid_id,
                hash: valid_hash,
                source: "given on the command line",
            }));
        }
        (None, None) => {}
        _ => return Err("--client-id and --client-secret must be given together".to_string()),
    }

    match env {
        (Some(id), Some(hash)) => {
            let (valid_id, valid_hash) = validate_credentials(&id, &hash)?;
            return Ok(Some(ApiCredentials {
                id: valid_id,
                hash: valid_hash,
                source: "from the environment",
            }));
        }
        (None, None) => {}
        _ => return Err("TG_API_ID and TG_API_HASH must be set together".to_string()),
    }

    if let Some((id, hash)) = load_api_env_file(user_env_path)? {
        return Ok(Some(ApiCredentials {
            id,
            hash,
            source: "loaded from user api.env",
        }));
    }

    if let Some((id, hash)) = load_api_env_file(system_env_path)? {
        return Ok(Some(ApiCredentials {
            id,
            hash,
            source: "loaded from /etc/apsis-messenger/api.env",
        }));
    }

    if builtin.0 > 0 && !builtin.1.is_empty() {
        let (valid_id, valid_hash) = validate_credentials(&builtin.0.to_string(), builtin.1)?;
        return Ok(Some(ApiCredentials {
            id: valid_id,
            hash: valid_hash,
            source: "built into this binary",
        }));
    }

    if let Some((valid_id, valid_hash)) =
        parse_compile_time_env_credentials(build_env.0, build_env.1)?
    {
        return Ok(Some(ApiCredentials {
            id: valid_id,
            hash: valid_hash,
            source: "built into this binary",
        }));
    }

    Ok(None)
}

/// Persists `api_id` and `api_hash` into `0600 ~/.config/apsis-messenger/api.env`
/// and activates them in-process immediately.
pub(crate) fn save_user_credentials(id: i32, hash: &str) -> Result<PathBuf, String> {
    let path = user_api_env_path();
    save_credentials_to_path(&path, id, hash)?;
    set(Some(ApiCredentials {
        id,
        hash: hash.to_string(),
        source: "saved in user api.env",
    }));
    Ok(path)
}

fn save_credentials_to_path(path: &Path, id: i32, hash: &str) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "Invalid configuration directory path".to_string())?;
    fs::create_dir_all(parent)
        .map_err(|e| format!("Could not create {}: {e}", parent.display()))?;
    let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));

    let tmp_path = parent.join(format!(".api.env.tmp.{}", std::process::id()));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp_path)
        .map_err(|e| format!("Could not write {}: {e}", tmp_path.display()))?;
    let body = format!(
        "# Apsis Messenger personal Telegram API credentials (0600, local only)\nTG_API_ID={id}\nTG_API_HASH={hash}\n"
    );
    file.write_all(body.as_bytes())
        .and_then(|_| file.sync_all())
        .map_err(|e| format!("Could not flush {}: {e}", tmp_path.display()))?;
    drop(file);

    fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("Could not set permissions on {}: {e}", tmp_path.display()))?;
    fs::rename(&tmp_path, path)
        .map_err(|e| format!("Could not install {}: {e}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_hash() -> String {
        "a1b2c3d4".repeat(4)
    }

    #[test]
    fn validates_id_and_hex_hash() {
        let h = sample_hash();
        let (id, normalized) = validate_credentials(" 2048192 ", &h.to_uppercase()).unwrap();
        assert_eq!(id, 2048192);
        assert_eq!(normalized, h);

        assert!(validate_credentials("", &h).is_err());
        assert!(validate_credentials("0", &h).is_err());
        assert!(validate_credentials("-5", &h).is_err());
        assert!(validate_credentials("abc", &h).is_err());
        assert!(validate_credentials("12345", "short").is_err());
        assert!(validate_credentials("12345", &"z".repeat(32)).is_err());
    }

    #[test]
    fn parses_dotenv_formats_and_ignores_comments() {
        let h = sample_hash();
        let text = format!(
            "# comment\nexport TG_API_ID='987654'\nTG_API_HASH=\"{h}\"\nOTHER=ignored\n"
        );
        assert_eq!(parse_api_env_str(&text).unwrap(), Some((987654, h)));
        assert_eq!(parse_api_env_str("# empty file\n").unwrap(), None);
        assert!(parse_api_env_str("TG_API_ID=12345\n").is_err());
    }

    #[test]
    fn saves_0600_and_resolves_priority_order() {
        let base = std::env::temp_dir().join(format!(
            "apsis-api-creds-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let user_env = base.join("user/api.env");
        let sys_env = base.join("sys/api.env");
        let h_user = "11223344".repeat(4);
        let h_cli = "55667788".repeat(4);

        // No files, zero builtin -> None (first-run UI).
        let none = resolve_initial_with_paths((None, None), (None, None), &user_env, &sys_env, (0, ""))
            .unwrap();
        assert!(none.is_none());

        // Save user api.env with 0600 permissions and load it back.
        save_credentials_to_path(&user_env, 424242, &h_user).unwrap();
        let mode = fs::metadata(&user_env).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        let from_file =
            resolve_initial_with_paths((None, None), (None, None), &user_env, &sys_env, (0, ""))
                .unwrap()
                .unwrap();
        assert_eq!(from_file.id, 424242);
        assert_eq!(from_file.hash, h_user);

        // CLI overrides user file.
        let from_cli = resolve_initial_with_paths(
            (Some(777), Some(h_cli.clone())),
            (None, None),
            &user_env,
            &sys_env,
            (0, ""),
        )
        .unwrap()
        .unwrap();
        assert_eq!(from_cli.id, 777);
        assert_eq!(from_cli.hash, h_cli);

        // Built-in credentials work when no overrides exist, and user api.env overrides them.
        let missing = base.join("missing/api.env");
        let h_builtin = "99aabbcc".repeat(4);
        let from_builtin = resolve_initial_with_paths(
            (None, None),
            (None, None),
            &missing,
            &sys_env,
            (999999, &h_builtin),
        )
        .unwrap()
        .unwrap();
        assert_eq!(from_builtin.id, 999999);
        assert_eq!(from_builtin.hash, h_builtin);
        assert_eq!(from_builtin.source, "built into this binary");

        let user_overrides_builtin = resolve_initial_with_paths(
            (None, None),
            (None, None),
            &user_env,
            &sys_env,
            (999999, &h_builtin),
        )
        .unwrap()
        .unwrap();
        assert_eq!(user_overrides_builtin.id, 424242);
        assert_eq!(user_overrides_builtin.hash, h_user);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn valid_overrides_succeed_despite_invalid_build_env_fallback() {
        let missing = Path::new("/nonexistent-apsis-api-env-path");
        let valid_hash = "0123456789abcdef0123456789abcdef";

        let cli_res = resolve_initial_with_sources(
            (Some(42), Some(valid_hash.to_string())),
            (None, None),
            missing,
            missing,
            (0, ""),
            (Some("999"), None),
        )
        .expect("CLI override must succeed even when build-time fallback is partial");
        assert_eq!(cli_res.expect("some").id, 42);

        let env_res = resolve_initial_with_sources(
            (None, None),
            (Some("43".to_string()), Some(valid_hash.to_string())),
            missing,
            missing,
            (0, ""),
            (Some("not-an-int"), Some("bad")),
        )
        .expect("runtime env override must succeed even when build-time fallback is invalid");
        assert_eq!(env_res.expect("some").id, 43);

        let fallback_err = resolve_initial_with_sources(
            (None, None),
            (None, None),
            missing,
            missing,
            (0, ""),
            (Some("999"), None),
        );
        assert!(fallback_err.is_err());

        let fallback_ok = resolve_initial_with_sources(
            (None, None),
            (None, None),
            missing,
            missing,
            (0, ""),
            (Some("999"), Some(valid_hash)),
        )
        .expect("valid build-time fallback must succeed")
        .expect("expected Some");
        assert_eq!(fallback_ok.id, 999);
        assert_eq!(fallback_ok.source, "built into this binary");
    }
}
