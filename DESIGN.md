# Ash architecture

The Message/Part cutover is the production architecture. [PROTOCOL.md](PROTOCOL.md) is the
wire contract. This is a breaking schema/API replacement; [MIGRATING.md](MIGRATING.md)
describes the data boundary.

One host owns a data directory. SQLite owns durable facts, one private Runtime orders mutations
and scheduling, and App exposes operations. Sessions have no resident actors. An Agent and its
model context exist only while an assistant or compaction Message executes.

## Boundaries

| Crate | Responsibility |
| --- | --- |
| ash-core | Message, Part, Branch, typed IDs, model/tool contracts and errors |
| ash-protocol | Provider request translation and streaming parsers |
| ash-tools | Cancellable filesystem, shell, search and web tools |
| ash-agent | Agent configuration, prompts, skills, MCP and execution loop |
| ash-app | Public App API, private Runtime, concrete SQLite Store and collaboration |
| ash-web | Public JSON-RPC DTOs, subscriptions, resources, PTY and Web assets |
| ash-cli | Process entry, Web host, confirmed CLI output, drain and Ctrl-C |

App and RPC do not maintain another lifecycle. Runtime owns active tasks, cancellation,
reservations, dispatch eligibility, stop barriers and observers. Database IO runs on one blocking
worker; models and tools run outside dispatch. There is no generic repository, event bus,
operation registry, per-session actor or second message log.

## Messages and branches

A Session owns project/configuration, parent/root Agent relationships, selected Branch and revision.
A Branch is a cursor into a shared parent tree, plus the scope of its pending queue. A Message has
stable identity and ordered Parts. Its internal MessageState has User (queue order and Delivery),
Assistant (Execution), or Compaction (Execution) variants; role and kind are derived. Public DTOs
keep their flat role, kind, queue_order, queue and execution fields. Part array order is the
only public content order. No Turn, Entry, response group, history sequence or per-Part status is
exposed. Private SQL depth and Part position support indexed queries and array reconstruction.

User input is a Message before execution. Delivery is Queued, Claimed by an assistant Message,
Consumed by a confirmed tool Part, or Withdrawn. Its FIFO queue_order is immutable in every state.
Queued/consumed/withdrawn messages have no parent; claiming attaches a user Message to the selected
head and creates its assistant child in one transaction. A session has at most one running Message.
Assistant and manual compaction messages have Running/Finished execution with usage and a terminal
result. These are facts; transient preparation and model calls do not add message phases.

Parts contain Text, Image, Reasoning, Tool, Summary, host-generated Context, or an internal
ContextBaseline. The initial baseline records effective context and is hidden from public DTOs;
later Context updates append chronologically without rewriting the existing prefix. Baselines render
as `<context kind="...">` and updates as `<context_update kind="...">` in model input. Tool progress distinguishes incomplete JSON,
parsed running input and a finished result. Tool call IDs belong to provider exchanges; PartId is
the durable application identity. Tool results preserve images and structured received inputs.
Summary progress is Running, Finished, Failed or Cancelled. Manual and automatic triggers use the
same engine operation and stable PartId from live preview to durable result. Running summaries are
temporary; terminal summaries are confirmed. Only Finished summaries replace model context and
invalidate covered provider continuations; only that variant carries text, covered_through and elapsed time.
Summary never stores context. Successful compaction atomically confirms the Summary and a baseline
of the full latest effective context, including retained tail updates. Previous-window updates are
removed from model projection, not persisted history. Summary coverage references an ancestor Message, not insertion
time or a numeric public sequence. Failed and cancelled summaries preserve the original context.

SQLite stores projects, preferences, sessions, branches, messages, message_parts and part_images. Agent request/creation tables hold only routing and idempotency metadata; content remains in Messages.
All typed images, including tool attachments and received Agent inputs, use BLOBs. Headers and
indexed parent traversal are loaded before a batch of selected Parts and a batch of their images;
other branches' payloads are not read. Summary coverage stops model-context traversal before covered
images. Foreign keys, immutable-content triggers, CHECKs and uniqueness constraints protect the
model. WAL, FULL synchronization and a canonical-directory OS lock protect local durability.

## Execution preparation

App owns the Instructions, Skills and Mcp resources; collaboration reads Runtime facts. A small
Extension contract returns typed Context observations and optional replacement tool candidates.
Runner observes at Start, before model requests for invalidated sources/current Agent summaries,
and before tool batches for the fixed global/cwd instruction sources. It validates ownership, duplicate names,
Profile and skill capabilities, folds/diffs against confirmed Context, commits through the existing
Committer, then replaces the validated execution state. No polling, plugin loader or general lifecycle registry
is needed. A handle refresh without a content diff still replaces executors; model-visible tool
changes invalidate private continuations.

Source names distinguish Instructions (AGENTS.md) from Collaboration (Agent tools and summaries).
Instructions owns its file reads and preparation, reusing the shared InstructionFile value.
App explicitly assembles the complete source list; setting PromptContext only sets the environment.
Skill::prepare builds catalogs, selected body and loader together without installing capabilities.
Candidate tool selection replaces source catalogs, validates names and Profile, then enables Skill
capabilities. Agent holds only its fixed configuration, base catalog, environment and source list.
Runner owns Capabilities (source tools, enabled executors and loaded skills) and ModelContext, source
revisions and the compaction plan in one execution State. A candidate State remains separate until
confirmation succeeds; no fallible local state transition happens after the durable commit.
Skill loaders return ToolEffect::SkillLoaded with explicit skill and tool names. Runner applies these
typed effects to the candidate before confirmation, without interpreting tool names or raw arguments.
Effects are runtime-only: serialization omits them and historical tool results never reactivate them.
Runner caps the combined effective Skill/MCP/Agent catalog text at 64 KiB after rendering, including
retained categories. Oversized catalogs fail before context commit or tool application; entries and
tool schemas are never silently discarded. This is separate from history/request token budgeting.

Context is a Part on the current execution, never a separate queued Message. Its five categories
replace complete values; omission preserves state and an explicit empty value revokes it. Providers
share one model-text projection and preserve Item order. Dynamic rules/catalogs move out of system
prompts. Instructions use only the global configuration and current working directory; tool targets
never change that scope or trigger another rule read.
Prompt metadata shares XML escaping across Context, environment and Skill results; Markdown bodies
remain verbatim. These tags are presentation, while Rust enums and host Parts carry identity.

Finished summaries preserve effective Context independently of generated prose. Replay restores
covered categories unless retained Items update them, including explicit revocation. Fork follows
only its prefix; Copy remaps structured internal identities without cloning resources or control.
Skills and MCP invalidate independently; MCP connections are shared by working directory/config.
See [context-updates.md](docs/context-updates.md) and [COLLABORATION.md](COLLABORATION.md).

## Execution and queue

send(branch_id, message_id, input) returns after durable enqueue. Same ID and immutable request
confirms the original fact, even after branch selection, archival or stopping; changed content
conflicts. Only a new genuine submission enables dispatch. Browser identity and exact input are
saved before transport; unknown results reuse that identity. Reconnection never resends work.

The selected branch's FIFO head is claimed atomically. A reserved head blocks later inputs rather
than allowing them to overtake it. Agent inputs and human inputs share the same queue. Single-message
cancel releases reservations and continues eligible queued work; Failed/Interrupted pause it.
Runtime keeps scheduling eligibility, round-robin order and wakeups together in Scheduler.
Root stop disables scheduling, cancels and joins its scope, preserving queued inputs. Pending branch
operations settle before the stop barrier is released, so regenerated input also remains paused. Resume or a
new genuine input enables work. No read, subscription, reconnect or unarchive activates execution.
Startup marks running Messages Interrupted and starts all queues disabled; it never replays tools.

The engine owns a non-Clone Committer. Confirmed Parts, consumed Agent inputs and cumulative usage
commit in one transaction before the next model request. Projection append, capability validation,
effective catalog budgets, output/context size checks and continuation filtering run on a candidate
before this commit. A rejected commit leaves the previous execution State intact. Compaction follows
the same order, validating the replacement projection before atomically confirming the Finished Summary
and its baseline. A runtime temporary tail overlays durable
Parts for display. Streaming, retries and terminal completion emit complete Message upserts. An
upsert replaces the whole Parts array, so removed temporary text disappears; it is not append-only.
Confirmed tool effects remain after cancellation, while unfinished attempts are discarded. CLI
reads durable Parts and prints each PartId once. Event arrival drives dispatch; preview batching
timers never scan business state.

ModelContext is an execution-local projection of user inputs and ordered Items, with no persisted
execution boundaries. Providers emit each tool call and result before the next Item; tool execution
can still run in parallel. Private provider continuation data lives on its owning Part with route,
protocol, model identity and a hash of the effective tool definitions. Preparation retains only compatible
continuations, including across execution recreation and restart. It never enters public DTOs. Summary prefix changes invalidate old
continuations; switching models invalidates existing branch prefixes even after switching back.
A fork drops inherited private continuations in projection without mutating shared history. New
responses on that branch may retain valid continuations. Copy strips private continuations.
An assistant execution may carry a net file-change summary outside its model context. Its patches
live in message_file_changes and are fetched separately. The execution task records a private Git
baseline, or copies explicit write/edit targets when Git is unavailable. Tool wrappers preserve the
catalog, including Profile-restricted capabilities enabled later by a Skill; Extension refreshes do
not bypass recording. Runtime performs no filesystem scans. Finalization, changes and Agent result
delivery commit in one SQLite transaction. Copy remaps the records to its new Message identities;
Fork shares the original facts. Recovery never invents missing diffs.


## Fork, regenerate, edit and copy

Fork creates a new Branch in the same Session after an ancestor whole Message (or at the empty
root). It stores no copied history. The original suffix, IDs, statistics and queued inputs remain
on their original branch. New branch queues start empty. Selection and Fork pause dispatch; they
cancel and join current execution before switching the cursor. Revision and target checks happen
before cancellation. Other clients observing the session receive an authoritative path Snapshot.

Regenerate forks before the assistant's triggering user Message and enqueues a fresh input in that
new branch. Editing a sent user Message forks before it and returns its exact Input, including
images, as a local draft. Withdrawing pending user input does not require a fork. Fork and selection
do not roll back file effects, commands or messages already delivered to other Agents.

Copy creates an independent root Session and copies all persisted branches/messages/parts, including
queued, consumed, withdrawn and summarized data. It requires an idle source, starts unarchived and
disabled, and does not clone live Agent children. Internal Message/Part/Branch references, summary
coverage and structured received-input references are remapped; arbitrary tool JSON/prose strings
are not. External references remain historical provenance and do not authorize tools. The complete
copy is one transaction. Store accepts each complete Message in parent-depth order, writes its
content while the database row is writable, then restores Delivery or seals Execution. These
storage phases do not change the supplied Message or require temporary domain copies.
An origin SessionId makes destination identity retries idempotent after
the source changes. Fork/regenerate/edit similarly retain their immutable request fingerprint on
the destination Branch; replay never reselects or enqueues again.

Session usage counts each actual assistant execution once across all branches. Shared prefixes do
not duplicate usage. Branch history and context follow the selected parent path. There is no part
fork, token-offset fork or partial-message usage reconstruction.

## Observation and clients

The Web client keeps one canonical fact projection. Each project has one local new-session view,
with no SessionId until creation succeeds. The first send saves the complete creation request;
uncertain retries reuse it. Creation transfers the same view and input to the server SessionId.
Existing sessions get an in-memory view only on first visit. Each view
owns input, pending operations and a workspace. Reading position, follow and expansion belong to
the pane instance, so the same session can be open twice without sharing scroll state. Selection
is synchronous; a scoped subscription supplies fresh facts independently. Cached content stays
visible during resubscription, but commands require a live scope. Model catalogs are independent
of navigation.

Workspace panels receive explicit targets and keep passive state with their owning view. Components
and resource requests load on first display; leaving the view releases mounted effects and scopes.
A bound panel can observe another session without changing its owner. Shared scope reference counts,
reconnect and obsolete callback rejection belong to the subscription manager. New view/panel state
has no persistence layer; existing command identities and draft storage retain their contracts.

Projects/project/session scopes return complete public snapshots followed by changes. A session
snapshot contains the selected path, selected pending queue, all branch cursors, related Agent
summaries and actual communications. Other branches' payloads are loaded when selected. No content
fetch, cursor history API, polling or separate collaboration log is required to render it. Session
views include the current Part from the live execution or the selected head, excluding Context preparation Parts. It is not stored
separately or summarized. Cards reuse the conversation Step renderer. Project subscribers receive
this Part with session changes. Overviews publish at step identity changes, tool or summary phase
changes, content commits and execution lifecycle or other session data changes. Text, tool argument,
reasoning duration and usage deltas within a step do not publish overviews. There is no overview
refresh timer or separate Step subscription. The engine publishes new Parts immediately, while
throttling content deltas within a Part. Active executions own confirmed messages and temporary
Parts, with no cached Session view. Step transitions are detected by borrowing the previous and next
Parts before mutation; only a transition rebuilds and publishes the ordinary Session view from the
same source as snapshots and lifecycle events. Complete Message upserts retain their 50 ms cadence
and go only to session scopes. Queue changes update session data, not execution status.

Snapshot capture and registration share Runtime's mutation boundary. Matching registrations are
fixed at publication; a connection writer preserves response/event order. Branch changes send a
replacement Snapshot to existing session subscribers. Clients maintain one canonical Message map
and derive visible history from the selected parent path; UI state is draft, focus, selection,
scrolling and observation ownership. A Message upsert replaces content while unchanged Part IDs
retain DOM nodes. Reconnect restores scopes still in use, including pinned Agent panels, from new
snapshots. Old connection callbacks cannot mutate current state. Rendering windows limit DOM, not
stored facts. No replay, ack window, generic JSON patch or capability negotiation is introduced.

Archive affects navigation only. Permanent deletion cancels/joins the selected Agent scope and
atomically deletes its sessions, branches and messages. Other sessions keep independent copies
and delivered messages, whose provenance may refer to deleted records. Shutdown cancels/joins,
drains necessary commits, closes resources and Store, then releases the directory lock.

Agent display status is a coarse hint derived by the shared Web agent-status module from Session
facts. Sidebar, Agent summaries and board filters use the same idle/running/waiting judgment.
The latest Part supplies a useful hint; parallel tools do not require an exact aggregate state.
