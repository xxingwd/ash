//! Persist typed image content separately from JSON metadata.
use super::{db, Result};
use ash_core::{Content, PartBody, ToolProgress};
use std::sync::Arc;

fn images(body: &mut PartBody) -> impl Iterator<Item = &mut Arc<[u8]>> {
    let (image, output) = match body {
        PartBody::Image { data, .. } => (Some(data), None),
        PartBody::Tool {
            progress: ToolProgress::Finished {
                result: Ok(output), ..
            },
            ..
        } => (None, Some(output)),
        _ => (None, None),
    };
    image
        .into_iter()
        .chain(output.into_iter().flat_map(|output| {
            output
                .attachments
                .iter_mut()
                .chain(
                    output
                        .messages
                        .iter_mut()
                        .flat_map(|message| &mut message.input.content),
                )
                .filter_map(|content| match content {
                    Content::Image { data, .. } => Some(data),
                    Content::Text(_) => None,
                })
        }))
}

pub(super) fn split(body: &PartBody) -> (PartBody, Vec<Arc<[u8]>>) {
    let mut metadata = body.clone();
    let bytes = images(&mut metadata).map(std::mem::take).collect();
    (metadata, bytes)
}

pub(super) fn restore(body: &mut PartBody, bytes: Vec<Arc<[u8]>>) -> Result<()> {
    let mut bytes = bytes.into_iter();
    for data in images(body) {
        *data = bytes.next().ok_or_else(|| db("missing Part image"))?;
    }
    if bytes.next().is_some() {
        return Err(db("unexpected Part image"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{storage::Store, Session};
    use ash_core::{
        BranchId, Input, MessageId, MessageResult, Part, ReceivedInput, SessionId, ToolCallId,
        ToolOutput, Usage,
    };

    #[tokio::test]
    async fn nested_images_survive_confirmation_reopen_copy_and_source_deletion() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        let project = store
            .register_project(dir.path().into(), None)
            .await
            .unwrap();
        let session = SessionId::new();
        let branch = BranchId::new();
        let created_at = super::super::now();
        store
            .create_session(Session {
                id: session,
                project_id: project.id,
                parent_id: None,
                root_id: session,
                selected_branch_id: branch,
                name: "root".into(),
                title: None,
                config: ash_agent::AgentConfig::new(ash_core::ModelId::new("p/m"), None, None),
                archived: false,
                revision: 0,
                origin: None,
                updated_at: created_at.clone(),
                created_at,
            })
            .await
            .unwrap();
        store
            .send(
                branch,
                MessageId::new(),
                Input::user("question"),
                None,
                None,
            )
            .await
            .unwrap();
        let (_, assistant) = store
            .claim(branch, Default::default())
            .await
            .unwrap()
            .unwrap();
        let image = |size, byte| Content::Image {
            media_type: "image/png".into(),
            data: vec![byte; size].into(),
        };
        let received_input = Input {
            content: vec![Content::Text("agent image".into()), image(4096, 8)],
        };
        let (received, _) = store
            .send(
                branch,
                MessageId::new(),
                received_input.clone(),
                Some(assistant.reference(None)),
                None,
            )
            .await
            .unwrap();
        let part = Part::new(PartBody::Tool {
            call_id: ToolCallId::new(),
            name: "send_message".into(),
            progress: ToolProgress::Finished {
                input: serde_json::json!({}),
                result: Ok(ToolOutput {
                    attachments: vec![
                        Content::Text("attachment".into()),
                        image(3 * 1024 * 1024, 255),
                        image(1024, 7),
                    ],
                    messages: vec![ReceivedInput {
                        message_id: received.id,
                        session_id: session,
                        input: received_input,
                    }],
                    ..Default::default()
                }),
            },
        });
        assert!(store
            .confirm(assistant.id, vec![part.clone()], Usage::default(), vec![])
            .await
            .is_err());
        assert!(store.message(assistant.id).await.unwrap().parts.is_empty());
        store
            .confirm(
                assistant.id,
                vec![part.clone()],
                Usage::default(),
                vec![(received.id, part.id)],
            )
            .await
            .unwrap();
        store
            .finish(
                assistant.id,
                MessageResult::Yielded,
                Usage::default(),
                Vec::new(),
            )
            .await
            .unwrap();
        let part_id = part.id;
        store.call(move |connection| {
            let (json, bytes): (String, i64) = connection.query_row(
                "SELECT payload,(SELECT sum(length(data)) FROM part_images WHERE part_id=message_parts.id) FROM message_parts WHERE id=?1",
                [part_id.to_string()], |row| Ok((row.get(0)?, row.get(1)?)),
            ).map_err(super::super::db)?;
            assert!(json.len() < 2048, "nested binary data must not enter JSON");
            assert_eq!(bytes, 3 * 1024 * 1024 + 1024 + 4096);
            assert!(connection.execute("UPDATE part_images SET data=X'00' WHERE part_id=?1", [part_id.to_string()]).is_err());
            assert!(connection.execute("INSERT INTO part_images(part_id,position,data) VALUES(?1,3,X'00')", [part_id.to_string()]).is_err());
            Ok(())
        }).await.unwrap();
        store.close().await.unwrap();
        let store = Store::open(dir.path()).await.unwrap();
        assert_eq!(store.message(assistant.id).await.unwrap().parts, vec![part]);
        let revision = store.session(session).await.unwrap().revision;
        let fork = store
            .fork(session, BranchId::new(), Some(assistant.id), revision)
            .await
            .unwrap();
        assert_eq!(
            store.history(fork.id).await.unwrap(),
            store.history(branch).await.unwrap()
        );
        store
            .call(|connection| {
                assert_eq!(
                    connection
                        .query_row("SELECT count(*) FROM part_images", [], |row| row
                            .get::<_, i64>(0))
                        .map_err(super::super::db)?,
                    4,
                    "Fork must share image blobs"
                );
                Ok(())
            })
            .await
            .unwrap();
        let copy = SessionId::new();
        store.copy_session(session, copy).await.unwrap();
        let copy_branch = store.session(copy).await.unwrap().selected_branch_id;
        let copied = store.history(copy_branch).await.unwrap();
        let original = store.history(branch).await.unwrap();
        let copied_images: Vec<_> = copied
            .iter()
            .flat_map(|message| &message.parts)
            .map(|part| split(&part.body).1)
            .collect();
        let original_images: Vec<_> = original
            .iter()
            .flat_map(|message| &message.parts)
            .map(|part| split(&part.body).1)
            .collect();
        assert_eq!(copied_images, original_images);
        store.delete_session(session).await.unwrap();
        assert_eq!(store.history(copy_branch).await.unwrap(), copied);
        store.delete_session(copy).await.unwrap();
        store
            .call(|connection| {
                assert_eq!(
                    connection
                        .query_row("SELECT count(*) FROM part_images", [], |row| row
                            .get::<_, i64>(0))
                        .map_err(super::super::db)?,
                    0
                );
                Ok(())
            })
            .await
            .unwrap();
        store.close().await.unwrap();
    }

    #[test]
    fn missing_or_extra_image_blobs_fail_instead_of_returning_partial_content() {
        let mut body = PartBody::Image {
            media_type: "image/png".into(),
            data: Arc::from([]),
            alt: None,
        };
        assert!(restore(&mut body, vec![]).is_err());
        let mut body = PartBody::Text {
            text: "text".into(),
        };
        assert!(restore(&mut body, vec![Arc::from([1])]).is_err());
    }

    #[tokio::test]
    async fn schema_four_is_rejected_without_overwriting_existing_data() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("ash.sqlite3");
        let connection = rusqlite::Connection::open(&database).unwrap();
        connection.execute_batch("CREATE TABLE original(value TEXT); INSERT INTO original VALUES('preserved'); PRAGMA user_version=4;").unwrap();
        drop(connection);
        assert!(Store::open(dir.path()).await.is_err());
        let connection = rusqlite::Connection::open(database).unwrap();
        assert_eq!(
            connection
                .pragma_query_value(None, "user_version", |row| row.get::<_, i64>(0))
                .unwrap(),
            4
        );
        assert_eq!(
            connection
                .query_row("SELECT value FROM original", [], |row| row
                    .get::<_, String>(0))
                .unwrap(),
            "preserved"
        );
    }
}
