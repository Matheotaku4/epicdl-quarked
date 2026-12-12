//! Epic achievements: definition (names, descriptions, icons, rarity) merged
//! with the player's unlock records.
//!
//! Epic publishes those as two GraphQL queries. A missing player record is not
//! an error: new accounts often have no entry until the game runs once.

use crate::api::EpicApi;
use crate::error::{Error, Result};
use crate::models::{AchievementInfo, AchievementRow};
use serde_json::Value;
use std::collections::HashMap;

pub async fn fetch(api: &EpicApi, app_name: &str) -> Result<AchievementInfo> {
    let game = api.game(app_name).await?;
    let namespace = game
        .namespace()
        .ok_or_else(|| Error::InvalidData("the game has no Epic namespace".to_string()))?;
    let definition = api.achievements_definition(namespace).await?;
    let player = api.achievements_player(namespace).await.ok();
    parse(&definition, player.as_ref())
}

/// Pure merge function so the shape can be tested without network access.
pub fn parse(definition: &Value, player: Option<&Value>) -> Result<AchievementInfo> {
    if let Some(errors) = definition.get("errors").and_then(Value::as_array) {
        if let Some(message) = errors
            .first()
            .and_then(|error| error.get("message"))
            .and_then(Value::as_str)
        {
            return Err(Error::Api(format!("Epic achievements: {message}")));
        }
    }
    let record = definition
        .pointer("/data/Achievement/productAchievementsRecordBySandbox")
        .ok_or_else(|| Error::Api("this game does not publish Epic achievements".to_string()))?;
    let total = record
        .get("totalAchievements")
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;

    let mut player_records: HashMap<String, PlayerRecord> = HashMap::new();
    if let Some(player) = player {
        let root = player
            .pointer("/data/PlayerAchievement/playerAchievementGameRecordsBySandbox")
            .unwrap_or(player);
        let records = match root {
            Value::Array(records) => records.as_slice(),
            other => other
                .get("records")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]),
        };
        for record in records {
            let awards = record
                .get("playerAchievements")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            for award in awards {
                let Some(achievement) = award.get("playerAchievement") else {
                    continue;
                };
                let name = achievement
                    .get("achievementName")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if name.is_empty() {
                    continue;
                }
                let unlocked = achievement
                    .get("unlocked")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let mut progress = achievement
                    .get("progress")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0) as f32;
                if progress > 1.0 && progress <= 100.0 {
                    progress /= 100.0;
                }
                player_records.insert(
                    name.to_string(),
                    PlayerRecord {
                        unlocked,
                        progress,
                        unlock_date: achievement
                            .get("unlockDate")
                            .and_then(Value::as_str)
                            .map(str::to_string),
                    },
                );
            }
        }
    }

    let mut rows = Vec::new();
    if let Some(achievements) = record.get("achievements").and_then(Value::as_array) {
        for entry in achievements {
            let Some(achievement) = entry.get("achievement") else {
                continue;
            };
            let key = achievement
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_string();
            if key.is_empty() {
                continue;
            }
            let player = player_records.get(&key);
            let unlocked = player.map(|record| record.unlocked).unwrap_or(false);
            let unlocked_name = non_empty(achievement, "unlockedDisplayName");
            let locked_name = non_empty(achievement, "lockedDisplayName");
            let name = if unlocked {
                unlocked_name.or(locked_name).unwrap_or_else(|| key.clone())
            } else {
                locked_name.or(unlocked_name).unwrap_or_else(|| key.clone())
            };
            let description = if unlocked {
                non_empty(achievement, "unlockedDescription")
                    .or_else(|| non_empty(achievement, "lockedDescription"))
            } else {
                non_empty(achievement, "lockedDescription")
                    .or_else(|| non_empty(achievement, "unlockedDescription"))
            }
            .unwrap_or_default();
            let icon_url = if unlocked {
                non_empty(achievement, "unlockedIconLink")
                    .or_else(|| non_empty(achievement, "lockedIconLink"))
            } else {
                non_empty(achievement, "lockedIconLink")
                    .or_else(|| non_empty(achievement, "unlockedIconLink"))
            };
            let rarity = achievement
                .pointer("/rarity/percent")
                .and_then(Value::as_f64)
                .map(|percent| percent as f32);
            let xp = achievement
                .get("XP")
                .and_then(Value::as_u64)
                .or_else(|| achievement.get("xp").and_then(Value::as_u64))
                .map(|value| value as u32);
            rows.push(AchievementRow {
                key: key.clone(),
                name,
                description,
                unlocked,
                progress: if unlocked {
                    1.0
                } else {
                    player.map(|record| record.progress).unwrap_or(0.0)
                },
                rarity,
                icon_url,
                unlock_date: player.and_then(|record| record.unlock_date.clone()),
                xp,
            });
        }
    }

    if rows.is_empty() && total == 0 {
        return Err(Error::Api(
            "this game does not publish Epic achievements".to_string(),
        ));
    }
    let unlocked = rows.iter().filter(|row| row.unlocked).count() as u32;
    let mut info = AchievementInfo {
        total: total.max(rows.len() as u32),
        unlocked,
        rows,
    };
    info.normalize();
    Ok(info)
}

fn non_empty(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

#[derive(Debug, Clone)]
struct PlayerRecord {
    unlocked: bool,
    progress: f32,
    unlock_date: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn definition() -> Value {
        json!({
            "data": {"Achievement": {"productAchievementsRecordBySandbox": {
                "totalAchievements": 2,
                "achievements": [
                    {"achievement": {
                        "name": "FIRST_STEPS", "hidden": false,
                        "unlockedDisplayName": "First steps",
                        "lockedDisplayName": "Take your first steps",
                        "unlockedDescription": "You moved.",
                        "lockedDescription": "Move for the first time.",
                        "unlockedIconLink": "https://cdn/on.png",
                        "lockedIconLink": "https://cdn/off.png",
                        "XP": 100,
                        "rarity": {"percent": 80.5}
                    }},
                    {"achievement": {
                        "name": "COLLECTOR", "hidden": false,
                        "unlockedDisplayName": "Collector",
                        "lockedDisplayName": "Collector",
                        "lockedDescription": "Collect five.",
                        "lockedIconLink": "https://cdn/off2.png",
                        "rarity": {"percent": 12.0}
                    }}
                ]
            }}}
        })
    }

    fn progress() -> Value {
        json!({
            "data": {"PlayerAchievement": {"playerAchievementGameRecordsBySandbox": {
                "records": [{
                    "playerAchievements": [
                        {"playerAchievement": {
                            "achievementName": "FIRST_STEPS",
                            "unlocked": true, "progress": null,
                            "unlockDate": "2026-01-01T10:00:00.000Z"
                        }},
                        {"playerAchievement": {
                            "achievementName": "COLLECTOR",
                            "unlocked": false, "progress": 0.5
                        }}
                    ]
                }]
            }}}
        })
    }

    #[test]
    fn definitions_and_player_records_are_merged() {
        let info = parse(&definition(), Some(&progress())).unwrap();
        assert_eq!(info.total, 2);
        assert_eq!(info.unlocked, 1);
        let first = info
            .rows
            .iter()
            .find(|row| row.key == "FIRST_STEPS")
            .unwrap();
        assert!(first.unlocked);
        assert_eq!(first.name, "First steps");
        assert_eq!(first.icon_url.as_deref(), Some("https://cdn/on.png"));
        assert_eq!(first.rarity, Some(80.5));
        assert_eq!(first.progress, 1.0);
        let second = info.rows.iter().find(|row| row.key == "COLLECTOR").unwrap();
        assert!(!second.unlocked);
        assert_eq!(second.progress, 0.5);
    }

    #[test]
    fn missing_player_records_leave_everything_locked() {
        let info = parse(&definition(), None).unwrap();
        assert_eq!(info.unlocked, 0);
        assert!(info.rows.iter().all(|row| !row.unlocked));
    }

    #[test]
    fn graphql_errors_are_surfaced() {
        let error =
            parse(&json!({"errors": [{"message": "sandbox not found"}]}), None).unwrap_err();
        assert!(error.to_string().contains("sandbox not found"));
    }
}
