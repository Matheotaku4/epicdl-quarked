use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;

/// One platform entry from Epic's launcher asset endpoint.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct GameAsset {
    pub app_name: String,
    pub asset_id: String,
    pub build_version: String,
    pub catalog_item_id: String,
    pub label_name: String,
    pub namespace: String,
    pub metadata: Value,
    pub sidecar_revn: u64,
}

/// A game (or DLC) with the catalog information Epic publishes.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Game {
    pub app_name: String,
    pub app_title: String,
    pub metadata: Value,
    pub asset_infos: BTreeMap<String, GameAsset>,
    pub base_urls: Vec<String>,
    /// Deployment id from the manifest sidecar, when the game publishes one.
    pub deployment_id: Option<String>,
}

impl Game {
    pub fn from_asset(asset: GameAsset, metadata: Value) -> Self {
        let app_name = asset.app_name.clone();
        let title = metadata
            .get("title")
            .and_then(Value::as_str)
            .filter(|title| !title.trim().is_empty())
            .unwrap_or(&app_name)
            .to_string();
        let mut asset_infos = BTreeMap::new();
        asset_infos.insert("Windows".to_string(), asset);
        Self {
            app_name,
            app_title: title,
            metadata,
            asset_infos,
            base_urls: Vec::new(),
            deployment_id: None,
        }
    }

    pub fn namespace(&self) -> Option<&str> {
        self.metadata.get("namespace").and_then(Value::as_str)
    }

    pub fn catalog_item_id(&self) -> Option<&str> {
        self.metadata.get("id").and_then(Value::as_str)
    }

    pub fn asset(&self, platform: &str) -> Option<&GameAsset> {
        self.asset_infos.get(platform)
    }

    pub fn version(&self, platform: &str) -> Option<&str> {
        self.asset(platform)
            .map(|asset| asset.build_version.as_str())
            .filter(|version| !version.is_empty())
    }

    pub fn is_dlc(&self) -> bool {
        self.metadata.get("mainGameItem").is_some()
    }

    pub fn is_mod(&self) -> bool {
        self.metadata
            .get("categories")
            .and_then(Value::as_array)
            .map(|categories| {
                categories
                    .iter()
                    .any(|category| category.get("path").and_then(Value::as_str) == Some("mods"))
            })
            .unwrap_or(false)
    }

    pub fn third_party_store(&self) -> Option<&str> {
        self.custom_attribute("ThirdPartyManagedApp")
            .or_else(|| self.custom_attribute("ThirdPartyManagedProvider"))
    }

    pub fn is_ubisoft_game(&self) -> bool {
        self.third_party_store()
            .map(|store| store.eq_ignore_ascii_case("ubisoftconnect"))
            .unwrap_or(false)
    }

    pub fn is_origin_game(&self) -> bool {
        self.third_party_store()
            .map(|store| {
                store.eq_ignore_ascii_case("origin") || store.eq_ignore_ascii_case("the ea app")
            })
            .unwrap_or(false)
    }

    /// Epic stores custom attributes as `{"Name": {"type": "...", "value": ...}}`.
    pub fn custom_attribute(&self, name: &str) -> Option<&str> {
        self.metadata
            .get("customAttributes")
            .and_then(|attributes| attributes.get(name))
            .and_then(|attribute| attribute.get("value"))
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
    }

    pub fn custom_bool(&self, name: &str) -> bool {
        let Some(attribute) = self
            .metadata
            .get("customAttributes")
            .and_then(|attributes| attributes.get(name))
            .and_then(|attribute| attribute.get("value"))
        else {
            return false;
        };
        match attribute {
            Value::Bool(value) => *value,
            Value::String(value) => {
                matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "true" | "1" | "yes"
                )
            }
            Value::Number(value) => value.as_u64().unwrap_or(0) != 0,
            _ => false,
        }
    }

    pub fn supports_cloud_saves(&self) -> bool {
        self.cloud_save_folder().is_some()
    }

    pub fn cloud_save_folder(&self) -> Option<&str> {
        self.custom_attribute("CloudSaveFolder")
    }

    pub fn cloud_include_list(&self) -> Vec<String> {
        self.custom_attribute("CloudIncludeList")
            .map(|value| {
                value
                    .split(',')
                    .map(str::trim)
                    .filter(|part| !part.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn cloud_exclude_list(&self) -> Vec<String> {
        self.custom_attribute("CloudExcludeList")
            .map(|value| {
                value
                    .split(',')
                    .map(str::trim)
                    .filter(|part| !part.is_empty())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn requires_ownership_token(&self) -> bool {
        self.custom_bool("RequiresOwnershipToken")
    }

    pub fn can_run_offline(&self) -> bool {
        self.custom_bool("CanRunOffline")
    }

    pub fn additional_command_line(&self) -> Option<&str> {
        self.custom_attribute("AdditionalCommandLine")
            .or_else(|| self.custom_attribute("AdditionalCommandline"))
    }

    pub fn folder_name(&self) -> String {
        self.custom_attribute("FolderName")
            .map(str::to_string)
            .unwrap_or_else(|| crate::util::sanitize_filename(&self.app_title, &self.app_name))
    }

    pub fn key_images(&self) -> &[Value] {
        self.metadata
            .get("keyImages")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Vertical store art, the format Quark uses for covers.
    pub fn cover_url(&self) -> Option<String> {
        const PREFERENCE: [&str; 8] = [
            "DieselGameBoxTall",
            "OfferImageTall",
            "DieselStoreFrontTall",
            "DieselGameBox",
            "Thumbnail",
            "OfferImageWide",
            "DieselStoreFrontWide",
            "featuredMedia",
        ];
        self.image_url(&PREFERENCE)
    }

    /// Wide art, used for the game page hero.
    pub fn hero_url(&self) -> Option<String> {
        const PREFERENCE: [&str; 4] = [
            "DieselStoreFrontWide",
            "OfferImageWide",
            "DieselGameBox",
            "Thumbnail",
        ];
        self.image_url(&PREFERENCE)
    }

    fn image_url(&self, preference: &[&str]) -> Option<String> {
        let images = self.key_images();
        for wanted in preference {
            let found = images
                .iter()
                .find(|image| image.get("type").and_then(Value::as_str) == Some(*wanted))
                .and_then(|image| image.get("url"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|url| url.starts_with("https://") || url.starts_with("http://"));
            if let Some(url) = found {
                return Some(url.to_string());
            }
        }
        images
            .iter()
            .filter_map(|image| image.get("url").and_then(Value::as_str))
            .map(str::trim)
            .find(|url| url.starts_with("https://") || url.starts_with("http://"))
            .map(str::to_string)
    }
}

/// An installation recorded by `epicdl`. The manifest is kept next to the
/// game so `verify` and `repair` work without the network.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct InstalledGame {
    pub app_name: String,
    pub title: String,
    pub install_path: PathBuf,
    /// Root chosen for the install. Recursive deletion is confined to it.
    pub install_root: PathBuf,
    pub version: String,
    pub platform: String,
    /// Executable relative to `install_path`.
    pub executable: String,
    pub install_size: u64,
    pub can_run_offline: bool,
    pub requires_ot: bool,
    pub save_path: Option<PathBuf>,
    pub manifest_path: PathBuf,
    pub base_urls: Vec<String>,
    pub launch_parameters: String,
    pub namespace: String,
    pub catalog_item_id: String,
    pub deployment_id: Option<String>,
    pub installed_at: i64,
    pub updated_at: i64,
}

impl Default for InstalledGame {
    fn default() -> Self {
        Self {
            app_name: String::new(),
            title: String::new(),
            install_path: PathBuf::new(),
            install_root: PathBuf::new(),
            version: String::new(),
            platform: "Windows".to_string(),
            executable: String::new(),
            install_size: 0,
            can_run_offline: false,
            requires_ot: false,
            save_path: None,
            manifest_path: PathBuf::new(),
            base_urls: Vec::new(),
            launch_parameters: String::new(),
            namespace: String::new(),
            catalog_item_id: String::new(),
            deployment_id: None,
            installed_at: 0,
            updated_at: 0,
        }
    }
}

impl InstalledGame {
    pub fn executable_path(&self) -> PathBuf {
        self.install_path.join(self.executable.replace('\\', "/"))
    }

    pub fn working_directory(&self) -> PathBuf {
        self.executable_path()
            .parent()
            .map(std::path::Path::to_path_buf)
            .unwrap_or_else(|| self.install_path.clone())
    }
}

/// Launch data for one game, shaped like Legendary's `launch --json` output.
/// `egl_parameters` are appended by the runner (Proton, umu, Wine).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LaunchParameters {
    pub game_parameters: Vec<String>,
    pub egl_parameters: Vec<String>,
    pub game_executable: String,
    pub game_directory: PathBuf,
    pub working_directory: PathBuf,
    pub account_id: String,
    pub display_name: String,
    pub namespace: String,
    pub offline: bool,
    pub requires_ot: bool,
    /// Extra arguments requested by the user, appended last.
    pub user_parameters: Vec<String>,
}

impl LaunchParameters {
    /// Arguments after the executable, in the order Epic expects.
    pub fn all_arguments(&self) -> Vec<String> {
        let mut arguments = self.game_parameters.clone();
        arguments.extend(self.egl_parameters.clone());
        arguments.extend(self.user_parameters.clone());
        arguments
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AchievementRow {
    pub key: String,
    pub name: String,
    pub description: String,
    pub unlocked: bool,
    pub progress: f32,
    pub rarity: Option<f32>,
    pub icon_url: Option<String>,
    pub unlock_date: Option<String>,
    pub xp: Option<u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AchievementInfo {
    pub total: u32,
    pub unlocked: u32,
    pub rows: Vec<AchievementRow>,
}

impl AchievementInfo {
    pub fn normalize(&mut self) {
        self.total = self.total.max(self.rows.len() as u32);
        let unlocked = self.rows.iter().filter(|row| row.unlocked).count() as u32;
        if self.unlocked == 0 {
            self.unlocked = unlocked;
        }
        self.unlocked = self.unlocked.min(self.total);
        for row in &mut self.rows {
            row.progress = row.progress.clamp(0.0, 1.0);
            if row.unlocked {
                row.progress = 1.0;
            }
        }
        self.rows.sort_by(|left, right| {
            right
                .unlocked
                .cmp(&left.unlocked)
                .then_with(|| left.name.to_lowercase().cmp(&right.name.to_lowercase()))
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn game_with_attributes(custom: Value) -> Game {
        Game {
            app_name: "App".into(),
            app_title: "Title".into(),
            metadata: json!({
                "namespace": "ns",
                "id": "cat",
                "customAttributes": custom
            }),
            ..Game::default()
        }
    }

    #[test]
    fn custom_attributes_keep_their_string_values() {
        let game = game_with_attributes(json!({
            "FolderName": {"value": "My Game"},
            "CloudSaveFolder": {"value": "{appdata}/Game/Saves"},
            "CloudIncludeList": {"value": "*.sav, *.dat"},
            "RequiresOwnershipToken": {"value": "true"}
        }));
        assert_eq!(game.folder_name(), "My Game");
        assert_eq!(game.cloud_save_folder(), Some("{appdata}/Game/Saves"));
        assert_eq!(game.cloud_include_list(), vec!["*.sav", "*.dat"]);
        assert!(game.requires_ownership_token());
    }

    #[test]
    fn cover_prefers_vertical_and_hero_prefers_wide() {
        let mut game = game_with_attributes(json!({}));
        game.metadata["keyImages"] = json!([
            {"type": "OfferImageWide", "url": "https://cdn/wide.jpg"},
            {"type": "DieselGameBoxTall", "url": "https://cdn/tall.jpg"}
        ]);
        assert_eq!(game.cover_url().as_deref(), Some("https://cdn/tall.jpg"));
        assert_eq!(game.hero_url().as_deref(), Some("https://cdn/wide.jpg"));
    }

    #[test]
    fn achievements_are_normalised() {
        let mut info = AchievementInfo {
            rows: vec![AchievementRow {
                name: "Second".into(),
                unlocked: true,
                progress: 0.2,
                ..AchievementRow::default()
            }],
            total: 1,
            unlocked: 0,
        };
        info.normalize();
        assert_eq!(info.unlocked, 1);
        assert_eq!(info.rows[0].progress, 1.0);
    }
}
