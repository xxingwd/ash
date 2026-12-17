//! An editable exchange starts at a user message. Its prefix ends at the preceding
//! close, including the private records needed to replay the preceding response.
use super::*;
use crate::Session;

pub(in crate::storage) struct Prefix {
    pub head: Option<Cut>,
    pub history: Option<Position>,
}

fn previous(
    c: &Connection,
    scope: BranchScope,
    mut range: Span,
    mut before: u64,
) -> Result<Prefix> {
    let mut head = None;
    loop {
        let (public, close) = c
            .query_row(
                "SELECT (SELECT max(position) FROM items WHERE branch_id=?1 AND visibility='public'
                    AND position BETWEEN ?2 AND ?3) AS public,
                (SELECT max(position) FROM branch_marks WHERE branch_id=?1 AND kind='closed'
                    AND position BETWEEN ?2 AND ?3) AS closed",
                params![
                    range.owner.to_string(),
                    integer(range.first.get())?,
                    integer(before)?
                ],
                |r| Ok((position(r, "public")?, position(r, "closed")?)),
            )
            .map_err(db)?;
        if head.is_none() {
            if public > close {
                return Err(AppError::Conflict.into());
            }
            head = close.map(|position| Cut {
                position,
                ..range.cut
            });
        }
        if public.is_some() || range.parent.is_none() {
            return Ok(Prefix {
                head,
                history: public,
            });
        }
        range = range.parent(c, scope)?.ok_or(AppError::Conflict)?;
        before = range.cut.position.get();
    }
}

fn message(
    c: &Connection,
    scope: BranchScope,
    item: ItemId,
) -> Result<(BranchId, Position, TextBody)> {
    let (owner, at, body) = c
        .query_row(
            "SELECT branch_id,position,body FROM items
         WHERE session_id=?1 AND id=?2 AND position IS NOT NULL
           AND visibility='public' AND provider IS NULL AND kind='message'",
            params![scope.session_id.to_string(), item.to_string()],
            |r| {
                Ok((
                    id::<BranchId>(r, "branch_id")?,
                    position(r, "position")?,
                    model_history::text_body(r, 2, MAX_INPUT_BYTES),
                ))
            },
        )
        .optional()
        .map_err(db)?
        .ok_or(AppError::NotFound)?;
    Ok((owner, at.ok_or(AppError::NotFound)?, body?))
}

fn user(
    c: &Connection,
    scope: BranchScope,
    head: Option<Cut>,
    item: ItemId,
) -> Result<(Prefix, Vec<InputSlot>)> {
    let (owner, at, TextBody::User { content, .. }) = message(c, scope, item)? else {
        return Err(AppError::Forbidden.into());
    };
    let anchor = span(c, scope, head.ok_or(AppError::NotFound)?)?
        .locate(c, scope, at)?
        .filter(|range| range.owner == owner)
        .ok_or(AppError::NotFound)?;
    Ok((previous(c, scope, anchor, at.get() - 1)?, content))
}

pub(in crate::storage) fn reply(
    c: &Connection,
    scope: BranchScope,
    item: ItemId,
) -> Result<Prefix> {
    let (
        owner,
        at,
        TextBody::Assistant {
            incomplete: false, ..
        },
    ) = message(c, scope, item)?
    else {
        return Err(AppError::Forbidden.into());
    };
    let mut current = span(c, scope, branch(c, scope)?.head.ok_or(AppError::NotFound)?)?;
    let mut close = None;
    loop {
        if current.cut.position < at {
            return Err(AppError::NotFound.into());
        }
        if let Some(position) = c
            .query_row(
                "SELECT min(position) AS closed FROM branch_marks WHERE branch_id=?1
            AND position BETWEEN ?2 AND ?3 AND position>?4 AND kind='closed'",
                params![
                    current.owner.to_string(),
                    integer(current.first.get())?,
                    integer(current.cut.position.get())?,
                    integer(at.get())?
                ],
                |r| position(r, "closed"),
            )
            .map_err(db)?
        {
            close = Some(Span {
                cut: Cut {
                    position,
                    ..current.cut
                },
                ..current
            });
        }
        if current.first <= at {
            break;
        }
        current = current.parent(c, scope)?.ok_or(AppError::NotFound)?;
    }
    if current.owner != owner {
        return Err(AppError::NotFound.into());
    }
    let close = close.ok_or(AppError::Conflict)?;
    let prefix = previous(c, scope, close, close.cut.position.get())?;
    if prefix.history != Some(at) {
        return Err(AppError::Conflict.into());
    }
    Ok(prefix)
}

pub(in crate::storage) fn original(
    c: &Connection,
    scope: BranchScope,
    item: ItemId,
) -> Result<Input> {
    let (_, content) = user(c, scope, branch(c, scope)?.head, item)?;
    load_input(c, item, content, MAX_INPUT_BYTES)
}

pub(in crate::storage) fn select(
    tx: &Transaction<'_>,
    source: &Session,
    target: BranchScope,
    anchor: ItemId,
    expected: Position,
) -> Result<()> {
    let scope = super::super::session_access::scope(source);
    let selected = branch(tx, scope)?;
    if selected.history_head != Some(expected) {
        return Err(AppError::Conflict.into());
    }
    if selected.execution.is_some()
        || tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM queue WHERE branch_id=?1)
         OR EXISTS(SELECT 1 FROM sessions WHERE root_id=?2 AND execution_id IS NOT NULL)",
                params![scope.branch_id.to_string(), scope.session_id.to_string()],
                |r| r.get::<_, bool>(0),
            )
            .map_err(db)?
    {
        return Err(AppError::Busy.into());
    }
    let (prefix, _) = user(tx, scope, selected.head, anchor)?;
    tx.execute(
        "INSERT INTO branches(id,session_id,head_span_id,head_position,history_head,
                              next_position,provider_floor)
         VALUES (?1,?2,?3,?4,?5,coalesce(?4,0)+1,?4)",
        params![
            target.branch_id.to_string(),
            source.id.to_string(),
            prefix.head.map(|h| h.span.to_string()),
            prefix.head.map(|h| integer(h.position.get())).transpose()?,
            prefix.history.map(|p| integer(p.get())).transpose()?,
        ],
    )
    .map_err(db)?;
    tx.execute(
        "UPDATE sessions SET selected_branch_id=?2,revision=revision+1,last_result=NULL,
        consumed_through=NULL,dispatch_state='idle' WHERE id=?1",
        params![source.id.to_string(), target.branch_id.to_string()],
    )
    .map_err(db)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{storage::session_access::scope as session_scope, App};
    use ash_core::{
        ModelClient, ModelEvent, ModelRequest, ModelStream, ProtocolError, SessionId, StopReason,
    };
    struct Echo;
    impl ModelClient for Echo {
        fn stream(&self, request: ModelRequest) -> std::result::Result<ModelStream, ProtocolError> {
            let text = request.context.current().unwrap().0.text();
            Ok(Box::pin(futures::stream::iter([
                Ok(ModelEvent::Text(format!("answer {text}"))),
                Ok(ModelEvent::Stop(StopReason::EndTurn)),
            ])))
        }
    }
    async fn rows(app: &App, scope: BranchScope) -> Vec<HistoryItem> {
        app.history(
            scope,
            HistoryRead {
                cut: HistoryCut::Head,
                direction: HistoryDirection::Recent,
                limit: 50,
            },
        )
        .await
        .unwrap()
        .items
    }
    #[tokio::test]
    async fn edit_forks_only_on_send_and_the_copied_prefix_outlives_its_source() {
        let (app, project) = App::session_fixture(Arc::new(Echo)).await.unwrap();
        let id = SessionId::new();
        let scope = app.create_session(id, project, None).await.unwrap();
        let first = ItemId::new();
        let second = ItemId::new();
        for (item, text) in [(first, "first"), (second, "second")] {
            app.send(
                scope.branch_id,
                item,
                Input::user(text),
                InputMode::Followup,
            )
            .await
            .unwrap();
            app.drain(id).await.unwrap();
        }
        let before = rows(&app, scope).await;
        assert_eq!(before.len(), 4);
        let head = before.last().unwrap().position();
        assert_eq!(
            app.fork_input(scope, second).await.unwrap(),
            Input::user("second")
        );
        assert_eq!(rows(&app, scope).await, before);
        let new = ItemId::new();
        let send = |at| app.fork_send(scope.branch_id, second, at, new, Input::user("changed"));
        assert!(send(before[1].position()).await.is_err());
        assert_eq!(rows(&app, scope).await, before);
        send(head).await.unwrap();
        app.drain(id).await.unwrap();
        send(head).await.unwrap();
        assert!(app
            .fork_send(scope.branch_id, first, head, new, Input::user("changed"))
            .await
            .is_err());
        let selected = session_scope(&app.read_session(id).await.unwrap().session);
        assert_ne!(selected, scope);
        let after = rows(&app, selected).await;
        assert_eq!(&after[..2], &before[..2]);
        assert_eq!(after.len(), 4);
        assert_eq!(after[2].id(), new);
        assert!(app.fork_input(selected, second).await.is_err());
        let dest = SessionId::new();
        let anchor = before[1].id();
        app.copy_session(id, dest, Some(anchor)).await.unwrap();
        app.copy_session(id, dest, Some(anchor)).await.unwrap();
        assert!(app
            .copy_session(id, dest, Some(after[3].id()))
            .await
            .is_err());
        let copy = session_scope(&app.read_session(dest).await.unwrap().session);
        assert_eq!(rows(&app, copy).await.len(), 2);
        let whole = SessionId::new();
        app.copy_session(id, whole, None).await.unwrap();
        assert!(app.copy_session(id, whole, Some(anchor)).await.is_err());
        let reset = ItemId::new();
        app.fork_send(
            selected.branch_id,
            first,
            after[3].position(),
            reset,
            Input::user("restart"),
        )
        .await
        .unwrap();
        app.drain(id).await.unwrap();
        app.copy_session(id, whole, None).await.unwrap();
        let root = app.read_session(id).await.unwrap().session.clone();
        assert_eq!(rows(&app, session_scope(&root)).await.len(), 2);
        app.delete_session(id, root.revision).await.unwrap();
        app.send(
            copy.branch_id,
            ItemId::new(),
            Input::user("continued"),
            InputMode::Followup,
        )
        .await
        .unwrap();
        app.drain(dest).await.unwrap();
        assert_eq!(rows(&app, copy).await.len(), 4);
        app.shutdown().await.unwrap();
    }
}
