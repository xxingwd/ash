//! Retire the per-schedule interpreter; Bash is a host setting, not a task field.
use crate::{database, to_v46, InspectionError};
use rusqlite::{params, Connection, TransactionBehavior};
use serde::{Deserialize, Serialize};

pub(super) const TARGET_VERSION: i64 = 47;

pub(super) fn verify_layout(db: &Connection) -> Result<(), crate::to_v35::UpgradeError> {
    to_v46::verify_layout_at(db, TARGET_VERSION)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Config {
    name: String,
    enabled: bool,
    interval_seconds: u32,
    action: Action,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Prompt {
        prompt: String,
    },
    Script {
        script: String,
        #[serde(default)]
        notify: Notification,
        #[serde(default = "default_timeout")]
        timeout_seconds: Option<u32>,
        #[serde(
            default,
            deserialize_with = "present_interpreter",
            skip_serializing_if = "Option::is_none"
        )]
        interpreter: Option<Interpreter>,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Interpreter {
    Bash,
    Sh,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Notification {
    #[default]
    None,
    Inject,
    Followup,
}

fn default_timeout() -> Option<u32> {
    Some(30)
}

fn present_interpreter<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Interpreter>, D::Error> {
    Interpreter::deserialize(deserializer).map(Some)
}

fn decode(raw: &str) -> Result<Config, InspectionError> {
    serde_json::from_str(raw).map_err(|_| InspectionError::Upgrade)
}

pub(super) fn verify_facts(db: &Connection) -> Result<(), InspectionError> {
    to_v46::verify_facts(db).map_err(|_| InspectionError::Upgrade)?;
    let mut stmt = db
        .prepare("SELECT config FROM bot_schedules")
        .map_err(|_| InspectionError::Upgrade)?;
    let mut rows = stmt.query([]).map_err(|_| InspectionError::Upgrade)?;
    while let Some(row) = rows.next().map_err(|_| InspectionError::Upgrade)? {
        let raw: String = row.get(0).map_err(|_| InspectionError::Upgrade)?;
        if matches!(
            decode(&raw)?.action,
            Action::Script {
                interpreter: Some(_),
                ..
            }
        ) {
            return Err(InspectionError::Upgrade);
        }
    }
    Ok(())
}

pub(super) fn upgrade(db: &mut Connection) -> Result<usize, InspectionError> {
    to_v46::verify_layout(db).map_err(|_| InspectionError::Upgrade)?;
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| InspectionError::Upgrade)?;
    let mut disabled = 0;
    let changes = {
        let mut stmt = tx
            .prepare("SELECT id, config, revision FROM bot_schedules")
            .map_err(|_| InspectionError::Upgrade)?;
        let mut rows = stmt.query([]).map_err(|_| InspectionError::Upgrade)?;
        let mut changes = Vec::new();
        while let Some(row) = rows.next().map_err(|_| InspectionError::Upgrade)? {
            let raw: String = row.get(1).map_err(|_| InspectionError::Upgrade)?;
            let mut config = decode(&raw)?;
            let Action::Script { interpreter, .. } = &mut config.action else {
                continue;
            };
            let Some(interpreter) = interpreter.take() else {
                continue;
            };
            if matches!(interpreter, Interpreter::Sh) && config.enabled {
                config.enabled = false;
                disabled += 1;
            }
            let id: String = row.get(0).map_err(|_| InspectionError::Upgrade)?;
            let revision: i64 = row.get(2).map_err(|_| InspectionError::Upgrade)?;
            let next_revision = revision
                .checked_add(1)
                .filter(|_| revision >= 0)
                .ok_or(InspectionError::Upgrade)?;
            let config = serde_json::to_string(&config).map_err(|_| InspectionError::Upgrade)?;
            changes.push((id, config, next_revision));
        }
        changes
    };
    for (id, config, revision) in changes {
        tx.execute(
            "UPDATE bot_schedules SET config=?2,revision=?3 WHERE id=?1",
            params![id, config, revision],
        )
        .map_err(|_| InspectionError::Upgrade)?;
    }
    tx.pragma_update(None, "user_version", TARGET_VERSION)
        .map_err(|_| InspectionError::Upgrade)?;
    verify_layout(&tx).map_err(|_| InspectionError::Upgrade)?;
    verify_facts(&tx)?;
    database::validate_integrity(&tx)?;
    tx.commit().map_err(|_| InspectionError::Upgrade)?;
    Ok(disabled)
}

#[cfg(test)]
mod tests;
