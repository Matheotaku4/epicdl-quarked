//! Epic cloud saves.
//!
//! A cloud save is a normal Epic manifest plus its chunks, uploaded under the
//! `savesync/{account}/{app}` namespace:
//!
//! - `manifests/YYYY.MM.DD-HH.MM.SS.manifest`
//! - `ChunksV4/xx/{hash}_{guid}.chunk`
//!
//! The local folder comes from the game's `CloudSaveFolder` template. Tokens
//! such as `{appdata}` are resolved against the Wine/Proton prefix, including
//! the `Shell Folders` registry keys, so Quark can sync the same folder the
//! game sees under Proton.

use crate::api::{CloudFile, EpicApi};
use crate::error::{Error, Result};
use crate::install;
use crate::manifest::{self, ChunkInfo, ChunkPart, FileManifest, Manifest};
use crate::models::{Game, InstalledGame};
use crate::util::{filename_matches, now_ts, safe_join, CancelToken, ProgressSink};
use chrono::{TimeZone, Utc};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MIB: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, Default)]
struct DownloadMode {
    /// Copy the local folder before replacing it.
    backup: bool,
    /// Remove files the downloaded manifest no longer lists.
    clean: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SaveSyncOptions {
    pub app_name: String,
    pub wine_prefix: Option<PathBuf>,
    /// Override the game's cloud folder. Must be an absolute host path.
    pub save_path: Option<PathBuf>,
    pub force_upload: bool,
    pub force_download: bool,
    /// Copy the local folder before a download replaces it.
    pub backup: bool,
    pub dry_run: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudSaveVersion {
    /// Full object key under `savesync/...`.
    pub manifest: String,
    /// File name, `2026.01.02-03.04.05.manifest`.
    pub name: String,
    pub timestamp: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveSyncReport {
    /// `download`, `upload` or `none`.
    pub action: String,
    pub local_path: PathBuf,
    pub local_timestamp: Option<i64>,
    pub cloud_timestamp: Option<i64>,
    pub cloud_manifest: Option<String>,
    pub files_uploaded: usize,
    pub files_downloaded: usize,
    pub bytes: u64,
    pub backup_path: Option<PathBuf>,
}

impl SaveSyncReport {
    fn empty(action: &str, local_path: PathBuf) -> Self {
        Self {
            action: action.to_string(),
            local_path,
            local_timestamp: None,
            cloud_timestamp: None,
            cloud_manifest: None,
            files_uploaded: 0,
            files_downloaded: 0,
            bytes: 0,
            backup_path: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SaveTarget {
    pub path: PathBuf,
    pub game: Game,
    /// `None` when an explicit save path is used before the game is installed.
    pub installed: Option<InstalledGame>,
    pub account_id: String,
}

/// Resolves the host folder for a game's cloud saves.
pub async fn target(
    api: &EpicApi,
    app_name: &str,
    wine_prefix: Option<&Path>,
    override_path: Option<&Path>,
) -> Result<SaveTarget> {
    let game = api.game(app_name).await?;
    let installed = install::get_installed(api.config(), app_name).ok();
    let (account_id, _) = api.account_identity().await?;
    let env_prefix = default_wine_prefix();
    let prefix = wine_prefix.or(env_prefix.as_deref());
    let path = resolve_save_path_for(
        &game,
        installed.as_ref(),
        &account_id,
        prefix,
        override_path,
    )?;
    Ok(SaveTarget {
        path,
        game,
        installed,
        account_id,
    })
}

pub fn resolve_save_path_for(
    game: &Game,
    installed: Option<&InstalledGame>,
    account_id: &str,
    wine_prefix: Option<&Path>,
    override_path: Option<&Path>,
) -> Result<PathBuf> {
    if let Some(path) = override_path {
        if !path.is_absolute() {
            return Err(Error::InvalidData(
                "the save path override must be absolute".to_string(),
            ));
        }
        return Ok(path.to_path_buf());
    }
    let template = game.cloud_save_folder().ok_or_else(|| {
        Error::Unsupported(format!(
            "{} does not publish a cloud-save folder",
            game.app_title
        ))
    })?;

    let mut variables: HashMap<String, String> = HashMap::new();
    if let Some(installed) = installed {
        variables.insert(
            "{installdir}".to_string(),
            installed.install_path.display().to_string(),
        );
    } else if template.to_lowercase().contains("{installdir}") {
        return Err(Error::NotInstalled(
            "this save folder needs the game to be installed (its path uses {installdir})"
                .to_string(),
        ));
    }
    variables.insert("{epicid}".to_string(), account_id.to_string());
    if let Some(prefix) = wine_prefix {
        let paths = wine_shell_folders(prefix);
        variables.insert(
            "{appdata}".to_string(),
            paths.app_data.display().to_string(),
        );
        variables.insert(
            "{userdir}".to_string(),
            paths.documents.display().to_string(),
        );
        variables.insert(
            "{usersavedgames}".to_string(),
            paths.saved_games.display().to_string(),
        );
        variables.insert(
            "{userprofile}".to_string(),
            paths.user_profile.display().to_string(),
        );
        variables.insert(
            "{locallow}".to_string(),
            paths.local_low.display().to_string(),
        );
        variables.insert("{roaming}".to_string(), paths.roaming.display().to_string());
    }

    let mut expanded = template.replace('\\', "/");
    for (token, value) in &variables {
        expanded = replace_case_insensitive(&expanded, token, value);
    }
    expanded = expanded.replace(
        "%LOCALAPPDATA%",
        &variables.get("{appdata}").cloned().unwrap_or_default(),
    );
    expanded = expanded.replace(
        "%USERPROFILE%",
        &variables.get("{userprofile}").cloned().unwrap_or_default(),
    );
    let path = PathBuf::from(expanded);
    if !path.is_absolute() {
        return Err(Error::InvalidData(format!(
            "cloud-save folder did not resolve to an absolute path: {template}"
        )));
    }
    Ok(crate::util::resolve_case_insensitive(&path))
}

/// Lists available cloud save manifests, newest first.
pub async fn list(api: &EpicApi, app_name: &str) -> Result<Vec<CloudSaveVersion>> {
    let listing = api.cloud_saves(app_name, true).await?;
    let mut versions = Vec::new();
    for key in listing.files.keys() {
        if let Some(version) = version_from_key(key) {
            versions.push(version);
        }
    }
    versions.sort_by_key(|version| std::cmp::Reverse(version.timestamp));
    Ok(versions)
}

/// End-to-end sync. Local-newer uploads, cloud-newer downloads, close
/// timestamps are treated as already in sync (epic and Autosave clocks differ
/// by a few seconds).
pub async fn sync(
    api: &EpicApi,
    options: SaveSyncOptions,
    progress: ProgressSink,
    cancel: CancelToken,
) -> Result<SaveSyncReport> {
    let target = target(
        api,
        &options.app_name,
        options.wine_prefix.as_deref(),
        options.save_path.as_deref(),
    )
    .await?;
    if !target.game.supports_cloud_saves() {
        return Err(Error::Unsupported(format!(
            "{} does not support Epic cloud saves",
            target.game.app_title
        )));
    }
    std::fs::create_dir_all(&target.path)?;
    let versions = list(api, &options.app_name).await?;
    let cloud = versions.first().cloned();
    let local_timestamp = latest_mtime_filtered(
        &target.path,
        &target.game.cloud_include_list(),
        &target.game.cloud_exclude_list(),
    )?;
    let decision = decide(
        local_timestamp,
        cloud.as_ref().map(|version| version.timestamp),
        options.force_upload,
        options.force_download,
    );
    let mut report = SaveSyncReport::empty(decision.as_str(), target.path.clone());
    report.local_timestamp = local_timestamp;
    report.cloud_timestamp = cloud.as_ref().map(|version| version.timestamp);
    if decision == Decision::None || options.dry_run {
        return Ok(report);
    }
    if decision == Decision::Download {
        let version = cloud.ok_or_else(|| Error::Api("no cloud save to download".to_string()))?;
        let mut downloaded = download_version(
            api,
            &options.app_name,
            &target.path,
            &version,
            DownloadMode {
                // Sync may remove local files that are no longer in the cloud
                // version, so always keep a backup before it touches the folder.
                backup: true,
                clean: true,
            },
            &progress,
            &cancel,
        )
        .await?;
        downloaded.local_timestamp = local_timestamp;
        downloaded.cloud_timestamp = Some(version.timestamp);
        return Ok(downloaded);
    }
    let mut uploaded = upload_folder(api, &target, &target.path, &progress, &cancel).await?;
    uploaded.local_timestamp = local_timestamp;
    uploaded.cloud_timestamp = cloud.as_ref().map(|version| version.timestamp);
    Ok(uploaded)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Decision {
    None,
    Download,
    Upload,
}

impl Decision {
    fn as_str(self) -> &'static str {
        match self {
            Decision::None => "none",
            Decision::Download => "download",
            Decision::Upload => "upload",
        }
    }
}

fn decide(
    local: Option<i64>,
    cloud: Option<i64>,
    force_upload: bool,
    force_download: bool,
) -> Decision {
    if force_download {
        return Decision::Download;
    }
    if force_upload {
        return Decision::Upload;
    }
    match (local, cloud) {
        (None, None) => Decision::None,
        (None, Some(_)) => Decision::Download,
        (Some(_), None) => Decision::Upload,
        (Some(local), Some(cloud)) => {
            if (local - cloud).abs() < 60 {
                Decision::None
            } else if local > cloud {
                Decision::Upload
            } else {
                Decision::Download
            }
        }
    }
}

/// Downloads the newest (or named) cloud save into `save_dir`.
pub async fn download(
    api: &EpicApi,
    app_name: &str,
    save_dir: &Path,
    manifest_name: Option<&str>,
    backup: bool,
    progress: ProgressSink,
    cancel: CancelToken,
) -> Result<SaveSyncReport> {
    let versions = list(api, app_name).await?;
    let version = match manifest_name {
        Some(name) => versions
            .iter()
            .find(|version| version.name == name || version.manifest.ends_with(name))
            .cloned()
            .ok_or_else(|| Error::Api(format!("cloud save {name} was not found")))?,
        None => versions
            .first()
            .cloned()
            .ok_or_else(|| Error::Api("this game has no cloud saves".to_string()))?,
    };
    std::fs::create_dir_all(save_dir)?;
    let mut report = download_version(
        api,
        app_name,
        save_dir,
        &version,
        DownloadMode {
            backup,
            clean: false,
        },
        &progress,
        &cancel,
    )
    .await?;
    report.local_timestamp = latest_mtime(save_dir)?;
    report.cloud_timestamp = Some(version.timestamp);
    Ok(report)
}

async fn download_version(
    api: &EpicApi,
    app_name: &str,
    save_dir: &Path,
    version: &CloudSaveVersion,
    mode: DownloadMode,
    progress: &ProgressSink,
    cancel: &CancelToken,
) -> Result<SaveSyncReport> {
    cancel.check()?;
    let listing = api.cloud_saves(app_name, false).await?;
    let manifest_file = listing
        .files
        .get(&version.manifest)
        .or_else(|| {
            listing
                .files
                .iter()
                .find(|(key, _)| key.ends_with(&version.name))
                .map(|(_, file)| file)
        })
        .ok_or_else(|| Error::Api("the cloud save manifest disappeared".to_string()))?;
    let bytes = api
        .download_bytes_plain(&manifest_file.read_link, 120)
        .await?;
    let manifest = Manifest::parse(&bytes)?;
    if manifest.is_encrypted() {
        return Err(Error::Unsupported(
            "encrypted cloud-save manifests are not supported".to_string(),
        ));
    }
    if manifest.meta.is_file_data {
        return Err(Error::Unsupported(
            "legacy file-list save manifests are not supported".to_string(),
        ));
    }

    let prefix: Vec<&str> = version.manifest.split('/').take(3).collect();
    if prefix.len() < 3 {
        return Err(Error::InvalidData("unexpected cloud save path".to_string()));
    }
    let prefix = prefix.join("/");
    let mut chunk_data: HashMap<[u8; 16], Vec<u8>> = HashMap::new();
    let total_bytes: u64 = manifest.chunks.iter().map(|chunk| chunk.file_size).sum();
    let mut downloaded = 0u64;
    for (index, chunk) in manifest.chunks.iter().enumerate() {
        cancel.check()?;
        let key = format!("{prefix}/{}", chunk.path(manifest.version));
        let file = listing
            .files
            .get(&key)
            .ok_or_else(|| Error::Download(format!("cloud save is missing chunk {key}")))?;
        let bytes = api.download_bytes_plain(&file.read_link, 120).await?;
        let decoded = manifest::chunk::decode_chunk(&bytes, &HashMap::new())?;
        downloaded += bytes.len() as u64;
        chunk_data.insert(chunk.guid, decoded);
        progress(crate::util::ProgressEvent {
            stage: "downloading".to_string(),
            current: index as u64 + 1,
            total: manifest.chunks.len() as u64,
            downloaded_bytes: downloaded,
            total_bytes,
            bytes_per_second: 0,
            file: Some(chunk.path(manifest.version)),
            message: None,
        });
    }

    let mut backup_path = None;
    if mode.backup && !is_empty_dir(save_dir) {
        backup_path = backup_folder(api.config(), app_name, save_dir)?;
    }

    let mut files_downloaded = 0;
    for file in &manifest.files {
        if file.is_symlink() {
            return Err(Error::UnsafePath(PathBuf::from(&file.filename)));
        }
        let path = safe_join(save_dir, &file.filename)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut hasher = Sha1::new();
        let mut out = std::io::BufWriter::new(std::fs::File::create(&path)?);
        for part in &file.chunk_parts {
            let chunk = chunk_data.get(&part.guid).ok_or_else(|| {
                Error::Download("cloud save chunk is missing from the download".to_string())
            })?;
            let end = (part.offset as usize)
                .checked_add(part.size as usize)
                .ok_or_else(|| Error::InvalidData("save chunk part overflow".to_string()))?;
            let slice = chunk.get(part.offset as usize..end).ok_or_else(|| {
                Error::InvalidData("save chunk part is outside the chunk".to_string())
            })?;
            hasher.update(slice);
            out.write_all(slice)?;
        }
        out.flush()?;
        let hash: [u8; 20] = hasher.finalize().into();
        if hash != file.hash {
            return Err(Error::Download(format!(
                "{} failed its SHA-1 check after download",
                file.filename
            )));
        }
        set_mtime(&path, version.timestamp)?;
        files_downloaded += 1;
    }

    if mode.clean {
        // Only remove files the game's own filters would upload again;
        // excluded logs and caches stay on disk.
        let game = api.game(app_name).await?;
        clean_extra_files(
            save_dir,
            &manifest,
            &game.cloud_include_list(),
            &game.cloud_exclude_list(),
        )?;
    }

    let mut report = SaveSyncReport::empty("download", save_dir.to_path_buf());
    report.files_downloaded = files_downloaded;
    report.bytes = downloaded;
    report.cloud_manifest = Some(version.name.clone());
    report.cloud_timestamp = Some(version.timestamp);
    report.backup_path = backup_path;
    Ok(report)
}

/// Uploads a local folder as a new cloud-save version.
pub async fn upload(
    api: &EpicApi,
    app_name: &str,
    save_dir: &Path,
    progress: ProgressSink,
    cancel: CancelToken,
) -> Result<SaveSyncReport> {
    let target = target(api, app_name, None, Some(save_dir)).await?;
    if !target.game.supports_cloud_saves() {
        return Err(Error::Unsupported(format!(
            "{} does not support Epic cloud saves",
            target.game.app_title
        )));
    }
    let mut report = upload_folder(api, &target, save_dir, &progress, &cancel).await?;
    report.local_timestamp = latest_mtime(save_dir)?;
    Ok(report)
}

async fn upload_folder(
    api: &EpicApi,
    target: &SaveTarget,
    save_dir: &Path,
    progress: &ProgressSink,
    cancel: &CancelToken,
) -> Result<SaveSyncReport> {
    cancel.check()?;
    if !save_dir.is_dir() {
        return Err(Error::InvalidData(format!(
            "save folder does not exist: {}",
            save_dir.display()
        )));
    }
    let timestamp = latest_mtime_filtered(
        save_dir,
        &target.game.cloud_include_list(),
        &target.game.cloud_exclude_list(),
    )?
    .unwrap_or_else(now_ts);
    let package = package_folder(
        save_dir,
        &target.game.app_name,
        &target.account_id,
        target.game.cloud_save_folder(),
        &target.game.cloud_include_list(),
        &target.game.cloud_exclude_list(),
        timestamp,
    )?;
    if package.files == 0 {
        return Err(Error::InvalidData(
            "no save files matched the game's include/exclude filters".to_string(),
        ));
    }
    let keys: Vec<String> = package.objects.keys().cloned().collect();
    let created = api.create_cloud_saves(&target.game.app_name, &keys).await?;
    let mut links: HashMap<&str, &CloudFile> = HashMap::new();
    for (remote, file) in &created.files {
        for key in &keys {
            if remote == key || remote.ends_with(&format!("/{key}")) {
                links.insert(key.as_str(), file);
            }
        }
    }
    for key in &keys {
        if links
            .get(key.as_str())
            .map(|file| file.write_link.is_empty())
            .unwrap_or(true)
        {
            return Err(Error::Api(format!(
                "Epic returned no upload link for {key}"
            )));
        }
    }

    let total: u64 = package.objects.values().map(|data| data.len() as u64).sum();
    let mut uploaded = 0u64;
    for (index, (key, data)) in package.objects.iter().enumerate() {
        cancel.check()?;
        let file = links
            .get(key.as_str())
            .copied()
            .ok_or_else(|| Error::Api(format!("Epic returned no upload link for {key}")))?;
        let size = data.len() as u64;
        api.upload_bytes(&file.write_link, data.clone()).await?;
        uploaded += size;
        progress(crate::util::ProgressEvent {
            stage: "uploading".to_string(),
            current: index as u64 + 1,
            total: package.objects.len() as u64,
            downloaded_bytes: uploaded,
            total_bytes: total,
            bytes_per_second: 0,
            file: Some(key.clone()),
            message: None,
        });
    }
    let mut report = SaveSyncReport::empty("upload", save_dir.to_path_buf());
    report.files_uploaded = package.files;
    report.bytes = uploaded;
    report.cloud_manifest = Some(format!("manifests/{}.manifest", package.build_version));
    report.cloud_timestamp = Some(timestamp);
    Ok(report)
}

#[derive(Debug)]
struct SavePackage {
    objects: BTreeMap<String, Vec<u8>>,
    build_version: String,
    files: usize,
}

/// Packs a folder into a save manifest and its chunks. Each source file is
/// split into at most 1 MiB pieces, one chunk per piece.
fn package_folder(
    folder: &Path,
    app_name: &str,
    account_id: &str,
    cloud_folder: Option<&str>,
    include: &[String],
    exclude: &[String],
    timestamp: i64,
) -> Result<SavePackage> {
    let build_version = Utc
        .timestamp_opt(timestamp, 0)
        .single()
        .unwrap_or_else(Utc::now)
        .format("%Y.%m.%d-%H.%M.%S")
        .to_string();
    let mut manifest = manifest::save_manifest(
        &format!("{app_name}{account_id}"),
        &build_version,
        cloud_folder,
    );
    let mut objects = BTreeMap::new();
    let mut paths = Vec::new();
    for entry in walkdir::WalkDir::new(folder).follow_links(false) {
        let entry = entry.map_err(|error| Error::InvalidData(format!("walk: {error}")))?;
        if !entry.file_type().is_file() {
            continue;
        }
        let relative = entry
            .path()
            .strip_prefix(folder)
            .map_err(|_| Error::InvalidData("save path is outside its folder".to_string()))?
            .to_string_lossy()
            .replace('\\', "/");
        if !include.is_empty() && !filename_matches(&relative, include) {
            continue;
        }
        if filename_matches(&relative, exclude) {
            continue;
        }
        paths.push((relative, entry.path().to_path_buf()));
    }
    paths.sort_by(|left, right| left.0.cmp(&right.0));
    let file_count = paths.len();
    for (relative, source) in paths {
        let metadata = std::fs::metadata(&source)?;
        if metadata.len() > 512 * 1024 * 1024 {
            return Err(Error::InvalidData(format!(
                "save file is too large to sync: {relative}"
            )));
        }
        let mut file = FileManifest {
            filename: relative,
            ..FileManifest::default()
        };
        let mut hasher = Sha1::new();
        let mut input = std::fs::File::open(&source)?;
        let mut buffer = vec![0u8; MIB];
        let mut file_offset = 0u64;
        loop {
            let read = input.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
            let guid: [u8; 16] = rand::random();
            let encoded = manifest::chunk::encode_chunk(&buffer[..read], guid)?;
            let chunk = ChunkInfo {
                guid,
                hash: encoded.hash,
                sha_hash: encoded.sha_hash,
                group_num: manifest::group_number(&guid),
                window_size: encoded.window_size,
                file_size: encoded.bytes.len() as u64,
                ..ChunkInfo::default()
            };
            let path = chunk.path(18);
            objects.insert(path, encoded.bytes);
            manifest.chunks.push(chunk);
            file.chunk_parts.push(ChunkPart {
                guid,
                offset: 0,
                size: read as u32,
                file_offset,
            });
            file_offset += read as u64;
        }
        file.file_size = file_offset;
        file.hash = hasher.finalize().into();
        manifest.files.push(file);
    }
    let manifest_bytes = manifest.to_bytes()?;
    objects.insert(
        format!("manifests/{build_version}.manifest"),
        manifest_bytes,
    );
    Ok(SavePackage {
        objects,
        build_version,
        files: file_count,
    })
}

fn version_from_key(key: &str) -> Option<CloudSaveVersion> {
    let name = key.rsplit('/').next()?.to_string();
    let stem = name.strip_suffix(".manifest")?;
    let naive = chrono::NaiveDateTime::parse_from_str(stem, "%Y.%m.%d-%H.%M.%S").ok()?;
    Some(CloudSaveVersion {
        manifest: key.to_string(),
        name,
        timestamp: Utc.from_utc_datetime(&naive).timestamp(),
    })
}

fn clean_extra_files(
    save_dir: &Path,
    manifest: &Manifest,
    include: &[String],
    exclude: &[String],
) -> Result<()> {
    let expected: HashSet<String> = manifest
        .files
        .iter()
        .map(|file| file.filename.replace('\\', "/"))
        .collect();
    for entry in walkdir::WalkDir::new(save_dir)
        .follow_links(false)
        .contents_first(true)
    {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        if path == save_dir {
            continue;
        }
        let relative = path
            .strip_prefix(save_dir)
            .map(|path| path.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        if entry.file_type().is_dir() {
            // Never remove a directory that still has content.
            if std::fs::read_dir(path)
                .map(|mut entries| entries.next().is_none())
                .unwrap_or(false)
            {
                std::fs::remove_dir(path)?;
            }
            continue;
        }
        if expected.contains(&relative) {
            continue;
        }
        if !include.is_empty() && !filename_matches(&relative, include) {
            continue;
        }
        if filename_matches(&relative, exclude) {
            continue;
        }
        std::fs::remove_file(path)?;
    }
    Ok(())
}

fn latest_mtime(folder: &Path) -> Result<Option<i64>> {
    latest_mtime_filtered(folder, &[], &[])
}

fn latest_mtime_filtered(
    folder: &Path,
    include: &[String],
    exclude: &[String],
) -> Result<Option<i64>> {
    if !folder.is_dir() {
        return Ok(None);
    }
    let mut latest = 0i64;
    for entry in walkdir::WalkDir::new(folder).follow_links(false) {
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_file() {
            continue;
        }
        let relative = entry
            .path()
            .strip_prefix(folder)
            .map(|path| path.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| entry.file_name().to_string_lossy().to_string());
        if !include.is_empty() && !filename_matches(&relative, include) {
            continue;
        }
        if filename_matches(&relative, exclude) {
            continue;
        }
        if let Some(modified) = entry
            .metadata()
            .ok()
            .and_then(|metadata| metadata.modified().ok())
        {
            if let Ok(duration) = modified.duration_since(UNIX_EPOCH) {
                latest = latest.max(duration.as_secs() as i64);
            }
        }
    }
    Ok((latest > 0).then_some(latest))
}

fn is_empty_dir(folder: &Path) -> bool {
    std::fs::read_dir(folder)
        .map(|mut entries| entries.next().is_none())
        .unwrap_or(true)
}

fn backup_folder(
    config: &crate::config::Config,
    app_name: &str,
    source: &Path,
) -> Result<Option<PathBuf>> {
    if !source.is_dir() || is_empty_dir(source) {
        return Ok(None);
    }
    let stamp = Utc::now().format("%Y%m%d-%H%M%S");
    let destination = config
        .paths
        .save_backups()
        .join(crate::config::sanitize_app_name(app_name))
        .join(stamp.to_string());
    std::fs::create_dir_all(&destination)?;
    for entry in walkdir::WalkDir::new(source).follow_links(false) {
        let entry = entry.map_err(|error| Error::InvalidData(format!("walk: {error}")))?;
        let relative = entry
            .path()
            .strip_prefix(source)
            .map_err(|_| Error::InvalidData("backup path escaped its folder".to_string()))?;
        let target = destination.join(relative);
        if entry.file_type().is_dir() {
            std::fs::create_dir_all(&target)?;
        } else if entry.file_type().is_file() {
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(Some(destination))
}

fn set_mtime(path: &Path, timestamp: i64) -> Result<()> {
    if timestamp <= 0 {
        return Ok(());
    }
    let time = SystemTime::UNIX_EPOCH + Duration::from_secs(timestamp as u64);
    let file = std::fs::OpenOptions::new().write(true).open(path)?;
    file.set_times(std::fs::FileTimes::new().set_modified(time))?;
    Ok(())
}

#[derive(Debug, Clone, Default)]
pub struct WineShellFolders {
    pub app_data: PathBuf,
    pub local_low: PathBuf,
    pub documents: PathBuf,
    pub saved_games: PathBuf,
    pub user_profile: PathBuf,
    pub roaming: PathBuf,
}

/// Reads Wine's `user.reg` `Shell Folders` keys. Falls back to the standard
/// Proton user layout (`drive_c/users/steamuser/...`) when the registry is not
/// available yet.
pub fn wine_shell_folders(prefix: &Path) -> WineShellFolders {
    let user_root = wine_user_root(prefix);
    let mut folders = WineShellFolders {
        app_data: user_root.join("AppData/Local"),
        local_low: user_root.join("AppData/LocalLow"),
        documents: user_root.join("Documents"),
        saved_games: user_root.join("Saved Games"),
        user_profile: user_root.clone(),
        roaming: user_root.join("AppData/Roaming"),
    };
    let Ok(contents) = std::fs::read_to_string(prefix.join("user.reg")) else {
        return folders;
    };
    let mut in_section = false;
    for line in contents.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_section = trimmed.to_lowercase().contains("explorer\\\\shell folders");
            continue;
        }
        if !in_section {
            continue;
        }
        let Some((key, value)) = trimmed.split_once('=') else {
            continue;
        };
        let key = key.trim().trim_matches('"').to_lowercase();
        let value = value.trim().trim_matches('"').replace("\\\\", "\\");
        if value.is_empty() || value == "-" {
            continue;
        }
        let Some(host) = windows_to_host(&value, prefix) else {
            continue;
        };
        match key.as_str() {
            "local appdata" => folders.app_data = host,
            "appdata" => folders.roaming = host,
            "personal" | "my documents" => folders.documents = host,
            "{4c5c32ff-bb9d-43b0-b5b4-2d72e54eaaa4}" => folders.saved_games = host,
            "{a520a1a4-1780-4ff6-bd18-167343c5af16}" => folders.local_low = host,
            "user profile" | "userprofile" => folders.user_profile = host,
            _ => {}
        }
    }
    folders
}

fn wine_user_root(prefix: &Path) -> PathBuf {
    let users = prefix.join("drive_c/users");
    if let Ok(entries) = std::fs::read_dir(&users) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if entry.path().is_dir()
                && !name.eq_ignore_ascii_case("Public")
                && !name.eq_ignore_ascii_case("defaultuser0")
            {
                return entry.path();
            }
        }
    }
    users.join("steamuser")
}

fn windows_to_host(value: &str, prefix: &Path) -> Option<PathBuf> {
    let normalized = value.replace('\\', "/");
    if let Some(rest) = normalized.strip_prefix("C:") {
        Some(prefix.join("drive_c").join(rest.trim_start_matches('/')))
    } else if let Some(rest) = normalized.strip_prefix("Z:") {
        Some(PathBuf::from(rest))
    } else if normalized.starts_with('/') {
        Some(PathBuf::from(normalized))
    } else {
        None
    }
}

/// Removes cloud save versions older than `keep` for one game. Chunks are
/// left alone; Epic removes them when the manifest is deleted, or the next
/// upload can still reference them.
pub async fn delete_versions(api: &EpicApi, app_name: &str, keep: usize) -> Result<usize> {
    let versions = list(api, app_name).await?;
    let mut deleted = 0;
    for version in versions.into_iter().skip(keep) {
        api.delete_cloud_save(&version.manifest).await?;
        deleted += 1;
    }
    Ok(deleted)
}

/// Local file list helper used by tests and by Quark's preview.
pub fn package_preview(
    folder: &Path,
    include: &[String],
    exclude: &[String],
) -> Result<Vec<String>> {
    let mut files = Vec::new();
    for entry in walkdir::WalkDir::new(folder).follow_links(false) {
        let entry = entry.map_err(|error| Error::InvalidData(format!("walk: {error}")))?;
        if !entry.file_type().is_file() {
            continue;
        }
        let relative = entry
            .path()
            .strip_prefix(folder)
            .map_err(|_| Error::InvalidData("save path is outside its folder".to_string()))?
            .to_string_lossy()
            .replace('\\', "/");
        if !include.is_empty() && !filename_matches(&relative, include) {
            continue;
        }
        if filename_matches(&relative, exclude) {
            continue;
        }
        files.push(relative);
    }
    files.sort();
    Ok(files)
}

/// Storage helper for the CLI: prints a friendly manifest timestamp.
pub fn format_timestamp(timestamp: i64) -> String {
    Utc.timestamp_opt(timestamp, 0)
        .single()
        .map(|time| time.format("%Y-%m-%d %H:%M UTC").to_string())
        .unwrap_or_else(|| timestamp.to_string())
}

/// Proton sets `STEAM_COMPAT_DATA_PATH`; classic Wine sets `WINEPREFIX`.
/// Quark can let the library find the prefix this way, or pass it explicitly.
fn default_wine_prefix() -> Option<PathBuf> {
    if let Some(prefix) = std::env::var_os("WINEPREFIX").map(PathBuf::from) {
        if prefix.is_absolute() {
            return Some(prefix);
        }
    }
    if let Some(compat) = std::env::var_os("STEAM_COMPAT_DATA_PATH").map(PathBuf::from) {
        if compat.is_absolute() {
            return Some(compat.join("pfx"));
        }
    }
    let fallback = crate::config::home_dir().join(".wine");
    fallback.is_dir().then_some(fallback)
}

fn replace_case_insensitive(input: &str, needle: &str, value: &str) -> String {
    if needle.is_empty() {
        return input.to_string();
    }
    let lower = input.to_lowercase();
    let needle = needle.to_lowercase();
    let mut output = String::with_capacity(input.len());
    let mut cursor = 0;
    while let Some(index) = lower[cursor..].find(&needle) {
        let start = cursor + index;
        output.push_str(&input[cursor..start]);
        output.push_str(value);
        cursor = start + needle.len();
    }
    output.push_str(&input[cursor..]);
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Game;
    use serde_json::json;

    #[test]
    fn decisions_follow_the_newest_save() {
        assert_eq!(decide(None, None, false, false), Decision::None);
        assert_eq!(decide(None, Some(10), false, false), Decision::Download);
        assert_eq!(decide(Some(10), None, false, false), Decision::Upload);
        assert_eq!(decide(Some(100), Some(10), false, false), Decision::Upload);
        assert_eq!(
            decide(Some(10), Some(100), false, false),
            Decision::Download
        );
        assert_eq!(decide(Some(10), Some(20), false, false), Decision::None);
        assert_eq!(decide(Some(10), Some(100), true, false), Decision::Upload);
        assert_eq!(decide(Some(100), Some(10), false, true), Decision::Download);
    }

    #[test]
    fn cloud_manifest_names_are_parsed() {
        let version =
            version_from_key("savesync/abc/App/manifests/2026.01.02-03.04.05.manifest").unwrap();
        assert_eq!(version.name, "2026.01.02-03.04.05.manifest");
        assert!(version.timestamp > 1_700_000_000);
    }

    #[test]
    fn packing_produces_a_manifest_that_can_be_reassembled() {
        let root = std::env::temp_dir().join(format!("epicdl-saves-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("slot")).unwrap();
        std::fs::write(root.join("slot/one.sav"), b"hello save").unwrap();
        std::fs::write(root.join("slot/two.sav"), vec![7u8; 1_200_000]).unwrap();
        let package = package_folder(
            &root,
            "App",
            "Account",
            Some("{appdata}/App"),
            &[],
            &[".tmp".to_string()],
            1_750_000_000,
        )
        .unwrap();
        assert_eq!(package.files, 2);
        let manifest_key = format!("manifests/{}.manifest", package.build_version);
        let manifest = Manifest::parse(package.objects.get(&manifest_key).unwrap()).unwrap();
        assert_eq!(manifest.files.len(), 2);
        assert_eq!(manifest.chunks.len(), 3);
        for file in &manifest.files {
            let mut data = Vec::new();
            for part in &file.chunk_parts {
                let chunk = manifest
                    .chunks
                    .iter()
                    .find(|chunk| chunk.guid == part.guid)
                    .unwrap();
                let bytes = package
                    .objects
                    .get(&chunk.path(manifest.meta.feature_level))
                    .unwrap();
                let decoded = manifest::chunk::decode_chunk(bytes, &HashMap::new()).unwrap();
                data.extend_from_slice(
                    &decoded[part.offset as usize..(part.offset + part.size) as usize],
                );
            }
            assert_eq!(
                crate::util::sha1_digest(&data),
                file.hash,
                "{} did not round-trip",
                file.filename
            );
        }
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn filters_keep_only_matching_saves() {
        let root = std::env::temp_dir().join(format!("epicdl-filter-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("keep.sav"), b"a").unwrap();
        std::fs::write(root.join("drop.tmp"), b"b").unwrap();
        let files = package_preview(&root, &["*.sav".to_string()], &[]).unwrap();
        assert_eq!(files, vec!["keep.sav"]);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn wine_shell_folders_are_read_from_user_reg() {
        let root = std::env::temp_dir().join(format!("epicdl-wine-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("drive_c/users/steamuser")).unwrap();
        std::fs::write(
            root.join("user.reg"),
            r#"
[Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Shell Folders] 1700000000
"Personal"="C:\\users\\steamuser\\Documents"
"Local AppData"="C:\\users\\steamuser\\AppData\\Local"
"AppData"="C:\\users\\steamuser\\AppData\\Roaming"
"{4C5C32FF-BB9D-43B0-B5B4-2D72E54EAAA4}"="C:\\users\\steamuser\\Saved Games"
"#,
        )
        .unwrap();
        let folders = wine_shell_folders(&root);
        assert_eq!(
            folders.documents,
            root.join("drive_c/users/steamuser/Documents")
        );
        assert_eq!(
            folders.app_data,
            root.join("drive_c/users/steamuser/AppData/Local")
        );
        assert_eq!(
            folders.roaming,
            root.join("drive_c/users/steamuser/AppData/Roaming")
        );
        assert_eq!(
            folders.saved_games,
            root.join("drive_c/users/steamuser/Saved Games")
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn cloud_templates_resolve_against_the_prefix() {
        let root = std::env::temp_dir().join(format!("epicdl-template-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("drive_c/users/steamuser/AppData/Local/Game/Saves"))
            .unwrap();
        let game = Game {
            app_name: "App".into(),
            app_title: "Game".into(),
            metadata: json!({
                "namespace": "ns", "id": "cat",
                "customAttributes": {"CloudSaveFolder": {"value": "{appdata}/Game/Saves"}}
            }),
            ..Game::default()
        };
        let installed = crate::models::InstalledGame {
            install_path: root.clone(),
            ..crate::models::InstalledGame::default()
        };
        let path =
            resolve_save_path_for(&game, Some(&installed), "account", Some(&root), None).unwrap();
        assert_eq!(
            path,
            root.join("drive_c/users/steamuser/AppData/Local/Game/Saves")
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_game_without_cloud_saves_is_refused() {
        let game = Game::default();
        let installed = crate::models::InstalledGame::default();
        assert!(resolve_save_path_for(&game, Some(&installed), "a", None, None).is_err());
    }

    #[test]
    fn timestamps_are_printed_in_utc() {
        assert_eq!(format_timestamp(0), "1970-01-01 00:00 UTC");
    }
}
