//! Windows game installation, updates, verification, repair and removal.
//!
//! Downloads are chunk-based: every unique chunk is fetched once and written
//! to all its file offsets. Chunk SHA-1 and size are checked before writing.
//! There is no Python subprocess and no shared-memory staging; a bounded
//! number of chunks is held in memory at a time.

use crate::api::{EpicApi, ManifestInfo};
use crate::config::Config;
use crate::error::{Error, Result};
use crate::manifest::{chunk, ChunkInfo, FileManifest, Manifest};
use crate::models::{Game, InstalledGame};
use crate::util::{
    atomic_write, no_progress, now_ts, safe_join, safe_relative, CancelToken, ProgressEvent,
    ProgressSink, SpeedMeter,
};
use futures::stream::{self, StreamExt};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Semaphore;

const MANIFEST_FILE: &str = ".epicdl/manifest.bin";
const INSTALL_FILE: &str = ".epicdl/install.json";
const MAX_CHUNK_TRIES: usize = 4;

#[derive(Debug, Clone)]
pub struct InstallOptions {
    pub base_path: PathBuf,
    pub folder: Option<String>,
    pub workers: usize,
    /// Reinstall even when the installed version matches Epic's build.
    pub force: bool,
    /// Hash every file after the download. Slower but catches disk errors.
    pub verify_after: bool,
}

impl InstallOptions {
    pub fn from_config(config: &Config) -> Self {
        Self {
            base_path: config.settings.install_dir.clone(),
            folder: None,
            workers: config.settings.max_workers,
            force: false,
            verify_after: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallResult {
    pub installed: InstalledGame,
    pub manifest_version: u32,
    pub files: usize,
    pub chunks: usize,
    pub downloaded_bytes: u64,
    pub updated: bool,
    pub already_current: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct VerifyReport {
    pub checked: usize,
    pub missing: Vec<String>,
    pub corrupted: Vec<String>,
    pub symlink_mismatch: Vec<String>,
}

impl VerifyReport {
    pub fn is_ok(&self) -> bool {
        self.missing.is_empty() && self.corrupted.is_empty() && self.symlink_mismatch.is_empty()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepairResult {
    pub installed: InstalledGame,
    pub before: VerifyReport,
    pub after: VerifyReport,
    pub downloaded_bytes: u64,
}

#[derive(Default, Serialize, Deserialize)]
struct Registry {
    #[serde(default)]
    format_version: u32,
    #[serde(default)]
    games: BTreeMap<String, InstalledGame>,
}

static REGISTRY_LOCK: Mutex<()> = Mutex::new(());

fn registry_lock() -> std::sync::MutexGuard<'static, ()> {
    REGISTRY_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn load_registry(config: &Config) -> Result<Registry> {
    let path = config.paths.registry();
    if !path.is_file() {
        return Ok(Registry::default());
    }
    let bytes = std::fs::read(&path)?;
    let registry: Registry = serde_json::from_slice(&bytes)
        .map_err(|error| Error::InvalidData(format!("installed.json: {error}")))?;
    Ok(registry)
}

fn save_registry(config: &Config, registry: &Registry) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(registry)?;
    atomic_write(&config.paths.registry(), &bytes, 0o600)
}

fn store_installed(config: &Config, installed: &InstalledGame) -> Result<()> {
    let _guard = registry_lock();
    let mut registry = load_registry(config)?;
    registry.format_version = 1;
    registry
        .games
        .insert(installed.app_name.clone(), installed.clone());
    save_registry(config, &registry)?;
    let local = installed.install_path.join(INSTALL_FILE);
    if let Ok(bytes) = serde_json::to_vec_pretty(installed) {
        let _ = atomic_write(&local, &bytes, 0o600);
    }
    Ok(())
}

fn remove_installed_record(config: &Config, app_name: &str) -> Result<()> {
    let _guard = registry_lock();
    let mut registry = load_registry(config)?;
    registry.games.remove(app_name);
    save_registry(config, &registry)
}

pub fn list_installed(config: &Config) -> Result<Vec<InstalledGame>> {
    let registry = load_registry(config)?;
    let mut games: Vec<InstalledGame> = registry
        .games
        .into_values()
        .filter(|game| game.install_path.is_dir())
        .collect();
    games.sort_by_key(|game| game.title.to_lowercase());
    Ok(games)
}

/// Finds a record by app name or by display title. The CLI accepts both, and
/// the registry is keyed by the real app name, so every command must use the
/// same lookup rule.
fn find_installed<'a>(registry: &'a Registry, query: &str) -> Option<&'a InstalledGame> {
    let query = query.trim();
    registry.games.get(query).or_else(|| {
        registry.games.values().find(|game| {
            game.title.eq_ignore_ascii_case(query) || game.app_name.eq_ignore_ascii_case(query)
        })
    })
}

pub fn get_installed(config: &Config, app_name: &str) -> Result<InstalledGame> {
    let registry = load_registry(config)?;
    let game = find_installed(&registry, app_name)
        .cloned()
        .ok_or_else(|| Error::NotInstalled(format!("{app_name} is not installed by epicdl")))?;
    if !game.install_path.is_dir() {
        return Err(Error::NotInstalled(format!(
            "{} was removed from disk",
            game.title
        )));
    }
    Ok(game)
}

/// Installs or updates a game. When the installed build already matches the
/// asset build, the game is left untouched.
pub async fn install(
    api: &EpicApi,
    app_name: &str,
    options: InstallOptions,
    progress: ProgressSink,
    cancel: CancelToken,
) -> Result<InstallResult> {
    let game = api.game(app_name).await?;
    if game.is_ubisoft_game() || game.is_origin_game() {
        return Err(Error::Unsupported(
            "this title is activated in another launcher and has no Epic download".to_string(),
        ));
    }
    let existing = load_registry(api.config())
        .ok()
        .and_then(|registry| find_installed(&registry, app_name).cloned())
        .filter(|installed| installed.install_path.is_dir());

    if !options.force {
        if let Some(installed) = &existing {
            let target_version = game.version(&api.config().settings.platform);
            if target_version == Some(installed.version.as_str()) {
                return Ok(InstallResult {
                    installed: installed.clone(),
                    manifest_version: 0,
                    files: 0,
                    chunks: 0,
                    downloaded_bytes: 0,
                    updated: false,
                    already_current: true,
                });
            }
        }
    }

    let requested_base = std::path::absolute(&options.base_path)?;
    // An explicit --base-path wins; otherwise an update reuses the root that
    // the game was originally installed under.
    let default_base = std::path::absolute(&api.config().settings.install_dir).ok();
    let base_path = match &existing {
        Some(previous)
            if options.folder.is_none()
                && !previous.install_root.as_os_str().is_empty()
                && Some(&requested_base) == default_base.as_ref() =>
        {
            previous.install_root.clone()
        }
        _ => requested_base,
    };
    std::fs::create_dir_all(&base_path)?;
    let install_root = std::fs::canonicalize(&base_path)?;
    // Keep the folder chosen for an existing install, even when it does not
    // match the catalog's default name.
    let target = match (&existing, &options.folder) {
        (Some(previous), None) => std::fs::canonicalize(&previous.install_path)
            .unwrap_or_else(|_| previous.install_path.clone()),
        (_, Some(folder)) => install_root.join(safe_relative(folder)?),
        (_, None) => install_root.join(game.folder_name()),
    };
    install_game_at(
        api,
        &game,
        target,
        install_root,
        &options,
        true,
        progress,
        cancel,
    )
    .await
}

/// Lower-level entry point used by the EOS overlay installer: the caller
/// chooses the exact destination and whether the install is recorded.
#[allow(clippy::too_many_arguments)]
pub async fn install_game_at(
    api: &EpicApi,
    game: &Game,
    target: PathBuf,
    install_root: PathBuf,
    options: &InstallOptions,
    record: bool,
    progress: ProgressSink,
    cancel: CancelToken,
) -> Result<InstallResult> {
    if !install_root.is_absolute() || !target.is_absolute() {
        return Err(Error::InvalidData(
            "install paths must be absolute".to_string(),
        ));
    }
    if !target.starts_with(&install_root) {
        return Err(Error::UnsafePath(target));
    }
    std::fs::create_dir_all(&install_root)?;
    std::fs::create_dir_all(&target)?;
    let install_root = std::fs::canonicalize(&install_root)?;
    let target = std::fs::canonicalize(&target)?;
    if !target.starts_with(&install_root) {
        return Err(Error::UnsafePath(target));
    }
    cancel.check()?;
    emit(
        &progress,
        "preparing",
        0,
        0,
        0,
        0,
        None,
        Some(format!("Preparing {}", game.app_title)),
    );

    let info = api.manifest_info(game).await?;
    if info.preloaded {
        return Err(Error::Unsupported(
            "Epic only published a preloaded build for this game".to_string(),
        ));
    }
    let manifest_bytes = api.manifest_bytes(&info).await?;
    let mut manifest = Manifest::parse(&manifest_bytes)?;
    if manifest.is_encrypted() {
        manifest.decrypt(&info.secrets)?;
    }
    if manifest.meta.is_file_data {
        return Err(Error::Unsupported(
            "this game uses the legacy file-list manifest format".to_string(),
        ));
    }

    let deployment_id = info
        .sidecar
        .as_ref()
        .and_then(|sidecar| sidecar.get("config").and_then(serde_json::Value::as_str))
        .and_then(|config| serde_json::from_str::<serde_json::Value>(config).ok())
        .and_then(|config| {
            config
                .get("deploymentId")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        });

    // Load the previous record before writing anything: the new manifest is
    // stored only after the download succeeds, and the old manifest is needed
    // to remove files that the new build dropped.
    let previous_installed = record
        .then(|| load_registry(api.config()).ok())
        .flatten()
        .and_then(|registry| registry.games.get(&game.app_name).cloned());
    let previous_manifest = previous_installed
        .as_ref()
        .and_then(|installed| Manifest::from_file(&installed.manifest_path).ok());

    let (work, files) = plan_download(&manifest, &target, None)?;
    prepare_files(&target, &files)?;
    let downloaded_bytes = download_chunks(
        api,
        &manifest,
        &info,
        &target,
        work,
        options.workers,
        &progress,
        &cancel,
    )
    .await?;

    if let Some(previous) = &previous_manifest {
        remove_stale_files(&target, previous, &manifest);
    }
    apply_permissions(&target, &manifest)?;

    if options.verify_after {
        emit(&progress, "verifying", 0, 0, 0, 0, None, None);
        let report = verify_manifest_files(&manifest, &target)?;
        if !report.is_ok() {
            return Err(Error::Download(format!(
                "download finished but {} file(s) failed verification",
                report.missing.len() + report.corrupted.len()
            )));
        }
    }

    // Store an unencrypted copy: encrypted manifests have no file names until
    // decryption, and verify/repair must work without the launcher secrets.
    let stored_manifest = manifest.to_bytes()?;
    std::fs::create_dir_all(target.join(".epicdl"))?;
    atomic_write(&target.join(MANIFEST_FILE), &stored_manifest, 0o644)?;

    let now = now_ts();
    let executable = choose_executable(&manifest)?;
    let installed = InstalledGame {
        app_name: game.app_name.clone(),
        title: game.app_title.clone(),
        install_path: target.clone(),
        install_root: install_root.clone(),
        version: game
            .version(&api.config().settings.platform)
            .unwrap_or(&manifest.meta.build_version)
            .to_string(),
        platform: api.config().settings.platform.clone(),
        executable,
        install_size: manifest.total_file_size(),
        can_run_offline: game.can_run_offline(),
        requires_ot: game.requires_ownership_token(),
        save_path: None,
        manifest_path: target.join(MANIFEST_FILE),
        base_urls: info.base_urls.clone(),
        launch_parameters: manifest.meta.launch_command.clone(),
        namespace: game.namespace().unwrap_or_default().to_string(),
        catalog_item_id: game.catalog_item_id().unwrap_or_default().to_string(),
        installed_at: now,
        updated_at: now,
        deployment_id,
    };
    let installed = if let Some(previous) = previous_installed.as_ref() {
        InstalledGame {
            installed_at: previous.installed_at,
            updated_at: now,
            ..installed
        }
    } else {
        installed
    };

    if record {
        store_installed(api.config(), &installed)?;
    }
    emit(
        &progress,
        "finishing",
        manifest.files.len() as u64,
        manifest.files.len() as u64,
        downloaded_bytes,
        downloaded_bytes,
        None,
        Some(format!("{} is ready", installed.title)),
    );
    Ok(InstallResult {
        manifest_version: manifest.version,
        files: manifest.files.len(),
        chunks: manifest.chunks.len(),
        downloaded_bytes,
        updated: previous_installed.is_some(),
        already_current: false,
        installed,
    })
}

/// Estimates the installed size from the current manifest. This downloads the
/// manifest (a few megabytes), not the game. Quark uses it for its disk-space
/// check before starting a download.
pub async fn install_size(api: &EpicApi, app_name: &str) -> Result<u64> {
    let game = api.game(app_name).await?;
    let info = api.manifest_info(&game).await?;
    let bytes = api.manifest_bytes(&info).await?;
    let mut manifest = Manifest::parse(&bytes)?;
    if manifest.is_encrypted() {
        manifest.decrypt(&info.secrets)?;
    }
    Ok(manifest.total_file_size())
}

/// Hashes every installed file and reports missing, modified and wrong
/// symlinks. Read-only; no network is used.
pub fn verify(config: &Config, app_name: &str) -> Result<VerifyReport> {
    let installed = get_installed(config, app_name)?;
    let manifest = Manifest::from_file(&installed.manifest_path)?;
    verify_manifest_files(&manifest, &installed.install_path)
}

pub fn verify_manifest_files(manifest: &Manifest, root: &Path) -> Result<VerifyReport> {
    let mut report = VerifyReport::default();
    for file in &manifest.files {
        let path = match safe_join(root, &file.filename) {
            Ok(path) => path,
            Err(_) => {
                report.corrupted.push(file.filename.clone());
                continue;
            }
        };
        report.checked += 1;
        if file.is_symlink() {
            match std::fs::read_link(&path) {
                Ok(target) => {
                    let expected = file.symlink_target.replace('\\', "/");
                    if target.to_string_lossy().replace('\\', "/") != expected {
                        report.symlink_mismatch.push(file.filename.clone());
                    }
                }
                Err(_) => report.missing.push(file.filename.clone()),
            }
            continue;
        }
        if !path.is_file() {
            report.missing.push(file.filename.clone());
            continue;
        }
        match sha1_file(&path) {
            Ok(hash) if hash == file.hash => {}
            Ok(_) => report.corrupted.push(file.filename.clone()),
            Err(_) => report.missing.push(file.filename.clone()),
        }
    }
    Ok(report)
}

/// Re-downloads only the chunks used by broken files. The stored manifest is
/// authoritative; CDN roots and secrets come from the current API response.
pub async fn repair(
    api: &EpicApi,
    app_name: &str,
    progress: ProgressSink,
    cancel: CancelToken,
) -> Result<RepairResult> {
    let installed = get_installed(api.config(), app_name)?;
    let manifest = Manifest::from_file(&installed.manifest_path)?;
    let before = verify_manifest_files(&manifest, &installed.install_path)?;
    if before.is_ok() {
        return Ok(RepairResult {
            installed,
            before: before.clone(),
            after: before,
            downloaded_bytes: 0,
        });
    }
    let selected: HashSet<String> = before
        .missing
        .iter()
        .chain(before.corrupted.iter())
        .chain(before.symlink_mismatch.iter())
        .cloned()
        .collect();
    let game = api.game(app_name).await?;
    let info = api.manifest_info(&game).await?;
    let (work, files) = plan_download(&manifest, &installed.install_path, Some(&selected))?;
    prepare_files(&installed.install_path, &files)?;
    let downloaded_bytes = download_chunks(
        api,
        &manifest,
        &info,
        &installed.install_path,
        work,
        api.config().settings.max_workers,
        &progress,
        &cancel,
    )
    .await?;
    apply_permissions(&installed.install_path, &manifest)?;
    let after = verify_manifest_files(&manifest, &installed.install_path)?;
    Ok(RepairResult {
        installed,
        before,
        after,
        downloaded_bytes,
    })
}

/// Removes the game files and the registry entry. Recursive deletion is
/// confined to the root recorded at install time.
pub fn uninstall(config: &Config, app_name: &str, keep_files: bool) -> Result<()> {
    let installed = get_installed(config, app_name)?;
    if keep_files {
        return remove_installed_record(config, app_name);
    }
    let path = std::fs::canonicalize(&installed.install_path)?;
    let root = if installed.install_root.as_os_str().is_empty() {
        config.settings.install_dir.clone()
    } else {
        installed.install_root.clone()
    };
    let root = std::fs::canonicalize(&root).unwrap_or(root);
    let home = std::fs::canonicalize(crate::config::home_dir())
        .unwrap_or_else(|_| crate::config::home_dir());
    if path == root
        || !path.starts_with(&root)
        || path == home
        || home.starts_with(&path)
        || path.parent().is_none()
    {
        return Err(Error::UnsafePath(path));
    }
    std::fs::remove_dir_all(&path)?;
    remove_installed_record(config, app_name)
}

pub fn install_manifest_path(installed: &InstalledGame) -> &Path {
    &installed.manifest_path
}

fn sha1_file(path: &Path) -> std::io::Result<[u8; 20]> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha1::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher.finalize().into())
}

fn choose_executable(manifest: &Manifest) -> Result<String> {
    let candidate = if !manifest.meta.launch_exe.trim().is_empty() {
        manifest.meta.launch_exe.clone()
    } else {
        manifest
            .files
            .iter()
            .find(|file| file.executable())
            .map(|file| file.filename.clone())
            .unwrap_or_default()
    };
    let trimmed = candidate.trim_start_matches(['/', '\\']);
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    Ok(safe_relative(trimmed)?.to_string_lossy().replace('\\', "/"))
}

#[derive(Debug, Clone)]
struct WritePart {
    path: PathBuf,
    file_offset: u64,
    chunk_offset: u32,
    size: u32,
}

#[derive(Debug, Clone)]
struct ChunkWork {
    info: ChunkInfo,
    parts: Vec<WritePart>,
}

fn plan_download(
    manifest: &Manifest,
    target: &Path,
    selected: Option<&HashSet<String>>,
) -> Result<(Vec<ChunkWork>, Vec<FileManifest>)> {
    let chunk_version = manifest.meta.feature_level;
    let chunks = manifest.chunk_index();
    let mut work: HashMap<[u8; 16], ChunkWork> = HashMap::new();
    let mut files = Vec::new();
    for file in &manifest.files {
        if let Some(selected) = selected {
            if !selected.contains(&file.filename) {
                continue;
            }
        }
        let path = safe_join(target, &file.filename)?;
        files.push(file.clone());
        for part in &file.chunk_parts {
            let info = chunks.get(&part.guid).ok_or_else(|| {
                Error::Manifest(format!(
                    "file {} references an unknown chunk",
                    file.filename
                ))
            })?;
            work.entry(part.guid)
                .or_insert_with(|| ChunkWork {
                    info: (*info).clone(),
                    parts: Vec::new(),
                })
                .parts
                .push(WritePart {
                    path: path.clone(),
                    file_offset: part.file_offset,
                    chunk_offset: part.offset,
                    size: part.size,
                });
        }
    }
    let mut work: Vec<ChunkWork> = work.into_values().collect();
    work.sort_by_key(|chunk| chunk.info.path(chunk_version));
    Ok((work, files))
}

fn prepare_files(target: &Path, files: &[FileManifest]) -> Result<()> {
    for file in files {
        let path = safe_join(target, &file.filename)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if file.is_symlink() {
            let link_target = safe_relative(&file.symlink_target)?;
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
            std::os::unix::fs::symlink(link_target, &path)?;
        } else if file.chunk_parts.is_empty() {
            std::fs::File::create(&path)?;
        } else {
            // A previous install may have marked files read-only.
            if path.exists() {
                let _ = std::fs::set_permissions(
                    &path,
                    std::os::unix::fs::PermissionsExt::from_mode(0o644),
                );
            }
            let handle = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&path)?;
            handle.set_len(file.file_size)?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn download_chunks(
    api: &EpicApi,
    manifest: &Manifest,
    info: &ManifestInfo,
    target: &Path,
    work: Vec<ChunkWork>,
    workers: usize,
    progress: &ProgressSink,
    cancel: &CancelToken,
) -> Result<u64> {
    let total = work.len() as u64;
    let total_bytes: u64 = work.iter().map(|chunk| chunk.info.file_size).sum();
    let done = Arc::new(AtomicU64::new(0));
    let downloaded = Arc::new(AtomicU64::new(0));
    let meter = Arc::new(Mutex::new(SpeedMeter::new()));
    let base_urls = Arc::new(info.base_urls.clone());
    let secrets = Arc::new(info.secrets.clone());
    let version = manifest.meta.feature_level;
    let allow_http = api.config().settings.disable_https;
    let semaphore = Arc::new(Semaphore::new(workers.max(1)));
    let target = target.to_path_buf();

    if total > 0 {
        emit(
            progress,
            "downloading",
            0,
            total,
            0,
            total_bytes,
            None,
            None,
        );
    }

    let tasks = work.into_iter().map(|chunk| {
        let base_urls = base_urls.clone();
        let secrets = secrets.clone();
        let semaphore = semaphore.clone();
        let done = done.clone();
        let downloaded = downloaded.clone();
        let meter = meter.clone();
        let progress = progress.clone();
        let cancel = cancel.clone();
        let target = target.clone();
        async move {
            let _permit = semaphore.acquire().await.map_err(|_| Error::Cancelled)?;
            cancel.check()?;
            let path = chunk.info.path(version);
            let mut last_error = None;
            let mut payload = None;
            for base in base_urls.iter() {
                let mut url = format!("{}/{}", base.trim_end_matches('/'), path);
                if allow_http {
                    url = url.replacen("https://", "http://", 1);
                }
                for attempt in 0..MAX_CHUNK_TRIES {
                    cancel.check()?;
                    match api.download_bytes_plain(&url, 300).await {
                        Ok(bytes) => match chunk::decode_chunk(&bytes, &secrets) {
                            Ok(decoded) => {
                                payload = Some((decoded, bytes.len() as u64));
                                break;
                            }
                            Err(error) => last_error = Some(error),
                        },
                        Err(error) => last_error = Some(error),
                    }
                    if attempt + 1 < MAX_CHUNK_TRIES {
                        tokio::time::sleep(Duration::from_millis(300 * (1 << attempt))).await;
                    }
                }
                if payload.is_some() {
                    break;
                }
            }
            let (data, compressed_len) = payload.ok_or_else(|| {
                Error::Download(format!(
                    "chunk {path} failed: {}",
                    last_error
                        .map(|error| error.to_string())
                        .unwrap_or_else(|| "no CDN answered".to_string())
                ))
            })?;
            let parts = chunk.parts.clone();
            let target = target.clone();
            tokio::task::spawn_blocking(move || -> Result<()> {
                use std::os::unix::fs::FileExt;
                for part in parts {
                    let end = part
                        .chunk_offset
                        .checked_add(part.size)
                        .ok_or_else(|| Error::Manifest("chunk part overflow".to_string()))?
                        as usize;
                    let slice = data.get(part.chunk_offset as usize..end).ok_or_else(|| {
                        Error::Manifest("chunk part is outside the chunk".to_string())
                    })?;
                    let path = if part.path.starts_with(&target) {
                        part.path.clone()
                    } else {
                        return Err(Error::UnsafePath(part.path.clone()));
                    };
                    let file = std::fs::OpenOptions::new().write(true).open(&path)?;
                    file.write_all_at(slice, part.file_offset)?;
                }
                Ok(())
            })
            .await
            .map_err(|error| Error::InvalidData(format!("write task failed: {error}")))??;

            let completed = done.fetch_add(1, Ordering::SeqCst) + 1;
            let bytes = downloaded.fetch_add(compressed_len, Ordering::SeqCst) + compressed_len;
            let speed = meter
                .lock()
                .map(|mut meter| meter.add(compressed_len))
                .unwrap_or(0);
            progress(ProgressEvent {
                stage: "downloading".to_string(),
                current: completed,
                total,
                downloaded_bytes: bytes,
                total_bytes,
                bytes_per_second: speed,
                file: Some(path),
                message: None,
            });
            Ok::<u64, Error>(compressed_len)
        }
    });

    let mut stream = stream::iter(tasks).buffer_unordered(workers.max(1));
    let mut total_downloaded = 0u64;
    while let Some(result) = stream.next().await {
        total_downloaded += result?;
    }
    Ok(total_downloaded)
}

#[allow(clippy::too_many_arguments)]
fn emit(
    progress: &ProgressSink,
    stage: &str,
    current: u64,
    total: u64,
    downloaded_bytes: u64,
    total_bytes: u64,
    file: Option<String>,
    message: Option<String>,
) {
    progress(ProgressEvent {
        stage: stage.to_string(),
        current,
        total,
        downloaded_bytes,
        total_bytes,
        bytes_per_second: 0,
        file,
        message,
    });
}

fn apply_permissions(root: &Path, manifest: &Manifest) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    for file in &manifest.files {
        if file.is_symlink() {
            continue;
        }
        let path = safe_join(root, &file.filename)?;
        if !path.is_file() {
            continue;
        }
        let mode = if file.read_only() {
            0o444
        } else if file.executable() {
            0o755
        } else {
            0o644
        };
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode));
    }
    if !manifest.meta.launch_exe.trim().is_empty() {
        if let Ok(relative) = safe_relative(&manifest.meta.launch_exe) {
            let path = root.join(relative);
            if path.is_file() {
                let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755));
            }
        }
    }
    Ok(())
}

fn remove_stale_files(root: &Path, previous: &Manifest, next: &Manifest) {
    let keep: HashSet<&str> = next
        .files
        .iter()
        .map(|file| file.filename.as_str())
        .collect();
    let mut parents = HashSet::new();
    for file in &previous.files {
        if keep.contains(file.filename.as_str()) {
            continue;
        }
        if let Ok(path) = safe_join(root, &file.filename) {
            let _ = std::fs::remove_file(&path);
            if let Some(parent) = path.parent() {
                parents.insert(parent.to_path_buf());
            }
        }
    }
    for parent in parents {
        let mut current = Some(parent);
        while let Some(directory) = current {
            if directory == root || !directory.starts_with(root) {
                break;
            }
            match std::fs::remove_dir(&directory) {
                Ok(()) => current = directory.parent().map(Path::to_path_buf),
                Err(_) => break,
            }
        }
    }
}

/// Convenience wrapper for callers that do not care about progress.
pub async fn install_quiet(
    api: &EpicApi,
    app_name: &str,
    options: InstallOptions,
) -> Result<InstallResult> {
    install(api, app_name, options, no_progress(), CancelToken::new()).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{save_manifest, ChunkInfo, ChunkPart};
    use serde_json::json;

    fn synthetic_manifest(content: &[u8]) -> Manifest {
        let encoded = chunk::encode_chunk(content, [3u8; 16]).unwrap();
        let mut manifest = save_manifest("App", "1.0", None);
        manifest.chunks.push(ChunkInfo {
            guid: encoded.guid,
            hash: encoded.hash,
            sha_hash: encoded.sha_hash,
            window_size: encoded.window_size,
            file_size: encoded.bytes.len() as u64,
            ..ChunkInfo::default()
        });
        manifest.files.push(FileManifest {
            filename: "game/data.sav".to_string(),
            hash: crate::util::sha1_digest(content),
            chunk_parts: vec![ChunkPart {
                guid: encoded.guid,
                offset: 0,
                size: content.len() as u32,
                file_offset: 0,
            }],
            file_size: content.len() as u64,
            flags: 0x4,
            ..FileManifest::default()
        });
        manifest
    }

    #[test]
    fn verification_detects_missing_and_modified_files() {
        let root = std::env::temp_dir().join(format!("epicdl-verify-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("game")).unwrap();
        std::fs::write(root.join("game/data.sav"), b"wrong").unwrap();
        let manifest = synthetic_manifest(b"correct");
        let report = verify_manifest_files(&manifest, &root).unwrap();
        assert_eq!(report.corrupted, vec!["game/data.sav"]);
        std::fs::write(root.join("game/data.sav"), b"correct").unwrap();
        assert!(verify_manifest_files(&manifest, &root).unwrap().is_ok());
        std::fs::remove_file(root.join("game/data.sav")).unwrap();
        assert_eq!(
            verify_manifest_files(&manifest, &root).unwrap().missing,
            vec!["game/data.sav"]
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn manifests_with_traversal_are_refused_while_planning() {
        let root = std::env::temp_dir();
        let mut manifest = save_manifest("App", "1.0", None);
        manifest.files.push(FileManifest {
            filename: "../escape".to_string(),
            ..FileManifest::default()
        });
        assert!(plan_download(&manifest, &root, None).is_err());
    }

    #[test]
    fn stale_files_are_removed_after_an_update() {
        let root = std::env::temp_dir().join(format!("epicdl-stale-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("old")).unwrap();
        std::fs::write(root.join("old/keep.txt"), b"keep").unwrap();
        std::fs::write(root.join("old/drop.txt"), b"drop").unwrap();
        let mut previous = save_manifest("App", "1", None);
        previous.files = vec![
            FileManifest {
                filename: "old/keep.txt".to_string(),
                ..FileManifest::default()
            },
            FileManifest {
                filename: "old/drop.txt".to_string(),
                ..FileManifest::default()
            },
        ];
        let mut next = save_manifest("App", "2", None);
        next.files = vec![FileManifest {
            filename: "old/keep.txt".to_string(),
            ..FileManifest::default()
        }];
        remove_stale_files(&root, &previous, &next);
        assert!(root.join("old/keep.txt").is_file());
        assert!(!root.join("old/drop.txt").exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn installed_games_can_be_found_by_display_title() {
        let root = std::env::temp_dir().join(format!("epicdl-title-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths =
            crate::config::Paths::at(root.join("config"), root.join("data"), root.join("cache"))
                .unwrap();
        let config = crate::config::Config::at(
            paths,
            crate::config::Settings {
                install_dir: root.join("games"),
                ..crate::config::Settings::default()
            },
        );
        let install_path = root.join("games/World of Goo");
        std::fs::create_dir_all(&install_path).unwrap();
        let installed = InstalledGame {
            app_name: "AppAccount".to_string(),
            title: "World of Goo".to_string(),
            install_path,
            install_root: root.join("games"),
            ..InstalledGame::default()
        };
        store_installed(&config, &installed).unwrap();
        assert_eq!(
            get_installed(&config, "world of goo").unwrap().app_name,
            "AppAccount"
        );
        assert_eq!(
            get_installed(&config, "AppAccount").unwrap().app_name,
            "AppAccount"
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_missing_game_cannot_be_uninstalled() {
        let root = std::env::temp_dir().join(format!("epicdl-uninstall-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths =
            crate::config::Paths::at(root.join("config"), root.join("data"), root.join("cache"))
                .unwrap();
        let config = crate::config::Config::at(
            paths,
            crate::config::Settings {
                install_dir: root.join("games"),
                ..crate::config::Settings::default()
            },
        );
        assert!(uninstall(&config, "missing", false).is_err());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn executable_choice_falls_back_to_the_flag() {
        let mut manifest = synthetic_manifest(b"x");
        manifest.meta.launch_exe = "game/shipping.exe".to_string();
        assert_eq!(choose_executable(&manifest).unwrap(), "game/shipping.exe");
        manifest.meta.launch_exe.clear();
        assert_eq!(choose_executable(&manifest).unwrap(), "game/data.sav");
    }

    #[test]
    fn game_metadata_can_describe_an_overlay() {
        let game = Game {
            app_name: "overlay".into(),
            app_title: "Overlay".into(),
            metadata: json!({"namespace": "ns", "id": "cat"}),
            ..Game::default()
        };
        assert_eq!(game.namespace(), Some("ns"));
        assert!(!game.is_dlc());
    }
}
