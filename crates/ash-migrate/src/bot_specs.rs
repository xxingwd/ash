//! Offline conversion of the flat Bot creation replay record introduced by schema 25.

use crate::to_v35::UpgradeError;
use ash_core::{ProjectId, SessionId};
use rusqlite::{params, Connection, Transaction};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

// Freeze the destination replay shape so later App model changes do not alter this conversion.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateBot {
    id: SessionId,
    config: BotConfiguration,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BotConfiguration {
    name: String,
    model: Option<String>,
    profile: BotProfile,
    allowed_projects: Vec<ProjectId>,
    #[serde(default = "bot_enabled_by_default")]
    enabled: bool,
}

fn bot_enabled_by_default() -> bool {
    true
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BotProfile {
    description: String,
    instructions: String,
    tools: Vec<String>,
    skills: Vec<String>,
    mcp_servers: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FlatCreate {
    id: SessionId,
    config: FlatConfiguration,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FlatConfiguration {
    name: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    model: Option<String>,
    // Null meant an implicit host catalog. It cannot safely become an explicit
    // selection, so only arrays with provable names are accepted.
    skills: Vec<String>,
    mcp_servers: Vec<String>,
    allowed_projects: Vec<ProjectId>,
    enabled: bool,
}

#[derive(Deserialize)]
struct Schema25Profiles {
    generic: GenericProfile,
}

#[derive(Deserialize)]
struct GenericProfile {
    description: String,
    instructions: String,
    tools: Vec<String>,
}

// The official 24→25 script installed this generic built-in and copied the
// original resource selections to the flat spec. Neither today's built-in nor
// the current, mutable session config can reconstruct the original request.
pub(crate) const SCHEMA25_PROFILES: &str =
    include_str!("../../../scripts/fixtures/bot-profiles-schema25.json");

pub(crate) fn normalize(tx: &Transaction<'_>) -> Result<(), UpgradeError> {
    let mut statement = tx.prepare(SPECS)?;
    let mut rows = statement.query([])?;
    let defaults: Schema25Profiles =
        serde_json::from_str(SCHEMA25_PROFILES).map_err(|_| UpgradeError::BotCreationSpec)?;
    let mut updates = Vec::new();
    while let Some(row) = rows.next()? {
        let (id, raw, thread) = (
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, bool>(2)?,
        );
        if current_spec(&raw, &id, thread) {
            continue;
        }
        let replacement = convert(&raw, &id, thread, &defaults.generic)?;
        let spec =
            serde_json::to_string(&replacement).map_err(|_| UpgradeError::BotCreationSpec)?;
        updates.push((id, spec));
    }
    let mut update = tx.prepare("UPDATE bots SET creation_spec=?2 WHERE session_id=?1")?;
    for (id, spec) in updates {
        update.execute(params![id, spec])?;
    }
    Ok(())
}

pub(crate) fn verify(candidate: &Connection) -> Result<(), UpgradeError> {
    let mut statement = candidate.prepare(SPECS)?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let (id, raw, thread) = (
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, bool>(2)?,
        );
        if !current_spec(&raw, &id, thread) {
            return Err(UpgradeError::BotCreationSpec);
        }
    }
    Ok(())
}

const SPECS: &str = "SELECT b.session_id, b.creation_spec,
    EXISTS(SELECT 1 FROM bot_threads t WHERE t.session_id=b.session_id) FROM bots b";

fn current_spec(raw: &str, id: &str, thread: bool) -> bool {
    if thread {
        // Channel threads are system-created; '{}' marks absence of a public
        // Bot create request, not a legacy root replay fingerprint.
        return serde_json::from_str::<serde_json::Value>(raw)
            .is_ok_and(|value| value.as_object().is_some_and(|fields| fields.is_empty()));
    }
    serde_json::from_str::<CreateBot>(raw)
        .is_ok_and(|request| id.parse::<SessionId>() == Ok(request.id))
}

fn convert(
    raw: &str,
    id: &str,
    thread: bool,
    defaults: &GenericProfile,
) -> Result<CreateBot, UpgradeError> {
    let FlatCreate {
        id: request_id,
        config,
    } = serde_json::from_str(raw).map_err(|_| UpgradeError::BotCreationSpec)?;
    let FlatConfiguration {
        name,
        model,
        skills,
        mcp_servers,
        allowed_projects,
        enabled,
    } = config;
    if thread
        || id.parse::<SessionId>().ok() != Some(request_id)
        || name.trim().is_empty()
        || name.len() > 200
        || !valid_selection(&skills)
        || !valid_selection(&mcp_servers)
        || allowed_projects.iter().collect::<HashSet<_>>().len() != allowed_projects.len()
    {
        return Err(UpgradeError::BotCreationSpec);
    }
    Ok(CreateBot {
        id: request_id,
        config: BotConfiguration {
            name,
            model,
            profile: BotProfile {
                description: defaults.description.clone(),
                instructions: defaults.instructions.clone(),
                tools: defaults.tools.clone(),
                skills,
                mcp_servers,
            },
            allowed_projects,
            enabled,
        },
    })
}

fn valid_selection(names: &[String]) -> bool {
    let mut seen = HashSet::new();
    names
        .iter()
        .all(|name| !name.trim().is_empty() && seen.insert(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    const OWNER: &str = "11111111-1111-4111-8111-111111111111";
    const PROJECT: &str = "22222222-2222-4222-8222-222222222222";
    const THREAD: &str = "33333333-3333-4333-8333-333333333333";

    fn fixture() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE bots(session_id TEXT PRIMARY KEY, creation_spec TEXT NOT NULL);
             CREATE TABLE bot_threads(session_id TEXT PRIMARY KEY, owner_id TEXT NOT NULL);",
        )
        .unwrap();
        c
    }

    #[test]
    fn converts_original_flat_spec_using_schema25_defaults_and_explicit_selections() {
        let mut c = fixture();
        let flat = json!({"id":OWNER,"config":{
            "name":"Original Bot","model":"fixture/original","skills":["review","edit"],
            "mcp_servers":["search"],"allowed_projects":[PROJECT],"enabled":false
        }});
        c.execute(
            "INSERT INTO bots VALUES(?1,?2)",
            params![OWNER, flat.to_string()],
        )
        .unwrap();
        let tx = c.transaction().unwrap();
        normalize(&tx).unwrap();
        tx.commit().unwrap();
        verify(&c).unwrap();

        let raw: String = c
            .query_row("SELECT creation_spec FROM bots", [], |r| r.get(0))
            .unwrap();
        let actual: Value = serde_json::from_str(&raw).unwrap();
        let frozen: Value = serde_json::from_str(SCHEMA25_PROFILES).unwrap();
        assert_eq!(
            actual,
            json!({"id":OWNER,"config":{
                "name":"Original Bot","model":"fixture/original","allowed_projects":[PROJECT],"enabled":false,
                "profile":{
                    "description":frozen["generic"]["description"],
                    "instructions":frozen["generic"]["instructions"],
                    "tools":frozen["generic"]["tools"],
                    "skills":["review","edit"],"mcp_servers":["search"]
                }
            }})
        );
    }

    #[test]
    fn retains_current_spec_with_omitted_enablement_and_system_thread_sentinel() {
        let mut c = fixture();
        let current = serde_json::to_string_pretty(&json!({"id":OWNER,"config":{
            "name":"Original Bot","model":null,"allowed_projects":[],
            "profile":{"description":"original","instructions":"original","tools":["glob"],
                "skills":["custom"],"mcp_servers":[]}
        }}))
        .unwrap();
        let thread_spec = "  {} ";
        c.execute(
            "INSERT INTO bots VALUES(?1,?2),(?3,?4)",
            params![OWNER, current, THREAD, thread_spec],
        )
        .unwrap();
        c.execute(
            "INSERT INTO bot_threads VALUES(?1,?2)",
            params![THREAD, OWNER],
        )
        .unwrap();
        let tx = c.transaction().unwrap();
        normalize(&tx).unwrap();
        tx.commit().unwrap();
        verify(&c).unwrap();

        let mut statement = c
            .prepare("SELECT creation_spec FROM bots ORDER BY session_id")
            .unwrap();
        let specs = statement
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(specs, [current, thread_spec.to_owned()]);
    }

    #[test]
    fn refuses_implicit_resource_catalogs_and_mismatched_creation_identity() {
        let schema: Schema25Profiles = serde_json::from_str(SCHEMA25_PROFILES).unwrap();
        let mut flat = json!({"id":OWNER,"config":{
            "name":"Original Bot","model":null,"skills":null,
            "mcp_servers":[],"allowed_projects":[],"enabled":false
        }});
        assert!(matches!(
            convert(&flat.to_string(), OWNER, false, &schema.generic),
            Err(UpgradeError::BotCreationSpec)
        ));
        flat["config"]["skills"] = json!([]);
        assert!(matches!(
            convert(&flat.to_string(), THREAD, false, &schema.generic),
            Err(UpgradeError::BotCreationSpec)
        ));
    }
}
