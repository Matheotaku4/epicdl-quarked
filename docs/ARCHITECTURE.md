# Architecture

This document explains how `epicdl` works, which Epic formats it implements and
which invariants the code keeps. It is written for people who maintain the
crate or review the Quark integration.

## Scope

`epicdl` targets **Linux x86_64** and **Windows games sold on the Epic Games
Store**. It runs on Linux, downloads the Windows build and produces launch
parameters for a Windows runtime (Proton, Wine or umu-launcher). It does not run
Windows games by itself and does not target Windows or macOS.

Non-goals:

- bypassing DRM, ownership checks or store protections
- a graphical interface (Quark is the interface)
- Epic Games Launcher import/export, CrossOver, Vulkan overlay layers
- delta patching and automatic DLC installation
- third-party activation (Ubisoft Connect, EA App)

## Module map

| Module | Responsibility | Network |
| --- | --- | --- |
| `auth` | `Session`, token expiry, atomic `0600` store, Legendary import | no |
| `api` | Epic OAuth, assets, catalog, manifests, GraphQL, playtime, cloud saves | yes |
| `models` | `Game`, `GameAsset`, `InstalledGame`, `LaunchParameters`, achievements | no |
| `manifest::mod` | Binary manifest parser/writer, custom fields, encrypted data | no |
| `manifest::chunk` | Chunk header, zlib, AES-GCM, rolling hash, limits | no |
| `install` | Product, plan, download, write, verify, repair, registry, uninstall | yes (download) |
| `launch` | Epic argument assembly, ownership token, command-line splitting | yes (token) |
| `saves` | Wine path resolution, package, cloud upload/download, sync, backup | yes |
| `achievements` | Definition + player-record merge | yes |
| `playtime` | Library-service playtime | yes |
| `overlay` | EOS overlay install, Wine registry enable/disable/status | yes (install) |
| `quark` | Quark-shaped types and `EpicProvider` facade | through others |
| `config` / `util` | paths, settings, atomic writes, safe paths, progress, cancel | no |
| `main` | CLI only; no protocol logic | yes |

Every network call goes through `EpicApi`, which owns the `reqwest::Client`
pool and the single mutable session. `EpicApi` is safe to share: the session is
behind `tokio::sync::Mutex`, and refresh happens once per expiry window.

## Authentication

Epic uses OAuth 2.0 with the public Epic Games Launcher client credentials
(`34a02cf8…` / `daafbccc…`). These are launcher credentials, not a user secret;
they can be overridden with `EPICDL_CLIENT_ID` / `EPICDL_CLIENT_SECRET`.

Flow:

1. `auth url` prints
   `https://www.epicgames.com/id/login?redirectUrl=<encoded redirect API>`.
2. The redirect API returns JSON containing `authorizationCode`.
3. `POST /account/api/oauth/token` with basic auth and
   `grant_type=authorization_code&token_type=eg1`.
4. The response becomes a `Session`: account id, display name, access token,
   refresh token, expiry.
5. `SessionStore` writes `session.json` through a temporary file and `0600`.
6. Before any authenticated request, `access_token()` checks the expiry with a
   60-second margin and refreshes with `grant_type=refresh_token` when needed.
   The rotated refresh token is saved immediately.
7. `corrective_action_required` errors surface the `continuationUrl`, because
   Epic requires the user to accept a new agreement before tokens work.

Legendary and Quark write the raw token response to `user.json`.
`SessionStore::import_legendary` accepts absolute `expires_at` values, relative
`expires_in` values and both snake_case/camelCase names. This is the migration
path from Quark's current adapter.

## API endpoints

| Purpose | Endpoint |
| --- | --- |
| token, verify, exchange | `account-public-service-prod03.ol.epicgames.com/account/api/oauth/…` |
| launcher assets | `launcher-public-service-prod06.ol.epicgames.com/launcher/api/public/assets/Windows?label=Live` |
| manifest info | `…/launcher/api/public/assets/v2/platform/Windows/namespace/{ns}/catalogItem/{id}/app/{app}/label/{label}` |
| catalog metadata (batch 20) | `catalog-public-service-prod06.ol.epicgames.com/catalog/api/shared/namespace/{ns}/bulk/items` |
| entitlements (fallback) | `entitlement-public-service-prod08.ol.epicgames.com/entitlement/api/account/{id}/entitlements` |
| library items (fallback) | `library-service.live.use1a.on.epicgames.com/library/api/public/items` |
| playtime | `library-service.live.use1a.on.epicgames.com/library/api/public/playtime/account/{id}/artifact/{app}` |
| achievements | `launcher.store.epicgames.com/graphql` |
| cloud saves | `datastorage-public-service-liveegs.live.use1a.on.epicgames.com/api/v1/access/egstore/savesync/…` |
| ownership token | `ecommerceintegration-public-service-ecomprod02.ol.epicgames.com/…/ownershipToken` |

The library is built from launcher assets, like Legendary's `list`. Assets are
per account and already limited to owned, installable apps. DLC (`mainGameItem`)
and mods (`categories: mods`) are filtered out.

Catalog metadata is fetched in batches of 20 ids per namespace and cached under
`data/metadata/<app>.json`. A sync without `--refresh` reads the cache and only
requests missing apps. `fetch_metadata = false` skips catalog calls and uses the
app name as the title.

## Manifest format

A manifest is little-endian:

```
header (41 bytes, or 73 with feature level 22+)
  magic 0x44BEC00C (u32)
  header_size (u32)
  size_uncompressed (u32)
  size_compressed (u32)
  sha1 of uncompressed body (20 bytes)
  stored_as (u8): bit 0 compressed, bit 1 encrypted
  version (u32)
  if version >= 22: secret_guid (16), encryption_tag (16)
body (zlib when stored_as & 1)
  meta
  chunk data list (CDL)
  file manifest list (FML)
  custom fields
  encrypted data (feature level >= 24)
```

Strings are `i32` length:

- `0`: empty
- `> 0`: ASCII/UTF-8 bytes plus a one-byte null
- `< 0`: UTF-16LE code units (including the null); byte count is `-length * 2`

### Meta

`meta_size`, `data_version`, `feature_level`, `is_file_data`, `app_id`, then app
name, build version, launch executable, launch command, prerequisite ids, and
(data version 1+) build id, (data version 2+) uninstall path/args.

`is_file_data` marks an old manifest where files are not chunked. It is refused
with a clear error; current Epic Windows builds use chunks.

### Chunk data list (CDL)

Parallel arrays, which is why the reader allocates the vector first: GUIDs, u64
hash, SHA-1, group number, uncompressed window size, compressed file size, and
(feature level 22+) secret GUID, compressed window size, encryption tag.

Chunk paths:

```
feature level < 22: ChunksV{n}/{group:02}/{hash:016X}_{GUID_UPPER}.chunk
feature level >= 22: ChunksV5/{secret_b64|plain}/{group:02}/{hash_b64}_{guid_b64}.chunk
```

`GUID_UPPER` is four little-endian 32-bit words, each as eight uppercase hex
digits. It is not a plain byte-to-hex dump; byte order matters for Epic's
paths. `group` is `crc32(guid_bytes) % 100` for older manifests; newer
manifests store it. Base64 is URL-safe without padding. The CDN URL is
`base_url + "/" + chunk_path`; query parameters on the manifest URI are not used
for chunks, matching Legendary.

### File manifest list (FML)

Filenames, symlink targets, SHA-1, flags (read-only 0x1, executable 0x4),
install tags, then chunk parts. Each part starts with its own byte size (28),
then GUID, offset in the chunk, size, and an implicit `file_offset` accumulated
in file order. FML version 1 adds optional MD5 and MIME type; version 2 adds
SHA-256.

The parser always seeks to the recorded section end, so unknown trailing fields
do not break the next section. Truncated input returns `Error::Manifest`; it
never panics.

### Encrypted manifests

Feature level 24 can encrypt launch metadata and file names. The chunk list and
file hashes are not encrypted. `Manifest::parse` keeps the encrypted section and
`Manifest::decrypt(&secrets)`:

1. looks up the key by the uppercase secret GUID from the launcher response
2. AES-GCM decrypts with the manifest IV and tag
3. decompresses the plaintext when the encrypted header says so
4. reads launch exe/command, prerequisites, uninstall fields and every
   filename/symlink target

The installer calls `decrypt` before planning files. A missing secret is a
clear error naming the key; it never writes garbage paths.

## Chunk format

```
magic 0xB1FE3AA2 (u32)
version (u32)      1..4
header_size (u32)
compressed_size (u32)
guid (16)
hash (u64)         Epic rolling CRC-64 variant
stored_as (u8)     bit 0 compressed, bit 1 encrypted
version >= 2: sha1 (20), hash_type (u8) (bit 1 = SHA-1 present)
version >= 3: uncompressed_size (u32)
version >= 4: secret_guid (16), encryption_tag (16)
payload
```

Decoding:

1. check magic, header size and payload bounds
2. if encrypted, AES-GCM decrypt with `sha1[..12]` as nonce and the key from the
   launcher secrets (16/24/32-byte keys are accepted)
3. if compressed, zlib decompress with a 2 MiB limit
4. if the SHA-1 flag is set, compare the decompressed SHA-1

Saving uses the same layout: a save chunk is one MiB, zero-padded, compressed,
header version 3. The rolling hash is a 256-entry table with polynomial
`0xC96C5795D7870F42`, updating with `h.rotate_left(1) ^ table[byte]`.

## Installation

`install()`:

1. reads the asset and checks the platform build
2. if the installed version equals the asset build and the folder exists,
   returns `already_current` without downloading a manifest
3. resolves the install root (explicit base path, or the recorded root on
   update) and canonicalizes it
4. gets manifest info: CDN URLs, base URLs, SHA-1, preload flag, secrets,
   sidecar
5. downloads the manifest from the first working CDN and verifies its SHA-1
6. parses it, decrypts it when needed, refuses preloaded and file-data builds
7. loads the previous registry record and its manifest, if the game is
   installed
8. plans files and chunks (one entry per unique chunk; every file part is
   recorded with its destination and offsets)
9. creates directories, symlinks and empty files; sizes regular files with
   `set_len`
10. downloads chunks with `workers` in flight. A chunk is retried on every CDN
    base URL; decoded bytes are written with `write_all_at` to every part.
11. deletes files that were present in the previous manifest but not the new one
12. applies executable/read-only bits
13. optionally verifies every file
14. writes an unencrypted copy of the manifest (file names are readable by
    `verify` and `repair` without launcher secrets)
15. records `InstalledGame` in the registry and in `.epicdl/install.json`

Memory is bounded by `workers × (compressed chunk + 1 MiB)`. The downloader
does not keep the whole game in memory.

### Invariants

- No manifest path can escape the install root. `safe_relative` rejects `..`,
  absolute paths, drive letters and NUL bytes.
- Symlink targets must be relative and must stay inside the root.
- A chunk part must fit inside its chunk, and an offset addition cannot
  overflow.
- The registry is written atomically under a process-wide mutex.
- A failed or cancelled install writes no registry entry. Partial files remain;
  the next install truncates them.
- Update removes stale files only after new files are written.
- Uninstall canonicalizes both the game path and the recorded root, refuses the
  root itself, the home directory and any ancestor of home.

### Verify and repair

`verify` parses the stored manifest and streams each file through SHA-1. It
returns missing, corrupted and wrong-symlink lists.

`repair` collects the broken filenames, obtains fresh CDN bases and secrets,
plans only the chunks used by those files, truncates those files, writes them and
verifies again. It does not touch healthy files.

## Launch

`launch::prepare` reads the install record and:

1. checks that the executable exists
2. reads the account id and display name from the session
3. requests a fresh exchange code unless `--offline`
4. appends metadata `AdditionalCommandLine` parameters
5. builds the EGL arguments in Epic's order
6. requests and writes an ownership token when the app requires it
7. adds sandbox and deployment id

It returns `LaunchParameters` with both argument lists separately. Quark puts the
executable inside its Proton command and appends `game_parameters` then
`egl_parameters`. The CLI can start the executable with `--run --wine`.

## Cloud saves

### Path resolution

`CloudSaveFolder` is a Windows-style template. Tokens are replaced
case-insensitively:

| Token | Source |
| --- | --- |
| `{installdir}` | install path |
| `{epicid}` | account id |
| `{appdata}` | `Shell Folders/Local AppData` or `AppData/Local` |
| `{userdir}` | `Shell Folders/Personal` or `Documents` |
| `{usersavedgames}` | `Shell Folders/{4C5C32FF-…}` or `Saved Games` |
| `{userprofile}` | Wine user root |
| `{locallow}` | `Shell Folders/{A520A1A4-…}` or `AppData/LocalLow` |
| `{roaming}` | `Shell Folders/AppData` or `AppData/Roaming` |

The prefix comes from the caller, `$WINEPREFIX`, `$STEAM_COMPAT_DATA_PATH/pfx`
or `~/.wine`. Host paths are resolved case-insensitively because Linux is
case-sensitive and Windows paths are not.

### Save layout

```
savesync/<account>/<app>/manifests/YYYY.MM.DD-HH.MM.SS.manifest
savesync/<account>/<app>/ChunksV4/...chunk
```

Download:

1. list manifests and choose the newest or the requested one
2. download and parse the manifest
3. list all objects, build each chunk path from the manifest prefix, download
   and decode the chunks
4. optionally back up the local folder
5. write each file from its ordered chunk parts, verify SHA-1, set mtime to the
   manifest timestamp

Upload:

1. resolve the folder and filters
2. split each file into 1 MiB pieces; each piece becomes one chunk
3. build a version 18 manifest with `CloudSaveFolder`
4. ask Epic for write links for every object
5. PUT each object; fail before uploading if any write link is missing

Timestamp choice is intentional: the manifest name is the newest local file
mtime on upload, and downloaded files get the manifest mtime. A sync immediately
after a download sees the same timestamp and does nothing.

`sync` uses a 60-second tolerance because Epic save timestamps and local mtimes
can differ by a few seconds. Force flags override the decision.

## Concurrency, progress and cancellation

- `EpicApi` owns one HTTP pool. Parallel metadata and chunk requests share it.
- Downloads use `futures::stream::buffer_unordered(workers)` with a semaphore.
  Each chunk decode/write is one future; file writes run in `spawn_blocking`.
- `ProgressSink = Arc<dyn Fn(ProgressEvent) + Send + Sync>`. The library never
  prints and never assumes a UI. The CLI prints JSON lines to stderr; Quark maps
  the event to its transfer list.
- `CancelToken` is a cooperative atomic flag. It is checked before every chunk,
  before writes and before each save object. Cancellation returns
  `Error::Cancelled` and leaves no registry entry.
- Registry writes use a process-wide `Mutex` plus atomic rename. Separate CLI
  processes are not locked; Quark uses one process.

## Error model

`epicdl::Error` variants: `NotSignedIn`, `Api`, `Http`, `Io`, `InvalidData`,
`Manifest`, `Download`, `Unsupported`, `NotInstalled`, `Cancelled`,
`UnsafePath`.

Messages never contain tokens. API errors expose the Epic error code and
message, and the corrective-action URL when Epic returns one. Quark can match
`Cancelled` and `NotSignedIn` separately from generic failures.

## Security decisions

- Session and ownership tokens: atomic write, mode `0600`.
- No logging of headers or form bodies.
- Download URLs restricted to HTTP(S). `disable_https` is explicit.
- Manifest SHA-1, chunk SHA-1, file SHA-1 and save SHA-1 are checked.
- Zip-bomb limits: manifests 512 MiB, chunks 2 MiB, cloud files 512 MiB,
  encrypted payloads 512 MiB, strings 4 MiB, list counts 4 million.
- Symlinks and uninstall paths are confined.
- Save uploads skip symlinks; downloads reject symlinks in save manifests.

## Tests

Unit tests build synthetic manifests, chunks and cloud saves, so they do not
need an Epic account:

- manifest round-trip, UTF-16 strings, truncation, corruption, encryption
- chunk round-trip, zlib, SHA-1 rejection, rolling hash determinism
- save package → manifest → chunk reassembly
- Wine registry parsing and template resolution
- install verification, stale removal, traversal and uninstall safety
- launch quoting/order, achievement merge, Quark JSON shapes
- session storage, expiry and Legendary import

What still needs a live account: OAuth, real catalog responses, a real CDN
manifest and game download, a real achievement payload, and a real cloud-save
round-trip.

## Future work

- delta manifest application for updates
- DLC selection and install tags (selective download)
- chunk cache across updates
- background resume journal
- integration tests against recorded Epic responses
