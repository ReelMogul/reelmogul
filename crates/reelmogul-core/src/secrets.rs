// Copyright 2026 Bloq Inc.
// SPDX-License-Identifier: GPL-3.0-only

//! Secure local API key storage for BYOK AI providers.
//!
//! Secrets are NEVER persisted in SQLite, project files, or `.rmproject` exports.
//! Resolution order:
//! 1. Isolated test/override secrets file when `REELMOGUL_SECRETS_FILE` is set
//!    (ensures headless tests never touch the user's real keychain or config).
//! 2. OS native keychain via `keyring` (macOS Keychain, Windows Credential
//!    Manager, Linux Secret Service).
//! 3. Mode `0600` local fallback file (`~/.config/reelmogul/secrets.env`),
//!    matching user-managed key files on headless Linux/BSD.
//! 4. Process environment variables (`GEMINI_API_KEY`, `OPENAI_API_KEY`,
//!    `ANTHROPIC_API_KEY`, `VENICE_API_KEY`, `OLLAMA_API_KEY`).

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use specta::Type;

use crate::CoreError;

static SECRETS_FILE_LOCK: Mutex<()> = Mutex::new(());
static SECRETS_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Environment variable pointing to an explicit `secrets.env` file.
/// When set, `SecretStore` operates exclusively against that file and never
/// reads/writes the OS keychain or process API-key environment variables.
pub const SECRETS_FILE_ENV: &str = "REELMOGUL_SECRETS_FILE";

const KEYRING_SERVICE: &str = "ai.reelmogul.studio";

/// Safe, non-secret summary of a provider's stored credential returned to the UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct SecretStatus {
    /// Whether a non-empty credential is currently available.
    pub has_key: bool,
    /// Masked preview (e.g. `"AIza••••9xQ2"`), never the full key.
    pub masked_preview: Option<String>,
    /// Where the credential was resolved from (`"keychain"`, `"secrets_file"`, `"env"`, `"none"`).
    pub source: String,
}

/// Maps a provider ID to its canonical `secrets.env` / environment variable name.
///
/// The keychain account name is this variable name too, so `google` keeps the
/// historical `GEMINI_API_KEY` entry and saved keys survive the id rename.
pub fn provider_env_var(provider_id: &str) -> Result<&'static str, CoreError> {
    match provider_id {
        "google" | "gemini" => Ok("GEMINI_API_KEY"),
        "openai" => Ok("OPENAI_API_KEY"),
        "anthropic" => Ok("ANTHROPIC_API_KEY"),
        "venice" => Ok("VENICE_API_KEY"),
        "ollama" => Ok("OLLAMA_API_KEY"),
        "openai_compat" => Ok("LOCAL_OPENAI_COMPAT_API_KEY"),
        other => Err(CoreError::InvalidInput(format!(
            "provider '{other}' does not accept API keys"
        ))),
    }
}

/// Masks a secret string so only a tiny non-sensitive prefix/suffix is visible.
pub fn mask_secret(raw: &str) -> String {
    let trimmed = raw.trim();
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 8 {
        return "••••••••".to_string();
    }
    let prefix: String = chars[..4].iter().collect();
    let suffix: String = chars[chars.len() - 4..].iter().collect();
    format!("{prefix}••••{suffix}")
}

/// Secure credential store for provider API keys.
#[derive(Debug, Clone)]
pub struct SecretStore {
    isolated_file: Option<PathBuf>,
    fallback_file: Option<PathBuf>,
    use_keychain: bool,
}

impl SecretStore {
    /// Opens the default secret store, honoring `REELMOGUL_SECRETS_FILE` when set
    /// (for deterministic isolated test runs).
    pub fn open_default() -> Self {
        if let Ok(path) = std::env::var(SECRETS_FILE_ENV) {
            let trimmed = path.trim();
            if !trimmed.is_empty() {
                return Self::isolated_file(PathBuf::from(trimmed));
            }
        }
        Self {
            isolated_file: None,
            fallback_file: default_secrets_env_path(),
            use_keychain: true,
        }
    }

    /// Creates a completely isolated file-backed store (never touches OS keychain
    /// or real user environment variables).
    pub fn isolated_file(path: PathBuf) -> Self {
        Self {
            isolated_file: Some(path),
            fallback_file: None,
            use_keychain: false,
        }
    }

    /// Returns safe masked credential status for `provider_id` without exposing the key.
    pub fn status(&self, provider_id: &str) -> Result<SecretStatus, CoreError> {
        let _ = provider_env_var(provider_id)?;
        match self.resolve_with_source(provider_id)? {
            Some((secret, source)) => Ok(SecretStatus {
                has_key: true,
                masked_preview: Some(mask_secret(&secret)),
                source: source.to_string(),
            }),
            None => Ok(SecretStatus {
                has_key: false,
                masked_preview: None,
                source: "none".to_string(),
            }),
        }
    }

    /// Resolves the raw API key for internal provider HTTP calls. Never log this value.
    pub fn get_secret(&self, provider_id: &str) -> Result<Option<String>, CoreError> {
        Ok(self.resolve_with_source(provider_id)?.map(|(s, _)| s))
    }

    /// Stores or updates a provider API key.
    pub fn set_secret(&self, provider_id: &str, value: &str) -> Result<SecretStatus, CoreError> {
        let env_name = provider_env_var(provider_id)?;
        let clean = value.trim();
        if clean.is_empty() {
            return Err(CoreError::InvalidInput(
                "API key must not be empty".to_string(),
            ));
        }
        if clean.contains('\n') || clean.contains('\r') {
            return Err(CoreError::InvalidInput(
                "API key must be a single line".to_string(),
            ));
        }

        if let Some(ref iso) = self.isolated_file {
            write_env_key(iso, env_name, Some(clean))?;
            return self.status(provider_id);
        }

        if self.use_keychain
            && let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, env_name)
            && entry.set_password(clean).is_ok()
        {
            return Ok(SecretStatus {
                has_key: true,
                masked_preview: Some(mask_secret(clean)),
                source: "keychain".to_string(),
            });
        }

        if let Some(ref fallback) = self.fallback_file {
            write_env_key(fallback, env_name, Some(clean))?;
            return Ok(SecretStatus {
                has_key: true,
                masked_preview: Some(mask_secret(clean)),
                source: "secrets_file".to_string(),
            });
        }

        Err(CoreError::Provider(
            "no writable local secret storage available".to_string(),
        ))
    }

    /// Removes a stored provider API key from keychain and/or local secrets file.
    pub fn delete_secret(&self, provider_id: &str) -> Result<SecretStatus, CoreError> {
        let env_name = provider_env_var(provider_id)?;

        if let Some(ref iso) = self.isolated_file {
            write_env_key(iso, env_name, None)?;
            return self.status(provider_id);
        }

        if self.use_keychain
            && let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, env_name)
        {
            let _ = entry.delete_credential();
        }
        if let Some(ref fallback) = self.fallback_file
            && fallback.exists()
        {
            let _ = write_env_key(fallback, env_name, None);
        }
        self.status(provider_id)
    }

    fn resolve_with_source(
        &self,
        provider_id: &str,
    ) -> Result<Option<(String, &'static str)>, CoreError> {
        let env_name = provider_env_var(provider_id)?;

        if let Some(ref iso) = self.isolated_file {
            let map = read_env_file(iso)?;
            return Ok(map
                .get(env_name)
                .filter(|v| !v.trim().is_empty())
                .map(|v| (v.clone(), "secrets_file")));
        }

        if self.use_keychain
            && let Ok(entry) = keyring::Entry::new(KEYRING_SERVICE, env_name)
            && let Ok(secret) = entry.get_password()
            && !secret.trim().is_empty()
        {
            return Ok(Some((secret.trim().to_string(), "keychain")));
        }

        if let Some(ref fallback) = self.fallback_file
            && let Ok(map) = read_env_file(fallback)
            && let Some(val) = map.get(env_name).filter(|v| !v.trim().is_empty())
        {
            return Ok(Some((val.clone(), "secrets_file")));
        }

        if let Ok(val) = std::env::var(env_name) {
            let trimmed = val.trim().to_string();
            if !trimmed.is_empty() {
                return Ok(Some((trimmed, "env")));
            }
        }

        Ok(None)
    }
}

fn default_secrets_env_path() -> Option<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
        && !xdg.trim().is_empty()
    {
        return Some(PathBuf::from(xdg).join("reelmogul").join("secrets.env"));
    }
    if let Ok(home) = std::env::var("HOME")
        && !home.trim().is_empty()
    {
        return Some(
            PathBuf::from(home)
                .join(".config")
                .join("reelmogul")
                .join("secrets.env"),
        );
    }
    if let Ok(appdata) = std::env::var("APPDATA")
        && !appdata.trim().is_empty()
    {
        return Some(PathBuf::from(appdata).join("ReelMogul").join("secrets.env"));
    }
    None
}

fn read_env_file(path: &Path) -> Result<BTreeMap<String, String>, CoreError> {
    let mut map = BTreeMap::new();
    if !path.is_file() {
        return Ok(map);
    }
    let contents = fs::read_to_string(path)?;
    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line).trim();
        if let Some((k, v)) = line.split_once('=') {
            let key = k.trim();
            let val = v
                .trim()
                .trim_matches('"')
                .trim_matches('\'')
                .trim()
                .to_string();
            if !key.is_empty() && !val.is_empty() {
                map.insert(key.to_string(), val);
            }
        }
    }
    Ok(map)
}

fn write_env_key(path: &Path, key: &str, value: Option<&str>) -> Result<(), CoreError> {
    let _guard = SECRETS_FILE_LOCK
        .lock()
        .map_err(|_| CoreError::LockPoisoned)?;

    let mut map = read_env_file(path).unwrap_or_default();
    match value {
        Some(v) => {
            map.insert(key.to_string(), v.to_string());
        }
        None => {
            map.remove(key);
        }
    }

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
    }

    let mut out = String::from("# ReelMogul Studio local API keys (mode 0600, never committed)\n");
    for (k, v) in &map {
        out.push_str(&format!("{k}={v}\n"));
    }

    let seq = SECRETS_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let tmp = path.with_extension(format!("env.{pid}.{seq}.tmp"));

    #[cfg(unix)]
    let mut file = {
        use std::os::unix::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?
    };
    #[cfg(not(unix))]
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)?;

    if let Err(err) = file
        .write_all(out.as_bytes())
        .and_then(|()| file.sync_all())
    {
        drop(file);
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    drop(file);
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn masks_secrets_safely() {
        assert_eq!(mask_secret("AIzaSyDummyTestKey123456"), "AIza••••3456");
        assert_eq!(mask_secret("short"), "••••••••");
    }

    #[test]
    fn isolated_secret_store_round_trips_and_sets_0600() {
        let dir = TempDir::new().expect("temp dir");
        let path = dir.path().join("secrets.env");
        let store = SecretStore::isolated_file(path.clone());

        let initial = store.status("gemini").expect("initial status");
        assert!(!initial.has_key);
        assert_eq!(initial.source, "none");

        let saved = store
            .set_secret("gemini", "AIzaSyFakeKeyForTesting9876")
            .expect("save secret");
        assert!(saved.has_key);
        assert_eq!(saved.masked_preview.as_deref(), Some("AIza••••9876"));
        assert_eq!(saved.source, "secrets_file");
        assert_eq!(
            store.get_secret("gemini").expect("read secret").as_deref(),
            Some("AIzaSyFakeKeyForTesting9876")
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let deleted = store.delete_secret("gemini").expect("delete");
        assert!(!deleted.has_key);
        assert!(store.get_secret("gemini").expect("read deleted").is_none());
    }

    #[test]
    fn rejects_unknown_provider_or_multiline_secret() {
        let dir = TempDir::new().expect("temp dir");
        let store = SecretStore::isolated_file(dir.path().join("secrets.env"));
        assert!(store.set_secret("demo", "abc").is_err());
        assert!(store.set_secret("gemini", "line1\nline2").is_err());
    }
}
