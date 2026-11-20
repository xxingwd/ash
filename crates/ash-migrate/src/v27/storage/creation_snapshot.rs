//! Read the existing creation ledger without changing its historical retry fingerprint.
use super::{decode, id, optional_id, query, Result};
use crate::{creation_migration::SourceCreation, operations::OperationId};
use rusqlite::Connection;

pub(super) fn read(c: &Connection) -> Result<Vec<SourceCreation>> {
    query(c, "SELECT session_id,source_session,source_part,input_id,request,source_operation FROM agent_creations ORDER BY session_id", [], |row| {
        Ok(SourceCreation {
            session_id: id(row, "session_id")?,
            source_session: id(row, "source_session")?,
            source_part: optional_id(row, "source_part")?,
            input_id: optional_id(row, "input_id")?,
            request: decode(row.get("request")?)?,
            source_operation: optional_id(row, "source_operation")?.map(OperationId),
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::{MessageId, PartId, SessionId};

    #[test]
    fn reads_optional_legacy_fields_and_exact_request_values_without_writes() {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch("CREATE TABLE agent_creations(session_id TEXT,source_session TEXT,source_part TEXT,input_id TEXT,request TEXT,source_operation TEXT)").unwrap();
        let child = SessionId::new();
        let owner = SessionId::new();
        let part = PartId::new();
        let input = MessageId::new();
        let request = serde_json::json!({"original":[null, {"request_id":"not-rewritten"}],"name":" unchanged "});
        c.execute(
            "INSERT INTO agent_creations VALUES(?1,?2,?3,?4,?5,NULL)",
            rusqlite::params![
                child.to_string(),
                owner.to_string(),
                part.to_string(),
                input.to_string(),
                request.to_string()
            ],
        )
        .unwrap();
        let changes = c.total_changes();
        assert_eq!(
            read(&c).unwrap(),
            vec![SourceCreation {
                session_id: child,
                source_session: owner,
                source_part: Some(part),
                input_id: Some(input),
                request,
                source_operation: None
            }]
        );
        assert_eq!(c.total_changes(), changes);
        c.execute(
            "UPDATE agent_creations SET source_part=NULL,input_id=NULL,source_operation=?1",
            [uuid::Uuid::new_v4().to_string()],
        )
        .unwrap();
        let changes = c.total_changes();
        let rows = read(&c).unwrap();
        assert!(rows[0].source_part.is_none());
        assert!(
            rows[0].input_id.is_none(),
            "missing legacy input must remain explicit for conversion to reject"
        );
        assert!(rows[0].source_operation.is_some());
        assert_eq!(c.total_changes(), changes);
        c.execute("UPDATE agent_creations SET request='broken json'", [])
            .unwrap();
        assert!(read(&c).is_err());
    }
}
