//! Quark integration surface.
//!
//! Quark's Epic provider used to spawn the Python Legendary CLI and parse its
//! CSV/JSON output. These types and helpers replace that adapter: Quark can
//! depend on the crate, keep one [`EpicProvider`] in its state, and receive
//! the same information directly.
//!
//! The serialized shapes match `quark/src/providers/model.rs` exactly
//! (`snake_case`, `state`/`reason` for capabilities), so Quark can deserialize
//! them into its own `ProviderGame` during the migration.

use crate::api::EpicApi;
use crate::config::Config;
use crate::error::Result;
use crate::install::{self, InstallOptions, InstallResult};
use crate::launch::{self, LaunchOptions};
use crate::models::{AchievementInfo, Game, InstalledGame, LaunchParameters};
use crate::saves::{self, SaveSyncOptions, SaveSyncReport, SaveTarget};
use crate::util::{now_ts, CancelToken, ProgressSink};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuarkProvider {
    Steam,
    Epic,
    Gog,
    Itch,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuarkGameKey {
    pub provider: QuarkProvider,
    pub product_id: String,
}

/// Matches Quark's capability enum, including its JSON representation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case", tag = "state", content = "reason")]
pub enum QuarkCapability {
    Supported,
    Unsupported(String),
    #[default]
    Unknown,
    RequiresSetup(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct QuarkCapabilities {
    pub achievements: QuarkCapability,
    pub cloud_saves: QuarkCapability,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum QuarkInstallState {
    #[default]
    Unknown,
    NotInstalled,
    Queued,
    Installing,
    Installed,
    Updating,
    Repairing,
    Failed,
}

/// Drop-in replacement for `quark::providers::model::ProviderGame`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct QuarkProviderGame {
    pub key: QuarkGameKey,
    pub title: String,
    pub owned: bool,
    pub install_path: Option<PathBuf>,
    pub install_root: Option<PathBuf>,
    pub custom_save_paths: Vec<PathBuf>,
    pub install_state: QuarkInstallState,
    pub cover_url: Option<String>,
    pub install_exe: Option<PathBuf>,
    pub quark_game_id: Option<String>,
    pub capabilities: QuarkCapabilities,
    pub last_synced: Option<i64>,
}

impl Default for QuarkProviderGame {
    fn default() -> Self {
        Self {
            key: QuarkGameKey {
                provider: QuarkProvider::Epic,
                product_id: String::new(),
            },
            title: String::new(),
            owned: false,
            install_path: None,
            install_root: None,
            custom_save_paths: Vec::new(),
            install_state: QuarkInstallState::Unknown,
            cover_url: None,
            install_exe: None,
            quark_game_id: None,
            capabilities: QuarkCapabilities::default(),
            last_synced: None,
        }
    }
}

impl QuarkProviderGame {
    pub fn epic(app_name: &str, title: &str) -> Self {
        Self {
            key: QuarkGameKey {
                provider: QuarkProvider::Epic,
                product_id: app_name.to_string(),
            },
            title: title.to_string(),
            owned: true,
            ..Self::default()
        }
    }

    /// JSON value ready for Quark's provider store or IPC layer.
    pub fn to_value(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct QuarkAchievementRow {
    pub key: String,
    pub id: String,
    pub name: String,
    pub description: String,
    pub unlocked: bool,
    pub progress: f32,
    pub session: bool,
    pub rarity: Option<f32>,
    pub icon_url: Option<String>,
    pub icon_path: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct QuarkAchievementInfo {
    pub total: u32,
    pub unlocked: u32,
    pub rows: Vec<QuarkAchievementRow>,
}

impl From<AchievementInfo> for QuarkAchievementInfo {
    fn from(info: AchievementInfo) -> Self {
        Self {
            total: info.total,
            unlocked: info.unlocked,
            rows: info
                .rows
                .into_iter()
                .map(|row| QuarkAchievementRow {
                    id: row.key.clone(),
                    key: row.key,
                    name: row.name,
                    description: row.description,
                    unlocked: row.unlocked,
                    progress: row.progress,
                    session: false,
                    rarity: row.rarity,
                    icon_url: row.icon_url,
                    icon_path: None,
                })
                .collect(),
        }
    }
}

/// One Epic provider for a Quark process. Holds the HTTP pool and session;
/// every operation is in-process, so no managed tool download is needed.
pub struct EpicProvider {
    api: EpicApi,
}

impl EpicProvider {
    pub async fn new(config: Config) -> Result<Self> {
        Ok(Self {
            api: EpicApi::new(config).await?,
        })
    }

    pub fn from_api(api: EpicApi) -> Self {
        Self { api }
    }

    pub fn api(&self) -> &EpicApi {
        &self.api
    }

    pub async fn sign_in_with_code(&self, code: &str) -> Result<()> {
        self.api.login_with_code(code).await?;
        Ok(())
    }

    /// Migrates the session Quark/Legendary already wrote, so users do not
    /// have to sign in again after the switch.
    pub async fn import_legendary_session(&self) -> Result<()> {
        self.api.import_legendary_session().await?;
        Ok(())
    }

    /// Owned Windows library, in Quark's provider shape.
    pub async fn sync_owned(&self, refresh_metadata: bool) -> Result<Vec<QuarkProviderGame>> {
        let games = self.api.library(refresh_metadata).await?;
        let installed = installed_map(self.api.config());
        Ok(games
            .iter()
            .map(|game| quark_game(game, installed.get(&game.app_name), None))
            .collect())
    }

    /// Installed games only. Used when Quark restores its library without a
    /// network round-trip.
    pub async fn sync_installed(&self) -> Result<Vec<QuarkProviderGame>> {
        let installed = install::list_installed(self.api.config())?;
        Ok(installed
            .iter()
            .map(|record| {
                let mut game = QuarkProviderGame::epic(&record.app_name, &record.title);
                game.install_state = QuarkInstallState::Installed;
                game.install_path = Some(record.install_path.clone());
                game.install_root = Some(record.install_root.clone());
                game.install_exe = Some(record.executable_path());
                game.last_synced = Some(now_ts());
                game
            })
            .collect())
    }

    pub async fn install(
        &self,
        app_name: &str,
        options: InstallOptions,
        progress: ProgressSink,
        cancel: CancelToken,
    ) -> Result<InstallResult> {
        install::install(&self.api, app_name, options, progress, cancel).await
    }

    /// Installed size from the current manifest, for Quark's disk-space
    /// check before a download.
    pub async fn install_size(&self, app_name: &str) -> Result<u64> {
        install::install_size(&self.api, app_name).await
    }

    pub async fn verify(&self, app_name: &str) -> Result<install::VerifyReport> {
        install::verify(self.api.config(), app_name)
    }

    pub async fn repair(
        &self,
        app_name: &str,
        progress: ProgressSink,
        cancel: CancelToken,
    ) -> Result<install::RepairResult> {
        install::repair(&self.api, app_name, progress, cancel).await
    }

    pub fn uninstall(&self, app_name: &str, keep_files: bool) -> Result<()> {
        install::uninstall(self.api.config(), app_name, keep_files)
    }

    pub fn list_installed(&self) -> Result<Vec<InstalledGame>> {
        install::list_installed(self.api.config())
    }

    pub async fn launch_parameters(
        &self,
        app_name: &str,
        offline: bool,
        extra_args: Vec<String>,
    ) -> Result<LaunchParameters> {
        launch::prepare(
            &self.api,
            app_name,
            LaunchOptions {
                offline,
                extra_args,
                user_override: None,
            },
        )
        .await
    }

    pub async fn achievements(&self, app_name: &str) -> Result<QuarkAchievementInfo> {
        Ok(crate::achievements::fetch(&self.api, app_name)
            .await?
            .into())
    }

    pub async fn playtime(&self, app_name: &str) -> Result<u64> {
        crate::playtime::fetch(&self.api, app_name).await
    }

    /// Resolved host save folder for the prefix Quark is about to use.
    pub async fn save_target(
        &self,
        app_name: &str,
        wine_prefix: Option<&std::path::Path>,
    ) -> Result<SaveTarget> {
        saves::target(&self.api, app_name, wine_prefix, None).await
    }

    pub async fn sync_saves(
        &self,
        options: SaveSyncOptions,
        progress: ProgressSink,
        cancel: CancelToken,
    ) -> Result<SaveSyncReport> {
        saves::sync(&self.api, options, progress, cancel).await
    }

    pub fn overlay_status(
        &self,
        prefix: Option<&std::path::Path>,
    ) -> crate::overlay::OverlayStatus {
        crate::overlay::status(self.api.config(), prefix)
    }

    pub async fn install_overlay(
        &self,
        path: Option<PathBuf>,
        progress: ProgressSink,
        cancel: CancelToken,
    ) -> Result<PathBuf> {
        crate::overlay::install(
            &self.api,
            path,
            self.api.config().settings.max_workers,
            progress,
            cancel,
        )
        .await
    }

    pub fn enable_overlay(&self, prefix: &std::path::Path) -> Result<PathBuf> {
        crate::overlay::enable(self.api.config(), prefix)
    }
}

fn installed_map(config: &Config) -> std::collections::HashMap<String, InstalledGame> {
    install::list_installed(config)
        .unwrap_or_default()
        .into_iter()
        .map(|game| (game.app_name.clone(), game))
        .collect()
}

fn quark_game(
    game: &Game,
    installed: Option<&InstalledGame>,
    quark_game_id: Option<String>,
) -> QuarkProviderGame {
    let mut output = QuarkProviderGame::epic(&game.app_name, &game.app_title);
    output.cover_url = game.cover_url();
    output.quark_game_id = quark_game_id;
    output.capabilities.achievements = QuarkCapability::Supported;
    output.capabilities.cloud_saves = if game.supports_cloud_saves() {
        QuarkCapability::Supported
    } else {
        QuarkCapability::Unsupported("Epic publishes no cloud-save folder".to_string())
    };
    if let Some(record) = installed {
        output.install_state = QuarkInstallState::Installed;
        output.install_path = Some(record.install_path.clone());
        output.install_root = Some(record.install_root.clone());
        output.install_exe = Some(record.executable_path());
        if let Some(save_path) = record.save_path.clone() {
            output.custom_save_paths = vec![save_path];
        }
    } else {
        output.install_state = QuarkInstallState::NotInstalled;
    }
    output.last_synced = Some(now_ts());
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::Path;

    #[test]
    fn capabilities_use_quarks_json_shape() {
        assert_eq!(
            serde_json::to_value(QuarkCapability::Supported).unwrap(),
            json!({"state": "supported"})
        );
        assert_eq!(
            serde_json::to_value(QuarkCapability::Unsupported("none".into())).unwrap(),
            json!({"state": "unsupported", "reason": "none"})
        );
        assert_eq!(
            serde_json::to_value(QuarkCapability::Unknown).unwrap(),
            json!({"state": "unknown"})
        );
    }

    #[test]
    fn a_library_game_maps_to_quark_fields() {
        let mut game = Game {
            app_name: "App".into(),
            app_title: "Title".into(),
            metadata: json!({
                "namespace": "ns", "id": "cat",
                "keyImages": [{"type": "DieselGameBoxTall", "url": "https://cdn/tall.jpg"}],
                "customAttributes": {"CloudSaveFolder": {"value": "{appdata}/Game"}}
            }),
            ..Game::default()
        };
        game.base_urls = vec!["https://cdn".into()];
        let record = InstalledGame {
            app_name: "App".into(),
            title: "Title".into(),
            install_path: PathBuf::from("/games/Title"),
            install_root: PathBuf::from("/games"),
            executable: "Bin/Game.exe".into(),
            ..InstalledGame::default()
        };
        let mapped = quark_game(&game, Some(&record), Some("quark-id".into()));
        assert_eq!(mapped.key.product_id, "App");
        assert_eq!(mapped.key.provider, QuarkProvider::Epic);
        assert_eq!(mapped.install_state, QuarkInstallState::Installed);
        assert_eq!(
            mapped.install_exe.as_deref(),
            Some(Path::new("/games/Title/Bin/Game.exe"))
        );
        assert_eq!(mapped.cover_url.as_deref(), Some("https://cdn/tall.jpg"));
        assert_eq!(mapped.capabilities.cloud_saves, QuarkCapability::Supported);
        assert_eq!(mapped.quark_game_id.as_deref(), Some("quark-id"));
    }

    #[test]
    fn a_missing_install_is_marked_not_installed() {
        let game = Game {
            app_name: "App".into(),
            app_title: "Title".into(),
            metadata: json!({"namespace": "ns", "id": "cat"}),
            ..Game::default()
        };
        let mapped = quark_game(&game, None, None);
        assert_eq!(mapped.install_state, QuarkInstallState::NotInstalled);
        assert!(mapped.install_path.is_none());
        assert!(matches!(
            mapped.capabilities.cloud_saves,
            QuarkCapability::Unsupported(_)
        ));
    }

    #[test]
    fn achievement_rows_match_quarks_model() {
        let info = AchievementInfo {
            total: 1,
            unlocked: 1,
            rows: vec![crate::models::AchievementRow {
                key: "A".into(),
                name: "Achievement".into(),
                unlocked: true,
                progress: 1.0,
                icon_url: Some("https://cdn/icon.png".into()),
                ..crate::models::AchievementRow::default()
            }],
        };
        let mapped: QuarkAchievementInfo = info.into();
        let value = serde_json::to_value(&mapped).unwrap();
        assert_eq!(value["rows"][0]["id"], "A");
        assert_eq!(value["rows"][0]["session"], false);
        assert_eq!(value["rows"][0]["icon_url"], "https://cdn/icon.png");
    }
}
