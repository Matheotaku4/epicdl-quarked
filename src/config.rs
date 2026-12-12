use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

pub fn home_dir() -> PathBuf {
    env_path("HOME").unwrap_or_else(|| PathBuf::from("/tmp"))
}

/// File locations used by the library. Every path can be moved with an
/// environment variable, which makes the crate easy to test and lets Quark
/// keep Epic data next to its own configuration.
#[derive(Debug, Clone)]
pub struct Paths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub cache_dir: PathBuf,
}

impl Paths {
    pub fn discover() -> Result<Self> {
        let config_root = env_path("XDG_CONFIG_HOME").unwrap_or_else(|| home_dir().join(".config"));
        let data_root =
            env_path("XDG_DATA_HOME").unwrap_or_else(|| home_dir().join(".local/share"));
        let cache_root = env_path("XDG_CACHE_HOME").unwrap_or_else(|| home_dir().join(".cache"));
        Self::at(
            env_path("EPICDL_CONFIG_DIR").unwrap_or_else(|| config_root.join("epicdl")),
            env_path("EPICDL_DATA_DIR").unwrap_or_else(|| data_root.join("epicdl")),
            env_path("EPICDL_CACHE_DIR").unwrap_or_else(|| cache_root.join("epicdl")),
        )
    }

    pub fn at(config_dir: PathBuf, data_dir: PathBuf, cache_dir: PathBuf) -> Result<Self> {
        let paths = Self {
            config_dir,
            data_dir,
            cache_dir,
        };
        std::fs::create_dir_all(&paths.config_dir)?;
        std::fs::create_dir_all(&paths.data_dir)?;
        std::fs::create_dir_all(&paths.cache_dir)?;
        Ok(paths)
    }

    pub fn session(&self) -> PathBuf {
        self.config_dir.join("session.json")
    }

    pub fn settings(&self) -> PathBuf {
        self.config_dir.join("config.json")
    }

    pub fn registry(&self) -> PathBuf {
        self.data_dir.join("installed.json")
    }

    pub fn metadata_dir(&self) -> PathBuf {
        self.data_dir.join("metadata")
    }

    pub fn manifest_cache(&self, app_name: &str) -> PathBuf {
        self.data_dir
            .join("manifests")
            .join(format!("{}.manifest", sanitize_app_name(app_name)))
    }

    pub fn save_backups(&self) -> PathBuf {
        self.data_dir.join("save-backups")
    }

    pub fn tools(&self) -> PathBuf {
        self.data_dir.join("tools")
    }

    pub fn ownership_tokens(&self) -> PathBuf {
        self.cache_dir.join("ovt")
    }
}

pub fn sanitize_app_name(app_name: &str) -> String {
    app_name
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.') {
                character
            } else {
                '_'
            }
        })
        .collect()
}

/// User settings. The defaults are usable without a configuration file.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub install_dir: PathBuf,
    pub max_workers: usize,
    pub locale: String,
    pub country: String,
    pub platform: String,
    pub label: String,
    pub disable_https: bool,
    pub preferred_cdn: Option<String>,
    /// Fetch the catalog metadata for every owned game during a sync. On a
    /// large library this costs one batched API call per 20 games.
    pub fetch_metadata: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            install_dir: home_dir().join("Games"),
            max_workers: 8,
            locale: "en-US".to_string(),
            country: "US".to_string(),
            platform: "Windows".to_string(),
            label: "Live".to_string(),
            disable_https: false,
            preferred_cdn: None,
            fetch_metadata: true,
        }
    }
}

impl Settings {
    pub fn load(paths: &Paths) -> Result<Self> {
        let path = paths.settings();
        if !path.is_file() {
            let settings = Self::default();
            settings.save(paths)?;
            return Ok(settings);
        }
        let bytes = std::fs::read(&path)?;
        let mut settings: Self = serde_json::from_slice(&bytes)
            .map_err(|error| Error::InvalidData(format!("config.json: {error}")))?;
        settings.max_workers = settings.max_workers.clamp(1, 32);
        if settings.locale.trim().is_empty() {
            settings.locale = "en-US".to_string();
        }
        if settings.label.trim().is_empty() {
            settings.label = "Live".to_string();
        }
        Ok(settings)
    }

    pub fn save(&self, paths: &Paths) -> Result<()> {
        let bytes = serde_json::to_vec_pretty(self)?;
        crate::util::atomic_write(&paths.settings(), &bytes, 0o600)
    }
}

/// Configuration + paths, passed to [`crate::EpicApi`].
#[derive(Debug, Clone)]
pub struct Config {
    pub paths: Paths,
    pub settings: Settings,
}

impl Config {
    pub fn discover() -> Result<Self> {
        let paths = Paths::discover()?;
        let settings = Settings::load(&paths)?;
        Ok(Self { paths, settings })
    }

    pub fn at(paths: Paths, settings: Settings) -> Self {
        Self { paths, settings }
    }

    pub fn install_root(&self) -> &Path {
        &self.settings.install_dir
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_config_file_is_created_with_defaults() {
        let root = std::env::temp_dir().join(format!("epicdl-config-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = Paths::at(root.join("config"), root.join("data"), root.join("cache")).unwrap();
        let settings = Settings::load(&paths).unwrap();
        assert_eq!(settings.max_workers, 8);
        assert!(paths.settings().is_file());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn app_names_cannot_escape_the_manifest_cache() {
        assert_eq!(sanitize_app_name("../../evil"), ".._.._evil");
        assert_eq!(sanitize_app_name("A/B C"), "A_B_C");
    }
}
