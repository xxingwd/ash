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
        config: decode(row.get("config")?)?,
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
