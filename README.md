# epicdl-quarked

A from-scratch Rust client for Epic Games on Linux. It downloads Windows Epic
games, synchronizes cloud saves, reads achievements and playtime, and prepares
the launch parameters Epic titles expect.

`epicdl-quarked` is part of the [Quark](https://github.com/Matheotaku4/Quark)
ecosystem. It is both:

- **`epicdl`** — an async Rust library that Quark calls in-process, without
  Python and without parsing another program's output;
- **`epicdl`** — a command-line program for scripts, debugging and headless
  systems.

> **Platform:** Linux x86_64 only. There is no Windows or macOS build and no
> plan to add one. Games themselves are the **Windows** builds and are meant to
> run through Proton, Wine or another compatibility layer managed by Quark.

> **Status:** 0.1.1. The manifest, chunk, install, cloud-save, launch and
> Quark-shape paths are covered by unit tests. A real Epic account is required
> for the live endpoints. See [Limitations](#limitations).

---

## Contents

- [Why this project exists](#why-this-project-exists)
- [Features](#features)
- [Install](#install)
- [Quick start](#quick-start)
- [Command reference](#command-reference)
- [Use it as a Rust library](#use-it-as-a-rust-library)
- [Quark integration](#quark-integration)
- [How a download works](#how-a-download-works)
- [Files and state](#files-and-state)
- [Cloud save rules](#cloud-save-rules)
- [Achievements and playtime rules](#achievements-and-playtime-rules)
- [Security](#security)
- [Troubleshooting](#troubleshooting)
- [Development](#development)
- [Limitations](#limitations)
- [License and credits](#license-and-credits)

---

## Why this project exists

Quark used the Python [Legendary](https://github.com/legendary-gl/legendary)
CLI for every Epic action that needed more than a token. That forced Quark to:

- require a Python interpreter and a downloaded zipapp;
- start a process for every library, install, launch and save operation;
- parse human-readable stdout for progress, sizes and errors;
- keep two Epic sessions: Quark's OAuth account and Legendary's `user.json`;
- duplicate Epic library and playtime calls in Rust because the CLI did not
  expose them cleanly.

`epicdl-quarked` removes that coupling. The library owns the whole Epic session,
owned library, manifests, chunk downloads, cloud saves, achievements, playtime
and the EOS overlay. Quark can depend on it directly, and the CLI stays
available for debugging and for users who do not want a Rust dependency.

The complete migration plan is in
[docs/QUARK-INTEGRATION.md](docs/QUARK-INTEGRATION.md).

---

## Features

| Area | What it does |
| --- | --- |
| Authentication | Epic authorization code, automatic refresh, atomic `0600` session, Legendary/Quark `user.json` import |
| Library | Owned Windows apps, batched catalog metadata, covers, cloud-save metadata and an on-disk cache |
| Manifests | Binary Epic manifests 18–24, encrypted manifests, encrypted chunks, full file and chunk lists |
| Downloads | Concurrent chunks, retries on every CDN, SHA-1 verification, bounded memory, positional writes |
| Install | Install, update, verify, repair and safe uninstall, with a local registry and per-game state |
| Launch | Exchange code, ownership token, sandbox, account, locale and deployment arguments |
| Cloud saves | List, download, upload, two-way sync, backups, Wine/Proton `Shell Folders`, include/exclude filters |
| Achievements | Definition and player-record merge, hidden rows, progress, rarity, icons and XP |
| Playtime | Reads the value Epic publishes for the app; does not invent local time |
| EOS overlay | Install once, enable or disable per Wine prefix, detect a Launcher copy in the prefix |
| Quark | `EpicProvider` and serialized types that match Quark's provider model |
| CLI | Typed errors, JSON output, JSON-lines progress on stderr and cooperative cancellation |

### Not included

- Delta patching. An update downloads the new build's chunks.
- Automatic DLC installation. Base games only, like Quark's old `--skip-dlcs`.
- Ubisoft Connect / EA App activation. Those titles are refused.
- EGL import/export, CrossOver support and Vulkan overlay layers.
- A GUI. This is a library plus a CLI.

---

## Install

### Prebuilt binary

The release artifact is a static musl executable:

```text
dist/epicdl-quarked-linux-x86_64
dist/epicdl-quarked-linux-x86_64.sha256
```

Download both files from the GitHub release, then:

```bash
sha256sum -c epicdl-quarked-linux-x86_64.sha256
install -Dm755 epicdl-quarked-linux-x86_64 ~/.local/bin/epicdl
epicdl --version
# 0.1.1
```

A release is published by pushing a tag that matches the Cargo version:

```bash
git tag v0.1.1
git push origin v0.1.1
```

The `Release` workflow runs the tests, builds the musl binary, writes the
checksum and attaches both files to the GitHub release. A push to the `release`
branch does the same and creates the tag from `Cargo.toml`; use it when
protected tag pushes are unavailable.

It runs on any x86_64 Linux distribution with no shared libraries, no Python and
no Rust installation.

### Build from source

Requirements: Rust 1.85 or newer, a C compiler (for `ring`), and the usual
build tools.

```bash
cargo build --release
./target/release/epicdl --version
```

### Reproducible static build

The release script builds the static target and writes the checksum:

```bash
./scripts/build-release.sh
```

The script finds `x86_64-linux-musl-gcc` or `musl-gcc`. To choose a compiler:

```bash
MUSL_CC=x86_64-linux-musl-gcc ./scripts/build-release.sh
```

Without a musl toolchain, use the dynamically linked GNU build:

```bash
TARGET=x86_64-unknown-linux-gnu ./scripts/build-release.sh
```

The output is always `dist/epicdl-quarked-linux-x86_64`.

---

## Quick start

### 1. Sign in

```bash
epicdl auth url
```

Open the printed URL, sign in with Epic, copy the `authorizationCode` value, then:

```bash
epicdl auth login --code 'THE_CODE'
epicdl auth status
```

The session is stored at `$XDG_CONFIG_HOME/epicdl/session.json`
(`~/.config/epicdl/session.json` when `XDG_CONFIG_HOME` is unset) with mode
`0600`.

An existing Quark or Legendary session can be imported without a new sign-in:

```bash
epicdl auth import-legendary
```

### 2. Find the app

```bash
epicdl list
epicdl list --json | jq '.[] | select(.title | test("world of goo"; "i"))'
```

Commands accept the display title or the exact app name. The app name is the
stable id used by Epic.

### 3. Inspect the game

```bash
epicdl info "world of goo"
```

`info` shows the title, app name, namespace, catalog item, build version, cloud
save folder and cover.

### 4. Install

```bash
epicdl install "world of goo" --base-path "$HOME/Games"
```

The game is written to `$HOME/Games/<FolderName or sanitized title>`. Progress
is printed on stderr; the result on stdout.

### 5. Launch

Print the parameters for Quark's Proton runner:

```bash
epicdl launch "world of goo" --json
```

Or start it directly through Wine:

```bash
epicdl launch "world of goo" --run --wine /usr/bin/wine
```

### 6. Cloud saves

Epic stores saves as a manifest plus chunks. Quark passes the prefix it uses:

```bash
epicdl saves sync "world of goo" --prefix "$HOME/.local/share/quark/prefixes/world-of-goo"
```

`sync` uploads when the local folder is newer, downloads when the cloud version
is newer, and backs up the local folder before it replaces or removes files.

### 7. Achievements, playtime and overlay

```bash
epicdl achievements "world of goo"
epicdl playtime "world of goo"

epicdl overlay install
epicdl overlay enable "$HOME/.local/share/quark/prefixes/world-of-goo"
```

---

## Command reference

Global options work before or after the subcommand:

| Option | Meaning |
| --- | --- |
| `--json` | Emit machine-readable JSON where the command supports it |
| `-v`, `--verbose` | Verbose logs on stderr |
| `-V`, `--version` | Print `epicdl <version>` |
| `-h`, `--help` | Print help |

Exit status: `0` on success, `1` on any error. Errors are written to stderr as
`error: ...`. Progress is written to stderr as one JSON object per line, never
mixed with the result on stdout.

### `auth`

| Command | Effect |
| --- | --- |
| `epicdl auth url` | Print the Epic login URL |
| `epicdl auth login [--code CODE]` | Exchange a code; without `--code`, read it from stdin |
| `epicdl auth code CODE` | Exchange a code without writing a prompt |
| `epicdl auth import-legendary` | Read Quark's or Legendary's `user.json` and save a session |
| `epicdl auth status` | Show the account and expiry state without tokens |
| `epicdl auth logout` | Delete the local session |

The importer checks `$EPICDL_LEGENDARY_SESSION`,
`~/.config/quark/legendary/user.json`, `$LEGENDARY_CONFIG_PATH/user.json` and
`~/.config/legendary/user.json`.

### `list` and `info`

```bash
epicdl list [--refresh]
epicdl info <APP>
```

`list` reads Epic's launcher assets and batches catalog metadata 20 apps at a
time. `--refresh` ignores the metadata cache for this run. DLC and mod app
entries are filtered out; the library is the base games the account owns.

`info` always prints one object with `--json`; without it, a short readable
summary.

### `install`, `update`, `uninstall`

```bash
epicdl install <APP> [options]
epicdl update  <APP> [options]
epicdl uninstall <APP> [--keep-files]
```

| Option | Meaning |
| --- | --- |
| `--base-path <PATH>` | Root that contains the game folder; default is `install_dir` |
| `--folder <NAME>` | Override the folder name |
| `--workers <N>` | Concurrent chunk downloads, 1–32 |
| `--force` | Reinstall even when the build is current |
| `--verify` | Hash every file after installation |

`update` compares the installed build with Epic's current asset build. If they
match, it does nothing. Otherwise it reuses the original install root and folder
and replaces the build. `install` is also the update path.

An interrupted install leaves partial files but no registry entry. Running the
same command again truncates changed files and retries. `uninstall` refuses to
delete the install root, the home directory, or an ancestor of home.

### `launch`

```bash
epicdl launch <APP> [--offline] [--json]
epicdl launch <APP> --run --wine <WINE> [--extra ARG]...
```

The JSON result has `game_parameters`, `egl_parameters`, `game_executable`,
`game_directory`, `working_directory`, account identity, sandbox, offline state
and ownership-token state.

> `--json` includes the short-lived exchange code. Treat the output as sensitive
> and do not paste it into issues.

Quark builds the Proton/umu command and appends `game_parameters` then
`egl_parameters` after the executable.

### `verify` and `repair`

```bash
epicdl verify <APP> [--json]
epicdl repair <APP> [--json]
```

`verify` hashes every file against the stored manifest and reports missing files,
corrupted files and wrong symlinks. `repair` downloads only the chunks used by
the broken files.

```json
{
  "checked": 1823,
  "missing": ["Binaries/Game-Win64-Shipping.exe"],
  "corrupted": [],
  "symlink_mismatch": []
}
```

### Cloud saves

```bash
epicdl saves list     <APP>
epicdl saves download <APP> [--manifest NAME] [--backup]
epicdl saves upload   <APP>
epicdl saves sync     <APP> [--force-upload|--force-download] [--dry-run]
epicdl saves delete   <APP> [--keep N]
```

Shared options:

| Option | Meaning |
| --- | --- |
| `--prefix <PATH>` | Wine/Proton prefix used to resolve Windows folder tokens |
| `--path <PATH>` | Absolute host save folder, overriding the metadata |
| `--backup` | Copy the local folder before a direct download replaces it |
| `--force-upload` | Upload even when the cloud version looks newer |
| `--force-download` | Download even when the local folder looks newer |
| `--dry-run` | Print the decision without touching files |

`sync` always takes a backup when a download may replace or remove files. The
`--backup` flag adds the same backup to a direct `download`.

### Achievements and playtime

```bash
epicdl achievements <APP> [--json]
epicdl playtime <APP> [--json]
```

Achievements merge Epic's definitions with the player's unlock records. Playtime
is a single `u64` in seconds from Epic's library service.

### Overlay and status

```bash
epicdl overlay install [--path PATH]
epicdl overlay enable  <PREFIX>
epicdl overlay disable <PREFIX>
epicdl overlay status  [PREFIX]
epicdl status [--json]
```

`enable` accepts either the shared overlay install or a copy the Epic Games
Launcher created inside the prefix. The prefix must contain `user.reg`; start the
game once if it does not.

---

## Use it as a Rust library

Add the crate. A path dependency is shown; a git dependency on a tag works the
same way.

```toml
[dependencies]
epicdl = { path = "../epicdl-quarked" }
tokio = { version = "1", features = ["rt-multi-thread", "macros"] }
```

```rust
use epicdl::config::Config;
use epicdl::quark::EpicProvider;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let provider = EpicProvider::new(Config::discover()?).await?;

    for game in provider.sync_owned(false).await? {
        println!("{} {}", game.key.product_id, game.title);
    }

    let installed = provider.sync_installed().await?;
    println!("{} installed games", installed.len());
    Ok(())
}
```

Install with progress and cancellation:

```rust
use epicdl::install::InstallOptions;
use epicdl::util::{CancelToken, ProgressSink};
use std::sync::Arc;

let mut options = InstallOptions::from_config(provider.api().config());
options.base_path = "/home/me/Games".into();

let progress: ProgressSink = Arc::new(|event| {
    println!("{} {:?} {}", event.stage, event.percent(), event.speed_text().unwrap_or_default());
});

let result = provider
    .install("AppName", options, progress, CancelToken::new())
    .await?;
println!("{} is ready", result.installed.title);
```

`EpicProvider` exposes sync, install, install size, verify, repair, uninstall,
launch parameters, achievements, playtime, save target, save sync and overlay
methods. The Quark-shaped structs are in `epicdl::quark`.

An executable example is in [`examples/quark_provider.rs`](examples/quark_provider.rs).

---

## Quark integration

Recommended: depend on the crate and delete the subprocess adapter. The library
covers every Epic operation Quark performs, including the library and playtime
code that currently duplicates Epic endpoints in Rust.

Short term, the static `epicdl` binary is a drop-in replacement: point Quark's
managed tool or provider path at this repository's release asset and stop
wrapping it with `python3`.

See [docs/QUARK-INTEGRATION.md](docs/QUARK-INTEGRATION.md) for the current
coupling analysis, file-by-file migration, compatibility matrix and rollout
plan.

---

## How a download works

1. The account's launcher assets are read from Epic's public API.
2. Catalog metadata is fetched in batches and cached per app.
3. The manifest URL, CDN roots, SHA-1 and encryption secrets come from the
   launcher asset response.
4. The binary manifest is downloaded, hash-checked, parsed and decrypted when
   needed.
5. Paths are sanitized; absolute paths, `..`, drive letters and escaping
   symlinks are rejected.
6. Every unique chunk is planned once, even when several files use it.
7. Chunks are downloaded with a bounded worker pool, retried on every CDN base
   URL, SHA-1 checked and written at their exact file offsets.
8. Executable bits and read-only flags are applied, and files dropped by a new
   build are removed.
9. An unencrypted copy of the manifest is stored in `.epicdl/manifest.bin`, so
   `verify` and `repair` work without launcher secrets.
10. The install is recorded in the local registry and in
    `.epicdl/install.json`.

There is no global shared manifest cache and no Python process.

---

## Files and state

| Path | Purpose |
| --- | --- |
| `$XDG_CONFIG_HOME/epicdl/session.json` | Epic session, mode `0600` |
| `$XDG_CONFIG_HOME/epicdl/config.json` | Install root, workers, locale, country, label, CDN preference |
| `$XDG_DATA_HOME/epicdl/installed.json` | Install registry |
| `$XDG_DATA_HOME/epicdl/metadata/` | Catalog metadata cache per app |
| `$XDG_DATA_HOME/epicdl/save-backups/` | Local copies made before a cloud download |
| `$XDG_DATA_HOME/epicdl/tools/eos_overlay/` | EOS overlay files |
| `$XDG_CACHE_HOME/epicdl/ovt/` | Short-lived ownership token files |
| `<game>/.epicdl/manifest.bin` | Unencrypted manifest used by `verify` and `repair` |
| `<game>/.epicdl/install.json` | Per-game install record |

Every path can be moved:

| Variable | Effect |
| --- | --- |
| `EPICDL_CONFIG_DIR` | Replaces `~/.config/epicdl` |
| `EPICDL_DATA_DIR` | Replaces `~/.local/share/epicdl` |
| `EPICDL_CACHE_DIR` | Replaces `~/.cache/epicdl` |
| `EPICDL_LEGENDARY_SESSION` | Explicit `user.json` to import |
| `EPICDL_CLIENT_ID` / `EPICDL_CLIENT_SECRET` | Override the public Epic launcher credentials |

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

`disable_https` downgrades chunk and manifest URLs to HTTP for a LAN cache. It
does not affect authenticated API calls. `preferred_cdn` moves matching hosts to
the front of the CDN list.

---

## Cloud save rules

- Epic's `CloudSaveFolder` is a Windows-style template. `epicdl` resolves
  `{installdir}`, `{epicid}`, `{appdata}`, `{userdir}`, `{usersavedgames}`,
  `{userprofile}`, `{locallow}` and `{roaming}` against the prefix.
- Folder names are read from `Shell Folders` in `user.reg`. Without a registry,
  the Proton `drive_c/users/<user>` layout is used.
- `{installdir}` requires an installed game. An explicit `--path` bypasses the
  registry, so a save can be inspected or restored before installing.
- The newest cloud manifest is the newest object name under
  `savesync/<account>/<app>/manifests/`.
- The local timestamp is the newest matching file modification time. Include and
  exclude filters apply to both the timestamp and the upload.
- A local time less than 60 seconds from the cloud time is treated as already in
  sync. Use `--force-upload` or `--force-download` to override.
- `sync` mirrors the cloud version and removes local files it no longer lists,
  but only files that the game's filters would upload again. Excluded logs and
  caches stay on disk.
- A backup is always written before a sync download can remove files.
- Files are written from ordered chunk parts, SHA-1 checked, and given the
  manifest timestamp so the next sync sees no change.
- An empty local folder has no files to upload; it returns an error instead of
  creating an empty cloud version.
- Uploads skip symlinks. Downloads reject symlinks in the manifest.

---

## Achievements and playtime rules

- Definitions and player records come from two Epic GraphQL queries.
- A locked hidden achievement keeps Epic's masked name until it is unlocked.
- `unlocked` counts player records, not definitions. A new account with no
  records shows every achievement locked.
- Progress is 0.0–1.0. Rarity is the published percentage when Epic provides it.
- A game without an achievement definition block returns a clear error.
- Playtime is the value Epic's library service publishes for the app. Local
  session time is not added or uploaded.

---

## Security

- No Epic password is handled. Only the OAuth code and tokens.
- The session and ownership tokens are written atomically with mode `0600`.
- Tokens and authorization codes are never logged.
- Manifest filenames, symlink targets and save paths are checked against path
  traversal.
- Uninstall refuses to delete outside the recorded install root, the root
  itself, the home directory or a parent of the home directory.
- Download URLs must be HTTP(S); manifests, chunks and save files are
  hash-checked.
- Cloud-save downloads are SHA-1 checked before they replace local files, and
  sync takes a backup first.
- `disable_https` is opt-in; use it only on a trusted LAN.
- No telemetry. Epic API calls go directly from the machine to Epic.

Report a vulnerability as described in [SECURITY.md](SECURITY.md).

---

## Troubleshooting

### `Epic session ... sign in again`

The session is missing, expired without a refresh token, or refused by Epic.
Run `epicdl auth url`, then `epicdl auth login --code ...`. For Quark, check that
Quark and the CLI use the same `EPICDL_CONFIG_DIR`.

### `... is not in the Epic library`

The signed-in account does not own the app, or the app name is a DLC or mod that
is filtered from the base library. Copy the app name from `epicdl list --json`.

### `... is not installed by epicdl`

The local registry has no record, or the install folder was removed. Install the
game first. `verify`, `repair`, `launch` and `uninstall` need a recorded install.

### `manifest secret ... is missing from the launcher response`

Epic published an encrypted manifest without the key this client expects. The
error names the key. Retry after a library refresh; if it persists, the build
cannot be installed until Epic publishes the secret.

### `chunk SHA-1 does not match its header`

The CDN returned a corrupted chunk. The installer retries each CDN base URL a
few times. Re-run the install: valid files are kept and broken files are
truncated and fetched again. Use `epicdl repair <APP>` if the install is already
recorded.

### `the Epic overlay is not installed`

Run `epicdl overlay install` first. `enable` also accepts an overlay copy the
Epic Games Launcher created in the prefix.

### `... has no user.reg`

Start the game once so the prefix is initialized, then run `overlay enable`
again. A failure to enable the overlay never blocks the game launch.

### Cloud sync says `none`

The two sides are less than 60 seconds apart. Use `--force-upload` or
`--force-download` when the clock or the decision is wrong.

### The binary will not start on an old distribution

Use the static musl artifact. The GNU build needs the glibc of the build machine
or newer.

---

## Development

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
cargo build --release
```

The release workflow is in `.github/workflows/release.yml`. It runs on a `v*`
tag, checks that the tag matches the Cargo version, runs the tests, builds with
`scripts/build-release.sh`, and publishes the binary and checksum.

The test suite uses synthetic manifests, chunks and cloud saves; no Epic account
is needed:

- manifest round-trip, UTF-16 strings, truncation, encryption and GUID order;
- chunk compression, encryption, SHA-1 rejection and rolling hash;
- install planning, stale removal, verification, traversal safety and uninstall;
- cloud-save packaging, filters, Wine registry, templates, decisions and cleanup;
- launch quoting and executable paths;
- achievement merge and Quark JSON shapes;
- session storage and Legendary import.

Release checks:

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
TARGET=x86_64-unknown-linux-gnu ./scripts/build-release.sh
```

Design notes: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

---

## Limitations

- Linux x86_64 only. No Windows or macOS support is planned.
- Windows game builds only; native Linux builds are not part of Epic's Windows
  library.
- No delta patching. Updates download all chunks of the new build.
- No DLC auto-install, EGL import/export, CrossOver or Vulkan overlay layers.
- Ubisoft/EA managed titles are refused because they have no Epic download.
- Live Epic behavior is not part of CI. Epic can change an endpoint without
  notice; the HTTP layer returns a typed error instead of guessing.
- Encrypted manifests need the secrets Epic publishes in the launcher response.
- Concurrent CLI processes are not file-locked. Quark uses one process.
- The CLI is the compatibility surface. The Rust API may gain fields in a minor
  release; breaking changes follow semver.

---

## License and credits

MIT. See [LICENSE](LICENSE).

Protocol research and behavior compatibility are based on:

- [Legendary](https://github.com/legendary-gl/legendary) (GPL-3.0) — the
  reference implementation this project reimplements in Rust;
- [Quark](https://github.com/Matheotaku4/Quark) (MIT) — the target integration
  and its provider, launch and save expectations;
- Epic's public launcher services and the community documentation used by both
  projects.

This repository contains no code copied from Legendary. Command names, JSON
field names and provider shapes are kept compatible on purpose.

`epicdl` is an independent client. It is not affiliated with Epic Games. Use it
only with games you own. It does not bypass store protections or DRM.
