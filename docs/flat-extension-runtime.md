# Flat Skills/MCP runtime: persistence design handoff

**Status:** configured ordinary flat sessions support Skill and MCP execution with preview schema 5. Injected LAN preview, Bots and child sessions do not acquire these sources. The production database layout and Web transport contract are unchanged.

Initial baselines remain private and only enter replay on input acceptance. Inbox, rejected response and standalone context updates preserve exact confirmed order; a reset without public context is private. Changed tool preparation confirms rejection, response end, context and reset atomically without running the proposed tools. Isolated tests exercise restart/compaction, transaction rollback, real engine rejection, and a configured host running a local Skill and read-only MCP server, then revoking both without erasing frozen history.

## Why settings wiring alone is unsafe

The shared engine emits a nonempty `ContextBaseline` at fresh startup, then batches `Context` updates at model preparation, inbox receipt, or tool admission. Tool admission can reject a whole batch when sources change and emit the updates plus `ContinuationReset` with that response. Compaction can also atomically replace the effective baseline.

Before schema 3, flat confirmed only the known empty startup baseline and one workspace `AGENTS.md` update. The initial path now supports a private baseline and ordered updates; schema 5 also handles anchored post-acceptance context commits. Ignoring other engine Parts would let the first request use information that disappears when the next request reconstructs its history. Re-preparing after restart is not equivalent to replaying the prior observation. Reusing a Summary Item for startup is likewise incorrect: a Summary covers a confirmed history cut, which does not exist at first startup.

## Proposed durable contract

Schema 3 replaces the JSON contract of the existing `items(kind='context')` body through the registered [offline upgrade](../MIGRATING.md). Schema 4 adds the inbox anchor without rewriting existing rows. No SQL table, index, or column changes. Schema 5 adds response and standalone anchors and private reset-only effects. Do not alter `ash.sqlite3`, run a migration at startup, or keep dual read/write paths.

| Field | Type and meaning |
| --- | --- |
| `execution` | Run UUID; must match the durable receipt, response, or closure in the same owning branch. |
| `at` | Tagged `initial { claimed_position }`, `inbox { received_mark_position }`, `response { response_end_position }`, or `standalone { previous_position }`. Positions name existing durable facts on the same branch, not the latest head of a parent. |
| `effect` | Tagged `baseline { values, system }` or `updates { updates, reset_continuation }`. Use the existing typed `ContextRecord` and frozen text, not a new renderer. |

Write one bounded row per confirmed context batch, using the first Context Part's Item identity. Startup baseline is private; updates use the existing bounded, generic public Context label, never the model-facing body. A standalone update references the immediately preceding durable edge in that accepted execution. Do not treat a reserved inbox item or in-progress response as an anchor. Cap batch count and encoded bytes before commit; use the existing compaction baseline bounds plus replay byte/row budgets. Deny unknown fields and unsupported source kinds. Keep fixed Core/Profile and workspace-path checks distinct from mutable Skill/MCP source records.

Persist the model-facing catalog and selected context only. Never serialize an extension object, tool binding, MCP launch command or environment, provider credentials, or provider session handle into this record. Replayed catalog data supplies historical context, not proof of capability. An external source's text remains external content even if it claims to be host guidance.

## Commit and replay seam

- Validate the engine's whole confirmation envelope. Commit mixed inbox/context and response/context/reset envelopes in the same writer transaction; do not acknowledge a subset or emit public events before commit. Reuse the existing execution control, Stop, and bounded writer admission. Coordinate tool-response integration with the tool-effects owner rather than introduce a second tool gate.
- Stage `initial` until its input's `input_accepted` mark. Cancellation, failure, or recovery before acceptance must not promote the staged context into future model history. The accepted mark, owning branch, position, and execution must all match. After acceptance, apply inbox and response effects only in their exact durable order. A continuation reset must prevent reuse of provider continuations across that boundary while preserving canonical history.
- Preserve frozen effective values through manual, automatic, and live compaction. Checkpoint-fast replay and full replay must agree, including when a source is revoked during summary generation. Do not regenerate older records from mutable files. Forks obey their fixed inherited cut; copies remap the execution, not positions, and must retain the same private/public projection.
- The schema 3 offline upgrade converts each old single workspace observation to an `initial/updates` record using its preceding claimed item in the same owning branch; it preserves Item identity, position and preview, rejects ambiguous or malformed associations, and keeps the original database backup on explicit apply.
- Only after that Store seam is verified, install existing `Resources` Skills/MCP sources for explicitly configured, operator-authorized flat execution. Use the selected project's directory and the existing prepare/reload contract. Tool calls use the engine's current prepared capability and revalidation, not names inferred from historical Items. Do not enable these sources in injected preview/fixtures or grant them through transport flags, user input, or a replayed catalog.

## Acceptance gates (isolated, offline fixtures)

1. Persistent flat DB and injected, recording ModelClient: capture exact first request after nonempty baseline, then exact next request after shutdown/reopen with changed source files. Old confirmed bytes remain frozen; the new observation is ordered and not duplicated. Cover stop/recovery after the initial Context commit but before input acceptance.
2. Gate engine execution at a tool or inbox boundary, reload a temporary workspace Skill and revoke a local fixture tool. Verify receive/response and update/reset commit atomically; a revoked tool is never invoked. Reopen and compare model-facing order and continuation selection without launching anything from history.
3. Compare full replay and checkpoint replay across standalone and live compaction, including a source change during summary generation, a fixed ancestor cut, and a copy. Confirm pending input is not consumed by compaction.
4. Use existing harness with a temp Skill directory and a local, read-only MCP test fixture; no home config, user tools, or external provider calls. Assert public snapshots/events/HTTP do not include private frozen context or fixture credential markers. Assert an injected LAN host does not observe the sources.
5. Migrate only disposable v1 fixtures. Verify successful restart, exact preserved Items/spans/marks, source backup, and fail-closed behavior on malformed context, oversized payload, unknown association, and existing backup. Then and only then change Settings copy to state execution support.

Current regression baseline (not Skills/MCP coverage): `trusted_context_adds_one_item_and_replays_the_frozen_update` and `flat_live_compaction_replays_the_summary_without_consuming_queued_input` pass with `cargo test --offline`.
