# Ash architecture

The default App uses schema 53 and RPC 25. The [Item session design](docs/flat-session-design.md) describes the current storage and execution model. See [PROTOCOL.md](PROTOCOL.md) for the wire contract and [the data-directory cutover](MIGRATING.md) for the fresh-database requirement.

App owns one Runtime. The SQLite writer serializes Item admission, completion and publication. Each active execution has a cancellation token and a task. The host waits for committed settlement before acknowledging a stop. Profile selection uses the durable AgentConfig and process-local capabilities supplied by the host.

Rust hosts use `App` to submit input, read history and watch a session. Only the writer can stage a commit or publish a change. A claim moves queued input into history, and output settlement confirms a previously reserved item. Each history page follows the selected branch’s inherited cuts. Within each visible span, the reader resolves the first item’s predecessor and scans the intervening close marks once.

## Runtime model

One host owns a data directory. The Store serializes commits; Runtime claims, runs and retires
execution tasks. SQLite is the sole authority for queue and admission; wake hints carry only target identities. There is no
dual write, second queue or parallel execution lifecycle. Sessions have no resident actors; an Agent
and model context exist while a conversation or compaction Turn executes. The engine SDK's MessageId
and Part are execution-local projections at the boundary, not durable Message entities.

Trusted Rust App
export can access complete durable facts; public RPC exposes filtered, bounded projections instead.

## Boundaries

| Crate | Responsibility |
| --- | --- |
| ash-core | Item, Branch, engine IDs, model/tool contracts and errors |
| ash-protocol | Provider request translation and streaming parsers |
| ash-tools | Cancellable filesystem, search and web tools |
| ash-code-mode | QuickJS runtime and asynchronous bridge to the selected tools |
| ash-agent | Agent configuration, prompts, skills, MCP and execution loop |
| ash-app | Public App API, private Runtime, concrete SQLite Store and collaboration |
| ash-web | Public JSON-RPC DTOs, subscriptions, resources, PTY and Web assets |
| ash-cli | Process entry, Web host, confirmed CLI output, drain and Ctrl-C |

App and RPC do not maintain another execution lifecycle. SQLite holds the accepted queue and
per-session dispatch eligibility. One Store worker owns writes; independent WAL snapshots serve
ordinary reads. Runtime holds active tasks, cancellation, reservations and stop coordination, not an
idle eligibility mirror. Commits wake the target session. A claim in flight reserves one execution
slot; Runtime can process another session's completion without waiting for that claim. SQLite still
serializes admission: the transaction checks the selected branch, Bot/workspace authorization and
unique running Turn, and resolves the model for the admitted input. Models and tools run outside the write worker.
There is no long-lived per-session actor, connection pool, or second message log.

Configuration saves run outside Runtime: validation, atomic file replacement and source
revision invalidation finish before acknowledgement. On Unix the file and its parent directory are
synced before a successful acknowledgement. If directory sync fails after replacement, the live
configuration still matches the visible file and the reply reports `OutcomeUnknown`. Dropping the
caller does not interrupt an accepted save. Configuration payloads share the App write-byte budget with other writes.
Blocking file work stays off the async executor. Public App configuration operations
return AshError; Config and Storage retain underlying error sources until the transport formats them.

Core tool definitions retain canonical JSON Schema. Provider request builders adapt schema metadata
and optional nullable properties in ash-protocol without modifying the definition or executor.
MCP translates ordered text, images and resources into the existing ToolOutput content; structured
results are JSON text, while unsupported binary/audio content fails explicitly. Tool result text and
text attachments share one 64 KiB head/tail budget without reordering images or content blocks.

## Harness assembly

A Session's AgentConfig is its complete durable definition snapshot: a resolved model, optional
validated Profile and fixed system instructions. `App::create_session_with_config` exposes that
existing shape to trusted Rust consumers; it does not persist resource handles or change RPC.
Profile selection is always strict. Schema 42 snapshots no longer store the `strict_tools` marker;
older snapshots are normalized before Store startup.
The original builtin-profile create_session API and Bot/child defaults remain unchanged.

The v47 `App::open_with_harness` entry point accepts App-scoped Tool/Extension capabilities separately from Models and
Session definitions. Harness::default preserves the built-in tools, Instructions, Skills, MCP and
Collaboration sources. Harness::custom installs only explicit resources, retaining the project's
working-directory Environment without constructing optional product sources or reading their files.
Resources must be reinjected on reopen; missing strict selections fail preparation rather than
silently selecting a different definition. Role-specific collaboration omissions are only exempt
when the source declares the role's legal vocabulary and has actually contributed a tool snapshot.

Runtime passes the selected workspace and execution role from admission into the task. Bot admission
reads effective enablement and the external-thread marker together; Harness does not rediscover
those facts. Harness reads the selected history once. Ordinary sessions and local Bots revalidate
the directory and assemble tools and PromptContext on the same blocking worker. External Bot
threads retain a workspace reference for host metadata, but do not resolve or load it for model
execution. Setup still races cancellation outside Runtime dispatch; all roles use the same
engine::run and confirmation path. Injected Arc extensions are shared and must honor per-execution PrepareContext;
Capabilities and confirmed context still belong to Runner. See [Harness](docs/harness.md) for API,
resource lifetime, compatibility and the public two-definition example. No schema or protocol bump
is required, and no alternate backend or persistent Workflow is introduced.

## Execution workspaces

Session.project_id remains product ownership for lists, subscriptions and navigation;
parent/root remain the collaboration control domain. Schema 24 stores one session_workspaces row
per Session, referencing an existing Project resource. Project.directory is the sole durable path.
Defaults preserve owner-project roots and snapshot inheritance from the parent's bound workspace;
a trusted App/Collaboration caller can explicitly select another registered resource without changing
topology or permissions. Model tools may select the current workspace; Bot roots may also select
explicitly granted Projects. Children do not inherit their parent's extra grants or acquire spawn rights.

Explicit creation preflight checks visibility and replay identity in one read-only snapshot,
resolves the directory outside Runtime, then revalidates at Store commit. Precise retries do not reread
a deleted directory. Execution preparation resolves the fixed reference again and passes the same
directory to file/search/shell tools, PromptContext, Instructions, Skills, MCP and Environment.
Missing or redirected canonical directories fail, with no owner-project fallback. Copy preserves
only the reference; Stop/Delete remain scoped by root and never delete user resource directories.

The Store holds the data-directory lock from the read-only probe through shutdown. A missing or empty
database is initialized directly from `storage/schema.sql` at schema 53. An existing database must
match schema 53 exactly before recovery or modification. Any other version or layout fails with the
original file unchanged. There is no migration entry point or historical schema handling.
Managed Git resources, repository-generation validation and automatic resource collection remain
unimplemented. See [Workspaces](docs/workspaces.md) for the D03 audit and remaining ENV boundaries.

New Bots use a stable data/bots/<id>/workspace registered as an internal Project, with ownership
marked rather than a second durable cwd. Bot configuration contains name, model intent, skill/MCP
selection, extra Project grants and enablement, not arbitrary Profile text. An empty extra list grants
nothing beyond self. Existing Bot directories and bindings stay attached to their current resources;
custom constraints that cannot be expressed are rejected. Increasing the old coordinator's local-tool
capabilities requires explicit policy acceptance. Internal owners are hidden from business navigation
unless independently referenced by a non-Bot root/Copy.

Bot-tree create/followup and queued admission check the current root's grants, including final
acceptance after filesystem preflight. Revocation leaves active work able to finish and report but
blocks new work; interrupt and original request routing remain available. Workspace summaries are
bounded metadata, not cross-root control authority or filesystem isolation. Deletion releases SQL
relationships but retains owned directories/markers and external resources; automatic GC is not
claimed. A separate explicit offline cleanup uses the existing data-directory lock and a checked
SQLite transaction to reclaim only an empty, retired owned workspace with no ownership, execution,
grant or live terminal references. It refuses symlink components and observed directory identity
changes, never removes files or parent folders, and retains metadata on failure for retry. This is
not Git resource leasing or recursive artifact disposal. See [cleanup](docs/bot-workspace-cleanup.md),
[Bots](docs/bots.md).

## Progression and admission

SQLite stores admission separately from queue entries as `idle`, `paused`, `queued`, or `resume`.
Submission and admission share one transaction. Child tasks start with Followup. Explicit Agent
messages and reports of failure or output exhaustion use Steer. Normal completion, cancellation
and recovery interruption use Inject, as do all reports to a paused or stopping parent.
Automatic traffic can wake eligible enabled Bots but cannot lift a pause. Replays never grant
admission. Claim revalidates the selected branch, pending input and grant; consuming Resume
changes it to Queued in the claim transaction. A wakeup requests a check, never grants work;
startup and newly available capacity can discover eligible sessions directly from SQLite.

Completion and required reports stay in one Store transaction, including the parent's current Branch
and original Bot request routes. Bot enablement, queue admission and in-progress stopping barriers
remain independent. Boot clears prior process grants and reauthorizes only eligible enabled Bots.
Goal continuations keep their separate time and budget grant; their claim also checks durable pause.

## Bot schedules

Schedule definitions and bounded run history live in SQLite. The App reads history directly from
Store. The Store commits schedule updates/deletes and cancels any claimed script; Runtime owns
live script jobs and a due-scan cursor. The claim transaction advances the interval and stores the
run; Prompt also commits the existing session queue input in that transaction. Script runs outside
SQLite; finalization commits its result and any optional notification to the Bot main session's
selected branch together. The foreground model, Harness, and Extension do not execute scheduled
scripts. A schedule does not choose the interpreter: all scripts use the host-configured Bash.
See the [Bot schedule contract](docs/bots.md#bot-定时任务).

## Goal facts, not continuation authority

Schema26 adds one optional Goal record per root Session, revisioned independently from Session.
App, goal/read and goal/update RPC methods, and selected root tools share a Store CAS transaction.
Clear leaves a revision tombstone; changing content resets derived progress/state, while an identical
edit preserves them. Completion is an attributed claim with checked confirmed Item/Turn references
inside the root/direct-child control domain, never an independently verified result.

Goal state does not enqueue, grant queue admission, cancel work or override Stop. Active survives as data
but has no automatic run authority. Fork/Edit/Regenerate/select keep the current Session Goal; Copy
omits Goal rows and current preparation revokes the copied historical projection. Session deletion
cascades Goal data, not evidence-retention leases. Default Harness contributes the goal/current
Section and root read_goal/update_goal tools under normal strict selection; custom harnesses do not
implicitly construct this source. Preparation only observes; final mutations still check revision
and trusted ToolContext. The business transaction may precede engine ToolResult confirmation;
updated_by is operation provenance, not proof a referenced tool Item is confirmed. Same-batch tools may continue
and external side effects cannot be rolled back by Goal Pause or Clear.

RPC 21 exposes the host Goal input origin and finite continuation operations. A grant belongs only to
this Runtime process and one ordinary non-Bot root/current Branch. Explicit arm requires Active and
a matching Goal revision; state reads, Resume, restart and Copy never recreate a grant. It sets
bounded root-round, stalled-progress and time allowances, not shared token/cost reservations.

Runtime processes ordinary work first and checks buffered commands for each automatic admission.
Store rechecks Goal/Branch/role/archive/tree-idle/queue/deadline and atomically enqueues a typed Goal
input plus claims its running assistant. Failed or expired admission rolls back both; there is no
queued continuation to revive on restart. A successful claim counts one root execution, not its
provider attempts, summaries or child calls. Only progress from the exact in-flight automatic
input Item can advance the grant's revision. Human input in any Session of the tree, Stop/cancel,
actual Branch operations, external Goal edits, archive/delete and shutdown revoke future permission.
Deadline processing is independent of channel quietness, and driver-side revocation always settles
drains even when no future deadline remains. Old callbacks cannot mutate a rearmed grant.

Round/no-progress/deadline limits disarm with an explicit reason for human action; they do not
silently change Goal facts to Blocked/Completed or cancel admitted effects. A disarmed grant with
an execution still in flight cannot be replaced before it finishes. No grant/counter is persistent,
and there is still no cross-scope cost ledger, extra observer scope or Goal editor UI.
See [Goal](docs/goals.md) for D08, policy scope, evidence and actual public consumers. Compression
re-observes structured Goal facts before candidate confirmation; editing during summary generation
revokes future grant authority, while admitted work may finish. Summary calls are not new root rounds,
and restart never restores permission from the resulting prose or baseline.

## Turns, Items and branches

A Session owns project/configuration, parent/root relationships, selected Branch and revision. A
Branch is a cursor into a shared Turn parent path and scopes its own FIFO pending queue. A Turn is
Pending, Withdrawn, Running or Finished; a conversation Turn has an initial Item and a compaction
Turn may be empty. Item order, not an SDK Part array, is durable. `ItemBody::Message` represents
user, channel and agent inputs as well as assistant text or images, with typed source, submission
and optional reply reference. Reasoning, Tool, Context and Summary are Items; frozen baselines,
response boundaries and continuation resets are internal Items, never public process facts.
Provider continuation belongs to its owning Item and stays private.

A submitted Item has stable `ItemId`, immutable original mode and QueueOrder; the Pending Turn
initially owns it. Admission promotes the original Pending Turn to Running. Later accepted inbox
Items move canonically into the running Turn in the same transaction that removes their now-empty
Pending Turns, records `consumed_through`, confirms output bodies/provider data and usage. No second
receipt body or durable Received entity is created. Admission is not acceptance: initial acceptance
and later consumption become facts only on confirmation. Precise provenance uses Item, Turn,
Invocation, Selection and Slice references; no identity or authority is inferred from text.

A ContextRecord freezes both typed update and its model-facing text; a baseline freezes the effective
records and exact system bytes. Replays use those bytes, not today's renderer or environment. Summary
progress is Running, Finished, Failed or Cancelled; only Finished replaces model context and resets
covered continuations. Coverage is an exact `EndOfTurn` or inclusive `ThroughItem` cursor on the
selected path, not insertion time. Empty compaction has its own Turn even without a Summary Item.
Failed/cancelled compaction preserves the original context. Agent policy selects prefixes and builds
candidates; Runner validates and installs them only after Store confirmation.

### Model capacity and local counters

Each model permit acquisition has its own cancellable 120-second deadline. Request payload checks
run before waiting; cancellation wins simultaneous readiness, and the runner rechecks it after
acquisition. Expiry does not invoke an adapter, spend an attempt, infer provider usage, or retry
admission. This is not a whole-execution, provider-stream or Goal deadline. Model permits are still
released before transport retry backoff; summary calls share the same admission path.

Runner owns ModelCallStats separately from Usage: local preparations/failures, rejected request
checks, timed capacity requests/wait/expiry, and actual PreparedModelRequest::stream calls. Even a
synchronous adapter error counts as an attempt. ExecutionReport and the memory host's RunResult
return final statistics; Observer and persistent App outcomes do not acquire a parallel metrics
store. These counters are not delivery receipts, billing facts, or shared budget reservations.
The timeout itself changes no schema or wire data; the current host is schema 47/RPC 21.
See [engine verification](docs/engine-verification.md) and [SDK](docs/embedded-agent.md).

### Request budgeting and compaction

Budget decisions use the prepared request after protocol translation and model options have been
applied, not serialized history bytes or the execution's cumulative Usage. RequestEstimate separates
model-visible input tokens, the final output reserve, optional transport bytes and estimator version.
Protocol owns final wire-JSON shape estimation; Core owns shared types, visual rules and the neutral
fallback, not provider JSON interpretation. For a shared context window C, input budget B subtracts
the output reserve once and a 1% safety margin
capped at 1,024 tokens; synthetic windows below 1,024 omit the margin. Unknown output reserve remains
unknown rather than acquiring an invented fixed cap. App reads the prepared client's resolved output
cap when selecting history; Runner validates each fully prepared summary and replacement request.
Summary output limits are preferences resolved by Protocol against native options and provider constraints,
not unconditional wire fields. Explicit native caps retain precedence; a smaller synthetic cap must not
invalidate a valid thinking budget. The prepared estimate charges the final wire cap, including any
compatibility adjustment, before a summary can be sent.
Images contribute visual token estimates from model/detail/dimensions, never their base64 length.

Provider ModelUsage events are cumulative snapshots of one actual attempt, not deltas. Optional
counts distinguish unreported from explicitly reported zero. Cache read/creation counts are subsets
of total input, and reasoning counts are a subset of total output; they are not added again to window
occupancy. Retried, interrupted and summary attempts contribute to execution Usage separately, but
only a successful, complete, compatible observation can calibrate a future input estimate. A final
snapshot merges earlier reported fields without erasing them when the final event omits a field.

Internal ResponseEnd may carry an optional BudgetCheckpoint with estimator version, request scope,
estimated input and observed input. The scope fingerprints the measured prefix and identity of the
route/model, frozen system, summary, tool definitions and prepared protocol/configuration (including
endpoint and resolved options). It is calibration for that prefix, not a billing total or a promise
that the current request still fits. An unchanged matching prefix uses observed input plus the
estimated growth since that observation; edits, changed identity/version or incompatible estimates
fall back to full estimation. Estimator version 2 revised visual rules; current version 3 also includes
Anthropic structured-output `output_config.format` in the rough billable-input estimate, not the
output reserve. Version 1 and 2 checkpoints are invalidated and fall back to full estimation without
rewriting history or changing the database schema. Only ResponseEnd restores
checkpoints during App projection. Later
baselines, summaries and continuation resets invalidate them; a later compatible checkpoint may
restore calibration. Fork follows only its selected prefix; Copy preserves calibration data but
changed projected content still has to pass the fingerprint check. Raw/internal diagnostic message
reads and export can inspect this source; public DTOs hide it and no budget UI is introduced.

Automatic pressure begins at 80% of B. Prefix selection retains approximately 16% of B in raw recent
exchanges, rather than a fixed number of turns; response boundaries support confirmed prefixes of a
long execution and map to durable TurnCursor coverage, not in-memory item indices. An indivisible latest
exchange can exceed the retention target. Explicit manual compaction may cover the only completed
exchange, including images. After the summary succeeds, apply its saved coverage cursor first,
then re-observe dynamic sources using ModelRequest against the candidate. Merge pending context and
refresh capabilities before validating the complete replacement request. Summary and baseline share
one confirmation: no source failure becomes a silent revocation, and no candidate tools/context are
installed early. Core/Profile remain fixed; manual compaction cannot adopt a changed definition or
recover Goal authority from summary prose. Unchanged typed records retain their frozen text, while
new observations enter the new window without rewriting old Items. Manual compaction does not run a
normal reply. A replacement must fit B, reach at most 70%
of B and save at least 10% of the pre-compaction full request estimate. Summary generation has at
most three actual attempts, with bounded, explicit reductions of supplied tool bodies for recoverable
size/overflow errors; it does not silently discard a different history range. Protocol normalizes
provider context-limit rejections to a typed error; Runner does not classify them by parsing raw
provider payloads. A rejected, failed or cancelled candidate leaves original context and durable
history intact, and stops this execution even when the original request was below the hard limit.

Images do not block prefix selection. Summary input pairs numbered markers in the JSON transcript
with the original input, received-input and tool-result images attached to the same model request.
Markers identify supplied images, not durable tool-readable references. The current model must accept
those images; bounded recovery clips tool text, never the protected images or user constraints.
Unsupported or oversized image requests fail without installing a summary or dropping original context.
Successful compaction replaces covered model-visible images with summarized visual evidence, not a
lossless image copy; original images remain in durable history without a new generic readback API.
Inbox token-budget failures report the estimate and input budget separately from payload byte limits.
These are policy and fixture-tested contracts, not a completed live-provider benchmark.

SQLite stores projects, preferences, sessions, branches, Turns, Items and image BLOBs, together
with Goal, operation, creation, Bot and channel facts. Public reads select bounded fields without
provider continuation or image bytes; explicit authorized detail and attachment reads resolve the
owning Item. Internal trusted model, copy and export reads can restore complete facts. Immutable
content, ownership, queue, cursor and relation constraints are enforced transactionally. WAL, FULL
synchronization and the canonical-directory lock protect local durability. Branch rowid-order
metadata and indexes are private read optimizations, never authorization or dispatch flags: ordinary
ordered segments use bounded indexes, while non-monotonic paths require a complete correct path read.

## Execution preparation

App owns the Instructions, Skills and Mcp resources. Collaboration and Goal tools read advisory
state from one committed snapshot and submit writes directly to Store. Runtime only coordinates
active waits, promotion, compaction startup, and lifecycle. A small
Extension contract returns a complete typed section snapshot and optional replacement tool candidates.
Runner observes all sources at Start and before each model request; source modules own any resource
caches and invalidation. Instructions, Skills and MCP opt into another `prepare` at ToolBatch
through `revalidate_before_tools`. The environment skips this boundary, so a date change alone
cannot reject a tool batch. Runner validates source
ownership, duplicate names, Profile and skill capabilities, folds/diffs against confirmed Context,
commits through the existing
Committer, then replaces the validated execution state. No polling, plugin loader or general lifecycle registry
is needed. A handle refresh without a content diff still replaces executors; model-visible tool
changes invalidate private continuations.

Each execution owns one Profile-filtered tool catalog. Listing and lookup use the same
visibility rules. The model sees direct entries, `exec`, or both according to the host's
tool mode. Scripts see the selected executors, including individual MCP tools. A resolved
entry owns preview, argument handling and final preview updates for the entire call.
The execution step uses the snapshot after tool-batch revalidation.

QuickJS keeps the foreground and its callbacks in one runtime with a shared deadline.
The execution owns pending callbacks and drains the inbox before normal completion.
Progress notifications and callback results enter the session queue as script inputs
linked to the original tool. Background child records form a separate batch at a safe
response boundary. Replay validates their parent in the same execution and omits
them from provider messages. Only JSON values in the process-local branch store
cross JavaScript runtimes. Session copies and restarts do not restore running code.

When direct calls are enabled, `mcp_search` and `mcp_call` expose the selected MCP targets
without adding their schemas to provider declarations. The gateway preview shows the target
name and keeps arguments in the detail. Scripts use the same targets by their exact names
and preview them through the target's own implementation. Both routes apply the target's
timeout policy. Script-only mode skips gateway construction.
McpCatalog continues to announce tool names and descriptions through chronological Context updates.
Tool identity is case-sensitive. Remote names accept 1–128 ASCII letters, digits, `_`, `-` or
`.`, with unambiguous local encoding. The encoded identity has no provider-name length cap.

Source names distinguish Instructions (AGENTS.md) from Collaboration (Agent tools).
Current Agent state is queried through list_agents or wait_agent. The retired Agents Context category
is converted offline into explicitly historical text; runtime Context has no legacy Agent category.
Instructions owns its file reads and preparation, reusing the shared InstructionFile value.
App explicitly assembles the complete source list; setting PromptContext only sets the environment.
Skill::prepare builds catalogs, selected body and loader together without installing capabilities.
Candidate tool selection replaces source catalogs, validates names and Profile, then enables Skill
capabilities. Agent holds only its fixed configuration, base catalog, environment and source list.
Runner owns Capabilities (source tools, enabled executors and loaded skills), ModelContext and the
compaction plan in one execution State. Source identifiers are stable strings; PrepareOutput contains
sections and an optional ToolContribution with an explicit capability-selection policy, rather than
one framework enum variant per module. Missing sections in a complete source snapshot explicitly
revoke previously observed revocable sections; omitted chronological updates preserve other sources.
A candidate State remains separate until
confirmation succeeds; no fallible local state transition happens after the durable commit.
Skill loaders return ToolEffect::SkillLoaded with explicit skill and tool names. Runner applies these
typed effects to the candidate before confirmation, without interpreting tool names or raw arguments.
Effects are runtime-only: serialization omits them and historical tool results never reactivate them.
Profiles use one capability-selection rule: `Selected` tools follow `tools`, `Skill` loaders follow
`skills`, and `Mcp` executors follow the assembled `mcp_servers` scope. These policies are explicit,
not inferred from source identifiers or tool names. Skill effects validate against selected executors
and record the loaded Skill for later refreshes; they do not install executors. Resource scopes share
invalidation, not cached snapshots or selected capability state.

An Extension may declare its fixed local vocabulary through the default-empty `tool_names` method.
Only an assembled source that has contributed a tool snapshot can validate role-unavailable names
in a strict Profile. A declaration is not an executor: absent tools never enter model definitions,
cannot be called or enabled by Skill effects, and `Some(empty)` revokes the source's actual tools.
`None` remains unobserved rather than revocation. App Collaboration owns its original seven-name
vocabulary; ash-agent contains no collaboration-name allowlist or source-ID privilege. Custom SDK
sources use the same generic path. No vocabulary or executors are serialized into historical context. See
[source vocabularies](docs/context-updates.md#来源词汇与角色可用性).

Runner caps the combined effective Skill/MCP catalog text at 64 KiB after rendering, including
retained categories. Oversized catalogs fail before context commit or tool application; entries and
tool schemas are never silently discarded. This is separate from history/request token budgeting.

Context is an Item on the current Turn, never a separate queued input. Typed categories are
Instructions, SkillCatalog, ActiveSkill, McpCatalog and Environment; extensible Section values use
(source, key) identity. Environment records cwd, date, UTC offset, OS and architecture as observed
facts. A complete source observation revokes omitted revocable sections. Skipping an observation
preserves the source's state. Section uses None for revocation and Some("") for an empty body. Core/Profile sections stay fixed inside a window; source ownership is validated
before confirmation. A changed fixed definition may start a new execution window by confirming a
new ContextBaseline; reset_baseline invalidates old continuations and calibration without rewriting
historical Items. Within an execution, changed Core/Profile observations are rejected. Unchanged
typed definitions retain the old frozen bytes, not today's rendering. Providers share one model-text projection and preserve Item order. One renderer
assembles initial and post-compaction system prefixes in Core, Profile, Environment, Instructions,
Collaboration, Skills, MCP and then custom-source order. Dynamic changes append frozen Context records.
Each public batch stores a nonempty set of change kinds for history and live publication. Web
renders only those kinds, keeping paths, plugin identifiers and prompt text private. Provider
adapters share the assembled prompt. The default App installs Instructions alongside Skills and MCP.
It reads only the registered project's AGENTS.md at execution start, before model requests and
before tool batches. Tool targets never change the scope. The SDK can also configure global rules.
ResponseEnd preserves model-response boundaries without introducing model text. ContinuationReset
clears earlier private continuations across history and current output during replay, while retaining
the reset boundary; neither marker has a public Item preview or model-text representation.
Prompt metadata shares XML escaping across Context, environment and Skill results; Markdown bodies
remain verbatim. These tags are presentation, while Rust enums and host Items carry identity.

Finished summaries preserve effective Context independently of generated prose. Replay restores
covered categories unless retained Items update them, including explicit revocation. Fork follows
only its prefix; Copy remaps structured internal identities without cloning resources or control.
Skills and MCP invalidate independently. Executions with the same working-directory identity
and selected MCP configuration share an immutable catalog, tool adapters and connections. Each
execution adopts updates at its own preparation boundary; the resource registry holds only weak
references. Unchanged refreshes reuse the snapshot, and tools already in flight retain their own
connections until they finish.
See [context-updates.md](docs/context-updates.md) and [COLLABORATION.md](COLLABORATION.md).

## Bots and channels

A Bot is a registered root Session, not another execution host. SQLite owns its enablement; Runtime coordinates
request/task association and stop barriers; the existing Turn queue owns input and child reports.
Registration, channel routing and delivery facts are retained in SQLite. Each Bot can have multiple independent channel conversations. Validated channel
inputs retain their trusted origin and request identity; `bot_reply` persists an explicit reply intent
for that original request rather than accepting a model-provided destination. A successful external conversation may automatically reply with its final assistant text to the original request. The transactional `(channel_id, external_id)` receipt mapping
owns inbound deduplication; a genuinely new receipt gets a fresh input ItemId. Deleting a channel removes
its routing receipts, not conversation history. Recreating its textual ID never reuses a historical
Item or redirects an old request's replies to the new binding.

Web adapters perform platform IO outside Runtime and report bounded outcomes through App. Unknown
send results require explicit retry; restart pauses Bots and never silently resends interrupted work.
Credentials remain environment references, and platform reply capabilities stay private to the host.
The Bots surface is a peer of Sessions and Agent board; opening a Bot's conversation reuses the same
session view, subscriptions and history. See [bots.md](docs/bots.md) for channel trust boundaries.

## Execution and queue

send(branch_id, item_id, input, mode) returns after durable enqueue. Same ID and immutable request
confirms the original fact, even after branch selection, archival or stopping; changed content
conflicts. Only a new genuine submission enables dispatch. Browser identity and exact input are
saved before transport; unknown results reuse that identity. Reconnection never creates or replays work;
when that input ID is already observed, the browser may verify the exact original submission through
an idempotent send. It does not infer original identity from the input's promoted effective mode.

Followup and Steer authorize a new execution; Inject alone does not. The earliest non-Inject
queued input starts the execution, or explicit Resume authorizes the oldest Inject when none exists.
Only Steer and Inject are received at safe boundaries in a running execution; Followup remains for
the next execution. A queued user Followup may be promoted to Steer for the exact current execution;
its original mode remains immutable for submission retries, and an unconsumed promotion is cleared on
finish or recovery. Inject never starts another task. Agent and human inputs share the same queue.
Single-execution
cancel releases reservations and continues eligible queued work; Failed/Interrupted pause it.
SQLite keeps scheduling eligibility; the Runtime does not mirror it in memory.
Root stop disables scheduling in the Store writer and signals execution cleanup for its scope,
preserving queued inputs. Pending branch operations settle before the stop barrier is released, so
regenerated input also remains paused. Resume or a
new genuine input enables work. No read, subscription, reconnect or unarchive activates execution.
Startup marks running Turns Interrupted, clears stale admission and reauthorizes eligible enabled Bots; it never replays tools.

| Execution state | Followup | Steer | Inject |
| --- | --- | --- | --- |
| Idle, dispatch enabled | Starts its own execution in queue order | Starts an execution in queue order | Stays queued until an eligible execution or explicit Resume |
| Running, inbox Open | Stays queued for the next execution | Received before the next model request | Received before the next model request |
| Closing | Waits for the next execution | Cannot reopen this execution; eligible for the next one | Cannot reopen this execution; stays queued |
| Root stop in progress | New user submissions rejected as Busy | New user submissions rejected as Busy | New user submissions rejected as Busy |
| Stopped or Failed | A new submission or explicit Resume enables dispatch | A new submission or explicit Resume enables dispatch | Does not lift the pause |
| Recovered after restart | Preserved and paused until a new submission or Resume | Preserved and paused until a new submission or Resume | Preserved without enabling dispatch |

An identical existing submission remains idempotent in every state and never changes dispatch permission.
An execution-pinned promotion is different from a general Steer: if its execution finishes before receipt,
the queued input reverts to Followup instead of being received by a different execution.

The engine owns a non-Clone Committer and builds candidate context, capabilities and inputs before
confirmation. First acceptance requires successful preparation and an acquired owned model permit.
On the ordinary path that same permit covers the first reply stream. If inbox pressure triggers
compaction first, Runner releases the held permit before the summary and reacquires one for the
reply. There is no synthetic provider receipt. Failure
before confirmation does not mark the initial input consumed, and reserved queued inputs remain queued;
successful confirmation atomically moves canonical inbox
Items, removes empty Pending Turns, writes bodies/provider data, consumed checkpoint and usage.
Engine installs the candidate only after Store acknowledgement. Confirmed tool effects survive
cancellation; unconfirmed attempts are discarded. Runtime alone owns live temporary output and
publishes identity-only hints; clients read Item overviews and details as needed. CLI subscribes before
reading its initial confirmed history, then reads durable assistant text in Turn position order on Item
hints. The final history read after drain fills gaps without printing an Item twice; diagnostics stay on stderr.
The publisher coalesces live updates and flushes before commit and completion. History changes at claim, input promotion and finish notify the session, which can re-read without a Runtime command.

Execution, observation and transport channels have item and byte bounds; slow observers cannot block execution.
App's observation FIFO holds at most 128 items / 64 MiB. Explicit terminal closure takes precedence
over undelivered events: discard queued payloads and release their permits before returning Closed
once, including when recv was already waiting. Delivered events remain owned by their consumer until
dropped. Cancelling a pending recv does not consume its next event. Normal observer release/sender
shutdown with no terminal reason still permits draining queued facts before None; neither release,
overload, reconnect nor subscription changes cancel or authorize execution. Confirmed facts remain in
Store. Reconnecting registers scopes and separately reads metadata and ordinary history windows. Neither step resumes work or re-arms a Goal.
WebSocket connection teardown cancels and joins its RPC/observer/writer tasks, then releases the App
observer. Losing a reply does not revoke an operation already committed, and closing a
connection cannot cancel its parent Web scope. Cancelling the Web scope closes its child connections
but is not App Stop/Shutdown. Tests use real TCP upgrades and wait for the actual serve future to
finish while a model-gated accepted compaction remains active; reopening reads its eventual fact,
not an instruction to replay it.

ModelContext is an execution-local projection of user inputs and ordered ModelItems, with no persisted
execution boundaries. ModelItem has no durable identity, queue ownership or lifecycle; it is not a
persistent Turn content Item. Providers emit each tool call and result before the next ModelItem; tool execution
can still run in parallel. Private provider continuation data lives on its owning Item with route,
protocol, model identity and a hash of the effective tool definitions. Preparation retains only compatible
continuations, including across execution recreation and restart. It never enters public DTOs. Summary prefix changes invalidate old
continuations; switching models invalidates existing branch prefixes even after switching back.
A fork drops inherited private continuations in projection without mutating shared history. New
responses on that branch may retain valid continuations. Copy strips private continuations.
Execution finalization and Agent result delivery commit in one SQLite transaction. Executions do
not create filesystem snapshots or compute net diffs. Individual Edit tools retain their exact line
counts; workspace Git panels read changes only when explicitly requested by the user.


## Fork, regenerate, edit and copy

Fork creates a Branch in the same Session at an exact `EndOfTurn` or `ThroughItem` cursor, or at
the empty root. It shares immutable facts rather than copying history. Original suffix and queue
remain on the original Branch; the new queue is empty. Selection and Fork validate the revision and
target, cancel and join active execution, then pause dispatch before switching.

Regenerate forks before the original user trigger and enqueues a new input; later received inputs
are not replayed. Editing an accepted input returns its exact draft and uses a ThroughItem boundary
immediately before it to retain only the confirmed prefix. It does not synthesize a preserved
execution, duplicate input, rewrite old usage, or enqueue the draft. Original execution, suffix and
queue remain intact. Summary coverage and provider projection follow the exact selected boundary.
External effects are never rolled back by history navigation.

Copy is one transaction creating an independent root with remapped Branch/Turn/Item identities,
internal references, summary cursors and image facts. It preserves historical token usage and
calibration, but does not copy Goal facts, Goal grants, Bot execution eligibility, live children,
control authority or waits; it starts disabled. External references remain provenance only.
Copies do not rewrite arbitrary tool JSON or prose. Replays of Copy/Fork/Edit/Regenerate use stored
request fingerprints, not current defaults; they neither reselect nor schedule again.

Session usage counts each actual execution once across shared prefixes. `host_operations` binds
trusted owner-scoped OperationIds to complete requests and receipts. Tool and host authentication
are separate; both use the same domain transactions. Replays return accepted facts without creating
new work, and interruption targets the originally accepted Turn. See
[programmatic collaboration](docs/programmatic-collaboration.md).

## Model defaults and resolved execution choices

SQLite preferences own the explicit ordinary and optional child defaults; model YAML only owns the
provider/model catalog. Runtime resolves the effective ordinary default from the saved preference and
current catalog, falling back to the first configured model when the preference is absent or unavailable.
Saving the catalog validates and resolves that fallback before replacing YAML, without writing a preference;
the chosen model takes effect again if it returns to the catalog. The same resolution applies at startup.
Saving a default validates the catalog reference without mutating existing ordinary/child Sessions; a new
child uses its configured child default or ordinary fallback, never its parent's current model.
The existing explicit CLI model selection behavior remains unchanged.

Bots persist a separate nullable `model_override`. Null follows the ordinary default at
each subsequent execution preparation, while explicit configuration remains independent. The Session
config holds the resolved model; the original Bot creation spec remains an immutable retry identity,
not the source of current follow intent. A Bot with an explicit model stores that choice as an override.
Generic session model changes on a Bot also set that override in the same transaction. Active runs
retain their prepared Models/session snapshot, and changes reuse continuation invalidation boundaries.
When a configured model later disappears, execution preparation retains the existing ordinary-default
fallback without silently converting the child/Bot choice into follow mode. New invalid choices are
rejected. Model defaults do not broadcast project changes; consumers explicitly refresh the catalog
and defaults. See [PROTOCOL.md](PROTOCOL.md).

## Standalone in-memory execution

`ash_agent::memory` exposes the default engine through injected Agent, ModelClient, initial current
ModelContext, cancellation and shared permits, without App/SQLite/global configuration. Its host
acknowledges Stage/Inspect/Commit, owns confirmed Parts, and shares pure identity/order/completion
validators with the App rather than copying persistence or UI state. `run_with_failure` preserves
runtime AshError alongside the original serializable execution outcome; App persistence is unchanged.
A one-value watch carries bounded temporary previews, explicitly revoked at confirmation/failure/
cancellation; full confirmed output is returned by the awaited result. Dropping an observer does not
cancel work. Dropping its run handle requests cancellation; explicit discard waits for cleanup.
No runtime input injection, cross-restart recovery or external-effect rollback is implied. See
[embedded SDK](docs/embedded-agent.md).

## Observation and clients

The Web client keeps one canonical fact projection. Each project has one local new-session view,
with no SessionId until creation succeeds. The first send saves the complete creation request;
uncertain retries reuse it. Creation transfers the same view and input to the server SessionId.
Existing sessions get an in-memory view only on first visit. Each view
owns input, pending operations and a workspace. Reading position, follow and expansion belong to
the pane instance, so the same session can be open twice without sharing scroll state. An uncached
selection first prepares its local recovery asynchronously, then publishes the target atomically;
concurrent preparation shares one view, and obsolete navigation/deletion cannot publish a stale view.
A scoped subscription invalidates data; direct queries refresh it. Cached content stays visible during
resubscription. Commands check their target branch or Turn rather than waiting for the history refresh.
Model catalogs are independent of navigation.

Typed browser recovery lives in one IndexedDB `ash-recovery` / `recovery` store through `idb`;
lightweight preferences remain in localStorage. Updates compare persisted revisions, with tombstones
preventing stale writers from recreating cleared records. Required transactions finish before new RPCs;
creation transfers, send confirmation/draft cleanup and branch-result draft/acknowledgement each commit
atomically. Recovery records use one current format and never override a current record. Unknown outcomes retain their original identities, and reconnect does not replay an
offline queue. Closing a tab is only a best-effort flush; local storage is not a server backup.
New-project model selection belongs to its recoverable draft, not the global default. First creation
freezes the chosen local-or-global model in the retry identity; existing sessions keep their own model.
See [Web storage](web/README.md) for failure rules.

Workspace panels receive explicit targets and keep passive state with their owning view. Components
and resource requests load on first display; leaving the view releases mounted effects and scopes.
A bound panel can observe another session without changing its owner. Shared scope reference counts,
reconnect and obsolete callback rejection belong to the subscription manager. New view/panel state
has no persistence layer; existing command identities and draft storage retain their contracts.

Projects/project/session scopes share one bounded observation FIFO. Public reads progress from
Turn overview to bounded Item pages and explicit Item detail (at most 8 MiB); previews of sources,
references and text are bounded. Public overviews exclude provider continuation, raw tool arguments,
results and image bytes. Authorized detail and image reads are scoped to the owning Session and Item;
they cannot schedule, consume queues or mutate context. Trusted App export is not public RPC.

History, process directory, group members, queue, and Item details return typed RPC results
without creating observation ranges. Query side authorization uses the collaboration root, selected
branch and visible endpoints as applicable. Process reads use a read-only WAL snapshot and sample
only the requested live previews from the active execution; durable Items win overlap. Notifications
carry session-scope invalidation or existing live overview updates, not read responses. Shared
clients keep canonical Item identities, while each pane owns reading position and disclosure.
Unknown submission retries use the original ItemId and immutable input/mode.

The outer Turn summary counts confirmed tool calls and deduplicates successful edits/writes across
its branch-visible range, independently of directory reads. Active statistics advance on confirmation
using the execution's working-directory root; temporary tool items do not contribute. History
aggregates the returned Turns' tool metadata, not their detail payloads. Paths are normalized
lexically, not deduplicated by inode. A branch prefix reports `Loaded` coverage and is not an
untruncated total. Process-group and Debug statistics retain their own ranges.

Archive affects navigation only. Permanent deletion cancels/joins the selected Agent scope and
atomically deletes its sessions, branches, Turns and Items. Other sessions keep independent copies
and delivered messages, whose provenance may refer to deleted records. Shutdown cancels/joins,
drains necessary commits, closes resources and Store, then releases the directory lock.

Agent display status is a coarse hint derived by the shared Web agent-status module from Session
facts. Sidebar, Agent summaries and board filters use the same idle/running/waiting judgment.
The latest Item supplies a useful hint; parallel tools do not require an exact aggregate state.

### Session preview and detail boundaries

`SessionView.current_step` is a bounded App `StepPreview`, derived from the active Item or selected
branch head, not another durable fact. Tool previews expose bounded name, phase and resource; full
arguments/results require an authorized Item detail lease. Public metadata never contains provider
continuations or image bytes. Attached images are fetched separately by SessionId, ItemId and
content index. See [COLLABORATION.md](COLLABORATION.md) for input and report semantics.

## Unified execution input

InputMode controls scheduling; typed MessageSource records trusted provenance. Runtime reserves
bounded inbox batches for an Open execution. Engine prepares and validates the candidate, and Store
atomically confirms canonical Item movement, `consumed_through`, output and usage before the next
model stream. ToolOutput contains only its own output. Closing does not receive late input, and Inject
never grants idle dispatch. A Summary covers an exact Turn/Item cursor; unconfirmed inputs cannot
enter that prefix.

## Agent command sessions

The Linux App owns command sessions. Each `exec_command` starts one supervised shell with a
merged pipe or a PTY. `write_stdin` serializes raw input, interruption, polling and forced
closure per command. Output collection continues between calls. The final result becomes
available after process exit and stream drainage. A read-only Web preview has no effect on
the model cursor. Optional output conditions observe the pending stream before preview truncation.
Opt-in completion messages use the existing queue with a dedicated command source. Admission
checks the original branch, current grants and stop state on the writer. Tool output format is
a runtime hint for scripts. Persisted tool results keep one text representation.
See [command sessions](docs/ai-processes.md) for ownership and limits.

## Project terminals

`ash-app` owns project terminal identities, native PTYs, and the authoritative screen and scrollback.
Explicit creation supplies a `TerminalId`; repeating creation of a live identity returns that
session. List and attach do not start a shell, and the live registry is not stored in SQLite.

`ash-web` attaches to a live terminal at a consistent screen snapshot and forwards input and
subsequent screen updates. Refresh, disconnect, hide and project switch release only the browser
attachment. Explicit stop, natural shell exit and normal App shutdown close the terminal.
Project archive and Agent actions do not stop Web terminals. Restart does not restore or rerun a
shell, Vim, or SSH. AI command sessions do not share this PTY, its input, or its output.
