# Rust API migration

Existing session journals still load, including old accepted inputs, Agent sender identities and
ChildResult history. Image byte-array serialization is unchanged. New MessageAccepted, MessageStart
and InboxStep records, System messages and opaque continuations require an updated reader; older
binaries cannot read journals after new writes.

| Previous API | Current API | Migration |
| --- | --- | --- |
| TUI-owned runtime/control and session-tree lifecycle | `ash_tui::App::run(Session, Arc<ash_app::App>, Project, InputRecorder)` | Load `ash_app::AppConfig`, register a project, create/resume through App, and pass the shared App. Custom runtimes use `App::with_runtime` and `attach_session`. |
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

App owns roots and per-project execution assembly. ModelCatalog, ModelOption and ModelSelection are
interface-neutral ash-app types; the TUI reuses display options directly. New roots use application
defaults, resume uses the saved model, and fork uses the source configuration. Switching selection
leaves the previous root alive. `App::resume_session` reuses an active root and writer. TUI exit waits
for pending initialization and calls `App::shutdown`; embedding callers should explicitly await shutdown.
Accepted root lifecycle operations finish after caller disconnect. Shutdown waits for pending
initialization and registration before closing roots and children; dropping its awaiting future does
not abandon the cleanup.
`ModelCatalog::remember` is removed: catalogs only list and resolve models, while App owns runtime
preferences and writes `~/.ash/state.json`. Custom catalog implementations should remove that method.
`Models::load` now returns `Arc<Models>`; it only loads the model catalog and no longer reads preferences
or resolves a startup selection. Entry points should use `App::load` to select the CLI model, valid saved
model, or first configured identity in sorted provider/model order. Rename `~/.ash/ash.yaml` to
`~/.ash/model.yaml` and remove its top-level `model` field. Runtime selection and recent-model history
belong to `state.json`. App does not read the old files or migrate them automatically at startup.
To retain old recent history, copy the `model.json` array into `state.json`'s `recent_models` field;
the current model belongs in its `model` field. Delete obsolete files after updating the configuration.
`ModelOption` now includes the provider name so interfaces can display
the model name and provider without parsing its identity. Custom catalogs should supply this field.
Recent history only affects picker presentation. `App::with_runtime` uses in-memory
preferences. A successful model switch becomes the default for subsequent new roots; resume and fork
still use their own saved/source configuration. If its model identity was removed from the catalog,
initialization uses the first configured identity and its context window. This also covers child
restoration, fork/undo and stale startup-skill model overrides. Empty providers no longer prevent
loading other configured models; at least one model is still required. The model catalog is loaded
at startup, so edits require a process restart. Explicit invalid model
arguments and credential failures still report errors.
`App::list_sessions` reads metadata without creating actors or preparing provider credentials.
`App::with_runtime` returns `Result<App>` and resolves the supplied project directory before caching
its environment. Project execution and listing resolve directory aliases to the same canonical identity.
`Session::observe` returns history and events at one actor boundary. `history` remains the current
model-memory window, not a complete-history browsing API.
`Session::same_actor` compares running actor instances independently of durable session IDs.
`App::close_session(id)` closes one root by ID, and `App::drain(session)` settles a session's
in-flight collaboration deliveries.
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

## Inbox and collaboration

- `Submission::id()` is now `MessageId`, not TurnId. TurnId is allocated when ordinary FIFO execution
  starts. Use Started / Finished events or the completed Turn for execution correlation. `submit`
  still acknowledges only durable acceptance; dropping its handle does not cancel work.
- `Session::submit_once(SubmissionId, input)` persists session-scoped idempotency. Matching retries
  return the original message ID after restart; changed content fails with SubmissionConflict.
  Unkeyed messages remain independent. A Submission consumed by a tool returns MessageConsumed.
- `SessionInput::Agent.sender` is `AgentSender { session_id, name }`. Use `.into()` to convert a
  SessionIdentity when no collaboration display name is available. System notifications have an
  explicit agent/status/diagnostic variant. Legacy ChildResult remains readable without inferred ID.
- `ToolOutput.messages` stores received typed content; ordinary outputs default to empty. Its
  `inbox_receipt` is ephemeral and validated by the actor, never serialized or shown to a model.
  Use `..Default::default()` in literals. Messages and their consumed IDs commit together in InboxStep.
  Uncommitted or failed reservations restore acceptance order; interrupted committed turns retain
  consumed messages in history and do not replay them. `Session::take_messages(targets)` reserves
  a target's pending messages and returns them as a `ToolOutput` for the running tool batch;
  `wait_agent` uses it once targets stop. On the wire, protocol adapters send a text-only tool result
  once; when an output also carries images, its attachments and received messages move into a
  following user block labelled with the tool call ID, and the tool result keeps only its own text.
- Model tool `wait` is replaced by `wait_agent { agents?: string[] }`. Omission selects all existing
  children at invocation, empty arrays reject, duplicates deduplicate, and unknown targets fail.
  It waits for all chosen targets to stop and their owned deliveries to settle, then returns only
  their pending Agent/System messages. User and other-agent inputs stay queued. Each target returns
  received/no_messages plus state and last result; stopped targets without messages return immediately.
  It continues the same turn after ordinary Step commit. TurnControl::Yield and Yielded stay readable
  for legacy/custom tools but are no longer collaboration behavior. No `wait` model alias is installed.
- Both parent and child have `message`; children address `parent` and cannot create/remove/wait on
  agents. The model can send a text string or structured Input, but cannot provide sender identity.
  The public control MessageArgs now takes Input. Accepted results contain no execution/inbox IDs.
- Successful child turns no longer automatically send ChildResult. Models choose whether to send
  messages; completion hooks send abnormal System diagnostics only. Cross-session delivery remains
  best-effort with no replay/transaction. Owned acceptance tasks finish after caller cancellation;
  wait/drain observe transient in-flight deliveries as well as Session snapshots.
- SessionSnapshot removes queued_reports. AgentInfo adds stable id and removes reports_queued and
  processing_report. Queue counts and execution state come only from actors. Status display keeps
  legacy tool transcript fallbacks.
- Session command/inbox mailboxes are unbounded; QueueFull stays removed. Earlier delivery cursors,
  acknowledge/outputs APIs and ResultDelivered writes remain removed. Old delivery fields are read
  only in supported legacy output records. Unknown fields and duplicate consumption remain errors.
- Accepted compaction is owned by the actor even if its caller disconnects; use the explicit token,
  Session cancellation or close to cancel it. App shutdown closes all roots, including unselected
  or unadopted sessions; removing a project changes only persisted navigation.
