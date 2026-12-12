//! Epic Online Services overlay: install the overlay package once, then make
//! it visible to a Wine/Proton prefix through `HKCU\\Software\\Epic Games\\EOS`.
//!
//! This mirrors what the Epic Games Launcher does under Proton. Vulkan layers
//! are not registered because they do not work in Wine.

use crate::api::EpicApi;
use crate::config::Config;
use crate::error::{Error, Result};
use crate::install::{self, InstallOptions};
use crate::models::Game;
use crate::util::{CancelToken, ProgressSink};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::{Path, PathBuf};

pub const OVERLAY_APP: &str = "98bc04bc842e4906993fd6d6644ffb8d";
pub const OVERLAY_NAMESPACE: &str = "302e5ede476149b1bc3e4fe6ae45e50e";
pub const OVERLAY_CATALOG_ITEM: &str = "cc15684f44d849e89e9bf4cec0508b68";
const OVERLAY_DLL: &str = "EOSOVH-Win64-Shipping.dll";

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OverlayStatus {
    pub installed: bool,
    pub install_path: Option<PathBuf>,
    pub enabled_prefix: Option<PathBuf>,
    pub overlay_path_in_prefix: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct OverlayInstall {
    install_path: PathBuf,
}

fn overlay_game() -> Game {
    Game {
        app_name: OVERLAY_APP.to_string(),
        app_title: "Epic Online Services Overlay".to_string(),
        metadata: json!({
            "namespace": OVERLAY_NAMESPACE,
            "id": OVERLAY_CATALOG_ITEM,
            "title": "Epic Online Services Overlay"
        }),
        ..Game::default()
    }
}

pub fn default_path(config: &Config) -> PathBuf {
    config.paths.tools().join("eos_overlay")
}

/// Reads the overlay location recorded by a previous install.
pub fn installed_path(config: &Config) -> Option<PathBuf> {
    let state = config.paths.tools().join("overlay_install.json");
    if let Ok(bytes) = std::fs::read(state) {
        if let Ok(install) = serde_json::from_slice::<OverlayInstall>(&bytes) {
            if is_overlay_dir(&install.install_path) {
                return Some(install.install_path);
            }
        }
    }
    let fallback = default_path(config);
    is_overlay_dir(&fallback).then_some(fallback)
}

pub fn is_overlay_dir(path: &Path) -> bool {
    path.join(OVERLAY_DLL).is_file()
}

/// Downloads the overlay with the normal installer. It is not recorded in the
/// installed-games registry, since it is a tool rather than a game.
pub async fn install(
    api: &EpicApi,
    destination: Option<PathBuf>,
    workers: usize,
    progress: ProgressSink,
    cancel: CancelToken,
) -> Result<PathBuf> {
    let path = destination.unwrap_or_else(|| default_path(api.config()));
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let install_root = path
        .parent()
        .ok_or_else(|| Error::InvalidData("the overlay path needs a parent folder".to_string()))?;
    let options = InstallOptions {
        base_path: install_root.to_path_buf(),
        folder: None,
        workers,
        force: true,
        verify_after: false,
    };
    install::install_game_at(
        api,
        &overlay_game(),
        path.clone(),
        install_root.to_path_buf(),
        &options,
        false,
        progress,
        cancel,
    )
    .await?;
    if !is_overlay_dir(&path) {
        return Err(Error::Download(
            "Epic finished the download but the overlay DLL is missing".to_string(),
        ));
    }
    let state = OverlayInstall {
        install_path: path.clone(),
    };
    let bytes = serde_json::to_vec_pretty(&state)?;
    std::fs::create_dir_all(api.config().paths.tools())?;
    crate::util::atomic_write(
        &api.config().paths.tools().join("overlay_install.json"),
        &bytes,
        0o600,
    )?;
    Ok(path)
}

/// Registers the overlay in a Wine prefix's `user.reg`.
pub fn enable(config: &Config, prefix: &Path) -> Result<PathBuf> {
    // Accept the shared install or a copy the Epic Launcher created in this
    // prefix; `status` already reports both.
    let overlay = installed_path(config)
        .or_else(|| overlay_in_prefix(prefix))
        .ok_or_else(|| {
            Error::NotInstalled(
                "the Epic overlay is not installed; run `epicdl overlay install`".to_string(),
            )
        })?;
    let registry = prefix.join("user.reg");
    if !registry.is_file() {
        return Err(Error::InvalidData(format!(
            "{} has no user.reg; start the game once to initialise the prefix",
            prefix.display()
        )));
    }
    let contents = std::fs::read_to_string(&registry)?;
    let wine_path = to_wine_path(&overlay);
    let updated = patch_registry(&contents, &wine_path);
    if updated != contents {
        crate::util::atomic_write(&registry, updated.as_bytes(), 0o600)?;
    }
    Ok(overlay)
}

/// Removes the overlay registration from a prefix.
pub fn disable(prefix: &Path) -> Result<()> {
    let registry = prefix.join("user.reg");
    if !registry.is_file() {
        return Ok(());
    }
    let contents = std::fs::read_to_string(&registry)?;
    let updated = remove_registry_entry(&contents);
    if updated != contents {
        crate::util::atomic_write(&registry, updated.as_bytes(), 0o600)?;
    }
    Ok(())
}

pub fn status(config: &Config, prefix: Option<&Path>) -> OverlayStatus {
    let mut path = installed_path(config);
    if let Some(prefix) = prefix {
        if path.is_none() {
            path = overlay_in_prefix(prefix);
        }
    }
    let mut status = OverlayStatus {
        installed: path.is_some(),
        install_path: path,
        ..OverlayStatus::default()
    };
    if let Some(prefix) = prefix {
        if let Some(value) = read_registry_entry(&prefix.join("user.reg")) {
            status.enabled_prefix = Some(prefix.to_path_buf());
            status.overlay_path_in_prefix = Some(value);
        }
    }
    status
}

/// Wine accepts `Z:` for the Unix root. Epic's launcher stores this in
/// `HKCU\\Software\\Epic Games\\EOS`.
fn to_wine_path(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    if text.starts_with('/') {
        format!("Z:{text}")
    } else {
        text
    }
}

const EOS_SECTION: &str = r"[Software\\Epic Games\\EOS]";

fn patch_registry(contents: &str, overlay_path: &str) -> String {
    let entry = format!("\"OverlayPath\"=\"{overlay_path}\"");
    let mut lines: Vec<String> = contents.lines().map(str::to_string).collect();
    if let Some(index) = lines
        .iter()
        .position(|line| line.contains("\"OverlayPath\""))
    {
        lines[index] = entry;
    } else if let Some(index) = lines
        .iter()
        .position(|line| line.to_lowercase().contains(r"epic games\\eos"))
    {
        lines.insert(index + 1, entry);
    } else {
        lines.push(EOS_SECTION.to_string());
        lines.push(entry);
    }
    let mut output = lines.join("\n");
    output.push('\n');
    output
}

fn remove_registry_entry(contents: &str) -> String {
    let filtered: Vec<&str> = contents
        .lines()
        .filter(|line| !line.contains("\"OverlayPath\""))
        .collect();
    let mut output = filtered.join("\n");
    if !output.is_empty() {
        output.push('\n');
    }
    output
}

fn read_registry_entry(registry: &Path) -> Option<String> {
    let contents = std::fs::read_to_string(registry).ok()?;
    for line in contents.lines() {
        if line.contains("\"OverlayPath\"") {
            let (_, value) = line.split_once('=')?;
            return Some(value.trim().trim_matches('"').to_string());
        }
    }
    None
}

/// Overlay paths the Epic Games Launcher creates inside a prefix. Checked so a
/// manually installed overlay is recognised.
pub fn overlay_in_prefix(prefix: &Path) -> Option<PathBuf> {
    let candidates = [
        prefix.join("drive_c/Program Files (x86)/Epic Games/Launcher/Portal/Extras/Overlay"),
        prefix.join("drive_c/Program Files/Epic Games/Launcher/Portal/Extras/Overlay"),
        prefix.join("drive_c/Program Files (x86)/Epic Games/Epic Online Services/managedArtifacts/98bc04bc842e4906993fd6d6644ffb8d"),
        prefix.join("drive_c/Program Files/Epic Games/Epic Online Services/managedArtifacts/98bc04bc842e4906993fd6d6644ffb8d"),
    ];
    candidates.into_iter().find(|path| is_overlay_dir(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_entries_are_added_and_replaced() {
        let base = r"[Software\\Wine\\Test] 1".to_string() + "\n\"Value\"=\"x\"\n";
        let with_overlay = patch_registry(&base, "Z:/home/user/overlay");
        assert!(with_overlay.contains(r"[Software\\Epic Games\\EOS]"));
        assert!(with_overlay.contains("\"OverlayPath\"=\"Z:/home/user/overlay\""));
        let replaced = patch_registry(&with_overlay, "Z:/new/location");
        assert!(replaced.contains("Z:/new/location"));
        assert_eq!(replaced.matches("\"OverlayPath\"").count(), 1);
        let removed = remove_registry_entry(&replaced);
        assert!(!removed.contains("OverlayPath"));
        assert!(removed.contains(r"[Software\\Wine\\Test]"));
    }

    #[test]
    fn overlay_paths_use_the_z_drive() {
        assert_eq!(
            to_wine_path(Path::new("/home/user/.local/share/eos")),
            "Z:/home/user/.local/share/eos"
        );
    }

    #[test]
    fn an_empty_overlay_folder_is_not_considered_installed() {
        let root = std::env::temp_dir().join(format!("epicdl-overlay-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        assert!(!is_overlay_dir(&root));
        std::fs::write(root.join(OVERLAY_DLL), b"dll").unwrap();
        assert!(is_overlay_dir(&root));
        let _ = std::fs::remove_dir_all(root);
    }
}
