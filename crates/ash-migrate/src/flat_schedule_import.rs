//! Offline import of schema-47 Bot schedules into the Item candidate.
//!
//! The candidate keeps the schedule ledger tables unchanged. This module copies
//! their persisted rows without decoding and re-encoding JSON, changing dispatch
//! state, or executing schedule actions. It intentionally does not resolve
//! `result.delivered` or other cross-domain Item/branch references; the final
//! staged audit owns those checks after every domain has been imported.

use crate::{database, to_v47};
use ash_core::SessionId;
use rusqlite::{params, Connection, Transaction};
use std::collections::{BTreeMap, HashSet};

#[derive(Debug, thiserror::Error)]
pub(super) enum Error {
    #[error("source is not a valid schema-47 database")]
    Source,
    #[error("retained and channel Bots must partition the source Bots")]
    BotScope,
    #[error("retained Bot {0} is missing from the candidate")]
    MissingBot(SessionId),
    #[error("candidate schedule tables must be empty")]
    TargetOccupied,
    #[error("candidate schedule import requires foreign_keys=ON")]
    TargetForeignKeys,
    #[error("schedule run references unknown schedule {0}")]
    UnknownSchedule(String),
    #[error("schedule import readback changed persisted rows")]
    Roundtrip,
    #[error("invalid Bot identity: {0}")]
    Identity(String),
    #[error(transparent)]
    Sql(#[from] rusqlite::Error),
}

#[derive(serde::Serialize, Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Report {
    pub schedules: usize,
    pub runs: usize,
    pub excluded_schedules: usize,
    pub excluded_runs: usize,
}

#[derive(Debug, PartialEq, Eq)]
struct Schedule {
    id: String,
    bot_id: SessionId,
    config: String,
    next_at: i64,
    revision: i64,
}

#[derive(Debug, PartialEq, Eq)]
struct ScheduleRun {
    schedule_id: String,
    scheduled_at: i64,
    started_at: Option<i64>,
    finished_at: Option<i64>,
    result: String,
    stdout: String,
    stderr: String,
}

/// Import schedule facts for `retained_bots` into the caller-owned candidate
/// transaction. Source `bot_threads` identify excluded channel Bots; retained
/// and excluded Bots must partition the source Bot set.
///
/// The helper never commits. On error the caller rolls back the complete
/// candidate. It does not enable Bots, grant dispatch, or execute actions. The
/// copy is exact but does not validate cross-domain delivered Item or branch
/// references; that belongs to the final audit after all domains are staged.
pub(super) fn import(
    source: &Connection,
    target: &Transaction<'_>,
    retained_bots: &HashSet<SessionId>,
) -> Result<Report, Error> {
    to_v47::verify_layout(source).map_err(|_| Error::Source)?;
    to_v47::verify_facts(source).map_err(|_| Error::Source)?;
    database::validate_integrity(source).map_err(|_| Error::Source)?;

    let source_bots = read_bots(source)?;
    let excluded_bots = read_excluded_bots(source)?;
    let classified: HashSet<_> = retained_bots.union(&excluded_bots).copied().collect();
    if !retained_bots.is_disjoint(&excluded_bots) || classified != source_bots {
        return Err(Error::BotScope);
    }

    let foreign_keys: bool = target.pragma_query_value(None, "foreign_keys", |row| row.get(0))?;
    if !foreign_keys {
        return Err(Error::TargetForeignKeys);
    }
    let target_bots = read_bots(target)?;
    for bot in retained_bots {
        if !target_bots.contains(bot) {
            return Err(Error::MissingBot(*bot));
        }
    }
    let occupied: bool = target.query_row(
        "SELECT EXISTS(SELECT 1 FROM bot_schedules)
            OR EXISTS(SELECT 1 FROM bot_schedule_runs)",
        [],
        |row| row.get(0),
    )?;
    if occupied {
        return Err(Error::TargetOccupied);
    }

    let schedules = read_schedules(source)?;
    let runs = read_runs(source)?;
    let schedule_bots: BTreeMap<_, _> = schedules
        .iter()
        .map(|schedule| (schedule.id.clone(), schedule.bot_id))
        .collect();
    let mut retained_schedules = Vec::new();
    let mut retained_runs = Vec::new();
    let mut excluded_schedules = 0;
    let mut excluded_runs = 0;
    for schedule in schedules {
        if is_retained(schedule.bot_id, retained_bots, &excluded_bots)? {
            retained_schedules.push(schedule);
        } else {
            excluded_schedules += 1;
        }
    }
    for run in runs {
        let bot = schedule_bots
            .get(&run.schedule_id)
            .copied()
            .ok_or_else(|| Error::UnknownSchedule(run.schedule_id.clone()))?;
        if is_retained(bot, retained_bots, &excluded_bots)? {
            retained_runs.push(run);
        } else {
            excluded_runs += 1;
        }
    }

    for schedule in &retained_schedules {
        let changed = target.execute(
            "INSERT INTO bot_schedules(id,bot_id,config,next_at,revision)
             VALUES(?1,?2,?3,?4,?5)",
            params![
                schedule.id,
                schedule.bot_id.to_string(),
                schedule.config,
                schedule.next_at,
                schedule.revision
            ],
        )?;
        if changed != 1 {
            return Err(Error::Roundtrip);
        }
    }
    for run in &retained_runs {
        let changed = target.execute(
            "INSERT INTO bot_schedule_runs
                (schedule_id,scheduled_at,started_at,finished_at,result,stdout,stderr)
             VALUES(?1,?2,?3,?4,?5,?6,?7)",
            params![
                run.schedule_id,
                run.scheduled_at,
                run.started_at,
                run.finished_at,
                run.result,
                run.stdout,
                run.stderr
            ],
        )?;
        if changed != 1 {
            return Err(Error::Roundtrip);
        }
    }

    if read_schedules(target)? != retained_schedules || read_runs(target)? != retained_runs {
        return Err(Error::Roundtrip);
    }
    Ok(Report {
        schedules: retained_schedules.len(),
        runs: retained_runs.len(),
        excluded_schedules,
        excluded_runs,
    })
}

fn is_retained(
    bot: SessionId,
    retained_bots: &HashSet<SessionId>,
    excluded_bots: &HashSet<SessionId>,
) -> Result<bool, Error> {
    if retained_bots.contains(&bot) {
        Ok(true)
    } else if excluded_bots.contains(&bot) {
        Ok(false)
    } else {
        Err(Error::BotScope)
    }
}

fn identity(raw: String) -> Result<SessionId, Error> {
    let parsed: SessionId = raw.parse().map_err(|_| Error::Identity(raw.clone()))?;
    if parsed.to_string() != raw {
        return Err(Error::Identity(raw));
    }
    Ok(parsed)
}

fn read_bots(db: &Connection) -> Result<HashSet<SessionId>, Error> {
    let mut statement = db.prepare("SELECT session_id FROM bots ORDER BY session_id")?;
    let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
    rows.map(|row| identity(row?)).collect()
}

fn read_excluded_bots(db: &Connection) -> Result<HashSet<SessionId>, Error> {
    let mut statement = db.prepare("SELECT session_id FROM bot_threads ORDER BY session_id")?;
    let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
    rows.map(|row| identity(row?)).collect()
}

fn read_schedules(db: &Connection) -> Result<Vec<Schedule>, Error> {
    let mut statement =
        db.prepare("SELECT id,bot_id,config,next_at,revision FROM bot_schedules ORDER BY id")?;
    let mut rows = statement.query([])?;
    let mut schedules = Vec::new();
    while let Some(row) = rows.next()? {
        schedules.push(Schedule {
            id: row.get(0)?,
            bot_id: identity(row.get(1)?)?,
            config: row.get(2)?,
            next_at: row.get(3)?,
            revision: row.get(4)?,
        });
    }
    Ok(schedules)
}

fn read_runs(db: &Connection) -> Result<Vec<ScheduleRun>, Error> {
    let mut statement = db.prepare(
        "SELECT schedule_id,scheduled_at,started_at,finished_at,result,stdout,stderr
         FROM bot_schedule_runs ORDER BY schedule_id,scheduled_at",
    )?;
    let rows = statement.query_map([], |row| {
        Ok(ScheduleRun {
            schedule_id: row.get(0)?,
            scheduled_at: row.get(1)?,
            started_at: row.get(2)?,
            finished_at: row.get(3)?,
            result: row.get(4)?,
            stdout: row.get(5)?,
            stderr: row.get(6)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::{BranchId, ProjectId};
    use serde_json::json;

    const PROMPT_ID: &str = "11111111-1111-4111-8111-111111111111";
    const SCRIPT_ID: &str = "22222222-2222-4222-8222-222222222222";
    const EXCLUDED_ID: &str = "33333333-3333-4333-8333-333333333333";
    const PROMPT_CONFIG: &str = r#"{ "name" : "keep 原文", "enabled" : true, "interval_seconds" : 60, "action" : { "prompt" : "hello\nworld", "kind" : "prompt" } }"#;
    const SCRIPT_CONFIG: &str = r#"{ "action" : { "notify" : "followup", "timeout_seconds" : null, "script" : "printf '%s\\n' 'keep 原文'\n", "kind" : "script" }, "interval_seconds" : 90, "enabled" : false, "name" : "script" }"#;
    const EXCLUDED_CONFIG: &str = r#"{"name":"excluded","enabled":true,"interval_seconds":1,"action":{"kind":"prompt","prompt":"skip"}}"#;
    const FINISHED_RESULT: &str =
        r#"{ "notification" : "queued", "delivered" : "item 原文", "status" : "succeeded" }"#;
    const RUNNING_RESULT: &str = r#"{"status":"running","notification":"none"}"#;

    fn session_config() -> String {
        serde_json::to_string(&ash_agent::AgentConfig::new(
            ash_core::ModelId::new("fixture/model"),
            None,
            None,
        ))
        .unwrap()
    }

    fn creation_spec(bot: SessionId) -> String {
        json!({
            "id": bot,
            "config": {
                "name": "fixture",
                "enabled": true,
                "model": null,
                "profile": {
                    "description": "",
                    "instructions": "",
                    "tools": [],
                    "skills": [],
                    "mcp_servers": []
                },
                "allowed_projects": []
            }
        })
        .to_string()
    }

    fn insert_source_bot(db: &Connection, project: ProjectId, bot: SessionId) {
        let branch = BranchId::new();
        db.execute(
            "INSERT INTO sessions
                (id,project_id,root_id,selected_branch_id,name,config,created_at,updated_at)
             VALUES(?1,?2,?1,?3,'fixture',?4,'2026-01-01','2026-01-01')",
            params![
                bot.to_string(),
                project.to_string(),
                branch.to_string(),
                session_config()
            ],
        )
        .unwrap();
        db.execute(
            "INSERT INTO branches(id,session_id,request,next_queue)
             VALUES(?1,?2,'null',1)",
            params![branch.to_string(), bot.to_string()],
        )
        .unwrap();
        db.execute(
            "INSERT INTO bots(session_id,enabled,creation_spec) VALUES(?1,1,?2)",
            params![bot.to_string(), creation_spec(bot)],
        )
        .unwrap();
    }

    fn insert_target_bot(db: &Connection, project: ProjectId, bot: SessionId) {
        let branch = BranchId::new();
        db.execute(
            "INSERT INTO sessions
                (id,project_id,root_id,selected_branch_id,name,config,usage,created_at,updated_at)
             VALUES(?1,?2,?1,?3,'fixture',?4,'{}','2026-01-01','2026-01-01')",
            params![
                bot.to_string(),
                project.to_string(),
                branch.to_string(),
                session_config()
            ],
        )
        .unwrap();
        db.execute(
            "INSERT INTO branches(id,session_id) VALUES(?1,?2)",
            params![branch.to_string(), bot.to_string()],
        )
        .unwrap();
        db.execute(
            "INSERT INTO bots(session_id,enabled,creation_spec) VALUES(?1,0,?2)",
            params![bot.to_string(), creation_spec(bot)],
        )
        .unwrap();
    }

    fn source_fixture(retained: SessionId, excluded: SessionId) -> Connection {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch("PRAGMA foreign_keys=ON").unwrap();
        let tx = db.transaction().unwrap();
        crate::initialize_schema(&tx).unwrap();
        let project = ProjectId::new();
        tx.execute(
            "INSERT INTO projects(id,directory) VALUES(?1,'/fixture')",
            [project.to_string()],
        )
        .unwrap();
        insert_source_bot(&tx, project, retained);
        insert_source_bot(&tx, project, excluded);
        tx.execute(
            "UPDATE bots SET creation_spec='{}' WHERE session_id=?1",
            [excluded.to_string()],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO bot_threads(session_id,owner_id) VALUES(?1,?2)",
            params![excluded.to_string(), retained.to_string()],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO bot_schedules VALUES(?1,?2,?3,100,7)",
            params![PROMPT_ID, retained.to_string(), PROMPT_CONFIG],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO bot_schedules VALUES(?1,?2,?3,200,8)",
            params![SCRIPT_ID, retained.to_string(), SCRIPT_CONFIG],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO bot_schedules VALUES(?1,?2,?3,300,9)",
            params![EXCLUDED_ID, excluded.to_string(), EXCLUDED_CONFIG],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO bot_schedule_runs VALUES(?1,10,11,12,?2,?3,?4)",
            params![
                PROMPT_ID,
                FINISHED_RESULT,
                "stdout 原文\nsecond line",
                "stderr\0tail"
            ],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO bot_schedule_runs VALUES(?1,20,NULL,NULL,?2,'','')",
            params![SCRIPT_ID, RUNNING_RESULT],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO bot_schedule_runs VALUES(?1,30,31,32,?2,'excluded out','excluded err')",
            params![EXCLUDED_ID, FINISHED_RESULT],
        )
        .unwrap();
        tx.commit().unwrap();
        db
    }

    fn target_fixture(bots: &[SessionId]) -> Connection {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch("PRAGMA foreign_keys=ON").unwrap();
        crate::initialize_flat_preview(&db).unwrap();
        let tx = db.transaction().unwrap();
        let project = ProjectId::new();
        tx.execute(
            "INSERT INTO projects(id,directory) VALUES(?1,'/fixture')",
            [project.to_string()],
        )
        .unwrap();
        for bot in bots {
            insert_target_bot(&tx, project, *bot);
        }
        tx.commit().unwrap();
        db
    }

    fn schedule_rows(db: &Connection) -> Vec<(String, String, String, i64, i64)> {
        let mut statement = db
            .prepare("SELECT id,bot_id,config,next_at,revision FROM bot_schedules ORDER BY id")
            .unwrap();
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            })
            .unwrap();
        rows.collect::<rusqlite::Result<_>>().unwrap()
    }

    type RunRow = (
        String,
        i64,
        Option<i64>,
        Option<i64>,
        String,
        String,
        String,
    );

    fn run_rows(db: &Connection) -> Vec<RunRow> {
        let mut statement = db
            .prepare(
                "SELECT schedule_id,scheduled_at,started_at,finished_at,result,stdout,stderr
                 FROM bot_schedule_runs ORDER BY schedule_id,scheduled_at",
            )
            .unwrap();
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            })
            .unwrap();
        rows.collect::<rusqlite::Result<_>>().unwrap()
    }

    #[test]
    fn import_preserves_exact_retained_schedule_and_run_rows() {
        let retained = SessionId::new();
        let excluded = SessionId::new();
        let source = source_fixture(retained, excluded);
        let mut target = target_fixture(&[retained]);
        let tx = target.transaction().unwrap();

        let report = import(&source, &tx, &HashSet::from([retained])).unwrap();

        assert_eq!(
            report,
            Report {
                schedules: 2,
                runs: 2,
                excluded_schedules: 1,
                excluded_runs: 1
            }
        );
        assert_eq!(
            schedule_rows(&tx),
            vec![
                (
                    PROMPT_ID.into(),
                    retained.to_string(),
                    PROMPT_CONFIG.into(),
                    100,
                    7
                ),
                (
                    SCRIPT_ID.into(),
                    retained.to_string(),
                    SCRIPT_CONFIG.into(),
                    200,
                    8
                ),
            ]
        );
        assert_eq!(
            run_rows(&tx),
            vec![
                (
                    PROMPT_ID.into(),
                    10,
                    Some(11),
                    Some(12),
                    FINISHED_RESULT.into(),
                    "stdout 原文\nsecond line".into(),
                    "stderr\0tail".into(),
                ),
                (
                    SCRIPT_ID.into(),
                    20,
                    None,
                    None,
                    RUNNING_RESULT.into(),
                    String::new(),
                    String::new(),
                ),
            ]
        );
        tx.commit().unwrap();
    }

    #[test]
    fn import_does_not_change_bot_dispatch_or_queue() {
        let retained = SessionId::new();
        let excluded = SessionId::new();
        let source = source_fixture(retained, excluded);
        let mut target = target_fixture(&[retained]);
        let tx = target.transaction().unwrap();
        import(&source, &tx, &HashSet::from([retained])).unwrap();
        tx.commit().unwrap();

        let state: (i64, String, Option<String>) = target
            .query_row(
                "SELECT b.enabled,s.dispatch_state,s.execution_id
                 FROM bots b JOIN sessions s ON s.id=b.session_id",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(state, (0, "idle".into(), None));
        assert_eq!(
            target
                .query_row("SELECT count(*) FROM queue", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            0
        );
    }

    #[test]
    fn import_rejects_retained_channel_bot() {
        let retained = SessionId::new();
        let excluded = SessionId::new();
        let source = source_fixture(retained, excluded);
        let mut target = target_fixture(&[retained, excluded]);
        let tx = target.transaction().unwrap();

        let error = import(&source, &tx, &HashSet::from([retained, excluded])).unwrap_err();

        assert!(matches!(error, Error::BotScope));
        tx.rollback().unwrap();
        assert!(schedule_rows(&target).is_empty());
    }

    #[test]
    fn import_rejects_unclassified_source_bot() {
        let retained = SessionId::new();
        let excluded = SessionId::new();
        let source = source_fixture(retained, excluded);
        let unclassified = SessionId::new();
        let tx = source.unchecked_transaction().unwrap();
        let project: ProjectId = tx
            .query_row("SELECT id FROM projects", [], |row| row.get::<_, String>(0))
            .unwrap()
            .parse()
            .unwrap();
        insert_source_bot(&tx, project, unclassified);
        tx.commit().unwrap();
        let mut target = target_fixture(&[retained]);
        let target_tx = target.transaction().unwrap();

        let error = import(&source, &target_tx, &HashSet::from([retained])).unwrap_err();

        assert!(matches!(error, Error::BotScope));
    }

    #[test]
    fn import_rejects_retained_bot_missing_from_candidate() {
        let retained = SessionId::new();
        let excluded = SessionId::new();
        let source = source_fixture(retained, excluded);
        let mut target = target_fixture(&[]);
        let tx = target.transaction().unwrap();

        let error = import(&source, &tx, &HashSet::from([retained])).unwrap_err();

        assert!(matches!(error, Error::MissingBot(bot) if bot == retained));
    }

    #[test]
    fn import_rejects_occupied_candidate_schedule_tables() {
        let retained = SessionId::new();
        let excluded = SessionId::new();
        let source = source_fixture(retained, excluded);
        let mut target = target_fixture(&[retained]);
        target
            .execute(
                "INSERT INTO bot_schedules VALUES(?1,?2,?3,1,1)",
                params![EXCLUDED_ID, retained.to_string(), EXCLUDED_CONFIG],
            )
            .unwrap();
        let tx = target.transaction().unwrap();

        let error = import(&source, &tx, &HashSet::from([retained])).unwrap_err();

        assert!(matches!(error, Error::TargetOccupied));
        tx.rollback().unwrap();
        assert_eq!(schedule_rows(&target).len(), 1);
    }

    #[test]
    fn import_detects_roundtrip_mutation_and_leaves_rollback_to_caller() {
        let retained = SessionId::new();
        let excluded = SessionId::new();
        let source = source_fixture(retained, excluded);
        let mut target = target_fixture(&[retained]);
        target
            .execute_batch(
                "CREATE TRIGGER corrupt_imported_schedule AFTER INSERT ON bot_schedules
                 BEGIN UPDATE bot_schedules SET config='{}' WHERE id=NEW.id; END;",
            )
            .unwrap();
        let tx = target.transaction().unwrap();

        let error = import(&source, &tx, &HashSet::from([retained])).unwrap_err();

        assert!(matches!(error, Error::Roundtrip));
        tx.rollback().unwrap();
        assert!(schedule_rows(&target).is_empty());
        assert!(run_rows(&target).is_empty());
    }

    #[test]
    fn import_rejects_invalid_source_before_writing() {
        let retained = SessionId::new();
        let excluded = SessionId::new();
        let source = source_fixture(retained, excluded);
        source
            .execute(
                "UPDATE bot_schedules
                 SET config=json_set(config,'$.action.interpreter','sh')
                 WHERE id=?1",
                [SCRIPT_ID],
            )
            .unwrap();
        let mut target = target_fixture(&[retained]);
        let tx = target.transaction().unwrap();

        let error = import(&source, &tx, &HashSet::from([retained])).unwrap_err();

        assert!(matches!(error, Error::Source));
        tx.rollback().unwrap();
        assert!(schedule_rows(&target).is_empty());
    }

    #[test]
    fn import_rejects_orphan_run_before_writing() {
        let retained = SessionId::new();
        let excluded = SessionId::new();
        let source = source_fixture(retained, excluded);
        source.execute_batch("PRAGMA foreign_keys=OFF").unwrap();
        source
            .execute(
                "INSERT INTO bot_schedule_runs
                    (schedule_id,scheduled_at,result) VALUES('missing',1,'{}')",
                [],
            )
            .unwrap();
        let mut target = target_fixture(&[retained]);
        let tx = target.transaction().unwrap();

        let error = import(&source, &tx, &HashSet::from([retained])).unwrap_err();

        assert!(matches!(error, Error::Source));
        tx.rollback().unwrap();
        assert!(schedule_rows(&target).is_empty());
    }
}
