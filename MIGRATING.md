# Rust API migration

Existing session journals still load, and image byte-array serialization is unchanged. New opaque
continuation items require an updated reader; older binaries reject the new journal variant.

| Previous API | Current API | Migration |
| --- | --- | --- |
| CLI-mediated TUI command/event channels | `App::run(Session, AgentControl, Arc<dyn ModelCatalog>, InputRecorder)` | Pass the live session and control directly. Supply model catalog and input-history callbacks from the embedding application. |
| `Agent::tools() -> &[Arc<dyn Tool>]` | `Agent::tools() -> impl Iterator<Item = &Arc<dyn Tool>>` | Remove `.iter()`; use iterator operations or collect when a slice is required. |
| `Content::Image.data: Vec<u8>` | `Content::Image.data: Arc<[u8]>` | Convert owned byte buffers with `.into()`; use `.as_ref()` when reading a slice. |
| `SessionHistory { conversation, snapshot }` | `SessionHistory { conversation, snapshot, active }` | Include `active` when constructing history. Recover its committed steps before consuming buffered events. |
| Exhaustive `Item` / `ModelEvent` matching | Additional `Continuation` variant | Preserve the opaque payload in durable steps; display and business text consumers may ignore it. |

Async start, resume, fork, and child creation now wait for the actor's activation and return activation
errors directly. Registration precedes activation, and resume no longer runs activation twice.
Synchronous start APIs retain their asynchronous actor-activation behavior.

`ModelClient::estimate_request_tokens` now takes `ModelRequestRef<'_>` by value; callers pass
`request.view()`. Routing clients can replace the borrowed model field without copying context.
`ModelClient::prepare(ModelRequest)` has a default implementation, so clients implementing only
`stream` still work. Protocol adapters override preparation to return `PreparedModelRequest` with
an estimate and a repeatable stream factory backed by one serialized body. Routers should forward
preparation with the same API model mapping as `stream`. Clients returning `None` retain the
runtime's generic estimate. Context budget failures now use `AshError::Config`.

The TUI owns cleanup from terminal initialization through exit. Selection preparation preserves the
current session; adoption precedes retirement, and retirement failures warn without reverting the
selection. Exit waits for in-flight session initialization and closes unadopted and retired trees.
Fork and undo initialization no longer block the source actor, and failed initialization or activation
removes the newly allocated fork's journal.

Anthropic thinking signatures, redacted blocks, and Responses encrypted reasoning items are retained
with their protocol and API model. Display-only `Thought` text from older journals is not fabricated
into signed reasoning blocks. MCP tools are exposed as `mcp_<encoded-server>__<encoded-tool>`;
each component escapes `_` as `_u`. For example, server `a_` and tool `b` become `mcp_a_u__b`,
while server `a` and tool `_b` become `mcp_a___ub`. Names without underscores keep their spelling.
Connections reject invalid, duplicate or overlong tool names before exposing tools. Calls to the
server retain the original remote name. Update explicitly selected MCP tool names accordingly.

Earlier API migrations:

| Previous API | Current API | Migration |
| --- | --- | --- |
| `ash_core::repository::{project_directories, read_instruction}` | `ash_agent::repository::{project_directories, read_instruction}` | Add an `ash-agent` dependency and change the import. Filesystem discovery belongs to the agent layer; `RepositoryInstruction` remains in `ash-core`. Function signatures and path resolution are unchanged. |
| `AgentInfo.state: &'static str` | `AgentInfo.state: ash_collab::api::AgentState` | Replace string comparisons and literals with enum variants, such as `AgentState::Idle`. Serialized values remain `unavailable`, `idle`, `running`, `cancelling`, `compacting`, `closing`, and `closed`. |

`Agent::configure` continues to reload environment and repository instructions and can return filesystem errors. Existing initializers need no change. It remains synchronous; use the new `Runtime::start_async` when starting a root session from async code. Async resume, fork, and child creation run initialization on blocking workers; initializers must not depend on executing on the caller's async thread. `Runtime::start` and `start_at` remain available with their existing synchronous initialization behavior.

Compaction now retains model-reported usage when a summary is rejected or cancelled. Manual compaction may therefore append a usage record without a checkpoint; all-zero usage is omitted. Token totals and generation time survive reopening. Consumers must not interpret the number of usage records as the number of model calls.

`webfetch` preserves unfamiliar result layouts, featured answers, and reference links alongside recognized search results. Related-query text may appear in the returned Markdown. Navigation, footer, and image elements are omitted only when a recognized search result is present; ordinary pages and wholly unfamiliar search layouts keep their existing conversion behavior.

## Collaboration and yielding

- Model tool `list` is now `agent_status`; old list transcript entries remain displayable. No model
  alias is installed. Root-only `wait {}` stays running until the inbox has an accepted input, then
  yields the current turn; queued inputs create new turns. It observes without consuming, responds to
  cancellation/closure, and uses ordinary tool rendering. With no input it keeps waiting.
- Match the new `TurnResult::Yielded` and `ExecutionStatus::Yielded` variants. Older readers cannot
  read the new terminal variant. ToolOutput adds ephemeral `turn_control`, omitted from serialization;
  use `..Default::default()` in literals. Yielding tool steps are persisted before TurnEnd. A crash
  between them follows existing Interrupted recovery without re-executing committed tools.
- Session command and input mailboxes are unbounded. `SessionError::QueueFull` is removed.
- `outputs()`, `acknowledge()`, `pending_results`, `DeliveryId`, result cursors and acceptance
  positions are removed. `SessionOutput` retains only turn/status/text. Repeated reports are independent
  FIFO inputs; there is no replay, deduplication or delivery guarantee across restarts.
- `Runtime::with_completion` observes a persisted turn before its session becomes idle. Collaboration
  submits live reports through this hook; the callback must not await commands to its own actor.
  `close_idle()` checks execution and queue state atomically. There are no managed routing tasks.
- Snapshot queued_reports counts reports by agent name; agent_status includes reports_queued and
  processing_report, derived from the parent inbox and current input.
- New journals omit TurnEnd.output and never write ResultDelivered. Old delivery metadata is ignored
  on read, including SessionOutput.id; only SessionOutput allows these extra fields. Journal record
  structure, FIFO input order and duplicate TurnId checks remain strict. Interrupted turns are recorded
  on restoration without resending a report. Queued inputs still restore and execute normally.
