//! Minimal Quark-side usage of the library. Run after `epicdl auth login`:
//!
//! ```sh
//! cargo run --example quark_provider
//! ```
//!
//! It only reads data: no install, no save upload, no launch.

use epicdl::config::Config;
use epicdl::quark::EpicProvider;
use epicdl::util::{format_bytes, no_progress, CancelToken};
use std::sync::Arc;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut config = Config::discover()?;
    // Quark normally passes the install folder chosen in its settings.
    if config.settings.install_dir.as_os_str().is_empty() {
        config.settings.install_dir = std::path::PathBuf::from("Games");
    }

    let provider = EpicProvider::new(config).await?;

    // Quark keeps its own login UI; import its Legendary/Quark session once.
    if !provider.api().has_session().await {
        provider.import_legendary_session().await?;
    }

    let account = provider.api().current_session().await;
    println!(
        "account: {}",
        account
            .map(|session| session.display_name)
            .unwrap_or_else(|| "none".to_string())
    );

    // Read the metadata cache; pass true to refresh catalog metadata.
    let owned = provider.sync_owned(false).await?;
    println!("owned: {} games", owned.len());

    for game in owned.iter().take(5) {
        println!("  {} ({})", game.title, game.key.product_id);
    }

    let installed = provider.sync_installed().await?;
    for game in &installed {
        println!(
            "  installed: {} at {}",
            game.title,
            game.install_path
                .as_ref()
                .map(|path| path.display().to_string())
                .unwrap_or_default()
        );
    }

    if let Some(game) = owned.first() {
        let size = provider.install_size(&game.key.product_id).await?;
        println!("  install size for {}: {}", game.title, format_bytes(size));

        let achievements = provider.achievements(&game.key.product_id).await?;
        println!(
            "  achievements: {}/{}",
            achievements.unlocked, achievements.total
        );
    }

    // A progress sink is a plain closure: Quark forwards it to its UI.
    let sink: epicdl::util::ProgressSink = Arc::new(|event: epicdl::util::ProgressEvent| {
        println!(
            "{}: {:?} ({})",
            event.stage,
            event.percent(),
            event.speed_text().unwrap_or_default()
        );
    });

    // Install looks like this; kept commented so this example never writes.
    //
    // let mut options = epicdl::install::InstallOptions::from_config(provider.api().config());
    // options.base_path = std::path::PathBuf::from("/games/Epic");
    // let result = provider
    //     .install(
    //         game.key.product_id.as_str(),
    //         options,
    //         sink.clone(),
    //         CancelToken::new(),
    //     )
    //     .await?;
    // println!("installed {} at {}", result.installed.app_name, result.installed.install_path.display());

    let _ = (sink, no_progress(), CancelToken::new());
    Ok(())
}
