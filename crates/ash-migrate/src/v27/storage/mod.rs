use crate::{Project, Session};
use ash_core::{AshError, MessageId};
use rusqlite::{Connection, Row};
use serde::{de::DeserializeOwned, Serialize};
#[cfg(test)]
use std::path::Path;

pub(super) mod bot_snapshot;
pub(super) mod branch_order;
mod creation_snapshot;
pub(crate) mod foundation;
pub(crate) mod inspection;
mod legacy27;
#[cfg(test)]
pub(crate) fn inspect_snapshot<R>(
    directory: &Path,
    convert: impl FnOnce(inspection::Snapshot) -> std::result::Result<R, crate::InspectionError>,
) -> std::result::Result<R, crate::InspectionError> {
    crate::database::inspect(directory, |c| convert(inspection::snapshot(c)?))
}
pub(crate) type Result<T> = std::result::Result<T, AshError>;
pub(crate) const SCHEMA_VERSION: i64 = 28;
pub(super) fn db(error: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> AshError {
    AshError::Storage(error.into())
}
pub(crate) fn encode(value: &impl Serialize) -> Result<String> {
    serde_json::to_string(value).map_err(db)
}
pub(super) fn decode<T: DeserializeOwned>(value: String) -> rusqlite::Result<T> {
    serde_json::from_str(&value).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })
}

// Schema 27 stored the former strict_tools marker. Validate the original shape
// before converting it to the runtime profile; raw JSON is preserved separately.
pub(super) fn legacy_agent_config(
    raw: &str,
) -> std::result::Result<ash_agent::AgentConfig, serde_json::Error> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct OldAgent {
        #[serde(rename = "profile")]
        _profile: Option<OldProfile>,
        #[serde(rename = "model")]
        _model: ash_core::ModelId,
        #[serde(rename = "system_prompt")]
        _system_prompt: Option<String>,
    }
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct OldProfile {
        #[serde(rename = "name")]
        _name: String,
        #[serde(rename = "description")]
        _description: String,
        #[serde(rename = "instructions")]
        _instructions: String,
        #[serde(rename = "tools")]
        _tools: Option<Vec<String>>,
        #[serde(rename = "skills")]
        _skills: Option<Vec<String>>,
        #[serde(rename = "mcp_servers")]
        _mcp_servers: Option<Vec<String>>,
        #[serde(default, deserialize_with = "strict_marker", rename = "strict_tools")]
        _strict_tools: (),
    }
    fn strict_marker<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<(), D::Error> {
        if <bool as serde::Deserialize>::deserialize(d)? {
            Ok(())
        } else {
            Err(serde::de::Error::custom("non-strict profile"))
        }
    }
    let _: OldAgent = serde_json::from_str(raw)?;
    let mut value: serde_json::Value = serde_json::from_str(raw)?;
    if let Some(profile) = value
        .get_mut("profile")
        .and_then(serde_json::Value::as_object_mut)
    {
        profile.remove("strict_tools");
    }
    serde_json::from_value(value)
}
pub(super) fn id<T: std::str::FromStr>(row: &Row<'_>, column: &str) -> rusqlite::Result<T>
where
    T::Err: std::error::Error + Send + Sync + 'static,
{
    row.get::<_, String>(column)?.parse().map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })
}
fn optional_id<T: std::str::FromStr>(row: &Row<'_>, column: &str) -> rusqlite::Result<Option<T>>
where
    T::Err: std::error::Error + Send + Sync + 'static,
{
    row.get::<_, Option<String>>(column)?
        .map(|v| {
            v.parse().map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })
        })
        .transpose()
}
pub(super) fn natural(row: &Row<'_>, column: &str) -> rusqlite::Result<u64> {
    let value: i64 = row.get(column)?;
    value.try_into().map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Integer, Box::new(e))
    })
}
pub(super) fn integer(value: u64) -> Result<i64> {
    i64::try_from(value).map_err(db)
}
fn project(row: &Row<'_>) -> rusqlite::Result<Project> {
    Ok(Project {
        id: id(row, "id")?,
        directory: row.get::<_, String>("directory")?.into(),
        name: row.get("name")?,
        archived: row.get("archived")?,
    })
}
fn session(row: &Row<'_>) -> rusqlite::Result<Session> {
    Ok(Session {
        id: id(row, "id")?,
        project_id: id(row, "project_id")?,
        parent_id: optional_id(row, "parent_id")?,
        root_id: id(row, "root_id")?,
        selected_branch_id: id(row, "selected_branch_id")?,
        name: row.get("name")?,
        title: row.get("title")?,
        config: legacy_agent_config(&row.get::<_, String>("config")?).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
        })?,
        archived: row.get("archived")?,
        revision: natural(row, "revision")?,
        origin: row
            .get::<_, Option<String>>("origin")?
            .map(decode)
            .transpose()?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}
pub(super) fn query<T, P: rusqlite::Params>(
    c: &Connection,
    sql: &str,
    params: P,
    read: fn(&Row<'_>) -> rusqlite::Result<T>,
) -> Result<Vec<T>> {
    let mut statement = c.prepare(sql).map_err(db)?;
    let rows = statement.query_map(params, read).map_err(db)?;
    rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db)
}

#[cfg(test)]
mod legacy_profile_tests {
    use super::legacy_agent_config;
    use serde_json::json;

    #[test]
    fn frozen_schema25_profiles_project_without_the_retired_marker() {
        let frozen: serde_json::Value =
            serde_json::from_str(crate::bot_specs::SCHEMA25_PROFILES).unwrap();
        assert_eq!(
            ash_agent::BASE_INSTRUCTIONS,
            frozen["base_system_prompt"].as_str().unwrap()
        );
        for name in ["legacy", "generic"] {
            let raw = json!({"model":"p/m", "profile": frozen[name], "system_prompt": null});
            let projected = legacy_agent_config(&raw.to_string()).unwrap();
            let mut expected = frozen[name].clone();
            assert_eq!(
                expected.as_object_mut().unwrap().remove("strict_tools"),
                Some(json!(true))
            );
            assert_eq!(
                serde_json::to_value(projected.profile.unwrap()).unwrap(),
                expected
            );
        }
    }

    #[test]
    fn historical_profile_marker_is_checked_before_projection() {
        let mut value = json!({"model":"p/m","profile":{"name":"r","description":"d","instructions":"i","tools":[]},"system_prompt":null});
        assert!(legacy_agent_config(&value.to_string()).is_ok());
        value["profile"]["strict_tools"] = json!(true);
        assert!(legacy_agent_config(&value.to_string()).is_ok());
        for invalid in [json!(false), json!(null), json!("true")] {
            value["profile"]["strict_tools"] = invalid;
            assert!(legacy_agent_config(&value.to_string()).is_err());
        }
    }
}
