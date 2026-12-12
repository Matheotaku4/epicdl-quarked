# epicdl

**A native Rust Epic Games client for Linux, built for Quark.**

`epicdl` replaces the Python [Legendary](https://github.com/legendary-gl/legendary) CLI inside
[Quark](https://github.com/Matheotaku4/Quark). Authentication, the owned library, Windows game
installation, launch parameters, Epic cloud saves, achievements, playtime and the EOS overlay all
run in one Linux binary. Quark does not need Python, a managed Legendary download, a subprocess
or a call to `legendary.gl` at runtime.

> **Platform:** Linux x86_64 only. There is no Windows or macOS build and none is planned.
> Windows *games* are supported: they are installed on Linux and run through Proton, Wine or
> umu-launcher, exactly like the rest of Quark's library.

**Status:** 0.1.0, first release. The library, installer, manifest format, cloud saves and
achievement merge are covered by unit tests. Live Epic endpoints cannot be tested without a real
account, so treat the first signed-in runs as validation.

---

## Contents

- [Why this project exists](#why-this-project-exists)
- [Features](#features)
- [Requirements](#requirements)
- [Install](#install)
- [First run: sign in](#first-run-sign-in)
- [Commands](#commands)
- [Installing and updating games](#installing-and-updating-games)
- [Launching games](#launching-games)
- [Cloud saves](#cloud-saves)
- [Achievements and playtime](#achievements-and-playtime)
- [Epic Online Services overlay](#epic-online-services-overlay)
- [Using the Rust library](#using-the-rust-library)
- [Using epicdl from Quark](#using-epicdl-from-quark)
- [Files and paths](#files-and-paths)
- [Machine-readable output](#machine-readable-output)
- [Security](#security)
- [Architecture](#architecture)
- [Known limitations](#known-limitations)
- [Development](#development)
- [Licence](#licence)

---

## Why this project exists

Quark used Legendary for every Epic action that needed more than a token:

| Action | Before | With `epicdl` |
| --- | --- | --- |
| Sign in | Quark OAuth + Legendary `user.json` | `epicdl` session, with one-command Legendary import |
| Owned library | `legendary list --csv` and parsed CSVs | native assets + catalog API |
| Install | `legendary install` subprocess | native chunk downloader |
| Launch | `legendary launch --json` | native launch parameters, exchange code included |
| Achievements | `legendary achievements --json` | native GraphQL merge |
| Playtime | Quark reads Legendary's token file | native library-service call |
| Cloud saves | `legendary sync-saves` | native manifest/chunk save sync |
| EOS overlay | `legendary eos-overlay` | native overlay install + Wine registry |

The rewrite removes the external project from Quark's dependency graph. Quark links the crate,
holds one `EpicProvider` in its state, and gets the same data as typed Rust values or compatible
JSON. See [Using epicdl from Quark](#using-epicdl-from-quark) and
[docs/QUARK-INTEGRATION.md](docs/QUARK-INTEGRATION.md).

The CLI still exists for debugging, scripts and headless systems. It is not required for Quark.

---

## Features

### Accounts and library

- Epic OAuth sign-in with an authorization code from Epic's own login page.
- Automatic access-token refresh; refresh tokens are rotated and saved atomically.
- Migration from an existing Quark/Legendary `user.json` (`epicdl auth import-legendary`).
- Owned Windows library from Epic's launcher assets endpoint.
- Batched catalog metadata (title, images, cloud-save folder, categories) with an on-disk cache.
- JSON output for every query command.

### Games, installation and integrity

- Native Epic binary manifest parser: metadata, chunk list, file list, custom fields, symlinks,
  install tags signed as executable.
- Manifest versions 18 to 24, including **encrypted manifests** (feature level 24) and
  **encrypted chunks** (feature level 22+).
- Concurrent chunk downloader with retries, per-chunk SHA-1 verification and bounded memory.
- Files are assembled with positional writes; every unique chunk is fetched once.
- Install, update, verify, repair and uninstall.
- Update reuses the existing install path and removes files that the new build dropped.
- Path traversal protection for every manifest filename and symlink.
- Full install is recorded in a local registry and a per-game metadata file.

### Launch

- Fresh Epic exchange code for online play.
- Ownership token (`-epicovt`) for the titles that require it.
- Account id, display name, sandbox, locale and `-EpicPortal` arguments.
- `--offline` mode for games that allow it.
- Quark builds its Proton/umu command; `epicdl` supplies the arguments and the working directory.

### Cloud saves

- Lists Epic cloud save versions, newest first.
- Downloads a save and restores file modification times from the save timestamp.
- Packs and uploads a local folder as a new Epic save version.
- Two-way sync: local newer uploads, cloud newer downloads, timestamps within 60 seconds are in sync.
- Resolves Epic folder templates (`{appdata}`, `{userdir}`, `{usersavedgames}`, `{userprofile}`,
  `{installdir}`, `{epicid}`, `{locallow}`, `{roaming}`) against a Wine/Proton prefix.
- Reads `Shell Folders` from `user.reg`, and falls back to Proton's `drive_c/users/steamuser` layout.
- Honours `CloudIncludeList` and `CloudExcludeList`.
- Copies the local folder to `save-backups/` before a download replaces it.

### Achievements and playtime

- Merges Epic achievement definitions with the player's unlock records.
- Unlocked/locked names, descriptions, icons, rarity, XP, tier progress and unlock date.
- Hidden achievements keep Epic's masked name until unlocked.
- Playtime comes from Epic's library service; no local estimate is invented.

### EOS overlay

- Installs the Epic Online Services overlay through the same verified downloader.
- Enables it per Wine/Proton prefix through `HKCU\Software\Epic Games\EOS`.
- Detects an overlay already installed inside a prefix by the Epic Games Launcher.

### Quark integration

- `epicdl::quark::EpicProvider`: one object for Quark's Epic provider.
- `QuarkProviderGame`, `QuarkCapability`, `QuarkAchievementInfo` serialize with Quark's exact field
  and enum shapes.
- Progress and cancellation are passed as callbacks (`ProgressSink`, `CancelToken`).
- No managed-tool download, no Python, no `legendary` executable.

### Not included

- Delta patching. Updates download the new build's chunks; there is no reuse of the old build.
- Automatic DLC installation. Quark already used `--skip-dlcs`; DLC apps are filtered from the
  library like before.
- Ubisoft Connect / EA App activation. Those titles have no Epic download and are refused.
- Epic Games Launcher import/export (`egl-sync`), CrossOver support and Vulkan overlay layers.
- A GUI. Quark is the GUI.

---

## Requirements

**To run**

- Linux x86_64 (glibc 2.17+ or the static release binary).
- Network access to Epic's public services and CDN.
- Wine, Proton or umu-launcher *only to play* Windows games. `epicdl` does not bundle them.

**To build**

- Rust 1.85 or newer.
- A C toolchain (`gcc` or `musl-gcc`).
- No OpenSSL development package: TLS uses `rustls`.

---

## Install

### Release binary

Download the archive from the latest release and verify it:

```shell
sha256sum -c epicdl-0.1.0-linux-x86_64.tar.gz.sha256
tar -xzf epicdl-0.1.0-linux-x86_64.tar.gz
install -Dm755 epicdl-0.1.0-linux-x86_64/epicdl ~/.local/bin/epicdl
epicdl --version
```

The release is a static musl build: it runs without a Rust toolchain and without Python.

### Build from source

```shell
git clone https://github.com/Matheotaku4/epicdl-quarked.git
cd epicdl-quarked
cargo build --release --locked
./target/release/epicdl --version
```

Static build:

```shell
rustup target add x86_64-unknown-linux-musl
sudo apt-get install musl-tools
cargo build --release --locked --target x86_64-unknown-linux-musl
```

### Try it without an account

```shell
epicdl status
epicdl --help
epicdl install --help
```

---

## First run: sign in

`epicdl` signs in with Epic's normal authorization-code flow. No password ever passes through
`epicdl` or Quark.

```shell
epicdl auth url
```

1. Open the printed URL.
2. Sign in with Epic.
3. The page shows a JSON response. Copy the `authorizationCode` value.
4. Run:

```shell
epicdl auth login --code "PASTE_THE_CODE"
```

Or let the command prompt you:

```shell
epicdl auth login
```

Check the result without printing tokens:

```shell
epicdl auth status
```

### Migrate from Quark or Legendary

If Quark already wrote a session for Legendary, import it. No second sign-in is needed:

```shell
epicdl auth import-legendary
```

The importer checks, in order:

1. `$EPICDL_LEGENDARY_SESSION`
2. `~/.config/quark/legendary/user.json`
3. `$LEGENDARY_CONFIG_PATH/user.json`
4. `~/.config/legendary/user.json`

Tokens are stored in `~/.config/epicdl/session.json` with mode `0600`.

### Sign out

```shell
epicdl auth logout
```

---

## Commands

| Command | What it does |
| --- | --- |
| `epicdl auth url` | Print the Epic login URL. |
| `epicdl auth login [--code CODE]` | Exchange an authorization code. |
| `epicdl auth import-legendary` | Reuse Quark's or Legendary's session. |
| `epicdl auth status` | Show the account and token state. |
| `epicdl auth logout` | Delete the local session. |
| `epicdl list [--refresh]` | List owned Windows games. |
| `epicdl info APP` | Show metadata, version, cloud-save folder and cover. |
| `epicdl install APP [OPTIONS]` | Download and install a game. |
| `epicdl update APP` | Install a newer build, or report that it is current. |
| `epicdl list-installed` | List games installed by `epicdl`. |
| `epicdl verify APP` | Hash installed files against the manifest. |
| `epicdl repair APP` | Re-download only the broken files. |
| `epicdl uninstall APP [--keep-files]` | Remove a game and its record. |
| `epicdl launch APP` | Print launch parameters. |
| `epicdl launch APP --run --wine WINE` | Start the game through Wine. |
| `epicdl achievements APP` | Show achievement progress. |
| `epicdl playtime APP` | Show Epic playtime. |
| `epicdl saves list APP` | List cloud save versions. |
| `epicdl saves download APP` | Download the newest cloud save. |
| `epicdl saves upload APP` | Upload the local save folder. |
| `epicdl saves sync APP` | Upload or download, whichever is newer. |
| `epicdl saves delete APP --keep N` | Delete old cloud save versions. |
| `epicdl overlay install` | Install the EOS overlay. |
| `epicdl overlay enable PFX` | Enable the overlay in a Wine prefix. |
| `epicdl overlay disable PFX` | Remove the overlay registration. |
| `epicdl overlay status [PFX]` | Show overlay state. |
| `epicdl status` | Account, paths, install count and overlay state. |

All commands accept `--json` for machine-readable output. Progress is written to stderr, never
mixed with the result on stdout.

---

## Installing and updating games

```shell
epicdl list
epicdl info "world of goo"
epicdl install "world of goo" --base-path ~/Games
```

Install options:

| Option | Default | Meaning |
| --- | --- | --- |
| `--base-path PATH` | `~/Games` (`install_dir`) | Root that contains the game folder. |
| `--folder NAME` | catalog `FolderName` or title | Override the folder name. |
| `--workers N` | 8 | Concurrent chunk downloads (1–32). |
| `--force` | off | Re-download even when the build is current. |
| `--verify` | off | Hash every file after installation. |

The install flow:

1. Fetch the launcher asset for the app (namespace and catalog item).
2. Download the binary manifest from the first working CDN and check its SHA-1.
3. Parse the manifest and decrypt encrypted manifests with the launcher secrets.
4. Create and size the target files.
5. Download each unique chunk with retries, verify its SHA-1, then write all file parts.
6. Set executable bits, create symlinks, remove files dropped by the new build.
7. Write `.epicdl/manifest.bin`, `.epicdl/install.json` and the install registry entry.

An interrupted install leaves partial files but no registry entry. Running `epicdl install APP`
again truncates and retries. `epicdl repair APP` is the targeted option when the game is already
recorded.

### Update

```shell
epicdl update "world of goo"
```

`update` compares the installed version with Epic's current asset build. If they match, it does
nothing. Otherwise it reuses the original install root and folder and downloads the new build.
Files that disappeared from the new manifest are deleted after the new files are written.

### Verify and repair

```shell
epicdl verify "world of goo"
epicdl repair "world of goo"
```

`verify` checks every file's SHA-1 against the stored manifest and reports missing files,
corrupted files and wrong symlinks. `repair` downloads only the chunks used by the broken files.

`verify --json` returns:

```json
{
  "checked": 1823,
  "missing": ["Binaries/Game-Win64-Shipping.exe"],
  "corrupted": [],
  "symlink_mismatch": []
}
```

### Uninstall

```shell
epicdl uninstall "world of goo"
epicdl uninstall "world of goo" --keep-files
```

Deletion is confined to the install root recorded at install time. A game folder cannot be the
root itself, the home directory or one of its parents.

---

## Launching games

`epicdl` prepares the same arguments the Epic Games Launcher gives a game:

```
-AUTH_LOGIN=unused
-AUTH_PASSWORD=<short-lived exchange code>
-AUTH_TYPE=exchangecode
-epicapp=<app name>
-epicenv=Prod
-EpicPortal
-epicusername=<display name>
-epicuserid=<account id>
-epiclocale=<locale>
-epicsandboxid=<namespace>
[-epicdeploymentid=<deployment>]
[-epicovt=<ownership token file>]
```

Machine-readable launch data for Quark's Proton runner:

```shell
epicdl launch "world of goo" --json
```

```json
{
  "game_parameters": [],
  "egl_parameters": ["-AUTH_LOGIN=unused", "..."],
  "game_executable": "Binaries/Game.exe",
  "game_directory": "/home/user/Games/World of Goo",
  "working_directory": "/home/user/Games/World of Goo/Binaries",
  "account_id": "…",
  "display_name": "…",
  "namespace": "…",
  "offline": false,
  "requires_ot": false,
  "user_parameters": []
}
```

Start it directly through Wine:

```shell
epicdl launch "world of goo" --run --wine /usr/bin/wine
```

For Proton, umu-launcher, GameMode, MangoHud or gamescope, use Quark: it builds the command and
appends the two parameter lists after the executable.

Offline mode:

```shell
epicdl launch "world of goo" --offline --json
```

Offline mode sends an empty `AUTH_PASSWORD`. Games that require Epic authentication may refuse to
start; `info` shows whether the catalog allows offline play.

> `--json` includes the short-lived exchange code. Treat the output as sensitive and do not paste
> it into issues.

---

## Cloud saves

Epic stores a cloud save as a normal manifest plus chunks:

```
savesync/<account>/<app>/manifests/2026.01.02-03.04.05.manifest
savesync/<account>/<app>/ChunksV4/<group>/<hash>_<guid>.chunk
```

### List

```shell
epicdl saves list "world of goo"
```

### Sync

```shell
epicdl saves sync "world of goo"
```

The command resolves the save folder from the game's `CloudSaveFolder` metadata and the current
Wine/Proton prefix, then:

- local folder empty, cloud has a save → **download**
- local save newer than the newest cloud manifest → **upload**
- cloud newer than the local folder → **download**
- timestamps less than 60 seconds apart → **already in sync**

`sync` always backs up the local folder before a download replaces files, because it can also
remove files that the cloud version no longer lists. The backup goes to
`~/.local/share/epicdl/save-backups/<app>/<timestamp>/`. A direct `saves download --backup`
creates the same backup.

### Prefix resolution

Pass the prefix Quark is using:

```shell
epicdl saves sync "world of goo" --prefix ~/.local/share/quark/prefixes/world-of-goo
```

If `--prefix` is absent, `epicdl` reads in order:

1. `$WINEPREFIX`
2. `$STEAM_COMPAT_DATA_PATH/pfx`
3. `~/.wine`, when it exists

Inside the prefix, `epicdl` reads
`HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Shell Folders` from `user.reg`.
Without a registry it uses `drive_c/users/<user>/AppData/Local`, `Documents`, `Saved Games` and
`AppData/Roaming`.

Example game metadata: `CloudSaveFolder = {appdata}/World of Goo/Saves` becomes
`<prefix>/drive_c/users/steamuser/AppData/Local/World of Goo/Saves`.

### Download, upload, force

```shell
epicdl saves download "world of goo" --backup
epicdl saves download "world of goo" --manifest 2026.01.02-03.04.05.manifest
epicdl saves upload "world of goo"
epicdl saves sync "world of goo" --force-download
epicdl saves sync "world of goo" --force-upload
epicdl saves sync "world of goo" --dry-run
```

`--path` overrides the save folder with an absolute host path. It is useful for games whose
metadata is missing or wrong:

```shell
epicdl saves sync "world of goo" --path "/mnt/games/prefix/drive_c/users/steamuser/AppData/Local/World of Goo"
```

### Filters

Epic's `CloudIncludeList` and `CloudExcludeList` are applied while packing. Patterns are suffixes,
directory prefixes (`Saves/`) or shell wildcards (`*.sav`). To preview the selection, use the
library's `saves::package_preview`.

---

## Achievements and playtime

```shell
epicdl achievements "world of goo"
epicdl achievements "world of goo" --json
```

```
52 / 120 achievements unlocked
[x] First steps (81.2%)
    Move for the first time.
[ ] Collector (12.0%)
    Collect five objects.
```

The data is merged from Epic's two GraphQL queries:

- definitions: names, descriptions, icons, rarity, XP, hidden flag
- player records: unlocked flag, progress, unlock date

A game without achievements returns a clear error; a new account with no player record shows all
achievements locked.

```shell
epicdl playtime "world of goo"
epicdl playtime "world of goo" --json
```

Playtime is the value Epic publishes for the artifact. `epicdl` does not add local session time.

---

## Epic Online Services overlay

The overlay is a separate Epic download (app `98bc04bc842e4906993fd6d6644ffb8d`). Install it once,
then enable it in each prefix:

```shell
epicdl overlay install
epicdl overlay enable ~/.local/share/quark/prefixes/world-of-goo
```

Check it:

```sh
epicdl overlay status ~/.local/share/quark/prefixes/world-of-goo
```

`enable` writes:

```reg
[Software\\Epic Games\\EOS]
"OverlayPath"="Z:/home/user/.local/share/epicdl/tools/eos_overlay"
```

Remove the registration:

```shell
epicdl overlay disable ~/.local/share/quark/prefixes/world-of-goo
```

The overlay must be installed before it can be enabled. The prefix must contain `user.reg`; start
the game once if it does not.

---

## Using the Rust library

Add the crate from Git while the project is not on crates.io:

```toml
[dependencies]
epicdl = { git = "https://github.com/Matheotaku4/epicdl-quarked", tag = "v0.1.0" }
```

```rust
use epicdl::quark::EpicProvider;
use epicdl::util::{no_progress, CancelToken};
use epicdl::Config;

#[tokio::main]
async fn main() -> epicdl::Result<()> {
    let provider = EpicProvider::new(Config::discover()?).await?;
    for game in provider.sync_owned(true).await? {
        println!("{} ({})", game.title, game.key.product_id);
    }
    Ok(())
}
```

Install with progress and cancellation:

```rust
use epicdl::install::InstallOptions;
use epicdl::util::{ProgressEvent, CancelToken};
use std::sync::Arc;

let progress = Arc::new(|event: ProgressEvent| {
    // Forward to Quark's transfer list: stage, percent, bytes, speed.
    println!("{:?} {}/{}", event.stage, event.downloaded_bytes, event.total_bytes);
});
let cancel = CancelToken::new();
provider
    .install("world of goo", InstallOptions::from_config(provider.api().config()), progress, cancel)
    .await?;
```

Full API: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) and the rustdoc comments in `src/`.

---

## Using epicdl from Quark

Quark should depend on the crate and keep one `EpicProvider` in its state. The current
`src/providers/legendary.rs` adapter and the managed Legendary tool can then be deleted.

```toml
# quark/Cargo.toml
epicdl = { git = "https://github.com/Matheotaku4/epicdl-quarked", tag = "v0.1.0" }
```

```rust
// src/providers/epic.rs
use epicdl::quark::{EpicProvider, QuarkProviderGame};

pub struct EpicState {
    provider: EpicProvider,
}

impl EpicState {
    pub async fn sync(&self) -> Result<Vec<QuarkProviderGame>, String> {
        self.provider
            .sync_owned(false)
            .await
            .map_err(|error| error.to_string())
    }
}
```

`QuarkProviderGame` has the same field names and JSON shapes as Quark's `ProviderGame`; the
migration guide shows the four-line `From` conversion. Replace the old subprocess calls:

| Quark today | `epicdl` |
| --- | --- |
| `LegendaryAdapter::sync_owned` | `provider.sync_owned(refresh)` |
| `LegendaryAdapter::sync_installed` | `provider.sync_installed()` |
| `LegendaryAdapter::install_args` + runner | `provider.install(...)` |
| `LegendaryAdapter::launch_parameters` | `provider.launch_parameters(...)` |
| `achievements::epic_achievements` | `provider.achievements(...)` |
| `playtime::fetch` | `provider.playtime(...)` |
| `cloud_saves::sync_epic` | `provider.save_target(prefix)` / `provider.sync_saves(...)` |
| EOS overlay commands | `provider.install_overlay(...)` / `enable_overlay(prefix)` |

Quark's existing OAuth screen can keep working. Write its session into `epicdl` with
`provider.api().set_session(epicdl::Session { ... })`, or let `epicdl` import Legendary's
`user.json` once. Read [docs/QUARK-INTEGRATION.md](docs/QUARK-INTEGRATION.md) for the complete
patch plan, type conversion and test checklist.

---

## Files and paths

| Path | Contents |
| --- | --- |
| `~/.config/epicdl/session.json` | Epic OAuth session, mode `0600`. |
| `~/.config/epicdl/config.json` | Install root, workers, locale, country, label, CDN option. |
| `~/.local/share/epicdl/installed.json` | Install registry. |
| `~/.local/share/epicdl/metadata/` | Cached catalog metadata per app. |
| `~/.local/share/epicdl/save-backups/` | Local copies made before a cloud download. |
| `~/.local/share/epicdl/tools/eos_overlay/` | EOS overlay files. |
| `~/.cache/epicdl/ovt/` | Short-lived ownership token files. |
| `<game>/.epicdl/manifest.bin` | Manifest used by `verify` and `repair`. |
| `<game>/.epicdl/install.json` | Per-game install record. |

Every path can be moved:

| Variable | Effect |
| --- | --- |
| `EPICDL_CONFIG_DIR` | Replaces `~/.config/epicdl`. |
| `EPICDL_DATA_DIR` | Replaces `~/.local/share/epicdl`. |
| `EPICDL_CACHE_DIR` | Replaces `~/.cache/epicdl`. |
| `EPICDL_LEGENDARY_SESSION` | Explicit `user.json` to import. |
| `EPICDL_CLIENT_ID` / `EPICDL_CLIENT_SECRET` | Override the public Epic launcher credentials. |

Settings file:

```json
{
  "install_dir": "/home/user/Games",
  "max_workers": 8,
  "locale": "en-US",
  "country": "US",
  "platform": "Windows",
  "label": "Live",
  "disable_https": false,
  "preferred_cdn": null,
  "fetch_metadata": true
}
```

`disable_https` downgrades chunk and manifest URLs to HTTP for a LAN cache (for example
Lancache). It does not affect authenticated API calls. `preferred_cdn` moves matching hosts to the
front of the CDN list.

---

## Machine-readable output

Every command supports `--json`. Results go to **stdout**; progress goes to **stderr** as one JSON
object per line:

```json
{"event":"progress","stage":"downloading","current":42,"total":610,"downloaded_bytes":50331648,"total_bytes":1503238553,"percent":3.3,"bytes_per_second":8123456,"file":"ChunksV4/42/1234_ABCD.chunk","message":null}
```

Exit codes:

- `0` success
- `1` error (message on stderr)

The CLI prints errors as `error: …`; the Rust API returns `epicdl::Error` variants, so Quark can
show a translated message without parsing text.

---

## Security

- No password is handled by `epicdl`. Only Epic's OAuth code and tokens.
- `session.json` and ownership tokens are written atomically with mode `0600`.
- Tokens are never logged.
- Manifest filenames, symlink targets and save paths are checked against path traversal.
- Uninstall refuses to delete outside the recorded install root, the root itself, the home
  directory or a parent of the home directory.
- Download URLs must be HTTP(S); chunks and manifests are hash-checked.
- Cloud-save downloads are SHA-1 checked before they replace local files, and can be backed up.
- `disable_https` is opt-in and documented; use it only on a trusted LAN.
- No telemetry. Epic API calls go directly from your machine to Epic.

Report a vulnerability as described in [SECURITY.md](SECURITY.md).

---

## Architecture

```
Epic services ──HTTP──> api.rs ──> models.rs
                        │
          ┌─────────────┼───────────────┬──────────────┬─────────────┐
          v             v               v              v             v
       auth.rs      manifest/        install.rs     saves.rs    achievements.rs
      session      chunk codec      downloader      cloud sync    GraphQL merge
                                        │
                                        v
                                    quark.rs  ──> Quark's Epic provider
```

- `auth.rs` + `api.rs`: OAuth, refresh, assets, catalog, manifests, GraphQL, playtime, saves.
- `manifest/`: bounds-checked parser and writer; encrypted manifest/chunk support.
- `install.rs`: chunk planning, concurrent download, positional file writes, verify/repair,
  registry and safe uninstall.
- `saves.rs`: Wine path resolution, packaging, upload, download, sync and backups.
- `quark.rs`: Quark-shaped data and one provider facade.
- `main.rs`: CLI only; no business logic.

Design notes, format details and the error/cancellation model are in
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

---

## Known limitations

- **Linux only.** Windows and macOS are out of scope. Windows games run through Wine or Proton.
- **No delta patching.** An update downloads all chunks of the new build.
- **No DLC auto-install.** Base games only, matching Quark's old `--skip-dlcs` behaviour.
- **No Ubisoft/EA activation.** Third-party-managed apps are refused with a clear message.
- **No EGL import/export, CrossOver, or Vulkan overlay layers.**
- **Encrypted manifests** are supported only when Epic publishes the matching secrets in the
  launcher asset response (the normal case). Without a secret, the error names the missing key.
- **Live validation is pending.** The formats and merge logic are unit-tested; a real Epic account
  is required to exercise the endpoints end to end.
- **Concurrent CLI processes** are not file-locked. Quark uses one process with up to three
  concurrent installs; the registry writes are mutex-protected inside that process.
- **Cloud-save timestamps** are compared to manifest names, like Legendary/Epic. A machine with a
  badly wrong clock can choose the wrong side; use `--force-download` or `--force-upload`.

---

## Development

```shell
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
cargo build --release --locked
```

Tests cover:

- manifest and chunk round-trips, corruption, traversal
- encrypted manifest decryption
- launch argument parsing and ordering
- install verification, stale-file removal, safe paths
- cloud-save packaging/reassembly, filters, timestamps, Wine registry and templates
- achievement merge and Quark type shapes
- session storage and Legendary import

The release workflow (`.github/workflows/release.yml`) builds a static
`x86_64-unknown-linux-musl` binary on every `v*` tag, checks its SHA-256 and publishes the archive
with generated release notes. A push to the `release` branch does the same and creates the tag from
`Cargo.toml`; use it when protected tag pushes are unavailable.

---

## Licence

MIT. See [LICENSE](LICENSE).

`epicdl` is an independent client. It is not affiliated with Epic Games. Use it only with games
you own. It does not bypass store protections or DRM.
