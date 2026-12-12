# Changelog

## 0.1.0 - 2026-12-12

First release. Native Rust replacement for the Python Legendary CLI inside
Quark, targeting Linux only.

### Added

- Epic OAuth authorization-code sign-in, token refresh and Legendary session
  import.
- Owned Windows library with batched catalog metadata and local cache.
- Binary Epic manifest parser and writer (versions 18 to 24).
- Encrypted manifest (feature level 24) and encrypted chunk (feature level 22+)
  support.
- Concurrent, retrying chunk downloader with SHA-1 verification and positional
  file writes.
- Install, update, verify, repair and safe uninstall.
- Launch parameters with exchange code, ownership token, sandbox, locale and
  deployment id.
- Epic cloud saves: list, download, upload, two-way sync, backups, Wine/Proton
  `Shell Folders` resolution and include/exclude filters.
- Epic achievements merge (definitions + player records) and playtime.
- EOS overlay install, enable, disable and status for Wine prefixes.
- Quark provider module with serialized shapes matching Quark's model.
- CLI with JSON output and JSON-lines progress on stderr.
- Release workflow publishing a static x86_64 Linux binary, archive and SHA-256.

### Known limitations

- No delta patching.
- No DLC auto-install, EGL sync, CrossOver or Vulkan overlay layers.
- Ubisoft/EA managed titles are refused.
- Live Epic endpoints still need validation with a real account.
