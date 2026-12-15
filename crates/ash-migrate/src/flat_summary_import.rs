//! Narrow projection of standalone schema-47 compaction summaries into
//! schema-7 Flat Summary rows. The caller owns span allocation, companion
//! ContextBaseline handling, and the actual transaction.

use ash_core::{
    ContextRecord, Item, ItemBody, ItemSummary, StopReason, Turn, TurnKind, TurnResult, TurnState,
};
use serde::Serialize;
use serde_json::Value;
use uuid::Uuid;

const MAX_SUMMARY_BYTES: usize = 32 * 1024;
const MAX_BASELINE_BYTES: usize = 512 * 1024;
const MAX_BASELINE_RECORDS: usize = 16;

#[derive(Debug, thiserror::Error)]
pub(super) enum Error {
    #[error("only a standalone Compaction Summary is supported")]
    Unsupported,
    #[error("summary Item does not belong to the Compaction turn")]
    Summary,
    #[error("failed Summary and Turn errors differ")]
    FailureMismatch,
    #[error("summary and covered cut have different branch owners")]
    Owner,
    #[error("a durable fact intervenes between the covered cut and summary")]
    Intervening,
    #[error("latest public position is not before the covered cut")]
    Through,
    #[error("covered cut does not have a supported prior closure")]
    CoveredResult,
    #[error("summary text is empty or exceeds the Flat Summary limit")]
    Text,
    #[error("summary elapsed seconds exceed the supported range")]
    Elapsed,
    #[error("summary baseline is not representable by the Flat Summary codec")]
    Baseline,
    #[error("raw provider payload is not a JSON object")]
    Provider,
    #[error("raw provider presence differs from the source Item")]
    ProviderMismatch,
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub(super) struct Cut {
    pub span: Uuid,
    pub position: i64,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Baseline<'a> {
    pub values: &'a [ContextRecord],
    pub system: &'a str,
}

#[derive(Debug)]
pub(super) struct Input<'a> {
    pub turn: &'a Turn,
    pub summary: &'a Item,
    pub covered: Cut,
    pub covered_owner: ash_core::BranchId,
    pub through: i64,
    pub span_parent: Option<Cut>,
    pub covered_result: &'a str,
    pub intervening: bool,
    pub baseline: Baseline<'a>,
    pub raw_provider: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Output {
    pub id: ash_core::ItemId,
    pub body: String,
    pub preview: String,
    pub closure_result: &'static str,
    pub elapsed_seconds: i64,
    pub imported_provider: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Terminal {
    pub id: ash_core::ItemId,
    pub body: String,
    pub preview: String,
    pub closure_result: &'static str,
    pub elapsed_seconds: i64,
    pub imported_provider: Option<String>,
    pub original_failure: Option<String>,
}

#[derive(Serialize)]
#[serde(tag = "phase", rename_all = "snake_case", deny_unknown_fields)]
enum Body<'a> {
    Finished {
        text: &'a str,
        covered: Cut,
        through: i64,
        values: &'a [ContextRecord],
        system: &'a str,
    },
    Failed,
    Cancelled,
}

/// Project one standalone successful Compaction Summary.
///
/// The source turn must contain only the finished Summary Item, and its direct
/// parent cursor must equal the Summary coverage. `span_parent` is the planner
/// parent of the Summary span. `through` is the caller-verified latest public
/// position at the covered cut. The returned raw provider belongs only in the
/// candidate's `imported_provider` column; the reusable `provider` column stays
/// `NULL`.
pub(super) fn project(input: Input<'_>) -> Result<Output, Error> {
    let Input {
        turn,
        summary,
        covered,
        covered_owner,
        through,
        span_parent,
        covered_result,
        intervening,
        baseline,
        raw_provider,
    } = input;
    let TurnState::Finished {
        execution: TurnKind::Compaction,
        result: TurnResult::Stopped(StopReason::EndTurn),
        parent: Some(parent),
        ..
    } = &turn.state
    else {
        return Err(Error::Unsupported);
    };
    let ItemBody::Summary {
        progress:
            ItemSummary::Finished {
                text,
                covered: summary_covered,
                elapsed_seconds,
            },
    } = &summary.body
    else {
        return Err(Error::Unsupported);
    };
    if summary.session_id != turn.session_id
        || summary.turn_id != turn.id
        || summary.position != 0
        || *summary_covered != *parent
        || span_parent != Some(covered)
    {
        return Err(Error::Summary);
    }
    if covered_owner != turn.branch_id {
        return Err(Error::Owner);
    }
    if intervening {
        return Err(Error::Intervening);
    }
    if covered.position <= 0 || through <= 0 || through >= covered.position {
        return Err(Error::Through);
    }
    if !matches!(
        covered_result,
        "done" | "max_tokens" | "compact_failed" | "compact_cancelled"
    ) {
        return Err(Error::CoveredResult);
    }
    if text.trim().is_empty() || text.len() > MAX_SUMMARY_BYTES {
        return Err(Error::Text);
    }
    let elapsed_seconds = i64::try_from(*elapsed_seconds).map_err(|_| Error::Elapsed)?;
    validate_baseline(baseline)?;
    if summary.provider.is_some() != raw_provider.is_some() {
        return Err(Error::ProviderMismatch);
    }
    let imported_provider = raw_provider
        .map(|raw| {
            let value: Value = serde_json::from_str(raw)?;
            if !value.is_object() {
                return Err(Error::Provider);
            }
            Ok(raw.to_owned())
        })
        .transpose()?;
    let body = serde_json::to_string(&Body::Finished {
        text,
        covered,
        through,
        values: baseline.values,
        system: baseline.system,
    })?;
    Ok(Output {
        id: summary.id,
        body,
        preview: "\"finished\"".into(),
        closure_result: "compact_done",
        elapsed_seconds,
        imported_provider,
    })
}

/// Project one standalone failed or cancelled Compaction Summary.
///
/// The legacy Turn result must match the Summary terminal variant. Failed
/// summaries additionally require identical Turn and Summary error strings so
/// neither original failure is dropped. Raw provider data is returned only for
/// the candidate's `imported_provider` column.
pub(super) fn project_terminal(
    turn: &Turn,
    summary: &Item,
    raw_provider: Option<&str>,
) -> Result<Terminal, Error> {
    let TurnState::Finished {
        execution: TurnKind::Compaction,
        result,
        ..
    } = &turn.state
    else {
        return Err(Error::Unsupported);
    };
    if summary.session_id != turn.session_id || summary.turn_id != turn.id || summary.position != 0
    {
        return Err(Error::Summary);
    }
    let (body, preview, closure_result, elapsed_seconds, original_failure) = match &summary.body {
        ItemBody::Summary {
            progress:
                ItemSummary::Failed {
                    elapsed_seconds,
                    error,
                },
        } => {
            let TurnResult::Failed(turn_error) = result else {
                return Err(Error::Unsupported);
            };
            if turn_error != error {
                return Err(Error::FailureMismatch);
            }
            (
                Body::Failed,
                "\"failed\"",
                "compact_failed",
                *elapsed_seconds,
                Some(error.clone()),
            )
        }
        ItemBody::Summary {
            progress: ItemSummary::Cancelled { elapsed_seconds },
        } => {
            if !matches!(result, TurnResult::Cancelled) {
                return Err(Error::Unsupported);
            }
            (
                Body::Cancelled,
                "\"cancelled\"",
                "compact_cancelled",
                *elapsed_seconds,
                None,
            )
        }
        _ => return Err(Error::Unsupported),
    };
    let elapsed_seconds = i64::try_from(elapsed_seconds).map_err(|_| Error::Elapsed)?;
    if summary.provider.is_some() != raw_provider.is_some() {
        return Err(Error::ProviderMismatch);
    }
    let imported_provider = raw_provider
        .map(|raw| {
            let value: Value = serde_json::from_str(raw)?;
            if !value.is_object() {
                return Err(Error::Provider);
            }
            Ok(raw.to_owned())
        })
        .transpose()?;
    Ok(Terminal {
        id: summary.id,
        body: serde_json::to_string(&body)?,
        preview: preview.into(),
        closure_result,
        elapsed_seconds,
        imported_provider,
        original_failure,
    })
}

fn validate_baseline(baseline: Baseline<'_>) -> Result<(), Error> {
    if baseline.values.len() > MAX_BASELINE_RECORDS
        || baseline.system.len() > MAX_BASELINE_BYTES
        || serde_json::to_vec(&(baseline.values, baseline.system))?.len() > MAX_BASELINE_BYTES
    {
        return Err(Error::Baseline);
    }
    if baseline.values.is_empty() && baseline.system.is_empty() {
        return Ok(());
    }
    if ash_core::render_system(baseline.values) != baseline.system {
        return Err(Error::Baseline);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ash_core::{BranchId, ItemId, SessionId, TurnCursor, TurnId};

    fn fixture() -> (Turn, Item, Cut) {
        let session = SessionId::new();
        let branch = BranchId::new();
        let parent = TurnId::new();
        let turn_id = TurnId::new();
        let covered = TurnCursor::EndOfTurn { turn_id: parent };
        let turn = Turn {
            id: turn_id,
            session_id: session,
            branch_id: branch,
            created_at: "2026-01-01".into(),
            state: TurnState::Finished {
                execution: TurnKind::Compaction,
                parent: Some(covered),
                started_at: "2026-01-01".into(),
                finished_at: "2026-01-01".into(),
                result: TurnResult::Stopped(StopReason::EndTurn),
                usage: ash_core::Usage::default(),
                consumed_through: None,
            },
        };
        let summary = Item {
            id: ItemId::new(),
            session_id: session,
            turn_id,
            position: 0,
            provider: None,
            body: ItemBody::Summary {
                progress: ItemSummary::Finished {
                    text: "summary 原文".into(),
                    covered,
                    elapsed_seconds: 2,
                },
            },
        };
        let cut = Cut {
            span: Uuid::new_v4(),
            position: 10,
        };
        (turn, summary, cut)
    }

    fn input<'a>(turn: &'a Turn, summary: &'a Item, covered: Cut) -> Input<'a> {
        Input {
            turn,
            summary,
            covered,
            covered_owner: turn.branch_id,
            through: 8,
            span_parent: Some(covered),
            covered_result: "done",
            intervening: false,
            baseline: Baseline {
                values: &[],
                system: "",
            },
            raw_provider: None,
        }
    }

    #[test]
    fn projects_standalone_successful_summary_with_exact_flat_fields() {
        let (turn, summary, covered) = fixture();

        let output = project(input(&turn, &summary, covered)).unwrap();

        assert_eq!(output.id, summary.id);
        assert_eq!(output.preview, "\"finished\"");
        assert_eq!(output.closure_result, "compact_done");
        assert_eq!(output.elapsed_seconds, 2);
        assert_eq!(output.imported_provider, None);
        assert_eq!(
            serde_json::from_str::<Value>(&output.body).unwrap(),
            serde_json::json!({
                "phase": "finished",
                "text": "summary 原文",
                "covered": {"span": covered.span, "position": 10},
                "through": 8,
                "values": [],
                "system": ""
            })
        );
    }

    #[test]
    fn rejects_non_compaction_or_unsuccessful_turns() {
        let (mut turn, summary, covered) = fixture();
        turn.state = TurnState::Finished {
            execution: TurnKind::Conversation,
            parent: None,
            started_at: "2026-01-01".into(),
            finished_at: "2026-01-01".into(),
            result: TurnResult::Stopped(StopReason::EndTurn),
            usage: ash_core::Usage::default(),
            consumed_through: None,
        };
        assert!(matches!(
            project(input(&turn, &summary, covered)),
            Err(Error::Unsupported)
        ));
    }

    #[test]
    fn rejects_coverage_that_is_not_the_direct_parent_cut() {
        let (turn, summary, covered) = fixture();
        let mut request = input(&turn, &summary, covered);
        request.span_parent = None;
        assert!(matches!(project(request), Err(Error::Summary)));
    }

    #[test]
    fn rejects_intervening_facts_and_invalid_public_position() {
        let (turn, summary, covered) = fixture();
        let mut request = input(&turn, &summary, covered);
        request.intervening = true;
        assert!(matches!(project(request), Err(Error::Intervening)));
        let mut request = input(&turn, &summary, covered);
        request.through = covered.position;
        assert!(matches!(project(request), Err(Error::Through)));
    }

    #[test]
    fn rejects_invalid_text_elapsed_and_covered_result() {
        let (turn, mut summary, covered) = fixture();
        set_summary(&mut summary, " ", 2);
        assert!(matches!(
            project(input(&turn, &summary, covered)),
            Err(Error::Text)
        ));
        set_summary(&mut summary, "summary", u64::MAX);
        assert!(matches!(
            project(input(&turn, &summary, covered)),
            Err(Error::Elapsed)
        ));
        set_summary(&mut summary, "summary", 1);
        let mut request = input(&turn, &summary, covered);
        request.covered_result = "interrupted";
        assert!(matches!(project(request), Err(Error::CoveredResult)));
    }

    fn set_summary(summary: &mut Item, text: &str, elapsed_seconds: u64) {
        let ItemBody::Summary { progress } = &mut summary.body else {
            unreachable!()
        };
        let ItemSummary::Finished { covered, .. } = progress else {
            unreachable!()
        };
        *progress = ItemSummary::Finished {
            text: text.into(),
            covered: *covered,
            elapsed_seconds,
        };
    }

    #[test]
    fn preserves_raw_provider_only_as_imported_provider() {
        let (turn, mut summary, covered) = fixture();
        let raw = "{ \"route\" : \"fixture/model\", \"private\" : 7 }";
        summary.provider = Some(ash_core::ProviderData {
            tools_hash: None,
            route: "fixture/model".into(),
            protocol: "fixture".into(),
            model: "model".into(),
            data: serde_json::json!({"private":7}),
        });
        let mut request = input(&turn, &summary, covered);
        request.raw_provider = Some(raw);

        let output = project(request).unwrap();

        assert_eq!(output.imported_provider.as_deref(), Some(raw));
    }

    fn terminal_fixture(progress: ItemSummary, result: TurnResult) -> (Turn, Item) {
        let (mut turn, mut summary, _) = fixture();
        set_turn_result(&mut turn, result);
        summary.body = ItemBody::Summary { progress };
        (turn, summary)
    }

    fn set_turn_result(turn: &mut Turn, result: TurnResult) {
        let TurnState::Finished { result: slot, .. } = &mut turn.state else {
            unreachable!()
        };
        *slot = result;
    }

    #[test]
    fn projects_failed_terminal_summary_without_dropping_original_error() {
        let error = "failed 原文";
        let (turn, summary) = terminal_fixture(
            ItemSummary::Failed {
                elapsed_seconds: 3,
                error: error.into(),
            },
            TurnResult::Failed(error.into()),
        );

        let output = project_terminal(&turn, &summary, None).unwrap();

        assert_eq!(output.id, summary.id);
        assert_eq!(output.body, "{\"phase\":\"failed\"}");
        assert_eq!(output.preview, "\"failed\"");
        assert_eq!(output.closure_result, "compact_failed");
        assert_eq!(output.elapsed_seconds, 3);
        assert_eq!(output.original_failure.as_deref(), Some(error));
    }

    #[test]
    fn projects_cancelled_terminal_summary() {
        let (turn, summary) = terminal_fixture(
            ItemSummary::Cancelled { elapsed_seconds: 4 },
            TurnResult::Cancelled,
        );

        let output = project_terminal(&turn, &summary, None).unwrap();

        assert_eq!(output.body, "{\"phase\":\"cancelled\"}");
        assert_eq!(output.preview, "\"cancelled\"");
        assert_eq!(output.closure_result, "compact_cancelled");
        assert_eq!(output.elapsed_seconds, 4);
        assert_eq!(output.original_failure, None);
    }

    #[test]
    fn rejects_mismatched_terminal_results_and_failure_strings() {
        let (turn, summary) = terminal_fixture(
            ItemSummary::Failed {
                elapsed_seconds: 1,
                error: "summary".into(),
            },
            TurnResult::Cancelled,
        );
        assert!(matches!(
            project_terminal(&turn, &summary, None),
            Err(Error::Unsupported)
        ));

        let (turn, summary) = terminal_fixture(
            ItemSummary::Failed {
                elapsed_seconds: 1,
                error: "summary".into(),
            },
            TurnResult::Failed("turn".into()),
        );
        assert!(matches!(
            project_terminal(&turn, &summary, None),
            Err(Error::FailureMismatch)
        ));

        let (turn, summary) = terminal_fixture(
            ItemSummary::Cancelled { elapsed_seconds: 1 },
            TurnResult::Interrupted,
        );
        assert!(matches!(
            project_terminal(&turn, &summary, None),
            Err(Error::Unsupported)
        ));
    }
}
