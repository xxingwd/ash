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
| `ash-collab` | Direct-child relationships and live result delivery |
| `ash-tui` | Inline terminal state, rendering, and direct Session interaction |
| `ash-cli` | Configuration, provider catalog, capabilities, and process assembly |

Repository instruction discovery and filesystem reads stay in `ash-agent`; `ash-core` retains their
shared data types. Protocol JSON stays in `ash-protocol`; terminal state stays in `ash-tui`;
collaboration is installed by an embedding application rather than built into the runtime.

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
  Text | Thought | Continuation(protocol + model + opaque data) | ToolCall(arguments + result)
```

`Conversation` contains only completed facts in the current memory window. Committing a checkpoint
drops every covered `Arc<Turn>` and retains only its summary plus later turns. A running turn is private
`TurnRunner` state and is converted to one immutable `Arc<Turn>` at completion. There is no flat
message model. `TurnStats` is the durable per-turn statistics snapshot: provider
input/output tokens and generation time. Per-turn completed tool-call counts are derived from
structured tool calls in `Turn.steps`. `SessionStats` sums settled turns, usage, and completed tools;
`Conversation` retains an archived aggregate when context compaction releases old turns.

`ModelContext` is the provider-neutral request view. It combines the conversation checkpoint,
uncovered completed turns, and an optional current input/steps overlay. Provider adapters map that
view directly to their wire format. They do not receive local message IDs or a second message DTO.
Current input and committed steps are shared through `Arc`, so cloning a request for retry does not
copy tool outputs or image attachments. The CLI validates YAML model options into `ProviderConfig.model_config`; adapters apply this
explicit configuration rather than reading process-global environment during translation.

`Thought` is display text. `Continuation` retains the original signed thinking or encrypted reasoning
item; only the originating protocol adapter interprets it, and only for the same API model.
Anthropic and Responses replay this payload in its original position rather than fabricating provider
reasoning from `Thought`. Older journals without continuation data still load, but their display-only
thoughts are not sent as signed reasoning. Image contents share immutable `Arc<[u8]>` buffers;
their serialized byte-array representation is unchanged.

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
conversation and installed capabilities remain intact. The TUI calls the Session directly; a small
injected `ModelCatalog` resolves configuration and saves recent selections. Recent selections live in `~/.ash/model.json`, separately
from the explicit YAML default. The selected model is part of the saved session configuration.
Model changes are persisted before updating the running agent. Resume selects that model through
the current provider catalog and refreshes its context budget. Child models remain independent of
interactive root-session switches.

Provider prompt caching is adapter-specific: Responses sends the request's root
session ID as `prompt_cache_key`; Anthropic sends top-level
`cache_control: {"type": "ephemeral"}` and does not consume the session ID.
These request hints do not guarantee a cache hit.

MCP connections discover and validate their tool catalog before publication. Server and remote tool
names are nonempty ASCII letters, digits, underscores or hyphens. Exposed names use
`mcp_<encoded-server>__<encoded-tool>`, escaping every underscore in a component as `_u` so the
separator cannot collide with component contents. Duplicate remote tools and exposed names longer
than 64 bytes reject the connection. Calls retain the original remote name.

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

`PromptContext` loads global `~/.ash/AGENTS.md` followed by the project-root-to-cwd
`AGENTS.md` chain when a session starts or resumes. Typed `RepositoryInstruction` values
retain project file paths, directory scopes, and content. File tools do not discover rules in
deeper directories. Each instruction file is read with a 64 KiB bound; IO failures remain explicit.

The immutable Agent definition owns tool implementations once in its registered catalog and retains
selected tool names. `Agent::tools()` resolves a borrowed iterator from that catalog, so profile changes
and same-name replacements cannot leave selection and execution using different implementations.
A Session owns its current definition snapshot. Skills add registered tools rather than intersecting
profile tools. `ToolOutput` carries typed installed-tool effects; these fields are
not sent as extra provider content. The session actor validates all effects against one candidate definition,
persists the step before publishing the candidate definition in memory, then acknowledges the commit.
After acknowledgement, the runner applies the same effects to its turn-local definition for the next
request. Both definitions use the same registered catalog, and configuration cannot change during a turn.
Same-response tool calls use the previous snapshot. Invalid additions do not partially install;
other sessions remain unchanged. Runtime skill reads do not change models. Startup skills retain
existing explicit model overrides. Child definitions remove collab tools from both
the installed set and the registered catalog; a skill cannot reinstall forbidden creation tools.

`AgentConfig` stores the resolved profile, explicit prompt, model ID, and context budget.
Skills and installed tools are runtime state: neither an activation list nor installation effects are
replayed. Historical skill responses remain conversation content. The model can load skills again
through the current `skill` tool. Explicit startup skills are installed from the current startup
configuration. Environment and repository rules are reloaded during initialization.

The CLI discovers skills once at startup: embedded definitions, `~/.agents/skills`, then
`cwd/.agents/skills`. Skill discovery does not walk ancestors or locate a Git root. Later definitions
override earlier skills with the same name; each location scans only immediate child directories
containing `SKILL.md`. Names and descriptions must be nonblank, and descriptions must not exceed
1024 Unicode characters. Invalid disk skills are warned about and skipped; compatible names remain
usable without enforcing spelling or directory-name equality. The initializer reuses this
catalog for roots, children, resumed and forked sessions. Adding or editing a skill requires restarting
the CLI. The single-file `skill-creator` is embedded with `include_str!`, so it needs no installation,
extraction or dependency. Skill sources distinguish embedded content from filesystem paths; only
file sources expose a base directory and sampled resources. Embedded and file skills share parsing,
catalog disclosure and activation through the ordinary `skill` tool.

### Execution

`Agent` contains the assembled tools and prompt for a running session. `Runtime` owns the model
client, JSONL store, and one initializer supplied by the embedding application. The CLI supplies
base configuration and skill assembly, then obtains its execution runtime from `AgentControl::runtime()`.
`Agent::configure` applies configuration and reloads environment and repository rules, preserving
its synchronous filesystem IO contract. Async creation, resume, child
restoration and fork run initialization on blocking workers. The CLI uses `Runtime::start_async`;
`start` and `start_at` remain synchronous initialization entry points for embedding callers.
Sessions are registered before activation, and the actor runs activation exactly once before starting
its queue. Async root start, resume, fork, and child creation wait for activation and propagate failures;
the synchronous start APIs return a handle whose activation runs in the actor.
That runtime receives both `AgentConfig` and `SessionIdentity` at every initialization boundary:
root identities install collaboration tools, while child identities remove those capabilities from
both the installed set and catalog. New, resumed, and forked sessions use the same policy.
Coordination keeps only the profiles' fixed configurations, rather than copies of assembled Agents.
The capability initializer and installed tools hold weak references to control, preventing ownership cycles.
`Runtime::new`, `with_initializer` and direct `initialize` calls all take configuration and identity.
The CLI retains startup configuration only until creating a Session; later model selection and new
sessions read that Session's configuration, without retaining another assembled Agent or Runtime.

```text
start(config)                       -> new root session
resume(session_id)                   -> load configuration and history, then initialize
start_at(config, identity)           -> caller-owned identity
create_child(config, identity, title) -> persist child Init before publishing coordination
restore_children(identities)         -> prepare every child before starting restored queues
```

`Session` is an actor and the sole writer for its conversation and input queue.
`SessionInput` distinguishes user input, agent messages, and child results. All three use one FIFO.
`submit(input)` returns a `Submission` only after `InputAccepted` is synced. Dropping the submission
does not cancel accepted work. Its ID, cancellation and completion refer to that input.
`Submission::wait()` returns the durable Turn, including `Failed`, `Cancelled` and `Interrupted`
results; transport or persistence failures return an error instead.
The command channel and accepted-input FIFO have no capacity limit. Bounded command-processing
batches preserve scheduling fairness without imposing mailbox backpressure.
The actor writes `TurnStart` before invoking the model or tools. Cancellation settles only the current
turn; queued inputs retain independent cancellation tokens. Close stops scheduling, cancels and
settles the active turn, retains queued inputs, releases the writer, and then acknowledges shutdown.
Failed journal appends, including idle configuration and compaction writes, stop scheduling, release
the writer and close the actor; reopening recovers durable inputs instead of retrying IO in a loop.
Fork, undo, model changes and manual compaction require an empty queue and an idle boundary.

`history()` returns committed conversation, snapshot, and the active input's committed `Arc<Step>`s
at one actor boundary. This lets a subscriber recover durable progress during a running turn.
`snapshot()` is a
synchronous memory read; `events()` is the sole presentation subscription. Runtime's weak session
registry lets collaboration find the live parent without retaining it or restoring it during a query.
The root activation hook restores child relationships before the root queue starts. Batch child
restoration opens and initializes all children before any child queue can execute.

`SessionIdentity` contains `id`, `root_id`, and `parent_id`, and validates those relationships during
construction and deserialization. Collaboration uses instance IDs internally. Model-facing tools resolve stable
agent names within the root session, then apply direct-parent checks.
Agent names are drawn at random from the `fake` English first-name dictionary; an occupied name probes to the
next free entry, and an exhausted dictionary falls back to numeric suffixes. Names are persisted on nodes,
while events, execution state and storage paths retain IDs. Only structured identity metadata
is projected to names; message bodies and history cursor IDs are left intact. Controller methods return
typed results with resolved names. Tools serialize them once at the model boundary; no serialized
result is parsed back into JSON to rename fields.

## Persistence

The CLI stores sessions under `~/.ash/sessions/<SHA-256 of canonical cwd>/`.
`Runtime::new` requires an explicit session directory; the embedding application owns its selection.
The CLI does not read or migrate session files outside its workspace directory.

The only durable records are:

```text
Init { identity, created_at, title, config }
Config { config }
InputAccepted { accepted: { id, input: SessionInput } }
TurnStart { id, input }
TurnStep { step }
TurnEnd { result, stats, summary }
Usage { stats }
Checkpoint { summary, archived_stats }
```

Each record occupies one JSONL line. `Init` never embeds history. A turn is one `TurnStart`, zero or
more ordered `TurnStep` records, then one `TurnEnd`. `Init.config` is a required `AgentConfig`, never
runtime capabilities or the provider client. Its model and context budget are required.
`Init.created_at` is parsed as RFC3339 during deserialization. Model switches append a complete
`Config` at an idle boundary; replay uses the latest configuration even across checkpoints.
Every completed step is flushed and synced before
the runner accepts it into the next model request. Final provider statistics belong to `TurnEnd`.
`TurnEnd.summary`, when present, summarizes all turns before that record; a standalone
`Checkpoint` summarizes every turn before its position.

Replay validates every complete record and collects pending inputs across the whole journal.
Legacy TurnEnd.output and ResultDelivered records are read and ignored; new code writes neither.
Conversation bodies are loaded only from the latest compaction boundary. Input acceptance
may occur inside an active turn.
An open turn is settled once as interrupted, retaining committed steps and actual tool results.
It is never replayed. Later accepted inputs remain queued in their original order. Only an incomplete
final line is truncated. Nested starts, orphan steps or ends, duplicate turn IDs, and checkpoints
inside an open turn are corruption.

The writer lazily creates and exclusively locks `<session-id>.jsonl`. A successful append flushes and
syncs file data; first creation also syncs the session directory. A final line without a newline is
treated as an interrupted append and truncated when the session is reopened. Any malformed complete
record, empty complete line, invalid identity, or misplaced `Init` is corruption.

There is deliberately no format version, alternate legacy parser, or dual write. Record variants and
fields, including nested content and configuration, are strict; unknown fields, unknown variants,
and missing required fields are corruption. `ToolOutput.installed_tools` is omitted from durable
output because it describes an in-memory installation effect. A stored field with that name is rejected.

Root listing reads `Init` metadata without replaying conversation bodies. The title comes from
the first input and is stored in `Init.title`. Naming
makes no model request. The TUI owns terminal titles and their activity spinner. Child sessions
use the same store but cannot be resumed through the root path. Tree listing and deletion use
`root_id` to include durable descendants.
Session filenames use the canonical session ID. Every Init read checks that its identity matches the
filename; listing, replay, and deletion share this check.

## Fork and undo

`Conversation::before(turn_id)` is the only history split operation. It returns the turns before the
selected loaded turn plus that turn's input, and preserves the current checkpoint. Turns covered by
the checkpoint are intentionally unavailable as fork points. It is pure and performs no IO.

The session boundary turns a prefix into a new root and seeds its checkpoint before the copied turn
records. A prefix with neither checkpoint nor turns remains in memory until it receives a turn. The
title comes from the first copied turn, or from the selected input for a checkpoint-only prefix. The
original session is unchanged. Fork uses the current session configuration and the common initializer;
runtime skill/tool additions are not copied into the new session. The source actor captures only an
immutable fork plan at the idle boundary; initialization, journal seeding and activation run outside
its command loop. History, cancellation and close remain responsive. Initialization or activation
failure removes the incomplete fork journal without modifying the source.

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
`compact(cancellation)` accepts an explicit cancellation token. Dropping a compaction request
cancels its model wait, but lets any checkpoint write already in progress settle before the actor
handles the next command. While waiting for the model, the actor continues serving history, cancel,
close, and input acceptance. Accepted inputs queue behind compaction. On exit, the TUI restores
the terminal, drops ordinary operation futures, and closes the current Session and collaboration
control. It lets pending session changes finish initialization and closes their resulting session
trees before returning; an unadopted restored session cannot outlive the UI's cleanup.

Compaction is one independent model call with a fixed system prompt, no tools, and no business-level
`max_tokens`. It receives only the previous summary and newly uncovered turns. Tool text is bounded
while serializing this prompt and attachments are omitted. Prompt construction does not mutate the
conversation; covered turns are released only after the checkpoint commits. Compaction outcomes
retain reported usage independently of summary success; automatic compaction adds it to the turn
and manual compaction persists it even on rejection or cancellation. Only non-empty text ending
in `EndTurn` succeeds. Tool calls, other stops, truncation, cancellation, transport failure, and an
over-window input fail without writing a checkpoint.

## Stream integrity, stats, and cancellation

The collector completes as soon as it receives a semantic stop; it does not wait for transport EOF.
Provider EOF without a semantic stop is truncated. Truncated and retryable transport failures retry
with cancellation-aware exponential backoff before any tool side effect. Each request's reported
usage is added directly to the current `TurnStats`, including discarded retry attempts; missing usage
is zero. There is no separate session-wide usage ledger.
Before retry backoff, `Retrying` invalidates the uncommitted response preview without changing
committed steps or accumulated usage. Non-interactive output writes committed steps, not text
deltas; completion fills in any steps missed by the event receiver without printing them twice.

After each physical model response that reports non-zero usage, the runner adds that usage to
earlier calls in the same turn and emits one `Activity` snapshot: accumulated `TurnStats` plus the
count of tool calls completed so far, both derived in the runner. A completed tool batch likewise
emits one snapshot with its updated count. Responses without usage stay silent. The Session actor
updates its immutable snapshot before broadcasting each event; displays read the snapshot and never
infer statistics from tool lifecycle events. The
request preflight estimates the final outbound context after any compaction and emits a `Context`
event only when that `(tokens, limit)` snapshot changes. `ModelClient::prepare` returns a prepared
request with an optional estimate and a repeatable stream factory. HTTP adapters serialize the wire
body once, estimate those bytes and reuse them when starting or retrying a stream. Protocol JSON
stays in the adapter. Catalogs route preparation and borrowed `ModelRequestRef` estimates using the
same API model identity, without cloning request content to change that identity. Custom clients may
keep the default preparation and provider-neutral fallback. If the final estimate exceeds the limit,
the turn fails with a configuration error before another business model call, preserving committed
tool results.
Transient events are not persisted.
`StepCommitted` is published only after its `TurnStep` is synced; the final `Turn` remains canonical
and its tool-call count derives from `Turn.steps`.

Every accepted cancellation is committed as `TurnResult::Cancelled`, even without tool calls.
A crash leaves an interrupted terminal record on reopen. Recovery retains committed steps and
does not invent unfinished text or tool results, or replay external side effects.

## Tool execution

Generated tool schemas inline non-recursive nested types and omit `$schema` and `title`
annotations from schema nodes. Recursive types retain the references and definitions they
need. Parameter names, descriptions, constraints, defaults, and examples are preserved.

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

`read` and `edit` accept regular files (including symlinks to them), rejecting directories,
devices and FIFOs before reading. Their shared opener validates both the path and opened handle,
and uses nonblocking open on Unix so a raced FIFO cannot trap a blocking worker or the edit/write
mutex. `read` reports `read path is not a regular file` for these paths. `edit` and `write` resolve
existing symlink targets for replacement while reporting the requested path.
`bash` directs stdout and stderr to the same temporary file, preserving the order
of writes received there without inserting separators or newlines. Program buffering
can still affect that order.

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

`AgentControl` installs five root tools: `agent`, `message`, `agent_status`, `remove`, and `wait`.
Children have no collaboration tools in their installed set or registered catalog. Fixed child
configuration lives in its Session Init. Coordination saves only identity, name and profile; it has
no execution line, replacement queue, unread flag, receipt, or copy of child statistics.

Creation persists the child's Init, atomically publishes its relationship, and then accepts the
optional prompt into the child Session. Unpublished creation is rolled back. Uncertain directory
durability retains the child without starting the prompt and pauses new business commands until
restore confirms the saved state. Relationship mutations publish a candidate tree before adopting it.
If an unpublished removal cannot reopen its child, the original node stays visible and coordination
becomes unavailable; explicit restoration reloads the persisted tree and child sessions.
Message submits directly to the same child FIFO and does not
interrupt existing work. List reads Session state. Remove requires an idle child with no queued inputs
or an active completion handler, closes its writer, publishes removal and deletes its personal journal.

Each root has an async mutex for relationship mutations and a short synchronous display directory.
The global index never holds a lock across IO or await. Queries reuse immutable child metadata and
read current Session snapshots; they never load files, restore actors, or wait for the business mutex.
Accepted relationship operations finish in owned tasks if their caller drops the future.
Child restoration prepares the complete batch before starting queues, so a missing child cannot
cause other restored queues to execute during a failed restore.

Each live child turn produces one `SessionOutput`: the original TurnId, last nonempty Text,
terminal status, and existing diagnostic. `Runtime::with_completion` supplies a completion handler
invoked after TurnEnd is persisted and before Finished/Idle. Collaboration submits this one report
to the parent and waits only for durable acceptance, preserving per-child order without a separate
result queue or routing task. The handler must not await commands to its own Session actor.
Presentation events carry no delivery obligations.

```text
child TurnEnd fsync -> completion handler -> parent InputAccepted fsync -> child Finished/Idle
```

Delivery is best-effort across restarts: there is no DeliveryId, acknowledgement, acceptance prefix,
journal reader, retry or replay of completed reports. Child execution history and accepted parent
inputs remain durable personal history; they do not form a cross-session delivery transaction.
A crash or closure between the two appends can lose a report. Repeated submissions are independent
inputs. Restoring an interrupted turn settles its history without sending a synthetic report;
restored queued inputs execute normally and produce new live reports. Reports to an absent or closed
parent are dropped without marking collaboration unavailable. Other delivery errors, including
persistence failures, remain visible in the collaboration directory and are returned by queries and
drain, without turning a successful child execution into a failed turn. Error publication does not
acquire the relationship mutex.

`wait {}` is a root-only control tool. Its successful ToolOutput carries an ephemeral typed
`TurnControl::Yield`; after the entire tool batch is committed, the engine persists
`TurnResult::Yielded` and makes no further model request for that turn. Cancellation and persistence
failure retain their own outcomes. The tool waits for accepted inbox input through the existing
Session business notification, registering before checking the snapshot. It never consumes input.
While waiting, the turn remains Running and the actor continues accepting commands. Queued input
completes the tool immediately; otherwise it waits until input, cancellation or closure. The normal
actor FIFO then starts the next input as a separate turn. Yielded is a turn outcome, not a new
Session phase, not a claim of task completion, and not a provider StopReason. Children do not install
wait. Prompts direct the root to yield when dependent reports are missing, instead of sleeping or
publishing a premature final summary; optional wait cannot enforce semantic completeness.

Root shutdown cancels completion submissions and closes children, retaining accepted inputs and
child history. The caller closes the parent first. Dropping control also closes child actors.
Fork/undo copies personal history without queues or collaboration state. Filesystem side effects
and cross-session report delivery are not guaranteed exactly once.

Noninteractive CLI drains executing and queued inputs, including child completion submissions.
It holds the relationship boundary, observes every actor's business changes, and compares held
immutable snapshots before declaring quiescence. Completion handlers finish before a child becomes
idle, so there is no separate delivery counter or version. Callers must stop submitting external
input. Delivery errors and closed actors return errors rather than waiting indefinitely.
Removal closes a child at an atomic actor idle boundary; it does not wait for parent model processing.
An active wait remains running work even with no children. Prompts require dispatching work before
calling wait on its own. Wait uses ordinary tool rendering and the ordinary turn footer.
CLI prints every root turn independently; interactive mode keeps observing later turns.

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

Every child Session has its own row labelled with its profile and stable name. Rows read the
collaboration directory and the child's Session snapshot; child events are not forwarded.
Business routing is independent of these display events. A started event includes the typed input,
so automatically resumed turns can display their input without a CLI-maintained submission handle.

The TUI owns interaction and transcript state in `AppState`. Current preview turn tracking and the
committed-step count live together in `TranscriptTurn`; activity, context and title come from Session snapshots. Live blocks own
their streaming state; preview lookup needs no separate block IDs or allocation counter.
A small TUI session host owns the current Session, pending selections and retired session trees.
It prepares the next session's history, subscription and model metadata, then the UI adopts them
together before retiring the previous tree. Preparation failure leaves the current session intact;
the host closes the unadopted candidate. Retirement failure warns without rolling back the adopted
session, and the host retains the failed tree for another cleanup attempt at exit. Terminal entry,
history loading, first rendering and the event loop all share the host's unconditional shutdown path.
Render state contains presentation data, not live Session handles.
Session events carry their owning session ID so queued events from a previous source are ignored. Events produce a small
`RenderPlan` describing terminal IO. `TerminalUi` owns only the terminal surface. Rendering borrows
state and never stores a second conversation, operation, menu, stats, or transcript copy. Each
`StepCommitted` replaces the current preview with blocks borrowing the canonical `Arc<Step>` and moves them into native
scrollback. On finish, only missed steps and the footer are appended. Resume and checkpoint rebuilds
project the current `Conversation` into the existing history block model. Resize resets scrollback and
replays those same in-memory blocks at the new dimensions; it has no separate persistence or session
loading path.

Submission acknowledgements are pending UI state, polled by the main loop before live events.
The UI continues draining events while waiting for acceptance, so a full event channel cannot
deadlock submission. The TUI polls direct Session operation futures alongside keyboard and Session
events; the CLI has no UI command channel, event forwarding, or interactive controller. Cancellation
targets the executing turn through the Session command queue. A lagged event receiver resubscribes,
reads committed history, active committed steps, and execution state at one actor boundary, and corrects the preview without clearing
the composer's draft; delayed events and submission acknowledgements for already settled turns cannot duplicate it.
Context tokens and their limit are stored as one optional value in the Session snapshot.
The TUI queries display state every 350ms while the main operation, queued work or any child execution
is active, including the child completion submission before it becomes idle. Activity and Context events
refresh the view without forcing a redraw. Text and Thought fragments reuse the latest view; other
session events refresh it before updating the display. Title animation runs every 100ms while the displayed main operation is active.
The same loop waits for the earliest title or display deadline, coalesces due work, and skips missed
frames. A title-only deadline does not redraw the transcript. Neither deadline remains armed while
its work is idle. Partial deltas update the preview without terminal IO; newline, tool, step and
completion boundaries render immediately. Rendering cadence belongs only to the TUI.

`Conversation::push` adds only the newly settled turn to its cached `SessionStats`; reading totals is
constant-time. Compaction copies that aggregate to the archived prefix without changing the total.
Fork constructs the selected prefix through the same push boundary, so saturated counters never need
subtraction. Replay initializes both totals together; there is no setter that can invalidate them.
Each Session exposes one immutable `Arc<SessionSnapshot>` containing identity, first-input title,
settled totals, latest loaded settled turn ID, current typed input, queued-input count,
queued-report counts by agent name, last result status, phase and context usage.
Running and Cancelling phases contain the current turn ID and complete activity. The actor is the
only writer; readers clone the Arc under a short synchronous lock without awaiting IO. Committing a
turn publishes settled totals and clears current activity together, so displayed totals cannot count
the same turn twice. Manual compaction exposes its phase and adds its usage even if its summary is rejected.
Close settles active work before publishing Closed; pending queue counts remain readable after shutdown.
Only the actor owns the event producer. Session handles retain a read-only receiver used by `events()`
to create independent receivers starting at the current boundary, without replaying old fragments.
Actor termination releases the writer and publishes Closed before closing the event stream, even
when Session handles remain alive. Buffered events can drain; subscriptions after closure end immediately.
The initial JSONL validation scan also accumulates completed turn statistics and retains the total
before the selected replay boundary. Restoration still loads only the latest checkpoint and its tail;
interrupted turns contribute only committed facts and explicitly reported terminal statistics. Standalone checkpoints require an archived aggregate. Fork seeds
include that aggregate alongside the summary, so copied histories retain usage even without the covered
turn bodies. Automatic summaries in `TurnEnd` use the total preceding that turn as their archived prefix.

Each root owns a small in-memory directory of accepted node metadata and child Session handles.
There is one global root index; business transitions publish into their own root's directory under
a short synchronous lock, separately from its async business mutex. ChildInfo is immutable shared
metadata; view queries reuse it and read each child's current Session snapshot. TUI formats profile,
name and result labels from these facts. `AgentControl::view` never loads coordination
files, restores actors or waits for the business lock. An unloaded directory differs from a loaded empty
one, and unavailable lifecycle or missing child sessions remain explicit. Execution, queue and result state all come from the child Session.
There is no collaboration display broadcast or child-event forwarding task.
`AgentControl::child_session(parent, child)` retrieves the already loaded direct child from that
directory, checking its relationship to the caller. It reports unloaded, unrelated or unavailable
children instead of restoring them. Observers can read its snapshot and events without adopting a
new execution session or closing the root. Shared display types live in `ash-core`; the TUI uses
the agent runtime and collaboration control directly. Consumers use `view()` and the individual
Session's `events()`.

TUI activity and command availability derive from SessionPhase. Its independent mutable state is
the transcript event cursor, committed step count, pending command/submission and a TurnId whose
preview the user requested to suppress. A snapshot can advance before buffered body events arrive;
those events still follow the transcript cursor. There is no second Running/Cancelling state machine.

Markdown renders directly to ratatui `Line`/`Span`, sharing grapheme wrapping with tool output.
Prose uses word boundaries; code preserves whitespace. Callers retain their existing narrow-prefix
rules. Output widths and truncation use grapheme clusters and ratatui cell widths. Terminal write
failures propagate out of the UI; no partial-insertion retry state is maintained.
Composer movement and deletion also operate on whole grapheme clusters. Edit previews use a line
diff so unchanged context is not labelled as removed and added; write previews show the supplied
content without claiming it is an addition to an existing file.

Streaming Markdown retains its incremental cache and partial buffer updates. Assistant and reasoning
share the cache-update path, and one iterator combines stable rows, the block separator and the tail.
Cache updates also return the first invalidated row, so late reference definitions redraw previously
cached link text before completion. Full reparsing on every update was rejected after a release-mode rendering benchmark showed a large
regression for long responses. Tables, refresh pacing and native scrollback behavior are unchanged.

Session titles come directly from the first input, normalized to one line and bounded to 160
characters. They are stored only in `Init.title`. Naming makes no model requests. Terminal loading
reflects session activity only.

Built-in edit/write operations share one process-wide asynchronous mutex. The blocking operation owns
its guard until completion even if the caller drops its future. This serializes read-modify-replace
without path lock registries; external processes and shell writes remain outside this guarantee.
Existing symlink targets are resolved before reading and replacing; links are retained and dangling
links are rejected explicitly. Tool cancellation and deadlines also apply while waiting for the mutex.

Child-result transcript blocks preserve typed provenance and status. They default to a title, with
a failed-result preview, and share the global Ctrl-O expansion and render cache. Live, restored and
active-turn recovery all project SessionInput through the same function. agent_status (and legacy
list history) uses a structured summary with a visible fallback for malformed output. Parent report
counts come from its actual FIFO; child idle does not imply the parent has processed its reports.
