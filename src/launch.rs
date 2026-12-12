//! Launch preparation for Epic games.
//!
//! Epic titles need two kinds of arguments: the game's own parameters, and the
//! EGL parameters that carry a short-lived exchange code, the account identity
//! and the sandbox. Quark builds the Proton command; this module supplies the
//! arguments and never logs the token.

use crate::api::EpicApi;
use crate::error::{Error, Result};
use crate::install;
use crate::models::LaunchParameters;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default)]
pub struct LaunchOptions {
    pub offline: bool,
    pub extra_args: Vec<String>,
    pub user_override: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LaunchPlan {
    pub parameters: LaunchParameters,
    /// Complete command that can be spawned on Linux when `epicdl launch
    /// --run` is used (no Proton/Wine is added automatically).
    pub command: Vec<String>,
}

/// Builds the arguments for one game. Online mode calls Epic for a fresh
/// exchange code; offline mode uses an empty password and warns when the game
/// does not support offline play.
pub async fn prepare(
    api: &EpicApi,
    app_name: &str,
    options: LaunchOptions,
) -> Result<LaunchParameters> {
    let installed = install::get_installed(api.config(), app_name)?;
    let executable = installed.executable_path();
    if installed.executable.is_empty() || !executable.is_file() {
        return Err(Error::InvalidData(format!(
            "{} has no valid executable; run `epicdl repair {app_name}`",
            installed.title
        )));
    }
    let (account_id, stored_name) = api.account_identity().await?;
    let display_name = options
        .user_override
        .clone()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or(stored_name);

    let game = if options.offline {
        None
    } else {
        Some(api.game(app_name).await?)
    };
    let mut game_parameters = Vec::new();
    if !installed.launch_parameters.trim().is_empty() {
        game_parameters.extend(split_command_line(&installed.launch_parameters));
    }
    if let Some(game) = &game {
        if let Some(extra) = game.additional_command_line() {
            game_parameters.extend(split_command_line(extra));
        }
    }

    let game_token = if options.offline {
        String::new()
    } else {
        api.exchange_code().await?
    };
    let namespace = if installed.namespace.is_empty() {
        game.as_ref()
            .and_then(|game| game.namespace())
            .unwrap_or_default()
            .to_string()
    } else {
        installed.namespace.clone()
    };
    let locale = api.config().settings.locale.clone();
    let mut egl_parameters = vec![
        "-AUTH_LOGIN=unused".to_string(),
        format!("-AUTH_PASSWORD={game_token}"),
        "-AUTH_TYPE=exchangecode".to_string(),
        format!("-epicapp={app_name}"),
        "-epicenv=Prod".to_string(),
    ];

    if installed.requires_ot && !options.offline {
        if let Some(catalog_id) = game
            .as_ref()
            .and_then(|game| game.catalog_item_id())
            .map(str::to_string)
            .or_else(|| Some(installed.catalog_item_id.clone()))
        {
            let token = api.ownership_token(&namespace, &catalog_id).await?;
            std::fs::create_dir_all(api.config().paths.ownership_tokens())?;
            let name = format!(
                "{}{}.ovt",
                crate::config::sanitize_app_name(&namespace),
                crate::config::sanitize_app_name(&catalog_id)
            );
            let path = api.config().paths.ownership_tokens().join(name);
            crate::util::atomic_write(&path, &token, 0o600)?;
            egl_parameters.push(format!("-epicovt={}", path.display()));
        }
    }

    egl_parameters.extend([
        "-EpicPortal".to_string(),
        format!("-epicusername={display_name}"),
        format!("-epicuserid={account_id}"),
        format!("-epiclocale={locale}"),
        format!("-epicsandboxid={namespace}"),
    ]);
    if let Some(deployment) = installed.deployment_id.as_ref() {
        egl_parameters.push(format!("-epicdeploymentid={deployment}"));
    }

    Ok(LaunchParameters {
        game_parameters,
        egl_parameters,
        game_executable: installed.executable.clone(),
        game_directory: installed.install_path.clone(),
        working_directory: installed.working_directory(),
        account_id,
        display_name,
        namespace,
        offline: options.offline,
        requires_ot: installed.requires_ot,
        user_parameters: options.extra_args,
    })
}

impl LaunchPlan {
    pub fn new(parameters: LaunchParameters, wine: Option<PathBuf>) -> Self {
        let executable = Path::new(&parameters.game_executable);
        let executable = if executable.is_absolute() {
            executable.to_path_buf()
        } else {
            parameters.game_directory.join(executable)
        };
        let mut command = Vec::new();
        if let Some(wine) = wine {
            command.push(wine.display().to_string());
        }
        command.push(executable.display().to_string());
        command.extend(parameters.all_arguments());
        Self {
            parameters,
            command,
        }
    }
}

/// Splits a Windows-style command line. Supports single and double quotes and
/// backslash escapes; empty arguments are kept when quoted.
pub fn split_command_line(input: &str) -> Vec<String> {
    let mut arguments = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    let mut characters = input.chars().peekable();
    while let Some(character) = characters.next() {
        match character {
            // Windows paths keep their backslashes. A backslash only escapes a
            // quote, matching how Epic's launcher parses its arguments.
            '\\' => match characters.peek() {
                Some('"') | Some('\'') => {
                    if let Some(escaped) = characters.next() {
                        current.push(escaped);
                    }
                    started = true;
                }
                _ => {
                    current.push('\\');
                    started = true;
                }
            },
            '"' | '\'' => {
                if quote == Some(character) {
                    quote = None;
                } else if quote.is_none() {
                    quote = Some(character);
                } else {
                    current.push(character);
                }
                started = true;
            }
            character if character.is_whitespace() && quote.is_none() => {
                if started {
                    arguments.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            character => {
                current.push(character);
                started = true;
            }
        }
    }
    if started {
        arguments.push(current);
    }
    arguments
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn epic_style_arguments_are_split() {
        assert_eq!(
            split_command_line("-windowed -epiclocale=en-US"),
            vec!["-windowed", "-epiclocale=en-US"]
        );
        assert_eq!(
            split_command_line(r#"-path="C:\Games\My Game" -flag"#),
            vec!["-path=C:\\Games\\My Game", "-flag"]
        );
        assert_eq!(
            split_command_line("'one two' three"),
            vec!["one two", "three"]
        );
        assert!(split_command_line("  ").is_empty());
    }

    #[test]
    fn a_launch_plan_puts_arguments_after_the_executable() {
        let parameters = LaunchParameters {
            game_parameters: vec!["-windowed".into()],
            egl_parameters: vec!["-EpicPortal".into()],
            game_executable: "Bin/Game.exe".into(),
            game_directory: PathBuf::from("/games/Game"),
            working_directory: PathBuf::from("/games/Game/Bin"),
            ..LaunchParameters::default()
        };
        let plan = LaunchPlan::new(parameters, None);
        // The executable is relative to the install folder, never to its own
        // parent directory (`Bin/Bin/Game.exe` was the old bug).
        assert_eq!(plan.command[0], "/games/Game/Bin/Game.exe");
        assert_eq!(plan.command[1], "-windowed");
        assert_eq!(plan.command[2], "-EpicPortal");
    }
}
