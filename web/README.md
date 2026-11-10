# Ash Web client

The production client uses Message/Part with shared Branch cursors.
Architecture is in [DESIGN.md](../DESIGN.md). The breaking data boundary is in [MIGRATING.md](../MIGRATING.md).

The session sidebar's Debug tab keeps its branch filter, disclosures and scroll position with the
owning workspace. Its read-only `session/debugMessages` index covers all branches and detached
inputs, in bounded pages. Expanding a record reads public message/Part facts through the shared
observation; tool inputs and results load on disclosure. Provider continuation, context baselines
and image bytes remain outside these public facts. New messages offer an explicit refresh without
moving the current reader. Run `npm --prefix web run test:debug` against an isolated browser fixture.

`web/` is a SolidJS + strict TypeScript client built with Vite. Kobalte supplies unstyled
accessible buttons, text and number fields, file pickers, menus, dialogs/drawers, collapsibles, tabs,
toggles, alerts, toasts and the context meter; Lucide icons are compiled as inline SVG. Component CSS
Modules and semantic CSS variables preserve the custom appearance and system/light/dark themes.
App-authored controls use Kobalte and the existing shared wrappers (`IconButton`, `FormField`,
`SelectField`, `CheckField`, `Tooltip`) rather than parallel native controls or hand-written interaction
protocols. Style shared semantic classes/variables for global appearance changes; Kobalte itself is
unstyled. Browser-only plumbing (such as clipboard fallback elements) and specialized virtual trees,
node-preserving transcript placement and resize/scroll mechanics remain separate from generic controls.

Navigation uses Solid Router with resource paths: `/` is the workspace home, `/projects/:id`
represents a project's local draft, and `/sessions/:id` identifies a durable conversation.
The router owns browser history and direct page entry; the store and `SessionView` retain server
facts and local interaction state across route changes. The Rust asset fallback serves the embedded
application shell for these page paths while keeping API and asset errors as 404 responses.
Startup resolves the current browser location after project snapshots load. The selected project
is derived from the current `SessionView`; it has no separate selection state.
Sidebar preferences are browser-local: project collapse and manually expanded Agent trees use
separate per-entity keys. The displayed session count is temporary and resets to six on collapse. Each sidebar owns its interaction state and
restores saved preferences when mounted; changes are not synchronized between tabs. Confirmed
session deletions remove their preferences, while archived projects and sessions retain theirs.
The selected Agent's ancestry can be revealed without changing the saved expansion preference.

All runtime resources are local: scripts, CSS, selected Shiki grammars and both code
themes, xterm.js and its fit/link/WebGL addons. Terminals prefer WebGL, with DOM rendering
as a fallback, and distribute the unused cell space evenly through dynamic padding.
There are no CDN imports, remote icon/font requests or WASM downloads. Rust's build
script builds the frontend and embeds every generated asset (including lazy chunks) in the
binary. Running the binary needs neither Node nor a checkout/resource directory.
Cargo stages frontend sources and installs dependencies under its own `OUT_DIR/frontend`, leaving
the development server's `web/node_modules` untouched. An installation stamp contains both package
manifests; missing or changed contents trigger `npm ci`, including after a lockfile switch.

Frontend development requires Node 22.12+ (or another version supported by the pinned tooling)
and npm. `npm ci` installs the exact lockfile; all direct dependencies were pinned to the latest
stable registry versions when this migration was made. Versions stay explicit rather than
using floating `latest` dependencies in production.

With [go-task](https://taskfile.dev/docs/installation) installed, run `task dev` from the
repository root. It installs dependencies when the package manifests change, then starts
the Rust API on `127.0.0.1:8081` and Vite on `0.0.0.0:5178`. Open
`http://127.0.0.1:5178`; Vite proxies API and WebSocket requests to the backend. Press
Ctrl+C to stop both services. Frontend changes hot reload; restart after Rust changes.
Use `task dev WEB_PORT=5179 API_PORT=8082` to override ports, or run `task dev:backend`
and `task dev:frontend` separately. For a breaking schema switch, pass
`DATA_DIR=/path/to/new-data` to `task dev` / `task dev:backend`.

`task preview` builds and serves only the production frontend on `0.0.0.0:5178`.
It proxies `/api` and `/rpc` to the existing API on `127.0.0.1:8081` and does not
start the backend. Use `WEB_PORT` and `API_PORT` to override these ports.

The equivalent manual commands (run Vite and Cargo in separate terminals) are:

```sh
npm --prefix web ci
npm --prefix web run dev       # 0.0.0.0:5173, proxies /api and /rpc to 127.0.0.1:8081
npm --prefix web run build     # strict typecheck and production assets in ignored web/dist/
npm --prefix web run preview   # serves web/dist and proxies the same API
cargo run -p ash-cli -- --data-dir /path/to/new-data web --port 8081
```

Cargo automatically runs the frontend build when sources/configuration change; on a clean
checkout it runs `npm ci` first. Vite development has hot reload; embedded production updates
require rebuilding/restarting Ash. Cargo builds its embedded assets in its own OUT_DIR,
so independent frontend builds cannot delete Rust compilation inputs. Runtime asset responses restrict resources to this origin,
revalidate HTML/bootstrap, and cache content-hashed chunks immutably.

The source stays flat: `protocol.ts` is generated from the explicit Rust DTOs in
`ash-web/src/dto.rs` and imported directly. `state.ts` owns canonical facts by identity,
`rpc.ts` owns one JSON-RPC WebSocket. `subscriptions.ts` shares and releases scoped observations,
rejects obsolete callbacks, and derives synchronization readiness. `controller.ts` owns selection and
business operations; selecting a conversation performs no network request itself. `actions.ts` connects components to those operations. There is no session REST/SSE fallback
or periodic status query. Vite proxies both `/rpc` and resource `/api` requests, including PTYs.

`session-view.ts` creates in-memory state for visited project inputs and server sessions.
Each project has one new-session input; its SessionId is null until creation succeeds.
Inputs are stored by `project/sessionId`, with an empty session segment for the project's
new-session input. Only the first send allocates a destination SessionId and persists the complete
creation request; uncertain retries reuse its parameters even if the default model changes.
Creation moves the same view, workspace and current input to the
server session, then clears the creation request and frees the project's new-session slot.
Each view owns its input and pending operations; reading position belongs to its pane, and
server facts remain solely in `state.ts`. Returning to a cached session displays its transcript immediately; sending
waits for its current subscription, while drafting remains available offline. Model catalogs load
on connection, after local model changes, and when opening the model selector. Default-model and
model-configuration changes do not broadcast to other clients; they read on their next load or selector open.
Submissions keep their originating session when the user navigates away; navigation only controls
which pane receives route and feedback updates.
The first visit restores its local draft and pending request identities in either layout.
Drafts use only `ash.input.<project>/<session>`; legacy `ash.draft.*` keys are neither restored nor deleted.
The only submission-mode compatibility is at local recovery: a pre-v10 `ash.uncertain.*` record
without mode restores as `steer`, preserving its original request identity. New records always save
mode explicitly. Retain this normalization while upgrading existing browser storage is supported;
remove it only at an explicit storage reset/version boundary that handles unresolved submissions
without silently retrying them as Followup. It is not a server wire fallback.
`preferences.ts` owns browser storage access; creating a view does not import application state.
Navigation prepares session views before publishing pane targets; rendering only reads prepared views.
If transferring an input to its server session fails, the original input and creation request remain
available; navigation reports the failure and restores the address to the current pane.
The composer uses CSS `field-sizing: content` with responsive height limits, so existing text
resizes with its pane without JavaScript measurements.

The session and Agent board surfaces have separate layouts under the shared project navigation.
The sidebar has two collapsible sections: “最近” lists sessions globally, while “项目” groups
sessions by project. Sidebar rows have no project-name subtitles or status counts.
The board shows recent cards above project groups. Project headings retain a new-session `+` entry
(including empty projects) and share the sidebar's project context menu. New sessions open the same
per-project draft and `SessionPane` in the board's right sidebar at `/board/projects/:id`, without
leaving the board. First send promotes that view in place to `/board/sessions/:id`; switching to the
session list or reloading retains the shared draft. Recent and project cards share
the sidebar's rename, copy, archive and delete context menu, including keyboard access via Shift+F10.
Run `npm run test:board-actions` against an isolated browser fixture with `ASH_WEB_TEST_PROJECT` set
to verify these persistent operations. `npm run test:board` also covers narrow-screen draft drawers,
creation across layout switches, stale copy completions and live menu availability using controlled RPC.
Recent sections initially show six sessions with a more button, as do project lists.
Each group resets its displayed range to six when
collapsed; the selected session remains included. Extra rows are not restored after remount. The
sidebar (including project groups and child-Agent subtrees) and the board use the same ordering:
running or stopping sessions first, then descending `updated_at` with stable ID ties. The board
information panel's Agent tree instead uses ascending `created_at` with stable ID ties, so execution
activity never moves a node. Unread notifications do not affect ordering. Project lists follow the
backend's saved order: initially oldest-added first, with new projects appended. Drag a sidebar
project title directly, or use the project menu's move-up/down actions; `project/reorder` saves after
updating the local order. A 10px movement threshold distinguishes dragging from ordinary clicks,
which still toggle the group. On touch screens, swipe session rows or sidebar whitespace to scroll;
swiping a project title reorders it without a hold delay. Holding the title still opens its context
menu; dragging cancels that long press without toggling the group.
Only sorting is disabled while saving; failure restores the prior order without reverting concurrent
metadata changes or dropping newly received projects. Reordering is not broadcast: other clients
keep their current order until refresh/reconnect. Reopening an archived project retains its saved
position. Session activity and the selected project do not reorder projects. Dragging uses
`@thisbeyond/solid-dnd` for drag/drop registration and overlays, with a movement-threshold sensor
and explicit cancellation cleanup. `npm run test:project-order` verifies persistence and
refresh-only updates across two clients against an isolated browser fixture (use a Vite URL).
Collapse preferences are local and independent per surface. The board shows unarchived root Agents. “显示子 Agent” includes child Agents
and is off by default; the choice is saved with the other board filters. Filters never add implicit
parent matches. Board totals and recent/project unread and running counts use only the filtered Agents,
before the display limit; hidden children are excluded. Card footers separately summarize descendants.
Selecting a card opens its conversation in the board's right sidebar.
Cards have a fixed 13.5rem height, fill their grid columns and prefer at least 20rem of width.
The title and status badge share one row; the badge combines a visual indicator, explicit label and semantic color.
Running uses a small CSS opacity-only breathing dot (2.4s cycle); other states keep static icons.
Reduced-motion users see a static dot. The animation has no JavaScript timer or layout changes.
Status badges reuse theme colors: violet for running, green for completion, amber for waiting,
limits and interruptions, red for failure, and neutral gray for idle, stopping and cancellation.
Card backgrounds and borders do not breathe; the selected card retains its accent border.
An active run takes precedence over its previous result, while inactive cards distinguish completion,
failure, cancellation, interruption and output limits. The footer shows the model, current execution
elapsed time, child Agent totals/running counts, queued inputs and cumulative output tokens, without
repeating the project name. Elapsed time uses the server's `active_started_at`, includes tool execution
and waiting, ticks locally once per second and disappears when execution ends; metadata updates and
reconnects do not restart it. Child counts include all unarchived descendants, even when child cards
are hidden by board filters. Long model names are ellipsized and available on hover; statistics wrap
within the footer.
Current-step text is a clipped, five-line plain-text preview without nested scrolling or expandable
controls; the footer stays aligned as output changes. Tool previews intentionally contain only a name
and execution phase, not their arguments or results; select the card to read those in its conversation.
The board itself scrolls when more cards need to be shown.
Unread results are browser-memory state: execution starts do not mark unread, completed results do.
Internal compaction and branch switches do not generate unread results. A foreground, focused page
clears unread only when the conversation pane is visible, including the board preview. Hidden tabs
and collapsed rails retain unread; refreshing resets it. Reading does not change `updated_at`.
`updated_at` changes only when a new Followup or Steer is enqueued, regardless of its origin (human or
Agent); Inject, execution completion, recovery and reads keep the existing value.
Descendant counts do not change a parent Agent's own execution state or stored activity time.
The board reuses the session workspace's information, file, Git and opened resource tabs, adding
only a conversation tab; links open resources as tabs instead of an embedded conversation preview.
Both layouts use `WorkspaceTabs`, `WorkspaceContents` and `WorkspaceHeaderMenu`, and become a
drawer on narrow screens. `PanelSidebar` shares rail/drawer and tab-bar chrome, `PanelTab` shares
selectable/closable tabs with the terminal dock, and `SidebarToggle` shares navigation controls.
The conversation stays mounted while switching tabs. Agent links in the board's information panels
continue previewing in the board. The conversation has no separate open/close toolbar; the shared
sidebar controls hide the rail or drawer, and session navigation opens the session layout.
Opening an Agent selects its conversation before resource links
select their target tab; entering the session layout selects a resource tab if needed. There is no
conversation resource type, layout registry or additional backend state. The session layout keeps
its bottom terminal dock.

`panels.ts` creates a workspace with explicit session and directory targets. `WorkspacePanel`
receives that workspace, and `WorkspaceContext` passes its owner to links inside panel content.
Panels load their code and mount on first display. Switching sessions unmounts the old sidebar
and releases its subscriptions and requests; passive browser state (tabs, file selection, tree
expansion, split ratio and preview mode) remains with its panel instance. No extra persistence or
background components are used for visited sessions. Layout widths remain application preferences;
PTYs retain their existing project lifecycle.

The server initially returns at most 20 history messages, constrained by byte budgets. After loading
more than the 40-message local rendering window, `MessageList` keeps measured message shells in natural flow and mounts bodies near the viewport. Focused
or selected messages stay mounted; disclosure and nested scroll state belong to the pane.
One size observer measures message bodies; their heights stay local to the list, and width or
font changes invalidate them. Size updates apply together in an animation frame. Process steps
retain their DOM and use `content-visibility` with measured heights, refreshed when the line
width changes. Browser find only sees mounted message bodies in windowed history;
message navigation explicitly reveals its target. `npm run test:scroll` checks these reading
behaviors with mocked RPC, alongside `test:history` and `test:render`.

`Conversation` owns its viewport and return-to-bottom button together. `conversation-scroll.ts`
combines pane/session reading intent with viewport measurements: target changes request restoration,
size changes schedule tail placement, and reader scrolls save their position and following choice.
One animation frame reads the latest target and applies pending message navigation before restoration
or passive following. `Conversation` loads the required history range and discards navigation targets
absent from a loaded path; `MessageList.mount` materializes the target without scrolling. The controller
centers it within its own viewport through the same marked assignment used for restoration and following,
so delayed scroll events do not change reading intent. Hidden viewports defer placement and
do not overwrite saved reading state. Button visibility is reactive measured state, not a shared DOM
class. Message updates reach scrolling through layout measurement rather than a separate global
conversation subscription. `ScrollArea` owns only native scrolling, size observation and its overlay
thumb; it has no session or tail-following policy. Nested viewports use native scroll chaining:
while the inner viewport can scroll, wheel intent stays local; at its boundary, a new wheel gesture
can scroll the enclosing viewport. Wheel input is never canceled or manually forwarded. Only panel
and modal boundaries contain overscroll. `test:scroll-area` checks this shared behavior.

User and Agent inputs share a six-line `ScrollArea`, preserving plain text, full-copy content and
pane-local reading positions. Short inputs retain their natural height; final assistant answers are
not capped. Run `node input-scroll.test.js` against Vite to check input scrolling and restoration.

Application keybindings live in `src/shortcuts.ts`; matching, tooltips, command hints and
shortcut help share that table. Components register command callbacks with a scope and an
`enabled` accessor, and unregister them with `onCleanup`. `workspace-shortcuts.ts` owns
the single keyboard listener, overlay guards and scope resolution through
`data-shortcut-scope`. The selected file/Git browser handles `toggleNavigation` inside
the workspace, including its tab strip; other areas fall back to the global sidebar action.
Buttons call the same functions directly. To change a shortcut everywhere, edit its binding
in the table, including any alternate bindings.
Keyboard events inside sandboxed HTML/web preview iframes stay in those documents;
application shortcuts resume when focus returns to the surrounding workspace controls.

## Host and client semantics

Domain access needs no backend hostname configuration. The backend retains its same-origin checks:
when Origin is present it must use HTTP(S) and match Host, and `Sec-Fetch-Site: cross-site` is rejected.
A reverse proxy must preserve the browser's Host and Origin; forwarded-host headers are not trusted.
Vite's `allowedHosts` remains a separate frontend development-server check. The backend defaults to
binding all interfaces, and these checks neither authenticate clients nor prevent DNS rebinding;
restrict network access or use an authenticated proxy for remote use.

Projects and Session facts live in the host's SQLite database and are shared across clients.
Open an existing server directory to register it. Removing it archives navigation; reopening its
canonical path restores the registration. A new conversation stays a per-project browser draft
until the first nonempty send. The client saves draft, create/copy destination identity and exact
submission MessageId and BranchId before network calls; reconnect does not automatically submit business commands.

One host owns each data directory. A second CLI/Web host fails rather than becoming read-only.
Idle Sessions have no resident Agent. A new durable Input enables their work. Background pages
keep the shared connection for live status and completion notifications. Ordinary reconnect attempts are finite and backed off;
manual refresh can reconnect again. Disconnect does not cancel accepted execution or resume a
stopped queue.

The first time the platform opens, it requests browser notification permission once.
Granting enables completion alerts; denying or dismissing remembers that choice and does not ask again.
Blocked or unsupported browsers are not asked. Settings → Notifications can change the choice later.
The existing project observations detect completion and failure without opening session detail stores.
The focused conversation, child Agents, manual cancellation and initial history do not notify.
Overlapping scopes share canonical state, and notification tags coalesce alerts across tabs.
A small Service Worker displays notifications and opens their session through the existing router;
it does not intercept requests or cache resources. HTTPS (or localhost) and browser notification support
are required. The page must remain open; server Web Push for closed pages is not implemented.

The client subscribes to the project registry and complete project summaries. A Session snapshot
contains a bounded recent-history page, the first queue page, branch cursors, lightweight active
message and Agent/communication summaries, and configuration/usage. Earlier history, additional queue
items, communication previews and process Parts load through scoped page requests. Full tool inputs
and results load on disclosure. Snapshots, pages and later changes install through the same
observation stream; project scopes do not load message bodies.

One client owner manages subscriptions for current and bound Agent panels, shares identical scopes
and restores every still-used scope after reconnect. Components render state; they do not own model
streams or separate recovery loops. Replacement snapshots and old-connection isolation restore
observed ranges without business-command retries; confirmed history can be retained and needed
ranges recovered by anchor rather than downloading the whole conversation.

Message baselines carry public state, overview and the Parts required by their loaded ranges;
MessageUpdate operations update those facts without replacing every Part on each event. The host
keeps confirmed Parts durable and streams a temporary tail; retries and cancellation replace that
tail with confirmed content. Stable MessageId/PartId identities preserve unchanged DOM and Markdown
prefix nodes. Shared client facts and byte-bounded caches represent loaded content, not the complete
server history. Releasing a range can evict unused cached content; expanding it reads it again while
pane-local anchors and disclosures remain. Public attachment references are complete; image bytes,
private provider continuation and credentials stay on the host. Queue order fields use decimal
strings and BigInt.

Running assistant messages show animated Working/Thinking text followed by elapsed time, input/output
tokens, tool count and average generation speed, separated by dots. Metrics use compact k/m/b units; usage updates follow the
provider's reporting cadence. Zero or unavailable metrics stay hidden. A live Thinking block opens in a six-line
tail-following viewport, ticks its own duration each second, and collapses when text or a tool starts. Manual collapse
during thinking stays closed; opening it after thinking stays open. Successful completion shows
Worked with the final elapsed time from the execution timestamps, including tool and retry time.
A `preserved` prefix is not a completed run: it shows no Worked label, elapsed time or
usage-derived metrics.
Worked keeps the running label's size and uses the statistics' quiet color without animation.
Running tool names share the same three-second text sweep; completed tools return to their normal style.
Reduced motion disables the animation, and forced colors keeps
the animated text visible. Cancellation retains the execution's usage and shows Cancel.

Current text/thinking, every unfinished tool call, and running compaction remain outside the process
fold. Completed steps and user receipts share one chronological process window per assistant Message;
receipts fold with that window, rather than splitting it into separate segments. If there is no
collapsible process content, receipts remain visible. The process defaults to open during execution
and shows its latest content. It collapses when the Message finishes; the final answer stays outside.
Each pane retains the window's reading position and anchor. Only reader activity selects a restoration
anchor; saving or disposing the window does not count as reader activity. Paging earlier steps pauses
that window's tail following.
Manual open/closed choices survive updates and remounts within the same execution state.
Moving parts reuses their DOM and highlighted code; Text
stops streaming Markdown repair as soon as its own block completes, even while later work is running. It
uses normal body styling outside and compact process styling inside. Native `Element.moveBefore`
preserves focus; selection boundary nodes, offsets and direction are restored around moves. Process scrolling stays capped
at eighteen lines or 54% of the dynamic viewport height, whichever is smaller, with an overlay scrollbar.
Opening a process reveals its tail without flashing the top.
Both manual and automatic compaction show the same live summary block and elapsed timer. Success
folds the summary; its Markdown content is indented like internal Thinking content while keeping
summary-specific status styling. Failure and cancellation keep a visible result. Summary progress is not a percentage,
and unsuccessful compaction never discards history. `npm run test:process` covers these transitions.

Completed AI replies, including historical messages, offer copying of their last Text part.
An empty or whitespace-only last Text never falls back to an earlier Text. Only the latest
completed assistant reply offers regeneration. Running replies mount no action bar; completed
action bars remain in normal layout flow and reveal buttons on hover or keyboard focus
(always visible on touch devices). `npm run test:messages` covers these rules and layout stability.

Copy physically duplicates all durable branches and messages into an independent new Session,
remaps internal references and clears provider continuation. Fork adds a Branch cursor in the same
Session without copying history. Regenerate forks before the triggering input and sends a new
input. Editing a claimed input forks before it; editing a consumed input forks after its
execution's parent and materializes exactly the confirmed prefix through that input's receipt,
with fresh IDs, no provider, zero usage and a `preserved` result that is not a run (start and
finish times are equal, so no duration is inferred). The receipt keeps only inputs preceding the
edited one, and an empty prefix materializes no assistant message. The original input and its
Delivery stay unchanged; editing restores only the text/image draft without sending.
Original branch queues stay on their branch. Switching an active branch validates before cancelling,
waits for execution to finish, then publishes a complete path snapshot to every observing client.
Saved destination SessionId/BranchId/MessageId identities make uncertain results retryable without
duplicating work. Neither reads nor subscriptions activate execution.

Undo/Redo and history-head mutation are removed. Withdraw remains for unclaimed
Pending user inputs. Stop waits for root cancellation and preserves Pending; resume is explicit.
Pending user messages appear in an ordered, scrollable list above the composer. Each can be
cancelled independently without changing the local draft; only claimed inputs enter the transcript.
Archiving hides sessions from navigation; settings can unarchive or permanently delete them.
Deleting a session also deletes its Agent children. File/shell effects are unaffected by conversation copying.

See [PROTOCOL.md](../PROTOCOL.md) for the wire contract and
[DESIGN.md](../DESIGN.md) for ownership, transactions and copying rules.

## Workspace resources and presentation

Explorer/Git/configuration resources stay on same-origin HTTP; terminal PTYs use their separate
WebSocket route. A working directory resolves relative paths, not permissions. Absolute files and
files outside the project remain readable under process permissions, with regular-file checks,
size bounds and cancellation. File/Git trees and independently closable bound file/web/diff panels
retain their own owners. Terminal tabs live in the bottom dock; hiding a tab keeps its shell,
while closing the tab or connection reaps it. PTY exit and transport failure are distinct.

Tool headers stay on one line and show only the core parameter, stretched across the remaining width. Text fades only when it reaches that edge; short text stays sharp.
Agent calls keep the tool name concise and put a one-line session preview underneath; status, usage and open stay collapsed.
Hover labels to see their full text.
Grouped Read paths wrap when they exceed the available width; a name fades only at that edge.
Failed calls mark the tool name in red; activate the tool name to expand the error.
Successful Read/Write/Edit/WebFetch calls use
their file, diff or web target directly. Tools without a dedicated target and failed calls expand
to show input above output in compact sections, with keyboard controls. All tool headers keep
the same plain text appearance, including while expanded.
WebFetch labels decode Unicode URL text while preserving the navigation target.
Edit paths open an independent diff of that call's replacement fragments. Git status controls
belong to the navigation pane; the adjacent diff owns its own header and display controls.
Diff line counts appear in that header alongside the file title, outside the scrolling content.
Diff titles show project-relative paths with counts immediately after the filename. Headers stay
on one line; paths clip beneath the statistics and actions when space is limited. The diff scope
label stays vertically aligned with the action buttons.

Kobalte handles menus, dialogs and focus. Markdown uses Marked, Remend, DOMPurify and local Shiki
chunks. Each Markdown instance projects top-level blocks: stable verbatim prefixes at blank-line
boundaries are retained, while two content tokens remain available for tail grammar changes. Lists
and quotes remain atomic. Definitions trigger full-document lexing so forward and nested references
resolve immediately. Remend still runs on the original whole source (its repairs can cross blank
lines); a changed repaired prefix invalidates the frozen projection. Completion performs a final
unrepaired parse without remounting unchanged blocks. Long active lists/code blocks and documents
with reference definitions may still require whole-tail/document parsing; this is not a fully
incremental CommonMark parser or an all-input linear-time guarantee.
Solid keeps the semantic block nodes as direct children of `.markdown`, without layout wrappers.
Only changed block HTML enters the prefix-preserving DOM patcher. Code blocks own their copy controls,
serialized async highlighter and optional diagram, including inside lists/quotes; grammar changes
replace only that code card. A code append retains the highlighted prefix until new tokens arrive.
Fenced `mermaid` blocks render diagrams with a locally bundled, lazy-loaded renderer as soon as the
actual fence closes, or when their Text finishes. The code toolbar switches
between diagram and source; copying always keeps the original source. Invalid diagrams keep readable
code and show an inline error. Themes update diagrams live. Host-controlled strict security settings
cannot be overridden by diagram directives/frontmatter. Rendering runs in a hidden local document
whose CSP blocks network resources; sanitized SVG is displayed in image context, not inlined into
the page, so diagram CSS cannot fetch resources or affect the application. HTML labels, images,
links and click handlers are not installed. The source remains available as the textual alternative.
Themes and ordered system-font preferences apply live,
persist locally and synchronize across tabs. Navigation, forms and prose share a sans-serif stack;
code, diffs and terminals use a separate monospace stack. Inputs indicate focus through their
surface color without adding borders; keyboard navigation keeps visible control focus. No remote font download is needed. Settings edit
model/provider and MCP/skill configuration. Saved models update the live catalog; later executions use the new model and extension configuration while active executions retain their current environment. Skills can be installed from Git into the current project or user skill directory and reloaded without restarting.

## Verification

```sh
npm --prefix web run format:check
npm --prefix web run typecheck
npm --prefix web test
npm --prefix web run build
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

Start the real isolated fixture in another terminal:

```sh
cargo run -p ash-web --example browser_fixture
```

It prints JSON containing `url`, a temporary `project` directory, `project_id` and `session_id`.
SQLite, App, Runtime and the production router are real; only the model client is deterministic.
The `hold` prompt remains active until explicitly stopped; `fail` produces a deterministic failed Message. The fixture uses no external model API
or user credentials. Ctrl+C closes the host and removes its temporary data. Set
`ASH_WEB_FIXTURE_PORT=8096` for another port. Use a fresh fixture for a complete suite run.

Install a Playwright Chromium browser, then set the printed values in the test environment:

```sh
export ASH_WEB_TEST_URL=http://127.0.0.1:8092
export ASH_WEB_TEST_PROJECT=/tmp/ash-browser-EXAMPLE/workspace
# Optional: export ASH_WEB_BROWSER_PATH=/path/to/chromium
npm --prefix web run test:browser
npm --prefix web run test:images
npm --prefix web run test:controller
npm --prefix web run test:notifications
npm --prefix web run test:session
npm --prefix web run test:reconnect
npm --prefix web run test:stability
npm --prefix web run test:branches
npm --prefix web run test:queue
npm --prefix web run test:ui
npm --prefix web run test:commands
npm --prefix web run test:tooltip
npm --prefix web run test:render
npm --prefix web run test:markdown-stream
npm --prefix web run test:mermaid
npm --prefix web run test:tools
npm --prefix web run test:tool-input
npm --prefix web run test:panels
npm --prefix web run test:workspace
npm --prefix web run test:terminal
npm --prefix web run test:settings
npm --prefix web run test:fonts
npm --prefix web run test:theme
```

`test:browser` verifies durable drafts, two real clients, repeated identical text, withdraw,
stop/reload/resume, Fork/restart and source preservation. `test:session` verifies durable request
identity before transmission, a committed send with its response lost across page reload, Copy UI,
archiving/deletion, failed-input draft refill and bound Agent reconnect. Rust tests cover
full snapshots and transactional copying.
`test:images` covers upload/paste/drop, image-only messages, draft recovery, editing and regeneration.
`test:composer` also checks resizing an existing draft, retaining an observed submission until its
exact send response confirms the original identity, and preserving a fresh identical draft through
repeated confirmation pushes. It covers creation recovery with the original model,
failed input transfers followed by session navigation, board preview or browser history changes,
and starting another project input before an already opened creation receives its reply.
`test:controller` covers stale model responses, branch/copy recovery ownership, known copy failure cleanup,
input immediately after switching sessions, isolated composer updates without custom resize tasks during typing,
deferred draft persistence with page-exit saving, direct board-entry draft restoration, and attachment isolation after deleting a session.
It also checks that delayed automatic submission-check failures belong only to the visible primary
or board-preview owner, without clearing drafts or replaying the request when returning to a session.
`test:notifications` uses full Chromium with browser notification permissions and a real Service Worker;
it verifies delivery, quiet cases, duplicate scopes, click routing, snapshot recovery and settings.
Chromium Headless Shell always denies notifications and cannot run this test.
`test:reconnect` withdraws queued input through another client while offline and verifies snapshot recovery preserves the transcript, selection and draft.
`test:tool-input` checks complete preparing previews with a waiting-for-execution detail state, raw malformed input and copying, plus
retained tool cards, input nodes, copy-button focus, selection and expansion through running/completion
in both themes and viewport sizes.
It mocks RPC and can run against Vite without a backend fixture.
Render/theme/font tests intercept the current WebSocket DTO, without REST/SSE emulation.
Workspace/settings tests keep real resource APIs, Git and PTY IO. Settings requires a fresh, separate
fixture: it deliberately replaces model and extension configuration, and checks that the backend's
sole project matches the printed temporary directory before any writes. When using Vite, set
`ASH_WEB_API_URL` to that fixture's printed URL **before starting Vite**, use `--strictPort`, and
confirm the actual listening port; `ASH_WEB_TEST_PROJECT` alone does not isolate a proxy's backend.
Screenshots go into ignored `tmp/`.

`test:commands` and `test:tooltip` mock RPC and can run against Vite without a backend fixture.
They cover command selection identity, IME, keyboard navigation, focus, overlay dismissal,
disabled controls and responsive layouts.

`test:markdown-stream` uses mock RPC with real Solid components and can run against Vite without a backend.
It covers same-Text append/completion, retained highlighted spans and selections, closed-fence Mermaid,
source/copy state, list/table transitions, late reference definitions, and stale async replacement.
Unit projection tests compare whole-document output at each character boundary and exercise mixed
grammar chunks; a lexer-call assertion verifies that frozen prose stays outside later Marked calls.

`test:stability` checks retained DOM nodes, focus, selections and scroll positions during session
status updates, input processing, tab reconnection, command search and streamed output.

`test:branches` checks edit response/snapshot ordering, retained history nodes and reading position,
draft restoration, blocked concurrent submissions, deletion before a delayed reply, newer observed
history, and failed or uncertain requests with mocked RPC.

Regenerate the browser contract after editing Rust DTOs:

```sh
cargo run -p ash-web --example export_protocol
```

The exporter formats its output with the locked Prettier version. The Rust contract test formats
the generated declarations and compares the complete file with checked-in `protocol.ts`.

For a small concurrency/idle smoke measurement, start the fixture with `--release`, then run
`npm --prefix web run test:concurrency` with the same URL/project variables. It opens 1 and 10
clients with independent Sessions, waits for terminal events and checks that idle scopes stay silent.
On Linux, `ASH_WEB_FIXTURE_PID` additionally reports host RSS and idle CPU ticks. These local
measurements include the fixture model's deliberate delay and are not a production latency SLA.

`test:history`, `test:composer`, `test:controller`, `test:scroll`, `test:board-navigation`,
`test:debug`, `test:process-pagination`, `test:process-ranges`, `test:promotion`, `test:receipt`,
`test:receipt-stream` and `test:scroll-area` use Vite source-module imports for internal state checks.
Run these against a Vite development URL; an embedded production server does not serve `/src/*.ts`.
For suites that require real backend IO, point `ASH_WEB_API_URL` at the isolated fixture before
starting Vite. Mock-only suites need no backend. Other browser suites can use the embedded fixture
URL directly. Run `test:settings` after suites that depend on the fixture model catalog, because it
intentionally edits that isolated catalog.

The Web handshake is protocol v11 with a service instance UUID. Subscribe returns only its ID;
initial snapshots, read pages and updates share the observation stream. Session history and queue
pages contain at most 20 messages; the UI initially requests five history messages, fills a short viewport
with additional five-message pages, and prefetches near the top while preserving the reading anchor.
Loaded text remains complete. Tool parameters and results are fetched
only for expanded near-visible disclosures and shared across panes. Images use owned attachment URLs.
Runtime sends typed message operations, not cumulative transcript replacements. Overview cards render
bounded plain-text StepPreview without Markdown, images, full parameters or tool results.

The shared projection retains recent pages within 48 MiB / 240 messages / 96 ranges, protecting mounted
content, selections, pane anchors and active execution. Tool results use four concurrent reads and a
32 MiB cache; closing disclosures allows eviction. Reconnect validates fresh baselines and restores
anchors without fetching the complete transcript. Missing segments have an explicit fill action.
See [PROTOCOL.md](../PROTOCOL.md) for budgets and read/cancellation/range ownership.

DTO export can run without embedding the frontend, avoiding a generated-types/build cycle:
`cargo run -p ash-web --no-default-features --example export_protocol`. Normal binaries embed production
resources by default. The API-only feature is for tooling and does not serve UI resources.

`cargo run --release -p ash-web --no-default-features --example read_profile -- 2000` builds an isolated
SQLite/real-RPC fixture and prints wire bytes, read latency, process RSS and streamed publication metrics.
It never opens the user data directory. The synthetic profile requests five history messages, matching the UI.
`read_profile --copy /tmp/migrated-data` profiles a migrated SQLite copy; adding `--serve` serves only that
copy for browser measurement until Ctrl+C. Copies must be under the temporary directory.
Browser fixture tests support `ASH_WEB_BROWSER_PATH` for an installed Chromium. Use the Vite-required
suite list above for source-module checks; pagination, progressive-history and large-message suites
can use production assets.

工具详情使用协议 v11：历史和流式消息只含 ToolPreview；点击工具名展开完整参数与输出，点击旁边资源打开文件、历史 Edit、网页或 Agent。无独立详情箭头。
输入/输出分别由 session/toolInput、session/toolResult 获取，共享并发、容量与 Part 生命周期校验；折叠不请求，合并 Read 按行可见性加载。
Preparing 已有完整调用和有界预览；展开显示等待执行，尚不读取完整输入。执行阶段不等于参数生成阶段。
归档使用 `session/setArchived { session_id, archived, expected_revision }`，旧 `setMark` 不再接受。
Context 支持 instructions、skill_catalog、active_skill、mcp_catalog、section 与 environment。
Section 以 source/key 标识，null 撤销、空字符串保留为空正文；Environment 展示宿主记录的历史环境。
内部 frozen ContextRecord、baseline system 和 ResponseEnd/ContinuationReset 不进入公开 DTO。
当前 SQLite schema 20 使用 `scripts/migrate-schema20.py` 离线转换 schema 19；历史信息重建限制见 MIGRATING.md。
旧 Agents 概览仅由历史 schema 16 离线迁移保留为 Text。

Run `node web/prompt-context.test.js` against an isolated Vite URL (`ASH_WEB_TEST_URL`) to check
Section/Environment disclosures, historical environment values and retained context DOM/focus after later replies.

### Unified input (protocol v11)

Inputs expose typed `mode` and `origin`; provider role `user` does not imply a human author.
`send` requires an explicit `mode` (followup, steer or inject); `session/promote` promotes a queued
followup within the current execution. `updated_at` follows only new Followup and Steer inputs
(any origin): it is set to the later of the stored and enqueue times, never recalculated from history.
Inject, execution completion, recovery and reads leave it unchanged.
Every input with an `origin` renders as a user bubble. The prefix comes only from `origin` and `mode`:
a human followup has none, a human steer is labeled 补充, and agent, finished, or cancelled origins are
a clickable source session. Placement in a process receipt or the queue does not add another label.
`Received` process records reference canonical local messages and load them with `session/inputs`.
The collaboration panel loads an expanded input with `session/detail`. Tool results contain only tool
output and metadata. Context updates are one-line summaries in the process, not user bubbles.
The six collaboration tools are documented in [COLLABORATION.md](../COLLABORATION.md).
Run `npm run test:unified-input` with the same isolated fixture/browser environment as the other
browser tests to check input loading, source links and answer DOM continuity.

### Conversation process pagination (protocol v11)

Initial messages contain explicit overview facts and directly visible Parts. Expanding a process reads at most
50 Parts with a 256 KiB target; one larger Part occupies its own page up to the 8 MiB hard limit.
Process pages and visible output share Part identities. Confirm does not download bodies again.
Closing the last pane reader releases process demand and heavy components; confirmed pages remain in the
existing byte cache. A disconnected running range retains its immutable prefix and restores from the reading anchor.

Run `npm run test:process-pagination` against the isolated Vite/host fixture. Its thousand-step matrix checks
initial bytes and DOM, bounded requests, screen anchors, cached reopening, outside node identity and selection
on desktop/narrow viewports in both themes. `test:process`, `test:thinking` and `test:disclosures` cover live lifecycles.
