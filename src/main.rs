use clap::{Args, Parser, Subcommand};
use epicdl::config::Config;
use epicdl::error::{Error, Result};
use epicdl::install::{self, InstallOptions};
use epicdl::launch::{self, LaunchOptions, LaunchPlan};
use epicdl::saves::{self, SaveSyncOptions};
use epicdl::util::{format_bytes, CancelToken, ProgressEvent, ProgressSink};
use epicdl::{EpicApi, VERSION};
use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Parser, Debug)]
#[command(
    name = "epicdl",
    version,
    about = "Native Epic Games client for Linux and Quark",
    long_about = "Native Rust replacement for the Legendary CLI. Installs Windows Epic games, \
                  syncs Epic cloud saves, reads achievements and playtime. No Python."
)]
struct Cli {
    /// Machine-readable JSON output.
    #[arg(long, global = true)]
    json: bool,

    /// Verbose logs on stderr.
    #[arg(short, long, global = true)]
    verbose: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Sign in, import a Legendary session, or inspect the account.
    Auth {
        #[command(subcommand)]
        action: AuthAction,
    },
    /// List owned Epic games.
    List {
        /// Refresh catalog metadata instead of using the local cache.
        #[arg(long)]
        refresh: bool,
    },
    /// Show one game's Epic metadata.
    Info { app: String },
    /// Download and install a Windows game.
    Install {
        app: String,
        #[arg(long)]
        base_path: Option<PathBuf>,
        #[arg(long)]
        folder: Option<String>,
        #[arg(long)]
        workers: Option<usize>,
        #[arg(long)]
        force: bool,
        /// Hash every file after installation.
        #[arg(long)]
        verify: bool,
    },
    /// Check for and install a newer build.
    Update {
        app: String,
        #[arg(long)]
        base_path: Option<PathBuf>,
        #[arg(long)]
        workers: Option<usize>,
    },
    /// Remove a game.
    Uninstall {
        app: String,
        /// Keep the files and only remove the epicdl record.
        #[arg(long)]
        keep_files: bool,
    },
    /// List games installed by epicdl.
    #[command(name = "list-installed")]
    ListInstalled,
    /// Check installed files against the stored manifest.
    Verify { app: String },
    /// Re-download broken files.
    Repair { app: String },
    /// Print launch parameters, or start the game through Wine.
    Launch {
        app: String,
        #[arg(long)]
        offline: bool,
        /// Start the process instead of only printing parameters.
        #[arg(long)]
        run: bool,
        /// Wine or Proton binary used with --run.
        #[arg(long)]
        wine: Option<PathBuf>,
        #[arg(long, trailing_var_arg = true, allow_hyphen_values = true)]
        extra: Vec<String>,
    },
    /// Show Epic achievements.
    Achievements { app: String },
    /// Show Epic playtime.
    Playtime { app: String },
    /// List, download, upload or sync Epic cloud saves.
    Saves {
        #[command(subcommand)]
        action: SavesAction,
    },
    /// Install or enable the Epic Online Services overlay.
    Overlay {
        #[command(subcommand)]
        action: OverlayAction,
    },
    /// Account, paths and installation summary.
    Status,
}

#[derive(Subcommand, Debug)]
enum AuthAction {
    /// Print the Epic login URL.
    Url,
    /// Sign in. Without --code, the code is read from stdin.
    Login {
        #[arg(long)]
        code: Option<String>,
    },
    /// Exchange an authorization code.
    Code { code: String },
    /// Reuse the session written by Legendary or Quark.
    #[command(name = "import-legendary")]
    ImportLegendary,
    /// Show the stored account without printing tokens.
    Status,
    /// Delete the stored session.
    Logout,
}

#[derive(Subcommand, Debug)]
enum SavesAction {
    /// List cloud save versions.
    List { app: String },
    /// Download the newest cloud save.
    Download {
        app: String,
        #[arg(long)]
        prefix: Option<PathBuf>,
        #[arg(long)]
        path: Option<PathBuf>,
        #[arg(long)]
        manifest: Option<String>,
        #[arg(long)]
        backup: bool,
    },
    /// Upload the local save folder.
    Upload {
        app: String,
        #[arg(long)]
        prefix: Option<PathBuf>,
        #[arg(long)]
        path: Option<PathBuf>,
    },
    /// Upload or download, whichever side is newer.
    Sync {
        app: String,
        #[arg(long)]
        prefix: Option<PathBuf>,
        #[arg(long)]
        path: Option<PathBuf>,
        #[arg(long)]
        force_upload: bool,
        #[arg(long)]
        force_download: bool,
        #[arg(long)]
        backup: bool,
        /// Show what would happen without touching files.
        #[arg(long)]
        dry_run: bool,
    },
    /// Delete old cloud save versions.
    Delete {
        app: String,
        /// Number of newest versions to keep.
        #[arg(long, default_value_t = 1)]
        keep: usize,
    },
}

#[derive(Subcommand, Debug)]
enum OverlayAction {
    /// Download the overlay.
    Install {
        #[arg(long)]
        path: Option<PathBuf>,
    },
    /// Register the overlay in a Wine/Proton prefix.
    Enable { prefix: PathBuf },
    /// Remove the overlay registration.
    Disable { prefix: PathBuf },
    /// Show install and registration state.
    Status { prefix: Option<PathBuf> },
}

#[derive(Args, Debug, Clone)]
struct InstallArgs {
    #[arg(long)]
    base_path: Option<PathBuf>,
    #[arg(long)]
    folder: Option<String>,
    #[arg(long)]
    workers: Option<usize>,
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    if cli.verbose {
        let _ = tracing_subscriber::fmt()
            .with_env_filter(
                tracing_subscriber::EnvFilter::try_from_default_env()
                    .unwrap_or_else(|_| "epicdl=debug".into()),
            )
            .with_writer(std::io::stderr)
            .try_init();
    }
    if let Err(error) = run(cli).await {
        let _ = writeln!(std::io::stderr(), "error: {error}");
        std::process::exit(1);
    }
}

async fn run(cli: Cli) -> Result<()> {
    let json = cli.json;
    match cli.command {
        Command::Auth { action } => auth(action, json).await,
        Command::List { refresh } => list(refresh, json).await,
        Command::Info { app } => info(&app, json).await,
        Command::Install {
            app,
            base_path,
            folder,
            workers,
            force,
            verify,
        } => {
            install_game(
                &app,
                InstallArgs {
                    base_path,
                    folder,
                    workers,
                },
                force,
                verify,
                json,
            )
            .await
        }
        Command::Update {
            app,
            base_path,
            workers,
        } => {
            install_game(
                &app,
                InstallArgs {
                    base_path,
                    folder: None,
                    workers,
                },
                false,
                false,
                json,
            )
            .await
        }
        Command::Uninstall { app, keep_files } => {
            let config = Config::discover()?;
            install::uninstall(&config, &app, keep_files)?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(
                        &serde_json::json!({"uninstalled": app, "kept_files": keep_files})
                    )?
                );
            } else {
                println!("Removed {app}.");
            }
            Ok(())
        }
        Command::ListInstalled => list_installed(json),
        Command::Verify { app } => {
            let config = Config::discover()?;
            let report = install::verify(&config, &app)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else if report.is_ok() {
                println!("All {} files match the manifest.", report.checked);
            } else {
                println!(
                    "{} checked: {} missing, {} corrupted, {} wrong symlink(s).",
                    report.checked,
                    report.missing.len(),
                    report.corrupted.len(),
                    report.symlink_mismatch.len()
                );
                for file in report
                    .missing
                    .iter()
                    .chain(report.corrupted.iter())
                    .chain(report.symlink_mismatch.iter())
                {
                    println!("  {file}");
                }
            }
            Ok(())
        }
        Command::Repair { app } => repair(&app, json).await,
        Command::Launch {
            app,
            offline,
            run,
            wine,
            extra,
        } => launch_game(&app, offline, run, wine, extra, json).await,
        Command::Achievements { app } => achievements(&app, json).await,
        Command::Playtime { app } => playtime(&app, json).await,
        Command::Saves { action } => saves(action, json).await,
        Command::Overlay { action } => overlay(action, json).await,
        Command::Status => status(json).await,
    }
}

async fn api() -> Result<EpicApi> {
    EpicApi::new(Config::discover()?).await
}

async fn auth(action: AuthAction, json: bool) -> Result<()> {
    match action {
        AuthAction::Url => {
            let url = EpicApi::login_url();
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({"login_url": url}))?
                );
            } else {
                println!("Open this URL, sign in, and copy the authorizationCode value:\n{url}");
            }
            Ok(())
        }
        AuthAction::Login { code } => {
            let api = api().await?;
            let code = match code {
                Some(code) => code,
                None => {
                    println!(
                        "Open this URL, sign in, and copy the authorizationCode value:\n{}",
                        EpicApi::login_url()
                    );
                    print!("authorizationCode: ");
                    let _ = std::io::stdout().flush();
                    let mut line = String::new();
                    std::io::stdin().read_line(&mut line)?;
                    line.trim().to_string()
                }
            };
            let session = api.login_with_code(&code).await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "account_id": session.account_id,
                        "display_name": session.display_name
                    }))?
                );
            } else {
                println!("Signed in as {}.", session.display_name);
            }
            Ok(())
        }
        AuthAction::Code { code } => {
            let api = api().await?;
            let session = api.login_with_code(&code).await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "account_id": session.account_id,
                        "display_name": session.display_name
                    }))?
                );
            } else {
                println!("Signed in as {}.", session.display_name);
            }
            Ok(())
        }
        AuthAction::ImportLegendary => {
            let api = api().await?;
            let session = api.import_legendary_session().await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "account_id": session.account_id,
                        "display_name": session.display_name,
                        "imported": true
                    }))?
                );
            } else {
                println!(
                    "Imported the existing session for {}.",
                    session.display_name
                );
            }
            Ok(())
        }
        AuthAction::Status => {
            let api = api().await?;
            match api.current_session().await {
                Some(session) => {
                    let valid = session.access_valid(epicdl::util::now_ts());
                    if json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&serde_json::json!({
                                "signed_in": true,
                                "account_id": session.account_id,
                                "display_name": session.display_name,
                                "expires_at": session.expires_at,
                                "access_token_valid": valid
                            }))?
                        );
                    } else {
                        println!(
                            "Signed in as {} ({}){}",
                            session.display_name,
                            session.account_id,
                            if valid {
                                ""
                            } else {
                                " - session will be refreshed on next use"
                            }
                        );
                    }
                }
                None => {
                    if json {
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&serde_json::json!({"signed_in": false}))?
                        );
                    } else {
                        println!("Not signed in. Run `epicdl auth login`.");
                    }
                }
            }
            Ok(())
        }
        AuthAction::Logout => {
            let api = api().await?;
            api.logout().await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({"signed_out": true}))?
                );
            } else {
                println!("Signed out.");
            }
            Ok(())
        }
    }
}

async fn list(refresh: bool, json: bool) -> Result<()> {
    let api = api().await?;
    let games = api.library(refresh).await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&games)?);
        return Ok(());
    }
    if games.is_empty() {
        println!("No owned Epic games were found.");
        return Ok(());
    }
    println!("{:<48} TITLE", "APP NAME");
    for game in games {
        println!("{:<48} {}", game.app_name, game.app_title);
    }
    Ok(())
}

async fn info(app: &str, json: bool) -> Result<()> {
    let api = api().await?;
    let game = api.game(app).await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&game)?);
        return Ok(());
    }
    println!("{} ({})", game.app_title, game.app_name);
    if let Some(version) = game.version(&api.config().settings.platform) {
        println!("Version:     {version}");
    }
    if let Some(namespace) = game.namespace() {
        println!("Namespace:   {namespace}");
    }
    if let Some(catalog) = game.catalog_item_id() {
        println!("Catalog:     {catalog}");
    }
    println!(
        "Cloud saves: {}",
        game.cloud_save_folder().unwrap_or("not supported")
    );
    println!(
        "Offline:     {}",
        if game.can_run_offline() { "yes" } else { "no" }
    );
    if let Some(cover) = game.cover_url() {
        println!("Cover:       {cover}");
    }
    Ok(())
}

async fn install_game(
    app: &str,
    args: InstallArgs,
    force: bool,
    verify: bool,
    json: bool,
) -> Result<()> {
    let config = Config::discover()?;
    let api = EpicApi::new(config.clone()).await?;
    let mut options = InstallOptions::from_config(&config);
    if let Some(base) = args.base_path {
        options.base_path = base;
    }
    options.folder = args.folder;
    if let Some(workers) = args.workers {
        options.workers = workers.clamp(1, 32);
    }
    options.force = force;
    options.verify_after = verify;
    let progress = progress_sink(json);
    let cancel = cancellation_token();
    let result = install::install(&api, app, options, progress, cancel).await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&result)?);
        return Ok(());
    }
    if result.already_current {
        println!("{} is already up to date.", result.installed.title);
    } else {
        println!(
            "{} {} at {}",
            if result.updated {
                "Updated"
            } else {
                "Installed"
            },
            result.installed.title,
            result.installed.install_path.display()
        );
        println!(
            "{} file(s), {} chunk(s), {} downloaded.",
            result.files,
            result.chunks,
            format_bytes(result.downloaded_bytes)
        );
    }
    Ok(())
}

async fn repair(app: &str, json: bool) -> Result<()> {
    let api = api().await?;
    let progress = progress_sink(json);
    let cancel = cancellation_token();
    let result = install::repair(&api, app, progress, cancel).await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&result)?);
        return Ok(());
    }
    println!(
        "{}: {} missing, {} corrupted before; {} downloaded.",
        result.installed.title,
        result.before.missing.len(),
        result.before.corrupted.len(),
        format_bytes(result.downloaded_bytes)
    );
    if !result.after.is_ok() {
        println!("Some files still fail verification.");
    }
    Ok(())
}

async fn launch_game(
    app: &str,
    offline: bool,
    run: bool,
    wine: Option<PathBuf>,
    extra: Vec<String>,
    json: bool,
) -> Result<()> {
    let api = api().await?;
    let parameters = launch::prepare(
        &api,
        app,
        LaunchOptions {
            offline,
            extra_args: extra,
            user_override: None,
        },
    )
    .await?;
    let plan = LaunchPlan::new(parameters, wine.clone());
    if run {
        if wine.is_none()
            && plan
                .parameters
                .game_executable
                .to_lowercase()
                .ends_with(".exe")
        {
            return Err(Error::InvalidData(
                "this is a Windows executable; pass --wine /path/to/wine (or use Quark for Proton)"
                    .to_string(),
            ));
        }
        let mut command = std::process::Command::new(&plan.command[0]);
        command
            .args(&plan.command[1..])
            .current_dir(&plan.parameters.working_directory);
        let child = command.spawn()?;
        if json {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "pid": child.id(),
                    "executable": plan.parameters.game_executable,
                    "offline": plan.parameters.offline
                }))?
            );
        } else {
            println!(
                "Started {} (pid {}).",
                plan.parameters.game_executable,
                child.id()
            );
        }
        return Ok(());
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&plan)?);
        return Ok(());
    }
    println!("Executable: {}", plan.parameters.game_executable);
    println!("Directory:  {}", plan.parameters.game_directory.display());
    println!("Arguments:  {}", plan.parameters.all_arguments().len());
    println!("Use --json for the full argument list, or --run --wine <wine> to start.");
    Ok(())
}

async fn achievements(app: &str, json: bool) -> Result<()> {
    let api = api().await?;
    let info = epicdl::achievements::fetch(&api, app).await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&info)?);
        return Ok(());
    }
    println!("{} / {} achievements unlocked", info.unlocked, info.total);
    for row in info.rows {
        let mark = if row.unlocked { "[x]" } else { "[ ]" };
        let rarity = row
            .rarity
            .map(|percent| format!(" ({percent:.1}%)"))
            .unwrap_or_default();
        println!("{mark} {}{rarity}", row.name);
        if !row.description.is_empty() {
            println!("    {}", row.description);
        }
    }
    Ok(())
}

async fn playtime(app: &str, json: bool) -> Result<()> {
    let api = api().await?;
    let seconds = epicdl::playtime::fetch(&api, app).await?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "app_name": app,
                "seconds": seconds,
                "formatted": epicdl::playtime::format_duration(seconds)
            }))?
        );
    } else {
        println!("{}", epicdl::playtime::format_duration(seconds));
    }
    Ok(())
}

async fn saves(action: SavesAction, json: bool) -> Result<()> {
    let api = api().await?;
    match action {
        SavesAction::List { app } => {
            let versions = saves::list(&api, &app).await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&versions)?);
            } else if versions.is_empty() {
                println!("No cloud saves for {app}.");
            } else {
                for version in versions {
                    println!(
                        "{}  {}",
                        saves::format_timestamp(version.timestamp),
                        version.name
                    );
                }
            }
            Ok(())
        }
        SavesAction::Download {
            app,
            prefix,
            path,
            manifest,
            backup,
        } => {
            let target = saves::target(&api, &app, prefix.as_deref(), path.as_deref()).await?;
            let progress = progress_sink(json);
            let cancel = cancellation_token();
            let report = saves::download(
                &api,
                &app,
                &target.path,
                manifest.as_deref(),
                backup,
                progress,
                cancel,
            )
            .await?;
            print_save_report(&report, json)
        }
        SavesAction::Upload { app, prefix, path } => {
            let target = saves::target(&api, &app, prefix.as_deref(), path.as_deref()).await?;
            let progress = progress_sink(json);
            let cancel = cancellation_token();
            let report = saves::upload(&api, &app, &target.path, progress, cancel).await?;
            print_save_report(&report, json)
        }
        SavesAction::Sync {
            app,
            prefix,
            path,
            force_upload,
            force_download,
            backup,
            dry_run,
        } => {
            let progress = progress_sink(json);
            let cancel = cancellation_token();
            let report = saves::sync(
                &api,
                SaveSyncOptions {
                    app_name: app,
                    wine_prefix: prefix,
                    save_path: path,
                    force_upload,
                    force_download,
                    backup,
                    dry_run,
                },
                progress,
                cancel,
            )
            .await?;
            print_save_report(&report, json)
        }
        SavesAction::Delete { app, keep } => {
            let deleted = saves::delete_versions(&api, &app, keep).await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "deleted": deleted,
                        "kept": keep
                    }))?
                );
            } else {
                println!("Deleted {deleted} cloud save version(s).");
            }
            Ok(())
        }
    }
}

fn print_save_report(report: &saves::SaveSyncReport, json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(report)?);
        return Ok(());
    }
    match report.action.as_str() {
        "download" => println!(
            "Downloaded {} file(s), {} to {}.",
            report.files_downloaded,
            format_bytes(report.bytes),
            report.local_path.display()
        ),
        "upload" => println!(
            "Uploaded {} file(s), {} from {}.",
            report.files_uploaded,
            format_bytes(report.bytes),
            report.local_path.display()
        ),
        _ => println!("Already in sync: {}", report.local_path.display()),
    }
    if let Some(backup) = &report.backup_path {
        println!("Backup: {}", backup.display());
    }
    Ok(())
}

async fn overlay(action: OverlayAction, json: bool) -> Result<()> {
    let config = Config::discover()?;
    match action {
        OverlayAction::Install { path } => {
            let api = EpicApi::new(config.clone()).await?;
            let progress = progress_sink(json);
            let cancel = cancellation_token();
            let installed =
                epicdl::overlay::install(&api, path, config.settings.max_workers, progress, cancel)
                    .await?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "install_path": installed,
                        "installed": true
                    }))?
                );
            } else {
                println!("Epic overlay installed at {}.", installed.display());
            }
            Ok(())
        }
        OverlayAction::Enable { prefix } => {
            let path = epicdl::overlay::enable(&config, &prefix)?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "prefix": prefix,
                        "overlay_path": path,
                        "enabled": true
                    }))?
                );
            } else {
                println!("Epic overlay enabled in {}.", prefix.display());
            }
            Ok(())
        }
        OverlayAction::Disable { prefix } => {
            epicdl::overlay::disable(&prefix)?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "prefix": prefix,
                        "enabled": false
                    }))?
                );
            } else {
                println!("Epic overlay disabled in {}.", prefix.display());
            }
            Ok(())
        }
        OverlayAction::Status { prefix } => {
            let status = epicdl::overlay::status(&config, prefix.as_deref());
            if json {
                println!("{}", serde_json::to_string_pretty(&status)?);
            } else {
                println!(
                    "Installed: {}",
                    status
                        .install_path
                        .as_ref()
                        .map(|path| path.display().to_string())
                        .unwrap_or_else(|| "no".to_string())
                );
                println!("Enabled in prefix: {}", status.enabled_prefix.is_some());
            }
            Ok(())
        }
    }
}

async fn status(json: bool) -> Result<()> {
    let config = Config::discover()?;
    let api = EpicApi::new(config.clone()).await?;
    let session = api.current_session().await;
    let installed = install::list_installed(&config).unwrap_or_default();
    let overlay = epicdl::overlay::installed_path(&config);
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "version": VERSION,
                "signed_in": session.is_some(),
                "account": session.as_ref().map(|session| serde_json::json!({
                    "account_id": session.account_id,
                    "display_name": session.display_name,
                    "expires_at": session.expires_at
                })),
                "install_dir": config.settings.install_dir,
                "config_dir": config.paths.config_dir,
                "data_dir": config.paths.data_dir,
                "installed_games": installed.len(),
                "overlay": overlay,
                "platform": "Linux"
            }))?
        );
        return Ok(());
    }
    println!("epicdl {VERSION} (Linux)");
    match &session {
        Some(session) => println!(
            "Account:     {} ({})",
            session.display_name, session.account_id
        ),
        None => println!("Account:     not signed in"),
    }
    println!("Install dir: {}", config.settings.install_dir.display());
    println!("Config:      {}", config.paths.config_dir.display());
    println!("Installed:   {}", installed.len());
    println!(
        "Overlay:     {}",
        overlay
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| "not installed".to_string())
    );
    Ok(())
}

fn progress_sink(json: bool) -> ProgressSink {
    if json {
        Arc::new(|event: ProgressEvent| {
            let percent = if event.total_bytes > 0 {
                (event.downloaded_bytes as f64 / event.total_bytes as f64 * 100.0).min(100.0)
            } else if event.total > 0 {
                (event.current as f64 / event.total as f64 * 100.0).min(100.0)
            } else {
                0.0
            };
            let value = serde_json::json!({
                "event": "progress",
                "stage": event.stage,
                "current": event.current,
                "total": event.total,
                "downloaded_bytes": event.downloaded_bytes,
                "total_bytes": event.total_bytes,
                "percent": (percent * 10.0).round() / 10.0,
                "bytes_per_second": event.bytes_per_second,
                "file": event.file,
                "message": event.message
            });
            let _ = writeln!(std::io::stderr(), "{value}");
        })
    } else {
        Arc::new(|event: ProgressEvent| {
            if let Some(message) = &event.message {
                let _ = writeln!(std::io::stderr(), "{message}");
                return;
            }
            let percent = if event.total_bytes > 0 {
                event.downloaded_bytes as f64 / event.total_bytes as f64 * 100.0
            } else if event.total > 0 {
                event.current as f64 / event.total as f64 * 100.0
            } else {
                0.0
            };
            let sizes = if event.total_bytes > 0 {
                format!(
                    "  {} / {}",
                    format_bytes(event.downloaded_bytes),
                    format_bytes(event.total_bytes)
                )
            } else {
                String::new()
            };
            let _ = write!(
                std::io::stderr(),
                "\r[{}] {:5.1}%{}   ",
                event.stage,
                percent,
                sizes
            );
            let _ = std::io::stderr().flush();
            if event.current == event.total && event.total > 0 {
                let _ = writeln!(std::io::stderr());
            }
        })
    }
}

fn cancellation_token() -> CancelToken {
    let token = CancelToken::new();
    let clone = token.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            clone.cancel();
        }
    });
    token
}

fn list_installed(json: bool) -> Result<()> {
    let config = Config::discover()?;
    let installed = install::list_installed(&config)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&installed)?);
        return Ok(());
    }
    if installed.is_empty() {
        println!("No games installed by epicdl.");
        return Ok(());
    }
    println!("{:<32} {:<12} PATH", "TITLE", "VERSION");
    for game in installed {
        println!(
            "{:<32} {:<12} {}",
            game.title,
            game.version,
            game.install_path.display()
        );
    }
    Ok(())
}
