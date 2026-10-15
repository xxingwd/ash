# Ash Design

Ash is an embeddable agent runtime. The shared App assembles execution resources; CLI, TUI and Web select entry points and presentation. Workspace crates own
reusable execution semantics. The design keeps one owner for each piece of mutable state and keeps
provider, persistence, and presentation details at their boundaries.

## Crate boundaries

| Crate | Responsibility |
| --- | --- |
| `ash-core` | Provider-neutral conversation data, model streams, events, tools, errors, and IDs |
| `ash-protocol` | Translation between provider wire formats and `ash-core::ModelContext` |
| `ash-tools` | Filesystem, search, shell, editing, and web tools |
| `ash-agent` | Agent definition, turn execution, sessions, compaction, and JSONL persistence |
| `ash-collab` | Direct-child relationships, bidirectional messages, and targeted waiting |
| `ash-app` | Configuration, model catalog, projects, execution assembly, and root-session lifetimes |
| `ash-tui` | Inline terminal state, rendering, and direct Session interaction |
| `ash-web` | Local HTTP commands, SSE history/events, state projections, and embedded frontend assets |
| `ash-cli` | Arguments, logging, input history, and process entry points |

Repository instruction discovery and filesystem reads stay in `ash-agent`; `ash-core` retains their
shared data types. Protocol JSON stays in `ash-protocol`; terminal state stays in `ash-tui`;
collaboration is installed by an embedding application rather than built into the runtime.

The Web transport shares `App` root lifetimes with the CLI and TUI. `Session::observe` captures the
history baseline and event subscription at one actor boundary. Reconnect replaces the browser's
projection; event lag requests a new baseline instead of replaying incomplete deltas. Browser
disconnect does not cancel accepted input. Root events stream directly; child state currently comes
from periodic `App::view` projections. Transport DTOs and browser state remain in `ash-web` and `web/`.
The browser uses SolidJS/TypeScript and Vite; `ash-web` builds and embeds the complete static
output, including fonts and lazy syntax-highlighting chunks. Runtime resources are same-origin
and need neither Node nor a filesystem asset directory. Typed replay remains independent of
component rendering; HTTP/SSE and focus/scroll effects stay at the browser boundary.
Workspace previews are independent of session actors: `ash-web::workspace` serves bounded,
cancellable file/tree reads and read-only Git status/diffs for registered projects, reusing
`ash-tools` regular-file checks. Browser layout, preview targets and resource views have separate
owners and communicate through typed targets and plain project paths. Preview targets are retained
as individually closable tabs; terminal tab state belongs to a separate bottom dock beneath the
conversation, with no dependency on the inspector or session actors. `ash-web::terminal` owns
connection-scoped PTYs over same-origin WebSockets; xterm.js/addons are local embedded chunks.
Hiding a pane preserves its socket; disconnect or project switching ends and reaps that shell.
PTY EOF sends an explicit `exit` control message before closing the socket, so shell exit removes
its tab while transport failures remain retryable. Terminal lifetimes do not change persistent App
session lifetimes.
Web new-conversation navigation opens a per-project browser draft without allocating a Session.
The first nonempty send creates the actor, transfers the draft to that Session, then submits input.
Browser navigation detaches its subscription without closing the actor. Close is a runtime lifecycle
operation, not a Web navigation control; manual compaction belongs to the session context menu.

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
`TurnRunner` state and is converted to one immutable `Arc<Turn>` at completion. Initial messages and received tool messages retain their typed provenance at their history position. `TurnStats` is the durable per-turn statistics snapshot: provider
input/output tokens and generation time. Per-turn completed tool-call counts are derived from
structured tool calls in `Turn.steps`. `SessionStats` sums settled turns, usage, and completed tools;
`Conversation` retains an archived aggregate when context compaction releases old turns.

`ModelContext` is the provider-neutral request view. It combines the conversation checkpoint,
uncovered completed turns, and an optional current input/steps overlay. Provider adapters map that
view directly to their wire format. They do not receive local message IDs or a second message DTO.
Current input and committed steps are shared through `Arc`, so cloning a request for retry does not
copy tool outputs or image attachments. The App validates YAML model options into `ProviderConfig.model_config`; adapters apply this
explicit configuration rather than reading process-global environment during translation.

`Thought` is display text. `Continuation` retains the original signed thinking or encrypted reasoning
item; only the originating protocol adapter interprets it, and only for the same API model.
Anthropic and Responses replay this payload in its original position rather than fabricating provider
reasoning from `Thought`. Older journals without continuation data still load, but their display-only
thoughts are not sent as signed reasoning. Image contents share immutable `Arc<[u8]>` buffers;
their serialized byte-array representation is unchanged.

OpenAI refusal text is projected to ordinary assistant text for display and persistence. Responses
streams refusal deltas and uses the completed refusal only when that content part has no deltas;
refusals complete normally and do not trigger transport retries.

## Model configuration

The App loads only `model.yaml` in the shared Ash data directory (`~/.ash/model.yaml`).
Read, parse or validation errors fail startup. The configuration file is not rewritten.
The catalog is loaded once per process; file edits take effect after restart. Empty providers
are ignored, but the complete catalog must contain at least one model.
Providers share endpoint and credentials; each model declares its own
protocol, so one provider can expose multiple wire APIs. Typed provider/model entries resolve to a model catalog implementing
`ModelClient`. Requests carry the configured `provider/model` identity until the App router selects
an adapter and substitutes the model map key as the API model ID. The optional model `name` is
display-only; there is no separate API ID override. Adapters keep native protocol options and never read
process environment. Environment assembly does not prepare connections; the session initializer
prepares the model from the resolved session configuration, so resume requires only the saved model's
credentials. Environment assembly and every root/child initializer share model reconciliation:
removed session, source or startup-skill identities use the first configured identity and its
context budget. Resume, child restoration, fork and undo preserve their histories; existing model
identities also receive their current context budget. New roots reconcile their saved preference
before resolving connections and remember the actual initialized model.
Model selection uses `-m/--model`, then the valid saved model, and finally the first
configured identity in sorted provider/model order. Recent history only affects picker presentation.
The YAML catalog rejects the top-level `model` field; selection belongs to application state.
Connection settings come only from YAML; environment variables supply credentials only through explicit
references. An unknown explicit model is a configuration error; a removed saved model falls back to the first identity.

`Session::set_model` changes the model and context budget atomically at an idle actor boundary;
conversation and installed capabilities remain intact. `ModelCatalog` only lists and resolves models;
`App::select_model` owns switching and preference persistence. Typed application preferences live in
`~/.ash/state.json`, separately from the explicit YAML configuration. `model` is the selected default;
`recent_models` is a bounded, ordered history for the picker. App and its catalog share immutable
`Arc<AppState>` snapshots from one state store.
Both terminal and Web entry points use these preferences. New root creation and model switches run
as serialized, owned application operations, so disconnected callers do not abandon accepted changes,
and new roots read the selection at execution time. Existing sessions retain their own configurations;
child profile defaults use the initial application model independently of root switches.
App retains its operation lock through state publication and saving; the state store needs no second
write queue. Its blocking worker owns disk and memory publication. State and project registry saves
share the atomic file replacement helper, while each caller controls its memory publication and
directory synchronization. Failed preference saves retain the live selection and report a warning.
If state.json is absent, preferences start empty. App does not read ash.yaml or model.json.
Recent history does not select a default model. Saves write only state.json.
Corrupt or unreadable state fails startup without falling back or
overwriting it. Embedded runtimes retain in-memory preferences without writing application state.
The selected model is also part of the saved session configuration.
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
Module installers own their text; App chooses definitions and installers. The composer has no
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
existing explicit model overrides. Child definitions keep only the `message` collaboration tool; creation, removal, status and wait tools
are removed from both the installed set and registered catalog, so skills cannot reinstall them.

`AgentConfig` stores the resolved profile, explicit prompt, model ID, and context budget.
Skills and installed tools are runtime state: neither an activation list nor installation effects are
replayed. Historical skill responses remain conversation content. The model can load skills again
through the current `skill` tool. Explicit startup skills are installed from the current startup
configuration. Environment and repository rules are reloaded during initialization.

App discovers skills when it first assembles each project environment: embedded definitions, `~/.agents/skills`, then
`project-directory/.agents/skills`. Skill discovery does not walk ancestors or locate a Git root. Later definitions
override earlier skills with the same name; each location scans only immediate child directories
containing `SKILL.md`. Names and descriptions must be nonblank, and descriptions must not exceed
1024 Unicode characters. Invalid disk skills are warned about and skipped; compatible names remain
usable without enforcing spelling or directory-name equality. The initializer reuses this
catalog for roots, children, resumed and forked sessions. Adding or editing the skill catalog requires recreating the App environment; repository instructions
are reloaded at session initialization, including resume and fork. The single-file `skill-creator` is embedded with `include_str!`, so it needs no installation,
extraction or dependency. Skill sources distinguish embedded content from filesystem paths; only
file sources expose a base directory and sampled resources. Embedded and file skills share parsing,
catalog disclosure and activation through the ordinary `skill` tool.

### Execution

`Agent` contains the assembled tools and prompt for a running session. `Runtime` owns the model
client, JSONL store, and one initializer supplied by the embedding application. The App supplies
base configuration and skill assembly, then obtains its execution runtime from `AgentControl::runtime()`.
`Agent::configure` applies configuration and reloads environment and repository rules, preserving
its synchronous filesystem IO contract. Async creation, resume, child
restoration and fork run initialization on blocking workers. The App uses `Runtime::start_async`;
`start` and `start_at` remain synchronous initialization entry points for embedding callers.
Sessions are registered before activation, and the actor runs activation exactly once before starting
its queue. Async root start, resume, fork, and child creation wait for activation and propagate failures;
the synchronous start APIs return a handle whose activation runs in the actor.
That runtime receives both `AgentConfig` and `SessionIdentity` at every initialization boundary:
root identities install collaboration tools, while child identities retain only `message` in
both the installed set and catalog. New, resumed, and forked sessions use the same policy.
Coordination keeps only the profiles' fixed configurations, rather than copies of assembled Agents.
The capability initializer and installed tools hold weak references to control, preventing ownership cycles.
`Runtime::new`, `with_initializer` and direct `initialize` calls all take configuration and identity.
App retains application defaults and caches per-project execution environments. New roots use those
defaults; resume uses the saved Session configuration, and fork uses the source configuration.
App retains live roots until explicit close or shutdown and serializes create/resume/fork/close so
concurrent root resumes reuse one actor and writer. Actor lifecycle operations run in owned tasks,
holding the serialization guard through initialization, registration and tree closure even after caller
disconnect. Shutdown rejects new roots, waits for those operations, then closes every retained tree.
The root owner outlives pending operations and closes retained trees when its last owner is dropped.
TUI selection changes do not close roots.
Project registry writes hold their owned lock through disk publication and the matching in-memory
update on a blocking worker, even after caller disconnect. Attaching or forking a managed root
checks the actor instance, not only its durable session ID.
Projects save canonical absolute directories and optional names in `projects.json`; removing a
project removes navigation only. Execution environments and managed roots use canonical directory
identities, including embedded runtimes and callers supplying directory aliases. Metadata listing
reads journals without assembling resources or starting actors. No operation changes the process
working directory. Tools, rules, skills and session storage use the supplied project directory, with
the previous directory hash mapping unchanged.

```text
start(config)                       -> new root session
resume(session_id)                   -> load configuration and history, then initialize
start_at(config, identity)           -> caller-owned identity
create_child(config, identity, title) -> persist child Init before publishing coordination
restore_children(identities)         -> prepare every child before starting restored queues
```

`Session` is an actor and the sole writer for its conversation and inbox. `Message` aliases
`SessionInput`: User and Agent carry `Input`, Agent carries `AgentSender { session_id, name }`, and
System carries an affected agent, execution status and diagnostic. ChildResult remains a readable
legacy variant without inferred identity. Every source shares one FIFO.

`submit(input)` returns a `Submission` only after `MessageAccepted` is synced. Its `MessageId`
identifies acceptance, not an execution turn. Dropping it does not cancel accepted work.
`Submission::wait()` returns a durable Turn for ordinary FIFO execution, including failed/cancelled/
interrupted outcomes. A message consumed by a tool instead returns `SessionError::MessageConsumed`.
`submit_once(SubmissionId, input)` persists an idempotency key scoped to this Session: retries return
the original MessageId even after consumption or restart; different content with the same key fails.
Unkeyed messages remain independent even with identical content.

The command channel and inbox have no capacity limit. Bounded command-processing batches preserve
fairness. Idle actors consume the head and allocate a TurnId, syncing `MessageStart` before model or
tool execution. Running actors queue later inputs. Cancellation settles the current operation;
queued submissions retain their own tokens. Close settles active work, retains unconsumed messages,
releases the writer and acknowledges shutdown. Failed journal writes stop scheduling and close the
actor; reopening recovers durable messages. Fork, undo, configuration and manual compaction require
an idle boundary with an empty queue.

A running tool may ask its own actor to reserve messages matching stable sender IDs. The actor
removes only that batch and returns typed messages with an ephemeral receipt. Step commit validates
receipts and payloads and atomically writes the Step and consumed IDs in one `InboxStep` line. Only
then are reservations settled. Cancellation, uncommitted output or write failure returns reservations
to their original acceptance positions, including across concurrent drains and newer arrivals.

`history()` returns the current model-memory conversation, snapshot and active committed steps.
`observe()` returns that history and a new event subscription at the same actor boundary, avoiding
a history/subscription gap. `snapshot()` reads immutable memory synchronously; `changes()` is the
business notification used with snapshots, and `events()` carries presentation progress. Lagged
consumers rebuild from history and snapshots; complete history pagination is not yet exposed.
Runtime's weak registry locates live parents without retaining or restoring them. Root activation
restores all child relationships before its queue starts; child restoration prepares the full batch
before any child queue executes.

`SessionIdentity` contains `id`, `root_id`, and `parent_id`, and validates those relationships during
construction and deserialization. Collaboration uses instance IDs internally. Model-facing tools resolve stable
agent names within the root session, then apply direct-parent checks.
Agent names are drawn at random from the `fake` English first-name dictionary. Collisions trigger another
random draw, up to the dictionary size; if all draws collide, the first dictionary name gets a unique numeric suffix.
Names are persisted on nodes,
while events, execution state and storage paths retain IDs. Only structured identity metadata
is projected to names; message bodies and history cursor IDs are left intact. Controller methods return
typed results with resolved names. Tools serialize them once at the model boundary; no serialized
result is parsed back into JSON to rename fields.

## Persistence

App stores sessions under `~/.ash/sessions/<SHA-256 of canonical project directory>/`.
`Runtime::new` requires an explicit session directory; the embedding application owns its selection.
App calculates this existing mapping from an explicitly selected project; it does not discover directories
by reversing hashes or migrate the old flat storage layout.

The durable records are:

```text
Init { identity, created_at, title, config }
Config { config }
MessageAccepted { accepted: { id: MessageId, message, submission_id? } }
MessageStart { id: TurnId, message_id: MessageId, input }
InboxStep { step, consumed: MessageId[] }
InputAccepted { accepted: { id: TurnId, input } }  // readable legacy
TurnStart { id, input }                         // legacy and fork seed
TurnStep { step }                               // legacy and fork seed
TurnEnd { result, stats, summary }
Usage { stats }
Checkpoint { summary, archived_stats }
```

Each record occupies one JSONL line. `Init` never embeds history. A turn is one `MessageStart` (or legacy `TurnStart`), zero or
more ordered step records, then one `TurnEnd`. Received messages live in `ToolOutput.messages`;
consumed IDs live only in the journal record. ToolOutput receipts are never serialized. `Init.config` is a required `AgentConfig`, never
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
inside an open turn are corruption. Duplicate message acceptance, submission keys, missing pending
consumption or mismatched typed tool messages are also corruption. Acceptance and consumption scans
cover the entire journal, including messages preceding compaction. Uncommitted reservations are
therefore recoverable; committed messages stay only in history even if the turn was interrupted.

The writer lazily creates and exclusively locks `<session-id>.jsonl`. A successful append flushes and
syncs file data; first creation also syncs the session directory. A final line without a newline is
treated as an interrupted append and truncated when the session is reopened. Any malformed complete
record, empty complete line, invalid identity, or misplaced `Init` is corruption.

There is no format version or dual write. Legacy input/turn records and old Agent sender identities
remain readable through explicitly supported variants; legacy ChildResult retains its original name
and lacks a stable sender ID. New record variants require the updated reader. Record variants and
fields, including nested content and configuration, are strict; unknown fields, unknown variants,
and missing required fields are corruption. `ToolOutput.installed_tools` and `inbox_receipt` are omitted from durable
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
`compact(cancellation)` accepts an explicit cancellation token. Dropping the caller
does not cancel accepted compaction. The explicit cancellation token, Session cancellation or close
still cancels model work; an in-progress checkpoint write settles before the next command. While waiting for the model, the actor continues serving history, cancel,
close, and input acceptance. Accepted inputs queue behind compaction. On exit, the TUI restores
the terminal and waits for pending session initialization before App shutdown closes all retained
root trees, including roots that were not adopted by the interface.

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
`StepCommitted` is published only after its step record is synced; the final `Turn` remains canonical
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

Root tools are `agent`, `message`, `agent_status`, `remove`, and `wait_agent`. Children install only
`message`, addressing their direct parent as `parent`. Root addressing accepts direct child names or
IDs. Senders come from the tool context and saved relationship metadata, never from model arguments.
Text strings and structured multimodal Input are accepted. No sibling broadcast or recursive child
management is installed. Coordination stores identity, name and profile, not a second execution queue.

Creation persists child Init, publishes the relationship, then accepts its optional prompt. Unpublished
creation rolls back; uncertain directory durability retains the child without starting its prompt and
pauses business operations until restore confirms state. Removal closes an idle empty child before
publishing removal and deleting its journal. Unpublished removal that cannot reopen the child leaves
the original node visible and marks coordination unavailable. Restoration prepares all children before
starting any restored queue. Relationship operations complete in owned tasks after caller disconnect.

Each root has an async relationship mutex and a short synchronous immutable directory. Queries reuse
metadata and current Session snapshots without IO or awaiting the relationship mutex. `message`
resolves direct relationships from that directory and performs durable acceptance in an owned task
without holding the relationship mutex across the target actor. It waits only for acceptance, not
execution or a response; stopping the sender does not retract acceptance. The result contains the
resolved agent and acceptance status, not a TurnId or inbox MessageId.

Ordinary successful child turns do not send automatic reports. Models decide whether to send progress,
questions or results. `Runtime::with_completion` observes durable completion before Finished/Idle;
collaboration uses it only for abnormal System notifications. The handler must not await its own actor.
Absent or closed parents drop notifications; other acceptance failures are observable in coordination
and cause status/drain errors. Personal journals are durable, but cross-session sends are best-effort:
a crash before target acceptance can lose a message. There is no cross-session transaction or replay.
Restoration records interrupted history without sending synthetic notifications or replaying tools.

`wait_agent { agents?: string[] }` fixes its direct-child targets at invocation. Omission selects all
current children; explicit empty arrays and unknown targets fail; duplicates are removed. Later children
and same-name replacements never enter that set. It observes each target's business notification,
registering before snapshot checks, plus coordination changes and cancellation. A target is stopped
when Idle with no queued messages and no owned delivery still accepting, or Closed. Closing waits for
Closed. Missing, unavailable and failed-delivery targets fail explicitly. User or unrelated incoming
messages do not end the wait. Zero targets or stopped targets with no messages return immediately.

After all targets stop, the parent actor reserves exactly their currently accepted Agent and System
messages in cross-sender FIFO order; other sources remain queued in original order. The ToolOutput
holds typed messages and a header with each target's identity, state, last result and
`message_status: received | no_messages`. No messages means only that no unconsumed message was
present. Step commit confirms consumption and continues the same turn; collaboration no longer yields
or starts a special turn. Uncommitted reservations roll back. Subsequent arrivals remain queued.
State checks across actors are observations, not a global transaction; stopped does not mean business
success. Prompts advise dispatching before waiting and choosing targets according to dependencies.

The noninteractive CLI drains all root/child operations, queues and owned deliveries. A transient
per-sender delivery count prevents an Idle sender whose tool was cancelled from hiding a still-running
acceptance task; it is not durable message state or a retransmission system. Relationship publication
preserves these guards. Drain observes actor and directory changes without polling sleeps. Callers
must stop external submissions. Root shutdown first closes the parent then children; App retains roots
across interface selection changes and coordinates shutdown. Fork/undo copies personal history,
including received tool content, without queues or relationships. External effects are not exactly once.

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
The TUI retains user text from Started and active snapshots. Discarding a turn with no committed
steps restores that text only when the composer is empty; incoming agent messages never become drafts.

The TUI owns interaction and transcript state in `AppState`. Current preview turn tracking and the
committed-step count live together in `TranscriptTurn`; activity, context and title come from Session snapshots. Live blocks own
their streaming state; preview lookup needs no separate block IDs or allocation counter.
A small TUI host owns the current selection and pending interface actions, sharing `Arc<ash_app::App>`.
It prepares atomic Session observation and model metadata, then adopts them together. Preparation
failure preserves the current selection; candidates remain owned by App. Previous roots remain alive
until explicit close or shutdown. Terminal entry, history loading, rendering and the event loop share
unconditional shutdown: finish pending initialization, then close every App-owned tree.
Render state contains presentation data; a retained Session handle only observes snapshots and views.
Session event sources are isolated by receiver ownership; transient events carry the owning turn ID.
Session selection adopts its history and receiver together. Events produce a small
`RenderPlan` describing terminal IO. `TerminalUi` owns only the terminal surface. Rendering borrows
state and never stores a second conversation, operation, menu, stats, or transcript copy. Each
`StepCommitted` replaces the current preview with blocks borrowing the canonical `Arc<Step>` and moves them into native
scrollback. On finish, only missed steps and the footer are appended. Resume and checkpoint rebuilds
project the current `Conversation` into the existing history block model. Resize resets scrollback and
replays those same in-memory blocks at the new dimensions; it has no separate persistence or session
loading path.

Submission acknowledgements are pending UI state, polled by the main loop before live events.
Submission clears the composer; later command results append output without clearing a new draft.
The UI continues draining events while waiting for acceptance, so a full event channel cannot
deadlock submission. The TUI polls direct Session operation futures alongside keyboard and Session
events; the CLI has no UI command channel, event forwarding, or interactive controller. Cancellation
targets the executing turn through the Session command queue. Lag recovery preserves the composer's
draft, but currently subscribes to events before separately reading history. It still needs to adopt
`Session::observe()` so history, active steps, execution state, and the new receiver share one actor boundary.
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
settled totals, latest loaded settled turn ID, current typed input, queued-message count,
last result status, phase and context usage.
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
App for root lifecycle and collaboration views, plus Session handles for execution. Consumers use `view()` and the individual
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

Agent and System inputs and received tool messages preserve provenance in model requests, transcript
and compaction. Text-only tool-result protocols send text once. If an output contains images, its
attachments and received messages move together into a following user block labelled with the tool
call ID; the tool result retains only its own text. Message order, captions and envelopes stay intact.
Legacy child-result transcript blocks preserve their original provenance and status. They default to a title, with
a failed-result preview, and share the global Ctrl-O expansion and render cache. Live, restored and
active-turn recovery all project SessionInput through the same function. agent_status (and legacy
list history) uses a structured summary with a visible fallback for malformed output. Live status has no queued_reports or processing_report fields; it reads Session queue counts and
execution snapshots. Idle does not imply that the parent has consumed a child's explicit messages.
