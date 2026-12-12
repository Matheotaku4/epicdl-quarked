use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

/// Seconds since the Unix epoch.
pub fn now_ts() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.2} {}", UNITS[unit])
    }
}

pub fn sha1_digest(bytes: &[u8]) -> [u8; 20] {
    let mut hasher = Sha1::new();
    hasher.update(bytes);
    hasher.finalize().into()
}

pub fn sha1_hex(bytes: &[u8]) -> String {
    hex::encode(sha1_digest(bytes))
}

/// Writes a file through a sibling temporary file, then renames it. Readers
/// never see a half-written session or library file.
pub fn atomic_write(path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("epicdl");
    let temp = path.with_file_name(format!(".{file_name}.{}.tmp", std::process::id()));
    {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(mode);
        }
        let mut file = options.open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(mode));
    }
    std::fs::rename(&temp, path)?;
    Ok(())
}

/// Rejects absolute paths, `..`, NUL bytes and Windows prefixes. Manifest
/// filenames come from Epic, but a compromised CDN must not escape the game
/// folder.
pub fn safe_relative(path: &str) -> Result<PathBuf> {
    let normalized = path.replace('\\', "/");
    if normalized.is_empty()
        || normalized.starts_with('/')
        || normalized.contains('\0')
        || normalized.contains(':')
    {
        return Err(Error::UnsafePath(PathBuf::from(path)));
    }
    let mut out = PathBuf::new();
    for component in Path::new(&normalized).components() {
        match component {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            _ => return Err(Error::UnsafePath(PathBuf::from(path))),
        }
    }
    if out.as_os_str().is_empty() {
        return Err(Error::UnsafePath(PathBuf::from(path)));
    }
    Ok(out)
}

pub fn safe_join(root: &Path, relative: &str) -> Result<PathBuf> {
    Ok(root.join(safe_relative(relative)?))
}

/// On Linux the game's save folder is stored with Windows casing. Resolve
/// each segment against the real directory listing so `Documents` finds
/// `documents`.
pub fn resolve_case_insensitive(path: &Path) -> PathBuf {
    if path.exists() {
        return path.to_path_buf();
    }
    let mut current = PathBuf::new();
    for component in path.components() {
        let Component::Normal(part) = component else {
            current.push(component.as_os_str());
            continue;
        };
        let candidate = current.join(part);
        if candidate.exists() {
            current = candidate;
            continue;
        }
        let lower = part.to_string_lossy().to_lowercase();
        let mut found = None;
        if let Ok(entries) = std::fs::read_dir(&current) {
            for entry in entries.flatten() {
                if entry.file_name().to_string_lossy().to_lowercase() == lower {
                    found = Some(entry.file_name());
                    break;
                }
            }
        }
        match found {
            Some(name) => current.push(name),
            None => {
                current.push(part);
                if !current.exists() {
                    return path.to_path_buf();
                }
            }
        }
    }
    current
}

/// `*` and `?` only. Enough for Epic's CloudIncludeList/CloudExcludeList,
/// which are simple suffixes and shell-style patterns.
pub fn wildcard_match(pattern: &str, name: &str) -> bool {
    fn inner(pattern: &[char], name: &[char]) -> bool {
        match pattern.split_first() {
            None => name.is_empty(),
            Some(('*', rest)) => {
                inner(rest, name) || (!name.is_empty() && inner(pattern, &name[1..]))
            }
            Some(('?', rest)) => !name.is_empty() && inner(rest, &name[1..]),
            Some((head, rest)) => !name.is_empty() && name[0] == *head && inner(rest, &name[1..]),
        }
    }
    let pattern: Vec<char> = pattern.chars().collect();
    let name: Vec<char> = name.chars().collect();
    inner(&pattern, &name)
}

pub fn filename_matches(filename: &str, patterns: &[String]) -> bool {
    patterns.iter().any(|pattern| {
        if pattern.ends_with('/') {
            filename.starts_with(pattern)
        } else {
            filename.ends_with(pattern) || wildcard_match(pattern, filename)
        }
    })
}

pub fn sanitize_filename(input: &str, fallback: &str) -> String {
    let cleaned: String = input
        .chars()
        .map(|character| match character {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            character if character.is_control() => '_',
            character => character,
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.').trim();
    if trimmed.is_empty() {
        fallback.to_string()
    } else {
        trimmed.chars().take(120).collect()
    }
}

/// A cooperative cancellation flag. The CLI sets it on Ctrl+C; Quark can set
/// it when the user presses Cancel in the download sheet.
#[derive(Clone, Default, Debug)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    pub fn check(&self) -> Result<()> {
        if self.is_cancelled() {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }
}

/// Progress is emitted as plain data so the CLI can print JSON lines and
/// Quark can forward it straight to its download sheet.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProgressEvent {
    pub stage: String,
    pub current: u64,
    pub total: u64,
    pub downloaded_bytes: u64,
    pub total_bytes: u64,
    pub bytes_per_second: u64,
    pub file: Option<String>,
    pub message: Option<String>,
}

impl ProgressEvent {
    /// Percentage in `0..=100`, or `None` when the total is unknown.
    pub fn percent(&self) -> Option<f32> {
        if self.total_bytes == 0 {
            return None;
        }
        Some((self.downloaded_bytes.min(self.total_bytes) as f32 / self.total_bytes as f32) * 100.0)
    }

    /// Throughput already formatted for a UI, e.g. `12.40 MiB/s`.
    pub fn speed_text(&self) -> Option<String> {
        (self.bytes_per_second > 0).then(|| format!("{}/s", format_bytes(self.bytes_per_second)))
    }

    pub fn eta_seconds(&self) -> Option<u64> {
        if self.bytes_per_second == 0 || self.total_bytes == 0 {
            return None;
        }
        let remaining = self.total_bytes.saturating_sub(self.downloaded_bytes);
        (remaining > 0).then(|| remaining.div_ceil(self.bytes_per_second))
    }

    /// Remaining time formatted for a UI, e.g. `3 min 12 s`.
    pub fn eta_text(&self) -> Option<String> {
        let seconds = self.eta_seconds()?;
        Some(if seconds >= 3600 {
            format!("{} h {:02} min", seconds / 3600, (seconds % 3600) / 60)
        } else if seconds >= 60 {
            format!("{} min {:02} s", seconds / 60, seconds % 60)
        } else {
            format!("{seconds} s")
        })
    }
}

pub type ProgressSink = Arc<dyn Fn(ProgressEvent) + Send + Sync>;

pub fn no_progress() -> ProgressSink {
    Arc::new(|_| {})
}

/// Simple fixed-window speed meter used by the installer.
#[derive(Debug)]
pub struct SpeedMeter {
    started: std::time::Instant,
    last: std::time::Instant,
    bytes: u64,
    last_bytes: u64,
    speed: u64,
}

impl SpeedMeter {
    pub fn new() -> Self {
        let now = std::time::Instant::now();
        Self {
            started: now,
            last: now,
            bytes: 0,
            last_bytes: 0,
            speed: 0,
        }
    }

    pub fn add(&mut self, bytes: u64) -> u64 {
        self.bytes += bytes;
        let elapsed = self.last.elapsed();
        if elapsed.as_millis() >= 500 {
            self.speed = ((self.bytes - self.last_bytes) as f64 / elapsed.as_secs_f64()) as u64;
            self.last = std::time::Instant::now();
            self.last_bytes = self.bytes;
        }
        self.speed
    }

    pub fn total(&self) -> u64 {
        self.bytes
    }

    pub fn elapsed_seconds(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }
}

impl Default for SpeedMeter {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_derives_percent_speed_and_eta() {
        let mut event = ProgressEvent {
            total_bytes: 200,
            downloaded_bytes: 50,
            bytes_per_second: 50,
            ..ProgressEvent::default()
        };
        assert_eq!(event.percent(), Some(25.0));
        assert_eq!(event.speed_text().as_deref(), Some("50 B/s"));
        assert_eq!(event.eta_seconds(), Some(3));
        assert_eq!(event.eta_text().as_deref(), Some("3 s"));
        event.downloaded_bytes = 200;
        assert_eq!(event.percent(), Some(100.0));
        assert_eq!(event.eta_seconds(), None);
    }

    #[test]
    fn rejects_traversal_and_absolute_manifest_paths() {
        assert!(safe_relative("../evil").is_err());
        assert!(safe_relative("/etc/passwd").is_err());
        assert!(safe_relative("C:/windows/system32").is_err());
        assert!(safe_relative("folder/../../evil").is_err());
        assert_eq!(
            safe_relative("Binaries\\\\Game.exe").unwrap(),
            PathBuf::from("Binaries/Game.exe")
        );
    }

    #[test]
    fn wildcard_matching_covers_epic_filters() {
        assert!(wildcard_match("*.sav", "profile.sav"));
        assert!(wildcard_match("save*", "savegame.dat"));
        assert!(!wildcard_match("*.sav", "profile.txt"));
        assert!(!filename_matches("Saves/one.sav", &["/Saves/".into()]));
        assert!(filename_matches("Saves/one.sav", &["Saves/".into()]));
        assert!(filename_matches("Saves/one.sav", &[".sav".into()]));
    }

    #[test]
    fn filenames_are_made_safe_for_linux() {
        assert_eq!(sanitize_filename("A/B:C", "fallback"), "A_B_C");
        assert_eq!(sanitize_filename("   ", "fallback"), "fallback");
    }

    #[test]
    fn speed_meter_reports_progress() {
        let mut meter = SpeedMeter::new();
        meter.add(1024);
        assert_eq!(meter.total(), 1024);
    }
}
