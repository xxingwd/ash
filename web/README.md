# Ash Web client

The production client uses Message/Part with shared Branch cursors.
Implementation and breaking-switch details are recorded in [todo2.md](../todo2.md) and [MIGRATING.md](../MIGRATING.md).

`web/` is a SolidJS + strict TypeScript client built with Vite. Kobalte supplies unstyled
accessible buttons, text fields, menus, dialogs/drawers, collapsibles, tabs, toggles, alerts,
toasts and the context meter; Lucide icons are compiled as inline SVG. Component CSS Modules and semantic
CSS variables preserve the custom appearance and system/light/dark themes.

All runtime resources are local: scripts, CSS, selected Shiki grammars and both code
themes, xterm.js and its fit/link/WebGL addons. Terminals prefer WebGL, with DOM rendering
as a fallback, and distribute the unused cell space evenly through dynamic padding.
There are no CDN imports, remote icon/font requests or WASM downloads. Rust's build
script builds the frontend and embeds every generated asset (including lazy chunks) in the
binary. Running the binary needs neither Node nor a checkout/resource directory.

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

The equivalent manual commands (run Vite and Cargo in separate terminals) are:

```sh
npm --prefix web ci
npm --prefix web run dev       # 0.0.0.0:5173, proxies /api and /rpc to 127.0.0.1:8081
npm --prefix web run build     # strict typecheck and production assets in ignored web/dist/
cargo run -p ash-cli -- --data-dir /path/to/new-data web --port 8081
```

Cargo automatically runs the frontend build when sources/configuration change; on a clean
checkout it runs `npm ci` first. Vite development has hot reload; embedded production updates
require rebuilding/restarting Ash. Cargo builds its embedded assets in its own OUT_DIR,
so independent frontend builds cannot delete Rust compilation inputs. Runtime asset responses restrict resources to this origin,
revalidate HTML/bootstrap, and cache content-hashed chunks immutably.

The source stays flat: `protocol.ts` is generated from the explicit Rust DTOs in
`ash-web/src/dto.rs` and imported directly. `state.ts` owns canonical facts by identity,
`rpc.ts` owns one JSON-RPC WebSocket, and `controller.ts` owns subscriptions, navigation and local
drafts. `actions.ts` connects components to those operations. There is no session REST/SSE fallback
or periodic status query. Vite proxies both `/rpc` and resource `/api` requests, including PTYs.

## Host and client semantics

Projects and Session facts live in the host's SQLite database and are shared across clients.
Open an existing server directory to register it. Removing it archives navigation; reopening its
canonical path restores the registration. A new conversation stays a per-project browser draft
until the first nonempty send. The client saves draft, create/copy destination identity and exact
submission MessageId and BranchId before network calls; reconnect does not automatically submit business commands.

One host owns each data directory. A second CLI/Web host fails rather than becoming read-only.
Idle Sessions have no resident Agent. A new durable Input enables their work. Background pages
disconnect; foreground pages resnapshot. Ordinary reconnect attempts are finite and backed off;
manual refresh can reconnect again. Disconnect does not cancel accepted execution or resume a
stopped queue.

The client subscribes to the project registry, complete project summaries and complete
Session state. A Session snapshot contains the selected Message path and queue, all Branch cursors,
marks/configuration/usage and related Agent/communication state. Later changes directly
update the canonical Store. No page/content query or separate collaboration subscription is
required to finish hydration. There is no fixed project eviction or silent record cutoff.

One client owner manages subscriptions for current and bound Agent panels, shares identical scopes
and restores every still-used scope after reconnect. Components render state; they do not own model
streams or separate recovery loops. Complete replacement snapshots and old-connection isolation
provide recovery without event replay or business-command retries.

Each message upsert replaces the complete public Message, including its Parts array. The host
keeps confirmed Parts durable and streams a temporary tail; retries and cancellation replace that
tail with confirmed content. Stable MessageId/PartId identities preserve unchanged DOM and Markdown
prefix nodes. Rendering may window DOM nodes, but must not evict facts or truncate history to fit
a byte budget. Public attachments are complete; private provider continuation and credentials stay
on the host. Queue order fields use decimal strings and BigInt.

Copy physically duplicates all durable branches and messages into an independent new Session,
remaps internal references and clears provider continuation. Fork adds a Branch cursor in the same
Session without copying history. Regenerate forks before the triggering input and sends a new
input; editing a sent user message forks before it and restores its text/image draft without sending.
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

Tool headers stay on one line and truncate long commands, parameters and paths with an ellipsis.
Hover labels to see their full text; no fading is applied.
Grouped Read paths scroll horizontally when they exceed the available width, keeping file links distinct.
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

Kobalte handles menus, dialogs and focus. Markdown uses DOMPurify, local syntax-highlighting chunks
and a small prefix-preserving DOM patcher. Themes and ordered system-font preferences apply live,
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
npm --prefix web run test:session
npm --prefix web run test:reconnect
npm --prefix web run test:stability
npm --prefix web run test:queue
npm --prefix web run test:ui
npm --prefix web run test:render
npm --prefix web run test:tools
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
full state beyond previous cutoffs and transactional copying; see N01–N12 in todo.md.
`test:images` covers upload/paste/drop, image-only messages, draft recovery, editing and regeneration.
`test:reconnect` withdraws queued input through another client while offline and verifies snapshot recovery preserves the transcript, selection and draft.
Render/theme/font tests intercept the current WebSocket DTO, without REST/SSE emulation.
Workspace/settings tests keep real resource APIs, Git and PTY IO. Run settings last or on a separate
fixture: it deliberately changes the model catalog. Screenshots go into ignored `tmp/`.

`test:stability` checks retained DOM nodes, focus, selections and scroll positions during session
status updates, input processing, tab reconnection, command search and streamed output.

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
