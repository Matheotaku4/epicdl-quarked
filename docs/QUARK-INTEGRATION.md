# Quark integration

This guide explains how Quark uses Legendary today and how to replace it with
`epicdl` without a Python runtime, a managed binary, a subprocess, or a call to
`legendary.gl`.

The goal is not a second store implementation next to Quark's. Quark keeps its
own library, settings, covers, Proton handling, prefixes and UI. `epicdl` only
replaces the Epic protocol + install + save + achievement engine behind a
native facade.

## What Quark does today

The Epic path is spread across these files (Quark 2.9):

| File | Current Legendary dependency |
| --- | --- |
| `src/providers/legendary.rs` | Adapter (1829 lines): login state, `list --json`, `list-installed`, install arguments, launch parameters, overlay install/enable, session file, install size, parsing |
| `src/providers/runner.rs` | Spawns the process, parses stdout for progress, cancels by killing it |
| `src/providers/tools.rs` | `ManagedToolId::Legendary`: downloads a GitHub asset, checks whether it is a zipapp, requires Python |
| `src/providers/cloud_saves.rs` | Builds `legendary sync-saves`, `download-saves`, `upload-saves` arguments and parses its output |
| `src/providers/achievements.rs` | Runs `legendary achievements --json` |
| `src/providers/playtime.rs` | Runs `legendary playtime --json` |
| `src/providers/mod.rs` | `is_logged_in`, overlay paths, diagnostics, `legendary_ready` |
| `quark-tauri/src/providers.rs` | `sync_provider`, `provider_install_info`, `provider_install`, overlay jobs, launch checks |
| `quark-tauri/src/main.rs` | Overlay status/install, `enable_epic_overlay_for_launch`, `epic_launch_parameters`, session masking |

Consequences for Quark users:

- a second runtime (Python 3) and a downloaded executable to keep updated
- a subprocess with text output that must be parsed and localized
- installs that cannot report a real percentage without scraping lines
- two session stores (`legendary user.json` and Quark's direct OAuth account)
- two library sources (`legendary list` and Quark's `epic_library`)
- no safe cancellation inside a chunk download
- no guarantee that a cancelled install leaves a consistent registry

## Target design

```
quark-tauri commands
        │
        ▼
quark/src/providers/epicdl.rs   (thin mapping, ~200 lines)
        │
        ▼
epicdl::quark::EpicProvider     (typed API, no process, no Python)
        │
        ├── EpicApi        HTTP, OAuth, catalog, GraphQL
        ├── install        manifest, chunks, verify, repair
        ├── saves          Wine paths, cloud sync, backups
        ├── launch         exchange code, ownership token, arguments
        ├── achievements   definitions + player records
        └── overlay        EOS installer and Wine registry
```

Quark's `ProviderGame`, `InstallState`, `CapabilityState`, library persistence,
cover cache and UI stay unchanged. `epicdl::quark::QuarkProviderGame` has the
same JSON field names so the adapter is a field mapping, not a translation
layer.

## Step 1: add the dependency

In the Quark workspace root `Cargo.toml` (the `quark` library crate):

```toml
[dependencies]
epicdl = { git = "https://github.com/Matheotaku4/epicdl-quarked", tag = "v0.1.0" }
```

Pin a tag or a commit, never a moving branch. `epicdl` is Rust 2021 with MSRV
1.85, so Quark's Rust 1.89 and edition 2024 are fine. If `quark-tauri` depends
on `quark` with `path = ".."`, only the root crate needs the dependency.

The lazy cell below uses `tokio::sync::OnceCell`. Add it directly to Quark's
manifest if it is not already a direct dependency:

```toml
tokio = { version = "1", features = ["sync"] }
```

`quark-tauri` does not need its own entry unless it calls `epicdl` types
directly; re-export what it needs:

```rust
// src/providers/mod.rs
pub use epicdl;
```

## Step 2: hold one provider per process

`EpicProvider` owns the HTTP connection pool, the session and the install
registry. Create it once. Quark's `AppState` lives in
`quark-tauri/src/main.rs`; add a lazy cell so startup does not block on the
network:

```rust
use epicdl::config::Config;
use epicdl::quark::EpicProvider;
use std::sync::Arc;
use tokio::sync::OnceCell;

pub(crate) struct AppState {
    // ... existing fields
    pub(crate) epic: OnceCell<Arc<EpicProvider>>,
}

impl AppState {
    pub(crate) async fn epic(&self) -> Result<&Arc<EpicProvider>, String> {
        self.epic
            .get_or_try_init(|| async {
                // Quark passes its own destination to `install()`; the global
                // default only matters for the CLI and for `list-installed`.
                let config = Config::discover().map_err(|error| error.to_string())?;
                EpicProvider::new(config)
                    .await
                    .map(Arc::new)
                    .map_err(|error| error.to_string())
            })
            .await
    }
}
```

Initialize the field with `OnceCell::new()` where `AppState` is built. All
commands use `state.epic().await?`; the first call creates the provider, the
others reuse it.

`Config::discover()` shares `~/.config/epicdl`, so the CLI and Quark use the
same session and install registry. Quark can instead use its own folders:

```rust
let paths = epicdl::config::Paths::at(
    quark_config_dir.join("epicdl"),
    quark_data_dir.join("epicdl"),
    quark_cache_dir.join("epicdl"),
)?;
let config = Config::at(paths, settings);
```

Prefer the shared defaults unless Quark ships a portable mode: a user who signs
in once should not sign in again in the CLI.

## Step 3: migrate the session

Quark already has a direct Epic account (`epic_account`). It also writes a
Legendary `user.json` for the CLI. On the first run after the migration:

```rust
// Preferred: read the existing Legendary/Quark session.
if !provider.api().has_session().await {
    let _ = provider.import_legendary_session().await;
}
```

`import_legendary_session` reads Quark's `legendary/user.json` (absolute or
relative expiry, snake_case or camelCase) and saves `epicdl/session.json` with
mode `0600`.

If the file is gone but `epic_account::connected_account()` has tokens, build
the session directly:

```rust
provider
    .api()
    .set_session(epicdl::auth::Session {
        account_id: account.account_id,
        display_name: account.display_name,
        access_token: account.access_token,
        refresh_token: account.refresh_token,
        expires_at: account.expires_at,
        // No scheduled refresh: the access token is checked against expires_at.
        refresh_expires_at: 0,
        scope: None,
    })
    .await
    .map_err(|error| error.to_string())?;
```

`set_session` persists the session, so this is a one-time import. Keep Quark's
account UI and its `remember_in_credentials` behaviour: the account still owns
the "connected" state; `epicdl` stores the working OAuth session.

Do not keep writing `user.json` after the switch. Remove
`session::write_legendary_session` and its tests once the migration is verified.

## Step 4: replace library sync

Today `sync_provider(Provider::Epic, …)` uses `LegendaryAdapter` and falls back
to `epic_library::library`. Replace both with one source:

```rust
// Replace the Epic arm of `sync_provider` with this helper. The caller is
// already an async Tauri command, so it can await it directly.
async fn sync_epic(
    existing: &[ProviderGame],
    epic: &epicdl::quark::EpicProvider,
) -> Result<(Vec<ProviderGame>, Option<String>), String> {
    let owned = epic
        .sync_owned(false)
        .await
        .map_err(|error| error.to_string())?;
    let installed = epic.sync_installed().await.unwrap_or_default();
    Ok((merge_epicdl(existing, &owned, &installed), None))
}
```

At the call site:

```rust
Provider::Epic => sync_epic(existing, state.epic().await?).await,
```

`sync_owned(false)` reads the metadata cache. A manual "refresh metadata" action
passes `true`; never do it on every start.

`merge_epicdl` is Quark's existing merge logic, with the input type changed:

```rust
use quark::providers::model::{
    CapabilityState, GameCapabilities, InstallState, Provider, ProviderGame,
    ProviderGameKey,
};

fn merge_epicdl(
    existing: &[ProviderGame],
    owned: &[epicdl::quark::QuarkProviderGame],
    installed: &[epicdl::quark::QuarkProviderGame],
) -> Vec<ProviderGame> {
    let mut games: Vec<ProviderGame> = existing
        .iter()
        .filter(|game| game.key.provider == Provider::Epic)
        .cloned()
        .collect();

    for remote in owned {
        let installed = installed
            .iter()
            .find(|game| game.key.product_id == remote.key.product_id);
        let index = games
            .iter()
            .position(|game| game.key.product_id == remote.key.product_id);

        let capabilities = GameCapabilities {
            achievements: capability(&remote.capabilities.achievements),
            cloud_saves: capability(&remote.capabilities.cloud_saves),
        };

        match index {
            Some(index) => {
                // Keep custom_save_paths, quark_game_id and cover: they belong
                // to Quark. Refresh store and install data.
                let game = &mut games[index];
                game.title = remote.title.clone();
                game.owned = remote.owned;
                game.capabilities = capabilities;
                game.last_synced = remote.last_synced;
                if let Some(installed) = installed {
                    game.install_state = install_state(&installed.install_state);
                    game.install_path = installed.install_path.clone();
                    game.install_root = installed.install_root.clone();
                    game.install_exe = installed.install_exe.clone();
                }
            }
            None => {
                let source = installed.unwrap_or(remote);
                games.push(ProviderGame {
                    key: ProviderGameKey {
                        provider: Provider::Epic,
                        product_id: source.key.product_id.clone(),
                    },
                    title: source.title.clone(),
                    owned: true,
                    install_path: source.install_path.clone(),
                    install_root: source.install_root.clone(),
                    custom_save_paths: source.custom_save_paths.clone(),
                    install_state: install_state(&source.install_state),
                    cover_url: source.cover_url.clone(),
                    install_exe: source.install_exe.clone(),
                    quark_game_id: source.quark_game_id.clone(),
                    capabilities,
                    last_synced: source.last_synced,
                });
            }
        }
    }

    // Drop Epic games that are no longer owned, but keep a game that is still
    // installed: a catalog glitch must not erase a local install.
    games.retain(|game| {
        owned.iter().any(|remote| remote.key.product_id == game.key.product_id)
            || game.install_path.as_ref().is_some_and(|path| path.is_dir())
    });
    games
}

fn install_state(state: &epicdl::quark::QuarkInstallState) -> InstallState {
    use epicdl::quark::QuarkInstallState as Q;
    match state {
        Q::NotInstalled => InstallState::NotInstalled,
        Q::Installed => InstallState::Installed,
        Q::Installing => InstallState::Installing,
        Q::Updating => InstallState::Updating,
        Q::Repairing => InstallState::Repairing,
        Q::Failed => InstallState::Failed,
        Q::Unknown => InstallState::Unknown,
    }
}

fn capability(value: &epicdl::quark::QuarkCapability) -> CapabilityState {
    use epicdl::quark::QuarkCapability as C;
    match value {
        C::Supported => CapabilityState::Supported,
        C::Unsupported(reason) => CapabilityState::Unsupported(reason.clone()),
        C::RequiresSetup(reason) => CapabilityState::RequiresSetup(reason.clone()),
        C::Unknown => CapabilityState::Unknown,
    }
}
```

If the installed list fails (registry unreadable), keep the store list and show
the warning; do not erase the library. The current `unwrap_or_default` does
that already.

After the switch, delete `epic_library.rs` or keep it behind a feature flag for
one release. Two sources of truth are how the "installed but not owned" bugs
come back.

## Step 5: install size

Quark checks free disk space before a download. `epic_install_size` currently
runs `legendary info`. Replace it with:

```rust
let size = state.epic().await?.install_size(&product_id).await.ok();
```

This downloads the manifest (a few MB), not the game. It fails cleanly when the
manifest is unavailable. Quark's existing `size.is_none()` error message stays
valid.

## Step 6: install, update, repair

The current install is a `spawn_blocking` closure that runs the Python process,
parses lines and re-syncs `list-installed`. Replace it with an async call:

```rust
use epicdl::install::InstallOptions;
use epicdl::util::{CancelToken, ProgressEvent};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

let provider = state.epic().await?.clone();
let cancel = CancelToken::new();

// Quark's InstallJob currently stores Arc<AtomicBool>. Bridge it:
let bridge = {
    let token = cancel.clone();
    let flag = cancel_for_job.clone();
    tauri::async_runtime::spawn(async move {
        while !flag.load(Ordering::Relaxed) {
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        }
        token.cancel();
    })
};

let progress_sink: epicdl::util::ProgressSink = {
    let progress = progress_for_job.clone();
    Arc::new(move |event: ProgressEvent| {
        let mut current = lock(&progress);
        current.percent = event.percent();
        current.stage = stage_label(&event.stage);
        current.written = Some(event.downloaded_bytes);
        current.total = Some(event.total_bytes);
        current.speed = event.speed_text();
        current.eta = event.eta_text();
    })
};

let mut options = InstallOptions::from_config(provider.api().config());
options.base_path = destination.clone();

let result = provider
    .install(&product_id, options, progress_sink, cancel)
    .await
    .map_err(|error| error.to_string())?;

// The install no longer needs the polling bridge.
bridge.abort();
```

Notes:

- `InstallOptions::base_path` is the folder Quark chose. `epicdl` creates
  `<base_path>/<FolderName or sanitized title>`; pass the same destination
  Quark shows in the UI.
- On update, `epicdl` reuses the recorded root even if `base_path` changed, so
  an update cannot scatter files into a new folder. If the recorded folder is
  gone, Quark should ask the user before a fresh install.
- `install` is also the update path. Compare the installed build with the asset
  build (Quark already has `install_state`); call `install` when `build !=
  installed_build`. There is no separate `update` command in the crate.
- Cancellation returns `Error::Cancelled`. Quark should mark the job
  `"cancelled"`, not `"failed"`, and keep the partial folder. There is no
  byte-range resume journal: the next install truncates changed files and
  downloads their chunks again.
- Do not call `sync_installed` to find the result: `InstallResult.installed` is
  the fresh record. Emit it directly, or re-read the registry once.

Progress mapping for Quark's UI:

| `ProgressEvent.stage` | Suggested French label |
| --- | --- |
| `preparing` | `Préparation…` |
| `downloading` | `Téléchargement` |
| `verifying` | `Vérification` |
| `finishing` | `Finalisation` |
| `done` | `Installation terminée` |

`event.percent()` is `0..=100` when a total is known and `None` otherwise.
`event.speed_text()` and `event.eta_text()` are already human-readable
(`12.40 MiB/s`, `3 min 12 s`). For tests, `percent`, `speed_text` and
`eta_text` are covered in `util`'s unit tests.

Update the cancel bridge if `InstallJob` can be refactored: store an
`epicdl::util::CancelToken` directly and remove the polling task.

## Step 7: launch

Replace `epic_launch_parameters`:

```rust
async fn epic_launch_parameters(
    provider: &epicdl::quark::EpicProvider,
    app_name: &str,
) -> Result<Vec<String>, String> {
    let parameters = provider
        .launch_parameters(app_name, false, Vec::new())
        .await
        .map_err(|error| error.to_string())?;
    Ok(parameters
        .game_parameters
        .into_iter()
        .chain(parameters.egl_parameters)
        .collect())
}
```

The existing call site is synchronous today. Change it to `.await` this async
helper in the launch plan; the Tauri command already runs on the async runtime.
Do not call `block_on` from an async Tauri command.

Behaviour differences:

- `--offline` / `offline: true` skips the exchange code. The game may refuse to
  start; Quark should only offer this when it already does.
- The ownership token is written to the cache directory, not passed on the
  command line. Quark's process listing stays clean.
- The returned arguments contain no bearer token and no password.
- `game_parameters` must come before `egl_parameters`, as in Epic's own order.

For the overlay, replace `LegacyAdapter::eos_overlay_installed_path` and
`enable_eos_overlay`:

```rust
let status = provider.overlay_status(Some(&prefix));
if status.installed || status.overlay_path_in_prefix.is_some() {
    let _ = provider.enable_overlay(&prefix); // best effort before launch
}
```

`overlay_status(Some(prefix))` returns both the shared install and the
per-prefix copy, so Quark's existing "installed globally or in this prefix"
logic becomes one call. `enable_overlay` writes the same Wine registry keys as
Legendary. A failure remains a diagnostic line, never a launch blocker.

## Step 8: cloud saves

Quark's launch plan already resolves a save folder for Ludusavi and runs
`cloud_saves::sync_epic`. Replace the argument-building function with the
provider:

```rust
// Resolve once, for both Ludusavi and Epic.
let target = provider
    .save_target(app_name, Some(&prefix))
    .await
    .map_err(|error| error.to_string())?;

// Use target.path as the Ludusavi custom path.

// After the game exits (or before launch, depending on the current policy):
let report = provider
    .sync_saves(
        epicdl::saves::SaveSyncOptions {
            app_name: app_name.to_string(),
            wine_prefix: Some(prefix.clone()),
            save_path: custom_path.clone(), // Quark's per-game override
            force_upload: false,
            force_download: direction == SyncDirection::DownloadOnly,
            backup: true,
            dry_run: false,
        },
        progress_sink,
        cancel,
    )
    .await
    .map_err(|error| error.to_string())?;
```

Mapping from Quark's current `SyncDirection`:

| Quark | `force_upload` | `force_download` |
| --- | --- | --- |
| `Both` | false | false |
| `DownloadOnly` | false | true |

Quark has no upload-only direction. For a manual upload, call the CLI's
`epicdl saves upload` semantics through `saves::upload`, or add a dedicated
`force_upload` action in the UI.

`SaveSyncReport` gives `action` (`download` / `upload` / `none`),
`files_downloaded`, `files_uploaded`, `bytes`, `backup_path`, and both
timestamps. Use those for the toast instead of parsing stdout.

Important differences from `legendary sync-saves`:

- `epicdl` resolves `{appdata}`, `{userdir}`, `{usersavedgames}`, `{locallow}`
  and `{roaming}` through the prefix's `Shell Folders`, not only by assuming
  `drive_c/users/steamuser`. Quark must pass the real prefix; do not rely on
  `$WINEPREFIX` when the game uses a per-game prefix.
- An empty local folder has no files to upload: `upload` returns an error
  instead of creating an empty cloud version. If a game can legitimately clear
  all saves, keep the previous cloud version rather than forcing an empty
  upload.
- Downloads back up the local folder when `backup: true`; keep Quark's backup
  setting mapped to it.
- Symlinks are skipped on upload and rejected on download.

## Step 9: achievements and playtime

```rust
let achievements = provider.achievements(&app_name).await?;
let playtime = provider.playtime(&app_name).await?;
```

`QuarkAchievementInfo` has `total`, `unlocked` and `rows`; each row has `key`,
`id`, `name`, `description`, `unlocked`, `progress`, `session`, `rarity`,
`icon_url` and `icon_path`. That is the shape Quark's `AchievementInfo`
consumes; map it once and delete the JSON parser for
`legendary achievements`.

Playtime is a single `u64` in seconds. Quark currently sends its own playtime;
keep that as the authoritative value and use Epic's only for display. Do not
write Epic playtime back; the library service endpoint is read-only.

## Step 10: remove Legendary

After the four paths above are live:

1. Delete `src/providers/legendary.rs` and its tests.
2. Remove `pub mod legendary` and every `legendary::` use from
   `src/providers/mod.rs`, `cloud_saves.rs`, `achievements.rs`, `playtime.rs`.
3. Remove `ManagedToolId::Legendary` from `tools.rs`, its asset selection,
   install checks and tests. Keep `Gogdl` and `Ludusavi`.
4. Remove `legendary_ready` from `ProvidersContext` and the UI. Replace the
   "Legendary ready" pill with "Epic session active".
5. Remove Python detection from the requirements screen and packaging docs.
6. Remove the Legendary download/update command and its UI action.
7. Keep a one-release migration that reads `legendary user.json` and imports it;
   delete the reader in the next release.
8. Delete the direct `epic_library.rs` fallback once the provider sync is
   verified.

`quark-tauri` commands to update:

- `provider_sync` → async provider call
- `provider_install_info` → `install_size`
- `provider_install` → `provider.install`
- `epic_overlay_install` → `provider.install_overlay`
- `epic_overlay_status` → `provider.overlay_status`
- `provider_login` / `provider_disconnect` → keep Quark's account flow; call
  `provider.api().logout().await` on disconnect
- `connection_diagnostics` → report the session state instead of the tool file

## Command mapping

| Old `legendary` call | New call |
| --- | --- |
| `legendary auth` | `provider.sign_in_with_code(code)` or Quark's OAuth UI |
| `legendary list --json` | `provider.sync_owned(false)` |
| `legendary list-installed --json` | `provider.sync_installed()` / `list_installed()` |
| `legendary info APP` | `provider.api().game(APP)` / `install_size(APP)` |
| `legendary install APP` | `provider.install(APP, options, progress, cancel)` |
| `legendary update APP` | `provider.install(...)` (same path) |
| `legendary uninstall APP` | `provider.uninstall(APP, keep_files)` |
| `legendary verify-game APP` | `provider.verify(APP)` |
| `legendary repair APP` | `provider.repair(APP, progress, cancel)` |
| `legendary launch APP --json` | `provider.launch_parameters(APP, offline, args)` |
| `legendary sync-saves APP` | `provider.sync_saves(options, progress, cancel)` |
| `legendary achievements APP --json` | `provider.achievements(APP)` |
| `legendary playtime --json` | `provider.playtime(APP)` |
| `legendary eos-overlay install` | `provider.install_overlay(None, progress, cancel)` |
| `legendary eos-overlay enable` | `provider.enable_overlay(prefix)` |

## What Quark gains

- No Python, no zipapp, no GitHub tool download for Epic.
- One session store and one library source.
- Real byte progress, speed and ETA for installs, repairs and saves.
- Cooperative cancellation that does not kill a process mid-write.
- Manifest-level verify/repair instead of re-downloading the game.
- Wine-aware save paths, so Proton prefixes work without hardcoded
  `steamuser`.
- Typed errors (`Cancelled`, `NotSignedIn`, `Unsupported`) instead of parsing
  stderr in six languages.
- Same code path for the CLI, so a bug reported in Quark can be reproduced
  with `epicdl` and vice versa.

## Test plan

Unit tests in `epicdl` already cover manifests, chunks, saves, install safety
and launch order. Quark still needs these integration checks:

1. Fresh account: Quark login → sync → 200+ games with covers.
2. Migrated account: existing `legendary/user.json` → no second login.
3. Install a small game → progress reaches 100 %, registry entry, executable
   exists, launch works.
4. Cancel at 50 % → job shows cancelled, no registry entry, retry succeeds.
5. Update a game → only changed files are replaced, old files removed.
6. Verify after deleting one file → repair restores it.
7. Uninstall → game folder removed, root and home preserved.
8. Save upload → second prefix download → files identical, timestamps stable.
9. Achievement page for a game with zero achievements → empty state, no error.
10. Overlay install → status in prefix, enable → launch → overlay present.

## Rollout

Ship in three steps:

1. **Shadow**: add `epicdl` and show its sync count in diagnostics. No writes.
2. **Switch**: use it for sync, install, launch, saves, achievements. Keep a
   setting that restores Legendary for one release.
3. **Remove**: delete the adapter, the tool entry, Python checks and the
   setting.

Do not ship steps 1 and 3 together: the migration path is the part that needs
real user data.
