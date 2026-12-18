use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

use crate::error::{Error, Result};

const SERVICE: &str = "serika-code";
const USER: &str = "session";

/// Session material kept in the OS credential store, never in config or logs.
#[derive(Clone, Serialize, Deserialize)]
pub struct StoredSession {
    pub token: String,
    pub refresh_token: String,
    pub user_id: String,
    pub username: String,
    pub email: String,
    pub is_premium: bool,
}

/// Debug output never includes the tokens.
impl std::fmt::Debug for StoredSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoredSession")
            .field("token", &"[redacted]")
            .field("refresh_token", &"[redacted]")
            .field("user_id", &self.user_id)
            .field("username", &self.username)
            .field("email", &self.email)
            .field("is_premium", &self.is_premium)
            .finish()
    }
}

impl Drop for StoredSession {
    fn drop(&mut self) {
        self.token.zeroize();
        self.refresh_token.zeroize();
    }
}

pub trait SecretStore: Send + Sync {
    fn load(&self) -> Result<Option<StoredSession>>;
    fn save(&self, session: &StoredSession) -> Result<()>;
    fn clear(&self) -> Result<()>;
}

/// The OS credential store: Keychain on macOS, Credential Manager on Windows, the Secret
/// Service (GNOME Keyring, KWallet) on Linux.
///
/// A Linux machine without a Secret Service (a server over SSH, a minimal window manager, a
/// container) cannot store anything there. Sign-in then keeps the session in a file only the
/// user can read (0600) in the config folder, with a warning, instead of failing. On macOS only
/// a Keychain that cannot be opened at all does the same.
pub struct KeyringStore;

const FALLBACK_FILE: &str = "credentials.json";

/// Where the session goes when there is no credential store. None when no config folder resolves.
pub fn fallback_path() -> Option<std::path::PathBuf> {
    crate::paths::AppPaths::resolve().ok().map(|paths| paths.home.join(FALLBACK_FILE))
}

/// True when the error means "there is no usable credential store here", as opposed to a store
/// that answered (no entry, a refused prompt, bad data).
fn store_missing(err: &keyring::Error) -> bool {
    if cfg!(windows) {
        return false;
    }
    match err {
        keyring::Error::NoDefaultStore => true,
        // On Linux a missing D-Bus session, or a bus without a Secret Service, comes back as one
        // of these. On macOS they can mean the user refused the Keychain prompt, which must
        // not quietly turn into a file.
        keyring::Error::NoStorageAccess(_) | keyring::Error::PlatformFailure(_) => {
            cfg!(all(unix, not(target_os = "macos")))
        }
        _ => false,
    }
}

fn warn_fallback(path: &std::path::Path, err: &keyring::Error) {
    let message = format!(
        "no system credential store is available ({err}); the session is kept in {} (readable only by you). \
         Install and unlock a Secret Service such as gnome-keyring or KWallet to use it instead.",
        path.display()
    );
    tracing::warn!("{message}");
    use std::io::IsTerminal;
    if std::io::stderr().is_terminal() {
        eprintln!("serika: warning: {message}");
    }
}

fn read_fallback() -> Result<Option<StoredSession>> {
    match fallback_path() {
        Some(path) => read_fallback_at(&path),
        None => Ok(None),
    }
}

fn read_fallback_at(path: &std::path::Path) -> Result<Option<StoredSession>> {
    match std::fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str(&raw)
            .map(Some)
            .map_err(|err| Error::msg(format!("stored credentials are unreadable ({err}). Sign in again."))),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(Error::msg(format!("could not read {}: {err}", path.display()))),
    }
}

fn write_fallback(session: &StoredSession) -> Result<std::path::PathBuf> {
    let path = fallback_path().ok_or_else(|| Error::msg("could not resolve the configuration directory"))?;
    write_fallback_at(&path, session)?;
    Ok(path)
}

fn write_fallback_at(path: &std::path::Path, session: &StoredSession) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let raw = serde_json::to_string(session)?;
    let partial = path.with_extension("json.tmp");
    let _ = std::fs::remove_file(&partial);
    {
        use std::io::Write;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&partial)?;
        file.write_all(raw.as_bytes())?;
        file.sync_all()?;
    }
    std::fs::rename(&partial, path)?;
    Ok(())
}

fn remove_fallback() -> Result<()> {
    if let Some(path) = fallback_path() {
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(Error::msg(format!("could not remove {}: {err}", path.display()))),
        }
    }
    Ok(())
}

impl SecretStore for KeyringStore {
    fn load(&self) -> Result<Option<StoredSession>> {
        let entry = match keyring::Entry::new(SERVICE, USER) {
            Ok(entry) => entry,
            Err(err) if store_missing(&err) => return read_fallback(),
            Err(err) => return Err(Error::msg(err.to_string())),
        };
        match entry.get_password() {
            Ok(raw) => {
                let session = serde_json::from_str(&raw).map_err(|err| {
                    Error::msg(format!("stored credentials are unreadable ({err}). Sign in again."))
                })?;
                Ok(Some(session))
            }
            Err(keyring::Error::NoEntry) if cfg!(windows) => Ok(None),
            // Signed in earlier while the store was missing.
            Err(keyring::Error::NoEntry) => read_fallback(),
            Err(err) if store_missing(&err) => read_fallback(),
            Err(err) => Err(Error::msg(format!("credential store: {err}"))),
        }
    }

    fn save(&self, session: &StoredSession) -> Result<()> {
        let raw = serde_json::to_string(session)?;
        let stored = keyring::Entry::new(SERVICE, USER).and_then(|entry| entry.set_password(&raw));
        match stored {
            Ok(()) => {
                // The store works now: do not leave an older copy in a file.
                if !cfg!(windows) {
                    let _ = remove_fallback();
                }
                Ok(())
            }
            Err(err) if store_missing(&err) => {
                let path = write_fallback(session)?;
                warn_fallback(&path, &err);
                Ok(())
            }
            Err(err) => Err(Error::msg(format!("credential store: {err}"))),
        }
    }

    fn clear(&self) -> Result<()> {
        let cleared = match keyring::Entry::new(SERVICE, USER) {
            Ok(entry) => match entry.delete_credential() {
                Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
                Err(err) if store_missing(&err) => Ok(()),
                Err(err) => Err(Error::msg(format!("credential store: {err}"))),
            },
            Err(err) if store_missing(&err) => Ok(()),
            Err(err) => Err(Error::msg(err.to_string())),
        };
        if !cfg!(windows) {
            remove_fallback()?;
        }
        cleared
    }
}

// ---- Named secrets (API keys the user pastes in Settings) ------------------------------------
//
// Kept like the session: in the OS credential store under the same service, one entry per
// name, with the same 0600-file fallback where no store exists. The value is never logged,
// never returned to the app (the app only learns whether one is set) and never printed.

/// Where a named secret goes when there is no credential store.
fn secret_fallback_path(name: &str) -> Option<std::path::PathBuf> {
    crate::paths::AppPaths::resolve().ok().map(|paths| paths.home.join(format!("{name}.secret")))
}

fn write_private(path: &std::path::Path, value: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let partial = path.with_extension("secret.tmp");
    let _ = std::fs::remove_file(&partial);
    {
        use std::io::Write;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&partial)?;
        file.write_all(value.as_bytes())?;
        file.sync_all()?;
    }
    std::fs::rename(&partial, path)?;
    Ok(())
}

fn read_secret_fallback(name: &str) -> Result<Option<String>> {
    let Some(path) = secret_fallback_path(name) else { return Ok(None) };
    match std::fs::read_to_string(&path) {
        Ok(raw) => Ok(Some(raw.trim().to_string()).filter(|s| !s.is_empty())),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(Error::msg(format!("could not read {}: {err}", path.display()))),
    }
}

/// A named secret (an API key), or None when none is saved.
pub fn load_secret(name: &str) -> Result<Option<String>> {
    let entry = match keyring::Entry::new(SERVICE, name) {
        Ok(entry) => entry,
        Err(err) if store_missing(&err) => return read_secret_fallback(name),
        Err(err) => return Err(Error::msg(err.to_string())),
    };
    match entry.get_password() {
        Ok(raw) => Ok(Some(raw.trim().to_string()).filter(|s| !s.is_empty())),
        Err(keyring::Error::NoEntry) if cfg!(windows) => Ok(None),
        Err(keyring::Error::NoEntry) => read_secret_fallback(name),
        Err(err) if store_missing(&err) => read_secret_fallback(name),
        Err(err) => Err(Error::msg(format!("credential store: {err}"))),
    }
}

/// Save a named secret; an empty value removes it.
pub fn save_secret(name: &str, value: &str) -> Result<()> {
    let mut value = value.trim().to_string();
    if value.is_empty() {
        return clear_secret(name);
    }
    let stored = keyring::Entry::new(SERVICE, name).and_then(|entry| entry.set_password(&value));
    let result = match stored {
        Ok(()) => {
            if let Some(path) = secret_fallback_path(name) {
                let _ = std::fs::remove_file(path);
            }
            Ok(())
        }
        Err(err) if store_missing(&err) => match secret_fallback_path(name) {
            Some(path) => {
                tracing::warn!("no system credential store is available ({err}); the {name} key is kept in {} (readable only by you)", path.display());
                write_private(&path, &value)
            }
            None => Err(Error::msg("could not resolve the configuration directory")),
        },
        Err(err) => Err(Error::msg(format!("credential store: {err}"))),
    };
    value.zeroize();
    result
}

/// Remove a named secret from the store (and its fallback file).
pub fn clear_secret(name: &str) -> Result<()> {
    let cleared = match keyring::Entry::new(SERVICE, name) {
        Ok(entry) => match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(err) if store_missing(&err) => Ok(()),
            Err(err) => Err(Error::msg(format!("credential store: {err}"))),
        },
        Err(err) if store_missing(&err) => Ok(()),
        Err(err) => Err(Error::msg(err.to_string())),
    };
    if let Some(path) = secret_fallback_path(name) {
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(Error::msg(format!("could not remove {}: {err}", path.display()))),
        }
    }
    cleared
}

/// In-memory store for tests. Production builds use [`KeyringStore`].
pub struct MemoryStore {
    inner: Mutex<Option<StoredSession>>,
}

impl MemoryStore {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(None),
        }
    }
}

impl Default for MemoryStore {
    fn default() -> Self {
        Self::new()
    }
}

impl SecretStore for MemoryStore {
    fn load(&self) -> Result<Option<StoredSession>> {
        Ok(self.inner.lock().unwrap_or_else(|err| err.into_inner()).clone())
    }

    fn save(&self, session: &StoredSession) -> Result<()> {
        *self.inner.lock().unwrap_or_else(|err| err.into_inner()) = Some(session.clone());
        Ok(())
    }

    fn clear(&self) -> Result<()> {
        *self.inner.lock().unwrap_or_else(|err| err.into_inner()) = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_store_roundtrip_and_clear() {
        let store = MemoryStore::new();
        assert!(store.load().unwrap().is_none());
        store
            .save(&StoredSession {
                token: "t".into(),
                refresh_token: "r".into(),
                user_id: "u".into(),
                username: "noa".into(),
                email: "noa@example.com".into(),
                is_premium: false,
            })
            .unwrap();
        let loaded = store.load().unwrap().unwrap();
        assert_eq!(loaded.username, "noa");
        store.clear().unwrap();
        assert!(store.load().unwrap().is_none());
    }

    #[test]
    fn fallback_file_roundtrip_is_private() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cfg").join(FALLBACK_FILE);
        assert!(read_fallback_at(&path).unwrap().is_none());
        let session = StoredSession {
            token: "t".into(),
            refresh_token: "r".into(),
            user_id: "u".into(),
            username: "noa".into(),
            email: "noa@example.com".into(),
            is_premium: true,
        };
        write_fallback_at(&path, &session).unwrap();
        // A second save replaces the first.
        write_fallback_at(&path, &session).unwrap();
        assert_eq!(read_fallback_at(&path).unwrap().unwrap().username, "noa");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }
}
