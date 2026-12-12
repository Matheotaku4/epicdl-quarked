use crate::config::{home_dir, Paths};
use crate::error::{Error, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// Public Epic launcher credentials. These are the same well-known client
/// credentials that Legendary and other open-source launchers use; they are
/// not a user secret. They can be overridden with `EPICDL_CLIENT_ID` and
/// `EPICDL_CLIENT_SECRET` if Epic rotates them.
pub const DEFAULT_CLIENT_ID: &str = "34a02cf8f4414e29b15921876da36f9a";
pub const DEFAULT_CLIENT_SECRET: &str = "daafbccc737745039dffe53d94fc76cf";

pub const OAUTH_HOST: &str = "account-public-service-prod03.ol.epicgames.com";

pub fn client_id() -> String {
    std::env::var("EPICDL_CLIENT_ID")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_CLIENT_ID.to_string())
}

pub fn client_secret() -> String {
    std::env::var("EPICDL_CLIENT_SECRET")
        .ok()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_CLIENT_SECRET.to_string())
}

pub const USER_AGENT: &str =
    "UELauncher/11.0.1-14907503+++Portal+Release-Live Windows/10.0.19041.1.256.64bit";
pub const LAUNCHER_USER_AGENT: &str = "EpicGamesLauncher/14.0.8-22004686+++Portal+Release-Live";

/// The saved Epic OAuth session. Access tokens are short lived; the refresh
/// token keeps Quark signed in across restarts.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    pub account_id: String,
    pub display_name: String,
    pub access_token: String,
    pub refresh_token: String,
    /// Unix timestamp in seconds.
    pub expires_at: i64,
    /// Unix timestamp in seconds. Zero when Epic did not publish it.
    pub refresh_expires_at: i64,
    pub scope: Option<String>,
}

impl Session {
    pub fn access_valid(&self, now: i64) -> bool {
        !self.access_token.is_empty() && (self.expires_at <= 0 || now < self.expires_at - 60)
    }

    pub fn refresh_valid(&self, now: i64) -> bool {
        !self.refresh_token.is_empty()
            && (self.refresh_expires_at <= 0 || now < self.refresh_expires_at - 60)
    }

    pub fn validate(&self) -> Result<()> {
        if self.account_id.trim().is_empty()
            || self.access_token.trim().is_empty()
            || self.refresh_token.trim().is_empty()
        {
            return Err(Error::InvalidData(
                "the Epic session is incomplete; sign in again".to_string(),
            ));
        }
        Ok(())
    }

    /// Turns Epic's token response into a session. Unknown fields are kept by
    /// the API layer for the raw login file, not here.
    pub fn from_token_response(value: &Value, now: i64) -> Result<Self> {
        let text = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let session = Self {
            account_id: text("account_id"),
            display_name: text("displayName"),
            access_token: text("access_token"),
            refresh_token: text("refresh_token"),
            expires_at: token_expiry(value, "expires_at", "expires_in", now),
            refresh_expires_at: token_expiry(
                value,
                "refresh_expires_at",
                "refresh_expires_in",
                now,
            ),
            scope: value
                .get("scope")
                .and_then(Value::as_str)
                .map(str::to_string),
        };
        session.validate()?;
        Ok(session)
    }
}

fn token_expiry(value: &Value, date_key: &str, seconds_key: &str, now: i64) -> i64 {
    if let Some(seconds) = value.get(seconds_key).and_then(Value::as_i64) {
        if seconds > 0 {
            return now + seconds;
        }
    }
    if let Some(date) = value.get(date_key).and_then(Value::as_str) {
        if let Ok(parsed) = DateTime::parse_from_rfc3339(date) {
            return parsed.with_timezone(&Utc).timestamp();
        }
    }
    0
}

/// Stores `session.json` with mode 0600. No token is ever written to logs.
#[derive(Debug, Clone)]
pub struct SessionStore {
    path: PathBuf,
}

impl SessionStore {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn for_paths(paths: &Paths) -> Self {
        Self::new(paths.session())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn exists(&self) -> bool {
        self.path.is_file()
    }

    pub fn load(&self) -> Result<Session> {
        if !self.path.is_file() {
            return Err(Error::NotSignedIn(
                "run `epicdl auth login` first".to_string(),
            ));
        }
        let bytes = std::fs::read(&self.path)?;
        let session: Session = serde_json::from_slice(&bytes)
            .map_err(|error| Error::InvalidData(format!("session.json: {error}")))?;
        session.validate()?;
        Ok(session)
    }

    pub fn save(&self, session: &Session) -> Result<()> {
        session.validate()?;
        let bytes = serde_json::to_vec_pretty(session)?;
        crate::util::atomic_write(&self.path, &bytes, 0o600)
    }

    pub fn clear(&self) -> Result<()> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    /// Reads the session Quark's current Legendary adapter (or Legendary
    /// itself) left on disk. This makes the switch to `epicdl` invisible: no
    /// second sign-in is needed.
    pub fn import_legendary(&self) -> Result<Session> {
        let mut candidates = Vec::new();
        if let Some(path) = std::env::var_os("EPICDL_LEGENDARY_SESSION")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
        {
            candidates.push(path);
        }
        candidates.push(home_dir().join(".config/quark/legendary/user.json"));
        if let Some(config) = std::env::var_os("LEGENDARY_CONFIG_PATH") {
            candidates.push(PathBuf::from(config).join("user.json"));
        }
        candidates.push(home_dir().join(".config/legendary/user.json"));

        for candidate in candidates {
            if !candidate.is_file() {
                continue;
            }
            let bytes = std::fs::read(&candidate)?;
            let value: Value = serde_json::from_slice(&bytes)?;
            let session = session_from_legendary_value(&value)?;
            self.save(&session)?;
            return Ok(session);
        }
        Err(Error::NotSignedIn(
            "no Legendary session found; sign in with `epicdl auth login`".to_string(),
        ))
    }
}

/// Legendary's `user.json` is the raw OAuth response. Quark writes the same
/// shape. Be tolerant about older field names.
pub fn session_from_legendary_value(value: &Value) -> Result<Session> {
    let now = crate::util::now_ts();
    let pick = |keys: &[&str]| -> String {
        keys.iter()
            .find_map(|key| value.get(*key).and_then(Value::as_str))
            .unwrap_or_default()
            .to_string()
    };
    let mut session = Session {
        account_id: pick(&["account_id", "accountId"]),
        display_name: pick(&["displayName", "display_name"]),
        access_token: pick(&["access_token", "accessToken"]),
        refresh_token: pick(&["refresh_token", "refreshToken"]),
        expires_at: 0,
        refresh_expires_at: 0,
        scope: value
            .get("scope")
            .and_then(Value::as_str)
            .map(str::to_string),
    };
    // Prefer the absolute expiry, then fall back to the relative lifetime.
    for (target, date_keys, seconds_keys) in [
        (
            &mut session.expires_at,
            ["expires_at", "expiresAt"].as_slice(),
            ["expires_in", "expiresIn"].as_slice(),
        ),
        (
            &mut session.refresh_expires_at,
            ["refresh_expires_at", "refreshExpiresAt"].as_slice(),
            ["refresh_expires_in", "refreshExpiresIn"].as_slice(),
        ),
    ] {
        for key in date_keys {
            if let Some(date) = value.get(*key).and_then(Value::as_str) {
                if let Ok(parsed) = DateTime::parse_from_rfc3339(date) {
                    *target = parsed.with_timezone(&Utc).timestamp();
                    break;
                }
            }
        }
        if *target == 0 {
            for key in seconds_keys {
                if let Some(seconds) = value.get(*key).and_then(Value::as_i64) {
                    if seconds > 0 {
                        *target = now + seconds;
                        break;
                    }
                }
            }
        }
    }
    session.validate()?;
    Ok(session)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_token_response_becomes_a_session() {
        let session = Session::from_token_response(
            &json!({
                "account_id": "abc",
                "displayName": "Player",
                "access_token": "access",
                "refresh_token": "refresh",
                "expires_in": 7200,
                "refresh_expires_in": 86400
            }),
            1_000,
        )
        .unwrap();
        assert_eq!(session.expires_at, 8_200);
        assert_eq!(session.refresh_expires_at, 87_400);
        assert!(session.access_valid(7_000));
        assert!(!session.access_valid(8_200));
    }

    #[test]
    fn legendary_sessions_are_imported() {
        let session = session_from_legendary_value(&json!({
            "account_id": "abc",
            "displayName": "Player",
            "access_token": "access",
            "refresh_token": "refresh",
            "expires_at": "2030-01-01T00:00:00.000Z"
        }))
        .unwrap();
        assert_eq!(session.account_id, "abc");
        assert!(session.expires_at > 1_800_000_000);
    }

    #[test]
    fn an_incomplete_session_is_rejected() {
        let error = session_from_legendary_value(&json!({"account_id": "abc"})).unwrap_err();
        assert!(matches!(error, Error::InvalidData(_)));
    }

    #[test]
    fn stored_sessions_are_private() {
        let root = std::env::temp_dir().join(format!("epicdl-session-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let store = SessionStore::new(root.join("session.json"));
        let session = Session {
            account_id: "abc".into(),
            display_name: "Player".into(),
            access_token: "access".into(),
            refresh_token: "refresh".into(),
            expires_at: crate::util::now_ts() + 3600,
            refresh_expires_at: crate::util::now_ts() + 86400,
            scope: None,
        };
        store.save(&session).unwrap();
        assert_eq!(store.load().unwrap().account_id, "abc");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(store.path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
        store.clear().unwrap();
        assert!(!store.exists());
        let _ = std::fs::remove_dir_all(root);
    }
}
