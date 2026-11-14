# Ash architecture

The Message/Part cutover is the production architecture. [PROTOCOL.md](PROTOCOL.md) is the
wire contract. This is a breaking schema/API replacement; [MIGRATING.md](MIGRATING.md)
describes the data boundary.

The [Agent SDK, Harness and workflow specification](docs/agent-sdk-harness.md) defines the
migration target discussed on 2026-11-13; the [unified TODO](todo.md) tracks its
implementation and acceptance checks. Those target capabilities are not all implemented. This
document continues to describe the production architecture until each migration is delivered.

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

Configuration saves also pass through Runtime: validation, atomic file replacement and source
revision invalidation finish before acknowledgement. Dropping the caller does not interrupt an
accepted save. Configuration payloads share the command channel's byte budget with other writes.
Blocking file work stays off the async executor. Public App configuration operations
return AshError; Config and Storage retain underlying error sources until the transport formats them.

Core tool definitions retain canonical JSON Schema. Provider request builders adapt schema metadata
and optional nullable properties in ash-protocol without modifying the definition or executor.
MCP translates ordered text, images and resources into the existing ToolOutput content; structured
results are JSON text, while unsupported binary/audio content fails explicitly. Tool result text and
text attachments share one 64 KiB head/tail budget without reordering images or content blocks.

## Messages and branches

A Session owns project/configuration, parent/root Agent relationships, selected Branch and revision.
A Branch is a cursor into a shared parent tree, plus the scope of its pending queue. A Message has
stable identity and ordered Parts. Its internal MessageState has User (queue order and Delivery),
Assistant (Execution), or Compaction (Execution) variants; role and kind are derived. Public DTOs
keep their flat role, kind, queue_order, queue and execution fields. Part array order is the
only public content order. No Turn, Entry, response group, history sequence or per-Part status is
exposed. Private SQL depth and Part position support indexed queries and array reconstruction.

User input is a Message before execution. Delivery is Queued, Claimed by an assistant Message,
Consumed by a confirmed Received Part, or Withdrawn. Its FIFO queue_order is immutable in every state.
Consumed carries a PartRef with a mandatory PartId; general MessageRef may still identify a whole message.
Queued/consumed/withdrawn messages have no parent; claiming attaches a user Message to the selected
head and creates its assistant child in one transaction. A session has at most one running Message.
Assistant and manual compaction messages have Running/Finished execution with usage and a terminal
result. Preserved is a terminal result for materialized edit history, not an execution; it carries
zero usage and a zero-length time span. These are facts; transient preparation and model calls do
not add message phases.

Parts contain Text, Image, Reasoning, Tool, Summary, host-generated Context, or internal
ContextBaseline, ResponseEnd and ContinuationReset markers. A ContextRecord stores the typed update
and the model-facing paragraph body frozen at confirmation. ContextBaseline stores the complete
ordered records and the exact rendered system string for a window; replay uses that stored string,
never today's environment, source files or renderer. Initial context enters the system prefix once;
later Context updates append chronologically as `<context_update kind="...">` without rewriting it.
The internal baseline and response/continuation markers are hidden from public DTOs, process counts
and final-answer selection. Tool progress distinguishes complete raw arguments awaiting execution,
parsed running input and a finished result. Tool call IDs belong to provider exchanges; PartId is
the durable application identity. Tool results preserve ordered text and images; host-generated
Received Parts reference original input Messages without copying their bodies.
Message overviews identify user-origin Received boundaries by PartId, position and user input IDs;
they derive from execution reservations while live and from confirmed Received Parts on the selected
path in history reads. A canonical input keeps its original Delivery owner even when another
preserved receipt references it. Web batches those user inputs into the existing shared fact cache
and places them chronologically in the Message's single process window using stable receipt identity.
Receipts fold with a collapsible process; without process content they remain visible. Reading and
follow state belong to the pane, not to individual receipts. Agent-only receipts remain lazy process
content; Received itself retains all input identities and never duplicates their bodies.
Summary progress is Running, Finished, Failed or Cancelled. Manual and automatic triggers use the
same engine operation and stable PartId from live preview to durable result. Running summaries are
temporary; terminal summaries are confirmed. Only Finished summaries replace model context and
invalidate covered provider continuations; only that variant carries text, covered_through,
optional covered_part and elapsed time.
Summary never stores context. Successful compaction atomically confirms the Summary and a baseline
of the full latest effective context, including retained tail updates, with a newly assembled system
string built from frozen paragraph bodies. Replay then restores those exact saved system bytes.
Previous-window updates are removed from model projection, not persisted history. Summary coverage
references a Message on the selected path and optionally a confirmed Part within it, inclusive; it is
not insertion time or a numeric public sequence. Without covered_part it covers the whole Message.
Failed and cancelled summaries preserve the original context.
Agent's compaction module owns the pressure decision, confirmed-prefix plan, summary request
construction and candidate context transformation. Request estimation stays in the context/protocol
layers; App selects the completed history prefix from the selected path. Runner alone owns model
calls, cancellation, retries, budget validation and confirmation, installing a candidate only after
confirmation succeeds. These are stateless policy/transform boundaries, not a separate service or
execution state owner.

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
long execution and map to durable PartId coverage, not in-memory item indices. An indivisible latest
exchange can exceed the retention target. Explicit manual compaction may cover the only completed
exchange, including images. Manual candidate validation includes the actual effective tool schemas, while retaining
frozen Instructions and the same atomic Summary/baseline commit; it does not run a normal reply.
A replacement must fit B, reach at most 70%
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

SQLite stores projects, preferences, sessions, branches, messages, message_parts and part_images. Agent creation metadata supports creation idempotency; communication content remains in Messages.
InputOrigin is the single persisted input provenance; communication sources are derived from it rather
than mirrored in a second column. Public byte budgets are computed from each selected projection,
not maintained as a full-message byte counter.
All typed images, including tool attachments and received Agent inputs, use BLOBs. Headers and
indexed parent traversal are loaded before a batch of selected Parts. Public reads use only payload;
finished tool results live in nullable result_payload on the same row, provider data in provider, and image
metadata references part_images(media_type,data). There is no duplicate full/light JSON. Optional
ResponseEnd budget data uses the existing internal Part payload; it adds no table, column or schema
version. A missing budget field decodes as None and None is omitted on write, preserving old
`{"kind":"response_end"}` JSON. Existing history is neither deleted nor backfilled. Internal model,
copy and export reads restore the complete typed result and selected images in batches;
other branches' payloads are not read. Summary coverage stops model-context traversal before covered
images. Foreign keys, immutable-content triggers, CHECKs and uniqueness constraints protect the
model. WAL, FULL synchronization and a canonical-directory OS lock protect local durability.

## Execution preparation

App owns the Instructions, Skills and Mcp resources; collaboration reads Runtime facts. A small
Extension contract returns a complete typed section snapshot and optional replacement tool candidates.
Runner observes all sources at Start and before each model request; source modules own any resource
caches and invalidation. Optional before-tools consistency checks preserve the narrower instruction
check without treating a date change as a reason to reject a tool batch. Runner validates source
ownership, duplicate names, Profile and skill capabilities, folds/diffs against confirmed Context,
commits through the existing
Committer, then replaces the validated execution state. No polling, plugin loader or general lifecycle registry
is needed. A handle refresh without a content diff still replaces executors; model-visible tool
changes invalidate private continuations.

MCP executors stay in the selected capability catalog. Models discover their complete schemas
through `mcp_search` and invoke them through `mcp_call`; individual MCP definitions are not added
to model tool declarations. These two stable entry points work across all provider protocols.
McpCatalog continues to announce tool names and descriptions through chronological Context updates.
Search and invocation share the current Profile/skill selection and refreshed executors.
Runner resolves `mcp_call` to the selected target before applying its timeout and tool-permit policy;
the gateway does not override those policies. Tool identity is case-sensitive. Remote names accept
1–128 ASCII letters, digits, `_`, `-` or `.`, with unambiguous local encoding; the encoded identity is
an argument, not a provider function declaration, and has no provider-name length cap.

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
New Profiles use strict selection: local and collaboration tools follow `tools`, while `skills` and
`mcp_servers` scope their resource catalogs before assembly. Selection rules come from the contribution's
explicit policy, never inferred from source identifiers or special tool names: `ToolPolicy::Selected`
and `Always` follow `tools`; `Skill` enables loaders when `skills` is inherited or nonempty; `Mcp` selects
assembled remote executors when `mcp_servers` is inherited or nonempty. Skill effects cannot install an
executor outside that selection. Existing stored Profiles without the strict marker retain legacy
semantics: `Always` contributions and `Skill` loaders are automatically enabled, including custom
sources, while `Mcp` contributions still follow the tool-name selection. Resource scopes share
invalidation, not cached snapshots or selected capability state.
Runner caps the combined effective Skill/MCP catalog text at 64 KiB after rendering, including
retained categories. Oversized catalogs fail before context commit or tool application; entries and
tool schemas are never silently discarded. This is separate from history/request token budgeting.

Context is a Part on the current execution, never a separate queued Message. Typed categories are
Instructions, SkillCatalog, ActiveSkill, McpCatalog and Environment; extensible Section values use
(source, key) identity. Environment records cwd, date, UTC offset, OS and architecture as observed
facts, not a live browser/host lookup during replay. Categories replace complete values; omission
preserves state and an explicit empty value revokes it (Section uses None, while Some("") is an
explicit empty body). Core/Profile sections stay fixed inside a window; source ownership is validated
before confirmation. Providers share one model-text projection and preserve Item order. One renderer
assembles initial and post-compaction system prefixes in Core, Profile, Environment, Instructions,
Collaboration, Skills, MCP and then custom-source order. Dynamic changes append frozen Context records;
provider adapters do not separately assemble prompts. Instructions use only the global configuration
and current working directory; tool targets never change that scope or trigger another rule read.
ResponseEnd preserves model-response boundaries without introducing model text. ContinuationReset
clears earlier private continuations across history and current output during replay, while retaining
the reset boundary; neither marker has a public Part or model-text representation.
Prompt metadata shares XML escaping across Context, environment and Skill results; Markdown bodies
remain verbatim. These tags are presentation, while Rust enums and host Parts carry identity.

Finished summaries preserve effective Context independently of generated prose. Replay restores
covered categories unless retained Items update them, including explicit revocation. Fork follows
only its prefix; Copy remaps structured internal identities without cloning resources or control.
Skills and MCP invalidate independently; MCP connections are shared by working directory/config.
Live execution snapshots retain the managers; the resource registry holds only weak references.
Unchanged refreshes reuse them, and the last scope dropping or replacing a configuration releases
its manager. Tools already in flight retain their own connections until they finish.
See [context-updates.md](docs/context-updates.md) and [COLLABORATION.md](COLLABORATION.md).

## Bots and channels

A Bot is a registered root Session, not another execution host. Runtime owns its enablement,
request/task association and stop barriers; the existing Message queue owns input and child reports.
Schema 21 adds registration, channel routing and durable delivery facts without rewriting schema 20's
frozen context or project ordering. Each Bot has at most one exact channel binding. Validated channel
inputs retain their trusted origin and request identity; `bot_reply` persists an explicit reply intent
for that original request rather than accepting a model-provided destination. Final assistant text
is not implicitly sent to a platform. The transactional `(channel_id, external_id)` receipt mapping
owns inbound deduplication; a genuinely new receipt gets a fresh MessageId. Deleting a channel removes
its routing receipts, not conversation history. Recreating its textual ID never reuses a historical
Message or redirects an old request's replies to the new binding.

Web adapters perform platform IO outside Runtime and report bounded outcomes through App. Unknown
send results require explicit retry; restart pauses Bots and never silently resends interrupted work.
Credentials remain environment references, and platform reply capabilities stay private to the host.
The Bots surface is a peer of Sessions and Agent board; opening a Bot's conversation reuses the same
session view, subscriptions and history. See [bots.md](docs/bots.md) for channel trust boundaries.

## Execution and queue

send(branch_id, message_id, input, mode) returns after durable enqueue. Same ID and immutable request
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
Single-message
cancel releases reservations and continues eligible queued work; Failed/Interrupted pause it.
Runtime keeps scheduling eligibility, round-robin order and wakeups together in Scheduler.
Root stop disables scheduling, cancels and joins its scope, preserving queued inputs. Pending branch
operations settle before the stop barrier is released, so regenerated input also remains paused. Resume or a
new genuine input enables work. No read, subscription, reconnect or unarchive activates execution.
Startup marks running Messages Interrupted and starts all queues disabled; it never replays tools.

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

The engine owns a non-Clone Committer. Confirmed Parts, received inputs and cumulative usage
commit in one transaction before the next model request. Projection append, capability validation,
effective catalog budgets, output/context size checks and continuation filtering run on a candidate
before this commit. A rejected commit leaves the previous execution State intact. Compaction follows
the same order, validating the replacement projection before atomically confirming the Finished Summary
and its baseline. Runtime is the only mutable owner of streamed Parts. Engine sends domain inserts,
text fragments and phase endings, then hands off one immutable completed batch and requests confirmation
by PartId. Store returns that same batch after its transaction; neither it nor Runtime rebuilds the entire
message as a commit receipt. Engine installs its prevalidated context/capabilities only after acknowledgement.
Runtime emits typed MessageUpdate operations, including UTF-16 append offsets, confirmation and removal.
Confirmed tool effects survive cancellation; unconfirmed attempts are discarded. CLI reads durable Parts
and prints each PartId once. Event arrival drives dispatch; one Runtime publisher batches at 50 ms.
Execution, observation and transport channels have item and byte bounds; slow observers cannot block execution.

ModelContext is an execution-local projection of user inputs and ordered Items, with no persisted
execution boundaries. Providers emit each tool call and result before the next Item; tool execution
can still run in parallel. Private provider continuation data lives on its owning Part with route,
protocol, model identity and a hash of the effective tool definitions. Preparation retains only compatible
continuations, including across execution recreation and restart. It never enters public DTOs. Summary prefix changes invalidate old
continuations; switching models invalidates existing branch prefixes even after switching back.
A fork drops inherited private continuations in projection without mutating shared history. New
responses on that branch may retain valid continuations. Copy strips private continuations.
Execution finalization and Agent result delivery commit in one SQLite transaction. Executions do
not create filesystem snapshots or compute net diffs. Individual Edit tools retain their exact line
counts; workspace Git panels read changes only when explicitly requested by the user.


## Fork, regenerate, edit and copy

Fork creates a new Branch in the same Session after an ancestor whole Message (or at the empty
root). It stores no copied history. The original suffix, IDs, statistics and queued inputs remain
on their original branch. New branch queues start empty. Selection and Fork pause dispatch; they
cancel and join current execution before switching the cursor. Revision and target checks happen
before cancellation. Other clients observing the session receive an authoritative path Snapshot.

Regenerate forks before the assistant's triggering user Message and enqueues a fresh input in that
new branch. Editing a claimed human input forks before that input. Editing a consumed human input
forks after its execution's parent and materializes exactly the confirmed Parts through that
input's receipt; the receipt keeps only input IDs before the edited input and is omitted when none
remain, and an empty prefix materializes no assistant Message. The prefix has fresh Message/Part
IDs, no provider continuation state, zero usage and terminal result Preserved; its started_at and
finished_at are equal, so no execution duration is invented. In-message summary cursors are
remapped. Earlier received inputs retain their canonical identities and original Delivery owners;
the new receipt identities on the selected path determine their visible placement. Editing returns
the selected input's exact Input, including images, as a local draft, without enqueueing it.
Original executions, suffixes and queued inputs remain on the old branch with their actual timing
and usage. No schema change or migration rewrites existing Delivery or execution records.
Withdrawing pending user input does not require a fork. Fork, edit and selection do not roll back
file effects, commands or messages already delivered to other Agents.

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

`host_operations` in schema 23 durably binds trusted App caller OperationIds to complete requests and
receipts until the owner Session is deleted. Tool and host invocations authenticate separately, then
share typed domain operations; host provenance references real inputs without fabricating ToolContext
or tool Parts. Replays return accepted facts before resolving current defaults or Branches, do not
recreate deleted targets and do not authorize scheduling. Host waits remain bounded process-local
registrations outside the active-execution concurrency discount. See
[programmatic collaboration](docs/programmatic-collaboration.md).

## Model defaults and resolved execution choices

SQLite preferences are the single durable authority for the ordinary default and optional child
default; model YAML remains a provider/model catalog. Runtime owns their current projection. Saving
a default validates the catalog reference without mutating existing ordinary/child Sessions; a new
child uses its configured child default or ordinary fallback, never its parent's current model.
The existing explicit CLI model selection behavior remains unchanged.

Bots persist a separate nullable `model_override` in schema 22. Null follows the ordinary default at
each subsequent execution preparation, while explicit configuration remains independent. The Session
config holds the resolved model; the original Bot creation spec remains an immutable retry identity,
not the source of current follow intent. Old Bots migrate their actual model to an explicit override.
Generic session model changes on a Bot also set that override in the same transaction. Active runs
retain their prepared Models/session snapshot, and changes reuse continuation invalidation boundaries.
When a configured model later disappears, execution preparation retains the existing ordinary-default
fallback without silently converting the child/Bot choice into follow mode. New invalid choices are
rejected. Model defaults do not broadcast project changes; consumers explicitly refresh the catalog
and defaults. See [protocol v12](PROTOCOL.md) and [offline migration](MIGRATING.md).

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
A scoped subscription supplies fresh server facts independently. Cached content stays visible during
resubscription, but commands require a live scope. Model catalogs are independent of navigation.

Typed browser recovery lives in one IndexedDB `ash-recovery` / `recovery` store through `idb`;
lightweight preferences remain in localStorage. Updates compare persisted revisions, with tombstones
preventing stale writers from recreating cleared records. Required transactions finish before new RPCs;
creation transfers, send confirmation/draft cleanup and branch-result draft/acknowledgement each commit
atomically. Legacy recovery sources are removed only after successful migration and never override a
current record. Unknown outcomes retain their original identities, and reconnect does not replay an
offline queue. Closing a tab is only a best-effort flush; local storage is not a server backup.
New-project model selection belongs to its recoverable draft, not the global default. First creation
freezes the chosen local-or-global model in the retry identity; existing sessions keep their own model.
See [Web storage](web/README.md) and [migration boundaries](MIGRATING.md) for failure and upgrade rules.

Workspace panels receive explicit targets and keep passive state with their owning view. Components
and resource requests load on first display; leaving the view releases mounted effects and scopes.
A bound panel can observe another session without changing its owner. Shared scope reference counts,
reconnect and obsolete callback rejection belong to the subscription manager. New view/panel state
has no persistence layer; existing command identities and draft storage retain their contracts.

Projects/project/session scopes share one bounded observation FIFO. Session snapshots contain the latest
history page, FIFO queue head, an active public baseline, branch cursors, related Agent summaries and bounded
communication previews. Public MessageView preserves complete loaded text and bounded tool previews; it excludes provider
state, tool arguments, tool result content and image bytes. Pages select at most 20 headers before one batch of public Parts;
8 MiB per-message and 12 MiB per-page budgets shorten contiguous pages or return an identified error.

The browser requests five history messages initially, then fills a short viewport with serial five-message
pages after content mounts. Near-top prefetch keeps the visible anchor stable; filling stops once the
viewport is full. Client page sizes remain within the host's 20-message and byte limits.

History/queue/communication/detail RPCs acknowledge acceptance; their baselines arrive only through the
same observation stream as subsequent updates. Runtime flushes pending updates, captures a page and registers
its explicit range at one serial boundary. Cancelling a queued read yields one error and no range. Range
release is idempotent and does not release overlapping or independently active baselines. Branch changes
send bounded replacement snapshots. Page positions follow ancestry, including inherited Fork prefixes.

SessionView carries a 160-character StepPreview, never a full Part. Cards render plain text; full Markdown,
arguments and explicit result disclosures belong to the conversation. Overview publication follows step,
phase, confirmation and lifecycle changes, not text/usage tokens. No overview timer or per-card history scope
exists. Tool summaries are derived by one App rule, including navigation destinations; Web only translates.

Clients share message/page facts, observation ownership and a bounded tool-result cache. Panes independently
own visibility, scroll, focus, selections and disclosure state. Confirmed Part identities and unchanged input
objects remain stable. Offscreen pages can be evicted with range release while mounted/selected content and
active messages remain protected. Reconnect validates service identity and fresh baselines; anchor pages
restore reading and explicit gap reads reconnect retained segments. Unknown-submit verification retries
the idempotent `session/send` with its saved branch, message ID, input and original mode; it never infers
the submitted mode from later promotion. Only observation updates install message facts, so a potentially
older command response cannot replace the live projection.

Tool results are requested only for expanded near-visible disclosures, shared across panes, and promoted
on Part confirmation without rereading. Retractions invalidate late responses. Attachments and file patches
use session/message/part-or-position ownership, never arbitrary resource paths. These read paths cannot
activate execution, select branches, consume queues or alter model context. No replay log, ACK window,
generic JSON patch or second mutable execution mirror is introduced.

Archive affects navigation only. Permanent deletion cancels/joins the selected Agent scope and
atomically deletes its sessions, branches and messages. Other sessions keep independent copies
and delivered messages, whose provenance may refer to deleted records. Shutdown cancels/joins,
drains necessary commits, closes resources and Store, then releases the directory lock.

Agent display status is a coarse hint derived by the shared Web agent-status module from Session
facts. Sidebar, Agent summaries and board filters use the same idle/running/waiting judgment.
The latest Part supplies a useful hint; parallel tools do not require an exact aggregate state.

### 会话概览读取

`SessionView.current_step` 使用 App 层的 `StepPreview`，从活动 Part 或所选分支头派生，不新增持久事实。
各字符串最多 160 个 Unicode 字符，工具仅公开名称、阶段及既有 Agent 请求等待提示。
Store 在 SQL 中选择有界字段，不读取 Provider 列或恢复图片；结果正文与公开 payload 已物理分列，
预览 JSON 提取不再解析工具结果。
Web DTO 机械转换预览；卡片使用纯文本，完整 Markdown、工具参数与输出在会话面板展示。

### 消息正文与过程范围

公开 MessageView 由消息概览和 outside Parts 组成；完整执行事实只在模型/持久化边界还原。
存储先选择消息及过程位置和字节预算，再按选中身份读取公开 payload；不以全量公开 Parts 再切片。
ProcessCursor 绑定会话、消息和确认边界；ProcessRange 表示已加载区间，沿用现有观察注册和 FIFO。
Runtime 对观察者按概览与过程范围投影增量，释放后清理身份跟踪，Confirm 不重读正文。
前端共用 Projection 中唯一 Part 事实；每个面板的 reader 声明过程需求，关闭后卸载重组件和嵌套详情。
已确认过程页复用字节缓存，临时内容在失去需求或断线后失效；阅读锚点、跟随与折叠状态属于面板。

### 工具预览与详情边界

Tool::preview 提供有界的 ToolPreview；Tool::finish_preview 只在成功后补充执行事实。
内置工具在各自模块定义资源和摘要，MCP 使用通用有界摘要；instructions 包装器转发两个钩子。
Edit 的实际增删行数在文件工作线程生成，不在 Runtime 或浏览器重算。
前端只按 file/edit/url/session 能力渲染与跳转，不维护内置工具名分支。

message_parts.payload 只含预览，input_payload 和 result_payload 分别保存完整输入和输出；
内部读取还原完整 Part。公开 SQLite 投影不选择这两列、Provider 或图片 BLOB，读取预算按预览计量。
活动参数仅在 Engine/Runtime 私有状态中组装，生成参数的片段不作为公开 Append 发布。
session/toolInput 与 session/toolResult 分别校验 SessionId/MessageId/PartId，正文可见且展开才读取。
两类读取共享四并发和 32 MiB 缓存，按 Part 身份确认、撤回与重连；已加载内容在本次展开期间
保持节点和高度，收起释放需求。Read 合并保持调用顺序，按各行可见性激活，避免一次展开读取整组。

## Unified execution input

InputMode controls scheduling; InputOrigin records trusted provenance. Neither is inferred from text.
The Runtime grants bounded inbox batches to an Open execution and owns its unconfirmed reservations.
The engine builds and validates a candidate State, commits an independent Received Part with local
input identities, then installs the candidate. SQLite atomically confirms Parts, consumption and usage.
ToolOutput carries only the tool's own output. Normal completion closes receiving through the same
serialized Runtime; Inject input never authorizes idle dispatch. See [COLLABORATION.md](COLLABORATION.md).

A Summary can cover a complete historical execution or a confirmed Part prefix of the current one.
The latter records both MessageId and PartId; restoration replaces the covered prefix with summary
and a continuation input, restores the effective Context baseline, and replays the uncovered tail.
Copy remaps both cursor identities. Unconfirmed received inputs are never included in a summary.

## Project terminals

`ash-app` owns project terminal identities and a private tmux socket namespace derived from the
canonical data directory. tmux owns the Shell, screen and history; terminal lists come from live
tmux sessions, without a second SQLite registry. Explicit creation supplies a `TerminalId`; repeating
creation of a live identity returns that session. List and attach never create a Shell.

`ash-web` owns only attach-client PTYs and WebSocket forwarding. Disconnect, refresh, project switches
and App shutdown release the attach client, leaving the tmux session alive. Reap the attach client
before dropping portable-pty's writer, whose Drop otherwise sends newline/EOF to the Shell.
Explicit terminal stop kills the exact project's session; a natural Shell exit also removes it.
Archiving a project and deleting/archiving Agent sessions preserve terminals. The current project
remove operation archives; a future permanent project deletion must end its terminals before deleting
the project. Host/container/tmux-server termination does not replay commands or rebuild sessions.
