# Ash architecture

Status: implemented and validated locally on 2026-10-16, including Copy/Fork, complete
subscriptions and removal of Undo. [todo.md](todo.md) records acceptance coverage.
This is a breaking schema/API replacement; see [MIGRATING.md](MIGRATING.md).

The Message/Part replacement and shared message-tree Fork are being implemented in
[todo2.md](todo2.md). The runtime described below remains active until that atomic cutover;
the new storage is currently exercised in isolated fixtures.

Ash has one execution host per data directory. SQLite owns durable facts; one private Runtime
orders business changes. A Session has no resident actor. An Agent and its model context exist
while a Turn runs. Web and CLI use App; a future TUI is a normal RPC client.

## Boundaries

| Crate        | Owns                                                                      |
| ------------ | ------------------------------------------------------------------------- |
| ash-core     | Typed IDs, Input / Entry / Turn, model and tool contracts, typed errors   |
| ash-protocol | Provider translation and model streaming parsers                          |
| ash-tools    | Cancellable filesystem, shell, search and web tools                       |
| ash-agent    | Agent configuration, prompts, skills, MCP and execution                   |
| ash-app      | Public App API, private Runtime, concrete SQLite Store and collaboration  |
| ash-web      | JSON-RPC DTOs, subscriptions, HTTP resources, PTY and embedded Web assets |
| ash-cli      | Process entry, Web host, committed CLI output, drain, Ctrl-C and update   |

```mermaid
flowchart TB
  Web[Web client] <-->|JSON-RPC /rpc| RPC[ash-web]
  TUI[Future TUI client] <-.->|Same protocol| RPC
  CLI[CLI run] --> App[App]
  RPC --> App
  App --> Runtime[Runtime: business order and scheduling]
  Runtime --> Store[SQLite worker]
  Store --> SQLite[(Durable facts)]
  Runtime --> Engine[Turn execution]
  Engine --> Providers[Models / tools / MCP]
  Engine -->|Confirmed output / ID-based collaboration| Runtime
  Runtime -->|Complete snapshot then changes| RPC
  RPC --> Client[Client Store]
  Client --> UI[Components render state]
```

The current view is a projection of durable facts and active execution, not another service,
entity, persistence layer or source of truth. App exposes operations; Runtime owns tasks and
mutation order; Store owns SQL; engine owns one execution. There is no generic repository,
event bus, operation registry, per-session actor or second lifecycle manager.

## Session, Turn and Entry

- Session stores project, Agent configuration, parent/root references, navigation marks and
  optional copy provenance. References do not own another Session.
- Turn represents one claimed Input execution or explicit Compaction. SQLite permits at most
  one unfinished Turn per Session. Preparation belongs to that Turn.
- Entry is Input, Output or Summary. Pending Input belongs to a Session before it has a Turn.
  An Input may instead be consumed by a confirmed Output/tool call.
- ModelContext is an execution-local projection of inputs and ordered output Items, without
  response groups. Providers write each tool call and result before the next Item.

`SessionId`, `TurnId`, `EntryId`, `QueueOrder` and `HistorySeq` remain distinct Rust types.
Queue order and committed history order are different: Pending has no history sequence.
Use enums for input processing and fork position, Option for optional references, and Result
for fallible operations. Do not encode these choices with independent booleans or sentinel IDs.

Entry content, source and order are immutable after creation. Pending withdrawal may set
`discarded_at`; processing and consumption references record what actually happened. Removing
Undo removes history-suffix invalidation, history head pointers and `history_revision` used only
for that mechanism. Session revision remains for ordinary metadata conflict checks.

SQLite stores projects, preferences, sessions, turns and entries. Foreign keys, CHECK constraints,
unique identities and per-session order indexes enforce local invariants. Store is concrete and
owns its connection on a blocking worker. WAL, FULL synchronization and a canonical-directory OS
lock provide local durability and single-host ownership. Model and extension configuration remain
resources; credentials and private provider continuations never enter public DTOs.

## Input and execution

`send(session_id, entry_id, input)` commits the Input before returning `Result<()>`. Same ID and
same immutable request confirms the existing fact; changed content conflicts. Identity checks
precede new-work checks, so confirming an old input cannot reactivate stopped work.

The browser creates and saves EntryId with the exact submission before sending. A retry of that
submission retains its identity. Editing it into another submission creates another identity;
identical text intentionally sent twice is also two submissions. The client keeps its draft and
unconfirmed submission separately, without a server outbox, receipt or operation status model.
A disconnected request has an unknown result until the fact is confirmed or the same identity is
submitted again. Reconnection itself does not send business commands.

New committed input enables event-driven FIFO scheduling. Claiming the head and creating its
Turn is one transaction; only then does cancellable preparation/execution start. Failure ends
that Turn and pauses subsequent work, retaining Pending. Explicit resume or a new input may enable
work; failed/cancelled/interrupted inputs are not automatically replayed.

Runtime owns active tasks, cancellation, enabled IDs, stop barriers, message reservations and
observers. Model/tool IO runs outside dispatch; database IO runs on the SQLite worker. Resource
caches may reuse environment and model clients, but never determine permissions or correctness.
There is no idle Agent or history cache required to receive a message.

The engine has a non-Clone Committer. Output, consumed inputs and confirmed usage commit together;
confirmation precedes another model request or tool grant. Source Output IDs are allocated before
tools run. Event arrival and task completion drive scheduling and waits; no queue/status scan runs
on a timer. Timers for cancellation deadlines, reconnect backoff and pending preview batching do
not query business state.

## Summary and context

Context is the current system/tool configuration, latest applicable Summary, and raw Input/Output
after its `covered_through` boundary. Summary insertion order does not determine coverage. A tool
call and result remain one complete exchange. Pending is not model history.

Summary is an Entry. Manual compaction uses a Compaction Turn; automatic compaction belongs to the
current Turn. Confirm Summary before replacing the in-memory prefix. A changed prefix invalidates
provider continuations. Model context budgets remain model execution concerns, not reasons to
truncate browser history or subscriptions.

## Copy and Fork

Both operations physically copy data into a new Session. They do not share an execution prefix,
move a history head, alter the source, replay tools or create Git branches/worktrees.

| Operation             | Copied data                                                                                                |
| --------------------- | ---------------------------------------------------------------------------------------------------------- |
| Copy                  | All persisted Turns and Entries of the selected Session, including summaries, Pending and withdrawn inputs |
| Fork before an Entry  | Committed history strictly before that Entry and inputs consumed by included outputs                       |
| Fork through an Entry | Committed history up to and including that Entry and inputs consumed by included outputs                   |

Fork positions are committed Entry boundaries. An Output already contains complete tool
calls/results, so copying one never cuts JSON or a tool exchange. Selecting an Input for “start
again here” means Fork before that Input. Fork at a first Input may produce an empty history.
Fork does not include later summaries or unrelated Pending. A Summary is eligible only when its
insertion and coverage are both inside the copied prefix.

The new Session stays in the same project, copies Agent configuration and title, has new creation
time, starts unarchived and has `parent_id = None`, `root_id = self`. Copying a child
also creates an independent root; neither operation clones other Agent instances or acquires
rights to the source's live children. Existing cross-session message references remain historical
provenance, not executable parent/child membership.

Allocate new TurnId and EntryId for every copied record. Remap all references within the copied
set, including trigger/Output/Summary ownership, consumed inputs, replies and structured received
messages embedded in tool results. Preserve tool-call IDs inside each complete exchange and opaque
historical tool arguments; do not globally rewrite strings in prose or arbitrary JSON. References
outside the copied set retain their original identities as historical provenance. Copied history
supplies its own model context without loading a shared prefix from the source.

For the initial implementation the source must have no active Turn; Pending is allowed. Copy
only persistent data, not previews, tasks, cancellation handles, reservations or resource caches.
A fork that ends within a completed Turn gives the copied partial Turn the existing Truncated
terminal result. Do not pretend that omitted outputs completed. Copy complete-Turn historical
usage as metadata; a partial Turn has no reconstructible prefix usage in today's schema and
starts with zero copied usage. The original retains its actual usage. There is no cross-copy
billing/deduplication model. Reconstruct provider requests from copied public history rather than
reuse opaque continuation state from the source execution.

A Session may keep a small optional `origin` value containing source SessionId and fork position
(None for full Copy). This supports returning to the source and confirming a repeated creation
request. It is not execution parentage and is never traversed to reconstruct context. Both public
operations use one private transactional copy implementation. Check a repeated destination ID
against origin first; the same request returns the already-created copy, even if the source has
since changed. A conflicting destination fails.

The transaction creates the complete destination and its counters, or nothing. Publish the new
Session after commit; respond normally after completion. Long copies may take time. They require
no progress entity, asynchronous acceptance response or resumable clone protocol. The transport
must still receive other calls while this call is pending. The destination is not automatically
enabled: copying Pending never executes it. The source, including every entry after a fork point,
remains intact and independently usable.

## User operations

“Copy conversation” creates the full copy and opens it. “Branch here” creates the selected prefix
and opens it. “Start again here” forks before the selected Input and restores that Input into the
new Session's local editor; editing and sending use a new EntryId. No model call occurs until an
explicit send/resume. The source remains in navigation; the user can archive it separately.

There is no Undo/Redo API, history pointer or history-suffix mutation. Withdraw remains for an
unclaimed, unreserved Pending user Input. `cancel` targets an active Turn; `stop` disables root
scheduling, cancels and joins active work while preserving Pending; `resume` enables that work.
Sessions are normal or archived. Archived organizes navigation; clearing it, reading, copying or
subscribing does not activate work. Discard permanently deletes the selected Session and its children
after cancelling and joining their active work. Delete removes their Entries and Turns atomically;
other sessions retain copied history and communication provenance, whose source may no longer exist.
Publish a SessionDeleted change for every removed Session. Archived sessions are managed in Settings
with unarchive and permanent delete actions. File/shell effects are not reversed by any
of these conversation operations.

## Complete state subscriptions

A Session subscription returns its complete public state: metadata/marks/configuration, every
persisted Entry and Turn, all Pending, current output previews, usage/scheduling/stop state, related
Agent summaries and real incoming/outgoing communication facts. Related summaries do not imply
cloning or recursively subscribing to every other Agent's full transcript. Those Agents have their
own SessionIds and the same subscription contract when opened.

Project/registry subscriptions likewise return complete lists and subsequent changes. No first-page
contract, fixed project-subscription eviction, 200-session cutoff, 50-Pending cutoff, 32-Turn cutoff,
512-entry window or browser byte-budget eviction defines the product. An arbitrary single-message
cap must not turn a legitimate full snapshot into an endless disconnect/reconnect loop. Optional
queries are not required to complete a Session subscription.

Snapshot capture and observer registration share Runtime's serial boundary; the snapshot is sent
before the newly registered changes. Publication fixes matching registrations, so an old change
cannot attach itself to a new observer. One connection writer preserves order. Once installed,
changes update the corresponding canonical records directly; no query follows every notification.

The server interprets model/tool streaming as state. It coalesces preview updates while work
arrives, then emits the current preview. Confirmed Output replaces only the matching EntryId;
terminal Turn clears unfinished previews. Preview is temporary state, not durable content.

The browser has one canonical Store, local drafts/selection and one owner for subscriptions.
Components read state and declare interest; they do not run independent RPC/event lifecycles.
Same-scope users share observation; reconnect restores all scopes still in use, including bound
panels, from complete new snapshots. Old connection callbacks cannot change the new view.
Rendering batches changes to animation frames and preserves stable DOM identities. It need not
render the entire history into DOM at once, but rendering optimization cannot discard state.

Initial delivery is deliberately direct: full state then changes, reconnect then full state again.
No network replay, ack window, generic JSON-patch framework, user quota catalogue or capability
negotiation for arbitrary business limits is added. Retain basic disconnect/error handling and
keep transport IO outside business execution. Future optimization must follow an observed issue.

## Collaboration and recovery

Messages use SessionId plus source Turn/Output/ToolCall and optional reply references. Runtime
activates a cold recipient from committed Input. Only the root/parent/child relationships authorize
tools; copy provenance does not. Real delivery/consumption facts support communication rendering
without a second message log.

`wait_agent` waits on selected children and reserves replies. Confirmed Output consumes them
transactionally; cancellation releases unconfirmed reservations. It does not poll or occupy a
model/tool request while waiting.

Startup locks the data directory, opens the database, marks unfinished Turns Interrupted and
starts with scheduling disabled. Shutdown cancels/joins, drains necessary commits, closes resources
and Store, then releases the lock. Recovery does not replay external effects. A second host fails
rather than taking over read-only.

Initial scope is a local single-user host with multiple clients. Future TUI, boards and scheduled
jobs call the same App/protocol; accounts add real authorization when implemented. Multi-host
coordination and plugin/state-replication frameworks are outside this initial design.
