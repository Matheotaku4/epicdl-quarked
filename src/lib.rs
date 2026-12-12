//! `epicdl` is a native Rust client for the Epic Games Store.
//!
//! It replaces the Python Legendary CLI inside Quark: authentication, owned
//! library, Windows game installation, launch parameters, Epic cloud saves,
//! achievements and playtime all run in-process. There is no runtime
//! dependency on Python, Legendary or legendary.gl.
//!
//! The public API is split into small modules so Quark can depend on the
//! library directly:
//!
//! - [`auth`] stores and refreshes the Epic OAuth session.
//! - [`api`] talks to the public Epic web services.
//! - [`manifest`] reads and writes Epic binary manifests and chunks.
//! - [`install`] downloads, verifies, repairs and removes games.
//! - [`launch`] builds the launch arguments that Epic games need.
//! - [`saves`] synchronises Epic cloud saves with a Wine/Proton prefix.
//! - [`achievements`] merges Epic achievement definitions and player progress.
//! - [`overlay`] installs and enables the Epic Online Services overlay.
//! - [`quark`] exposes the exact shapes Quark's provider layer needs.
//!
//! The project targets Linux only. Windows and macOS are explicitly out of
//! scope for now.

pub mod achievements;
pub mod api;
pub mod auth;
pub mod config;
pub mod error;
pub mod install;
pub mod launch;
pub mod manifest;
pub mod models;
pub mod overlay;
pub mod playtime;
pub mod quark;
pub mod saves;
pub mod util;

pub use api::EpicApi;
pub use auth::{Session, SessionStore};
pub use config::{Config, Paths, Settings};
pub use error::{Error, Result};
pub use models::{Game, GameAsset, InstalledGame, LaunchParameters};

/// Version of the crate, also printed by `epicdl --version`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
