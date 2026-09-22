# Ash Design

Ash is an embeddable agent runtime. The CLI and TUI assemble products; the workspace crates own
reusable execution semantics. The design keeps one owner for each piece of mutable state and keeps
provider, persistence, and presentation details at their boundaries.

## Crate boundaries

| Crate | Responsibility |
| --- | --- |
| `ash-core` | Provider-neutral conversation data, model streams, events, tools, errors, and IDs |
| `ash-protocol` | Translation between provider wire formats and `ash-core::ModelContext` |
| `ash-tools` | Filesystem, search, shell, editing, and web tools |
| `ash-agent` | Agent definition, turn execution, sessions, compaction, and JSONL persistence |
| `ash-collab` | Direct-child delegation, durable receipts, and recovery |
| `ash-tui` | Inline terminal state, rendering, and interaction |
| `ash-cli` | Provider, prompt, tool, collaboration, and UI assembly |

Protocol JSON stays in `ash-protocol`; terminal state stays in `ash-tui`; collaboration is installed
by an embedding application rather than built into the runtime.

## Conversation model

The durable domain is one typed tree:

```text
Conversation
  checkpoint: optional summary
  turns: Arc<Turn>[] after the checkpoint

Turn
  id, input, Arc<Step>[], result, stats

Step
  ordered Item[]

Item
  Text | Thought | ToolCall(arguments + result)
```

`Conversation` contains only completed facts in the current memory window. Committing a checkpoint
drops every covered `Arc<Turn>` and retains only its summary plus later turns. A running turn is private
`TurnRunner` state and is converted to one immutable `Arc<Turn>` at completion. There is no flat
message model. `TurnStats` is the durable per-turn statistics snapshot: provider
input/output tokens and generation time. Per-turn completed tool-call counts are derived from
structured tool calls in `Turn.steps`. `SessionStats` sums settled turns, usage, and completed tools;
`Conversation` retains an archived aggregate when context compaction releases old turns. Legacy
records that still carry a count field load unchanged and ignore it.

`ModelContext` is the provider-neutral request view. It combines the conversation checkpoint,
uncovered completed turns, and an optional current input/steps overlay. Provider adapters map that
view directly to their wire format. They do not receive local message IDs or a second message DTO.
Current input and committed steps are shared through `Arc`, so cloning a request for retry does not
copy tool outputs or image attachments. These ownership changes do not change the serialized turn
or step format. The CLI validates YAML model options into `ProviderConfig.model_config`; adapters apply this
explicit configuration rather than reading process-global environment during translation.

## Model configuration

The CLI loads only `ash.yaml` in the shared Ash data directory (`~/.ash/ash.yaml`),
alongside sessions and history. Providers share endpoint and credentials; each model declares its own
protocol, so one provider can expose multiple wire APIs. Typed provider/model entries resolve to a model catalog implementing
`ModelClient`. Requests carry the configured `provider/model` identity until the CLI router selects
an adapter and substitutes the model map key as the API model ID. The optional model `name` is
display-only; there is no separate API ID override. Adapters keep native protocol options and never read
process environment. Connections are prepared only when selected, so unused provider credentials
are not required. Model selection uses `-m/--model`, then the YAML default, recent valid selections,
and finally the first configured identity. Connection settings come only from YAML; environment
variables supply credentials only through explicit references. Missing models are a configuration error.

`Session::set_model` changes the model and context budget atomically at an idle actor boundary;
conversation and installed capabilities remain intact. The TUI owns only searchable display entries
and sends selection commands to the CLI. Recent selections live in `~/.ash/model.json`, separately
from the explicit YAML default. Model selection is a runtime preference, not part of the durable
agent snapshot; resumed sessions use the caller's current model. Child role definitions retain their
startup model independently of interactive root-session switches.

## Runtime and session

### Profiles and prompt composition

`ash-agent` embeds `agents/default.md`, `agents/explore.md`, and `agents/review.md`. Markdown
frontmatter has a description and optional comma-separated `tools`; the body is role instructions.
Omitted tools select the regular catalog, an empty string selects none, and invalid metadata or tool
names fail creation. Profiles do not select models. A session's resolved profile is fixed at creation,
including across resume.

`Agent::system_prompt()` composes explicit instructions, role, environment, installed tool instructions,
and repository rules. `Tool::instructions` makes the installed tool name the stable contribution key.
Module installers own their text; CLI only chooses definitions and installers. The composer has no
profile-specific branches or general plugin lifecycle. Creation tools render the actual profile catalog.

`PromptContext` loads the initial project-root-to-cwd `AGENTS.md` chain. Typed `RepositoryInstruction`
values retain file path, directory scope, and content. File tools discover deeper applicable rules
before execution; unseen rules return a deferred result without performing the operation. A subsequent
request may retry. Same-batch calls use the old observed snapshot and cannot bypass the check. Rules
are upserted by path, so changed files replace old versions rather than accumulating contradictory
System blocks. Sibling directory rules are not loaded. Bounds and IO failures remain explicit.
Shell instructions require checking applicable rules; arbitrary shell scripts are not path-analyzed
or sandboxed by this mechanism.

The immutable Agent definition retains a registered tool catalog separately from its selected tools.
A Session owns its current definition snapshot. Skills add registered tools rather than intersecting
profile tools. `ToolOutput` carries typed installed-tool, observed-rule, and receipt effects; these fields are
not sent as extra provider content. The session actor validates all effects against one candidate definition,
commits the step and resulting snapshot together, then returns that committed definition to the runner.
The runner uses this acknowledgement for the next request instead of applying the effects again.
Same-response tool calls use the previous snapshot. Invalid additions do not partially install;
other sessions remain unchanged. Runtime skill reads do not change models. Startup skills retain
existing explicit model overrides. Child definitions remove collab tools from both
the installed set and the registered catalog; a skill cannot reinstall forbidden creation tools.

`AgentSnapshot` stores resolved profile, explicit prompt, environment, tool names, tool-owned instructions,
and observed repository rules. Restore resolves names against registered implementations and fails
on missing tools instead of silently changing capabilities. Providers and API credentials remain
runtime configuration, not definition fields. Stored environment text is historical context; physical
file/shell working directory still belongs to the current runtime, so resume should use the same cwd.

### Execution

`Agent` is an immutable template copied into each session: model ID, system prompt, tools, context limit, and
tool timeout. `Runtime` owns the model client and the concrete JSONL store. Its root creation paths are:

```text
start(agent)                    -> new root session
start_child(agent, parent)      -> new child session
resume(agent, session_id)       -> existing root session
start_at(agent, identity)       -> caller-owned identity
restore_child(agent, identity)  -> existing child, or explicit missing record
```

`Session` is an actor and the sole writer for its conversation. It serializes a bounded FIFO of
submitted turns and allows view, fork, undo, and manual compaction only while idle. `TurnHandle`
owns cancellation and completion for a submitted turn; `Turn` is only the settled value.
The capacity of 64 counts every accepted turn, including the running turn and the actor's internal
queue. Each queued turn owns one semaphore permit until it finishes. `submit` waits for capacity;
`try_submit` reports `QueueFull` without blocking.

`SessionIdentity` contains `id`, `root_id`, and `parent_id`, and validates those relationships during
construction and deserialization. Collaboration uses instance IDs internally. Model-facing tools resolve stable
agent names within the root session, then apply direct-parent checks.
Agent names follow an index into the `fake` English first-name dictionary; exhausted or occupied names receive
numeric suffixes. Names are persisted on nodes,
while events, execution state and storage paths retain IDs. Only structured identity metadata
is projected to names; message bodies and history cursor IDs are left intact. Controller methods return
typed results with resolved names. Tools serialize them once at the model boundary; no serialized
result is parsed back into JSON to rename fields.

## Persistence

The only durable records are:

```text
Init { identity, created_at, title, definition }
Title { title }
TurnStart { id, input }
TurnStep { step, definition }
TurnEnd { result, stats, summary }
Checkpoint { summary, archived_stats? }
Definition { definition }
```

Each record occupies one JSONL line. `Init` never embeds history. A turn is one `TurnStart`, zero or
more ordered `TurnStep` records, then one `TurnEnd`. Definition includes the selected profile and
installed capabilities, never the provider client. Initial metadata is bounded at 1 MiB, and oversize
creation is rejected before writing. Every completed step is flushed and synced before
the runner accepts it into the next model request. Final provider statistics belong to `TurnEnd`.
`TurnEnd.summary`, when present, summarizes all turns before that record; a standalone
`Checkpoint` summarizes every turn before its position.

Replay first validates complete records and finds the latest compaction boundary, then reconstructs
the conversation from that boundary. Covered turns are not retained. A trailing open turn is not a
settled business result and is truncated from its `TurnStart` when the session reopens. The latest
committed ability snapshot is retained in a standalone `Definition` record, even when that incomplete
turn is removed, so repeated resume cannot lose previously committed tools. Nested starts, orphan steps or
ends, duplicate turn IDs, and checkpoints inside an open turn are corruption.

The writer lazily creates and exclusively locks `<session-id>.jsonl`. A successful append flushes and
syncs file data; first creation also syncs the session directory. A final line without a newline is
treated as an interrupted append and truncated when the session is reopened. Any malformed complete
record, invalid identity, or misplaced `Init` is corruption.

There is deliberately no format version, alternate legacy parser, or dual write. Additive fields may
use a Serde default for optional absent facts; there is no promised migration for obsolete collaboration
records.

Root listing reads `Init` and projects the latest `Title` record without replaying conversation bodies.
The first input remains the fallback title. Interactive root sessions generate a short name in a
separate, bounded, tool-free model request; the session actor remains the only metadata writer.
Names arriving during an interrupted turn are retained when that turn is truncated on reopen.
Terminal titles and their activity spinner are owned exclusively by the TUI. Child sessions use the same store but cannot be resumed through the
root path. Tree listing and deletion use `root_id` to include durable descendants.

## Fork and undo

`Conversation::before(turn_id)` is the only history split operation. It returns the turns before the
selected loaded turn plus that turn's input, and preserves the current checkpoint. Turns covered by
the checkpoint are intentionally unavailable as fork points. It is pure and performs no IO.

The session boundary turns a prefix into a new root and seeds its checkpoint before the copied turn
records. A prefix with neither checkpoint nor turns remains in memory until it receives a turn. The
title comes from the first copied turn, or from the selected input for a checkpoint-only prefix. The
original session is unchanged.

`undo` is `before(last_turn_id)`; it is not in-place rollback. Child sessions reject both operations.

## Turn execution and compaction

One turn follows a single control path:

```text
TurnRunner -> optional compact -> model stream -> optional ordered tool batch -> repeat
```

The private stream collector returns one exhaustive `ModelResponse`: stopped, truncated, cancelled,
or failed. `TurnRunner` owns retry policy, tool execution, and final `TurnResult`. Tool calls execute
only after a semantic `EndTurn`; unknown stops, token limits, and truncated responses retain text and
thoughts but discard unconfirmed tool calls.

Before every ordinary model request, the runner estimates the entire outbound request. At 80% of the
configured context window it may summarize all completed turns. A successful checkpoint therefore
drops the currently loaded turns; the current runner input and steps remain outside the summary. A
pending automatic summary is used immediately and committed atomically with the final turn.

Manual compaction applies the same plan while idle and writes a standalone `Checkpoint`. It does not
need a runner. Both paths skip compaction when there is no uncovered history or when the resulting
request is not smaller.
`compact_with_cancellation` accepts an external cancellation token. Dropping a compaction request
cancels its model wait, but lets any checkpoint write already in progress settle before the actor
handles the next command. The CLI drops that request when its UI event receiver closes.

Compaction is one independent model call with a fixed system prompt, no tools, and no business-level
`max_tokens`. It receives only the previous summary and newly uncovered turns. Tool text is bounded
while serializing this prompt and attachments are omitted. Prompt construction does not mutate the
conversation; covered turns are released only after the checkpoint commits. Only non-empty text ending
in `EndTurn` succeeds. Tool calls, other stops, truncation, cancellation, transport failure, and an
over-window input fail without writing a checkpoint.

## Stream integrity, stats, and cancellation

Provider EOF without a semantic stop is truncated. Truncated and retryable transport failures retry
with cancellation-aware exponential backoff before any tool side effect. Each request's reported
usage is added directly to the current `TurnStats`, including discarded retry attempts; missing usage
is zero. No session-wide usage is stored or reconstructed.
Before retry backoff, `Retrying` invalidates the uncommitted response preview without changing
committed steps or accumulated usage. Non-interactive output writes committed steps, not text
deltas; completion fills in any steps missed by the event receiver without printing them twice.

After each physical model response that reports non-zero usage, the runner adds that usage to
earlier calls in the same turn and emits one `Activity` snapshot: accumulated `TurnStats` plus the
count of tool calls completed so far, both derived in the runner. A completed tool batch likewise
emits one snapshot with its updated count. Responses without usage stay silent. Consumers replace
their view with this complete value; they never infer statistics from tool lifecycle events. The
request preflight estimates the final outbound context after any compaction and emits a `Context`
event only when that `(tokens, limit)` snapshot changes. Transient events are not persisted.
`StepCommitted` is published only after its `TurnStep` is synced; the final `Turn` remains canonical
and its tool-call count derives from `Turn.steps`.

Cancellation without an executed tool and without a queued successor discards the running turn and
writes no record. If the turn already has a tool result or a later turn depends on it, cancellation is
committed once as `TurnResult::Cancelled`. A process crash with an open turn truncates that unsettled
prefix; unfinished streaming output and unfinished tool work are not invented.

## Tool execution

Generated tool schemas express optional primitive/container fields with a single concrete type
and omission from `required`, rather than a `[type, "null"]` union. This avoids tool-stream
conversion failures in compatible providers. The transform follows schema nodes (including nested
objects and definitions), preserves required nullable fields and multi-type unions, and leaves
runtime deserialization unchanged: `Option<T>` still accepts omission and explicit null.

Tool-call events carry raw JSON arguments; protocol adapters only assemble their fragments. The
runtime parses arguments at the tool execution boundary. Both malformed JSON and typed argument
validation failures use the existing ToolError::Execution path and return tool errors to the model.
Malformed JSON calls are recorded with empty object arguments; the error preserves the original
argument text, subject to the usual output bound. The invalid call is not executed, valid sibling
calls still run, and the model can issue a corrected call. The persisted format is unchanged.
Missing names and malformed stream envelopes remain protocol errors; incomplete streams retain
retry behavior.

The working directory is a path-resolution base, not a filesystem sandbox. File tools accept
absolute paths and paths outside that directory; shell commands run with the host process's
permissions. Isolation is an embedding or deployment concern, not a guarantee of the path types.

Tools receive only execution facts:

```rust
pub struct ToolContext {
    pub identity: SessionIdentity,
    pub cancellation: CancellationToken,
    pub deadline: Option<Instant>,
}
```

Calls from one accepted model response execute concurrently in bounded batches of eight. Batch joins
preserve their wire order in the resulting `Step` while preventing an unbounded fan-out. `ToolContext::run`
gives cancellation stable priority over deadlines; the agent timeout applies unless a tool explicitly
disables it.

## Collaboration

`ash-collab::AgentControl` owns four tools: `agent`, `message`, `receive`, and `list`.
The root creates independent direct children using a profile and optional initial prompt. Definitions
are ordinary Agents. Children have no collaboration tools in either their installed set or registered
catalog; skills cannot restore those capabilities. Profile catalogs and coordination instructions belong
to the root's installed tools. Dynamic task input carries identity and sender facts, not authority.

Creation validates before preparing a Session, atomically saves the child, publishes its state, then
starts the optional task. Unpublished creation failures remove the new node. A failure after state
replacement retains the node and pauses submissions until restore saves successfully. Failure to start
a published child returns created=true and start_error with a receivable diagnostic; callers must reuse it.

Each Node owns one execution line, at most one accepted replacement, and a last result modelled as
absent, unread, or read. The result state serializes to the existing `result`/`unread` fields;
invalid combinations are rejected during deserialization.
The controller lock orders acceptance, replacement, completion and persistence. Execution IDs reject
late callbacks. Accepted commands finish in owned tasks even if the caller drops its tool future;
cancellation before acceptance rejects them. Different child Sessions run concurrently.

message addresses a direct child. It starts idle received work or cancels the current turn and starts
the accepted replacement after it settles. A second replacement while settling is rejected. Cancellation
does not roll back edits. Children report results or ask for help through their final replies.

receive follows the child's execution through replacement until it stops, returning its last text or
runtime diagnostic. Never-started children return null; stopping does not imply success. Multiple receive
calls join in batches of at most eight before the next model request. Cancelling receive does not cancel
the target. list inspects child states and pending work without receiving results.

The receipt boundary is:

```text
receive selects stopped result
  -> root TurnStep + ability snapshot fsync
  -> Tool::committed checks selected message ID
  -> collab unread=false state fsync
  -> next root model request
```

The selected receipt ID is stored in `ToolOutput.receipt`, independently of its display text.
Live acknowledgement and new durable proofs use this metadata. For older turns without the field,
receipt lookup retains a narrow compatibility fallback for the historical receive output shape.
Only a complete, newline-terminated `TurnEnd` can prove delivery.

Stopped unread children reject new messages. Same-response receive/message cannot bypass this boundary;
old receipts cannot clear newer results. Cancellation of remaining waits can still commit successful
outputs in the batch. On restore, uncertain delivery redelivers; only a completed personal turn proves
a durable receipt when an unfinished turn could be truncated.

State is atomically saved at collab/<root>/state.json: identities, names, fixed definitions and execution
lines. Failed publication leaves the previous state in place. Once rename succeeds, a directory-sync
failure must not roll memory back: accepted transitions finish, their results remain available, and new
submissions pause until a successful restore sync. Creation retains the new child without starting its
initial task when publication durability is uncertain. Restore validates that every child belongs
directly to the root and restores fixed capabilities.
Interrupted work becomes a diagnostic without replaying messages or shell commands. Missing completed
Session records fail explicitly. Old multi-level collaboration state is rejected. Root close cancels and
drains all children. Fork/undo copies personal history, not collaboration state. External effects are not
exactly-once, and agents share the filesystem.

Noninteractive CLI snapshots pending before closing children and reports unresolved work as an error.
Interactive mode warns without automatically dispatching or cancelling. Neither path adds a continuation loop.

## Events and TUI

`SessionEvent` has eleven facts: started, retrying, text, thought, activity, context, tool started, tool finished,
step committed, finished, and discarded. Transient events carry `TurnId`; activity is a replaceable
`TurnActivity` snapshot (full `TurnStats` plus the completed tool-call count), and context is a
request-level token estimate plus configured limit. `StepCommitted` carries an ordered, durable
`Arc<Step>`; completion carries the canonical `Arc<Turn>`.
When automatic compaction commits with that turn, completion also carries the summary so every
consumer can apply the same memory boundary.
`Discarded.error` is present only when a completed turn could not be persisted, so event-only
consumers do not mistake storage failure for cancellation. A resumed session replays the current
summary and loaded turns through the same block conversion as a live finish.

Collaboration events carry root, instance, and direct parent IDs. Every child Session has its own row
labelled with its profile and stable name. Execution generation checks discard stale streams. Restore
and lagged subscriptions replace rows from the same node snapshots used by list/receive. Parallel
receive tool rows retain aggregated titles.

The TUI has one business-state owner, `AppState`. Current turn tracking, activity, committed-step
count live together in `TurnView` and reset together at completion or replacement. Live blocks own
their streaming state; preview lookup needs no separate block IDs or allocation counter.
CLI session selection first prepares a `SessionChange`; only success adopts it, replaces the event
subscription and clears turn tracking. Failed selections leave the current session intact. Events mutate it directly and produce a small
`RenderPlan` describing terminal IO. `TerminalUi` owns only the terminal surface. Rendering borrows
state and never stores a second conversation, operation, menu, stats, or transcript copy. Each
`StepCommitted` replaces the current preview with canonical blocks and moves them into native
scrollback. On finish, only missed steps and the footer are appended. Resume and checkpoint rebuilds
project the current `Conversation` into the existing history block model. Resize resets scrollback and
replays those same in-memory blocks at the new dimensions; it has no separate persistence or session
loading path.

Submission acknowledgements are pending UI state, polled by the main loop before live events.
The UI continues draining events while waiting for acceptance, so a full event channel cannot
deadlock submission. The controller uses non-blocking `try_submit` to keep cancellation responsive
when the session reaches capacity. Context tokens and their limit are stored as one optional value.

`Conversation::push` adds only the newly settled turn to its cached `SessionStats`; reading totals is
constant-time. Compaction copies that aggregate to the archived prefix without changing the total.
Fork constructs the selected prefix through the same push boundary, so saturated counters never need
subtraction. Replay initializes both totals together; there is no setter that can invalidate them.
Sessions expose settled `SessionStats` through a watch snapshot, readable while a turn is running.
The initial JSONL validation scan also accumulates completed turn statistics and retains the total
before the selected replay boundary. Restoration still loads only the latest checkpoint and its tail;
unfinished turns do not contribute. Old checkpoints without aggregates are reconstructed from earlier
records. Fork seeds include the archived aggregate alongside the summary, so copied histories retain
usage even without the covered turn bodies. Previously created forks that already omitted those bodies
cannot reconstruct missing usage. Older binaries with strict record schemas cannot read the new optional
checkpoint aggregate field.

Subagent state uses one Snapshot event carrying settled totals and the latest settled turn ID. The TUI
only replaces its settled aggregate from these snapshots; Finished events never accumulate usage.
Displayed metrics combine that aggregate with the current turn's replaceable activity. An idle snapshot
or a snapshot covering the active turn clears live activity, regardless of when Finished is forwarded. Per-turn events and footers retain their original meaning; restarting the UI restores session
totals from the child's log rather than starting at zero.

Markdown renders directly to ratatui `Line`/`Span`, sharing grapheme wrapping with tool output.
Prose uses word boundaries; code preserves whitespace. Callers retain their existing narrow-prefix
rules. Output widths and truncation use grapheme clusters and ratatui cell widths. Terminal write
failures propagate out of the UI; no partial-insertion retry state is maintained.

Streaming Markdown retains its incremental cache and partial buffer updates. Assistant and reasoning
share the cache-update path, and one iterator combines stable rows, the block separator and the tail.
Cache updates also return the first invalidated row, so late reference definitions redraw previously
cached link text before completion. Full reparsing on every update was rejected after a release-mode rendering benchmark showed a large
regression for long responses. Tables, refresh pacing and native scrollback behavior are unchanged.

Session titles come directly from the first input, normalized to one line and bounded to 160
characters. They are stored only in `Init.title`; listing and restoration ignore legacy `Title`
records. Naming makes no model requests. Terminal loading reflects session activity only.
