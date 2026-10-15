# Ash Web client

`web/` is a SolidJS + strict TypeScript client built with Vite. Kobalte supplies unstyled
accessible buttons, text fields, menus, dialogs/drawers, collapsibles, tabs, toggles, alerts,
toasts and the context meter; Lucide icons are compiled as inline SVG. Component CSS Modules and semantic
CSS variables preserve the custom appearance and system/light/dark themes.

All runtime resources are local: scripts, CSS, selected Shiki grammars and both code
themes, xterm.js and its fit/link addons. There are no CDN imports, remote icon/font requests or WASM downloads. Rust's build
script builds the frontend and embeds every generated asset (including lazy chunks) in the
binary. Running the binary needs neither Node nor a checkout/resource directory.

Frontend development requires Node 22.12+ (or another version supported by the pinned tooling)
and npm. `npm ci` installs the exact lockfile; all direct dependencies were pinned to the latest
stable registry versions when this migration was made. Versions stay explicit rather than
using floating `latest` dependencies in production.

```sh
npm --prefix web ci
npm --prefix web run dev       # 0.0.0.0:5173, proxies /api to 127.0.0.1:8081
npm --prefix web run build     # strict typecheck and production assets in ignored web/dist/
cargo run -p ash-cli -- web --port 8081
```

Cargo automatically runs the frontend build when sources/configuration change; on a clean
checkout it runs `npm ci` first. Vite development has hot reload; embedded production updates
require rebuilding/restarting Ash. Runtime asset responses restrict resources to this origin,
revalidate HTML/bootstrap, and cache content-hashed chunks immutably.

The source is intentionally flat: `types.ts` defines wire contracts, `state.ts` handles replay,
`controller.ts` owns HTTP/SSE, session transactions and transcript scroll anchoring.
`actions.ts` exposes those operations to components; `components/` owns rendering and interaction.
`layout.ts` owns sidebar dimensions and visibility. `inspector.ts` is a small typed preview
entry point; `workspace-api.ts` and abortable resources handle project IO without touching
session transactions. Explorer, Git, preview and terminal views are independent components.
The Rust `workspace` module supplies read-only file/Git resources, while `terminal` owns PTY
connections. Neither requires a live agent. File previews reuse the tools crate's regular-file
checks, size limits and cancellation, preserving absolute paths and paths outside the project.
Dialogs, drawers and feedback use Solid signals in `overlays.ts`, while form validation lives in
the project dialog. Kobalte handles menu positioning/navigation, modal focus isolation,
dismissal and disclosure semantics. Markdown code actions also mount real Solid/Kobalte buttons.
Typed state transactions publish Solid signals; keyed project/session/turn/item identities
preserve DOM and focus. Only the Markdown boundary patches rich-text DOM to preserve selections.

Run `cargo run -p ash-cli -- web --port 8080`. The default bind address is `0.0.0.0`; use
`http://127.0.0.1:8080` locally or the server IP from another machine. The Web project list starts
empty: use **Open project** to add existing server directories. The manually opened list persists
in this browser's local storage; it does not import the CLI project registry. Removing a project
from the Web sidebar removes navigation only, leaving files, history and running sessions intact.

The three columns now display real runtime data:

- Manually opened projects and saved/active root sessions.
  Clicking a project heading toggles its session list without a disclosure icon. Collapse state
  persists in this browser; each list initially shows eight with an explicit More action.
  Collapsing resets pagination to eight, with the selected older session kept visible on reopening.
  Navigation has no search input or disclosure icons. The brand and appearance menu live in the
  left sidebar header; the project heading exposes its full directory on hover. There is no global
  top bar. The conversation has its own text-only project/title header. Session rows have no
  leading icon. Sessions follow the server's most-recently-modified order,
  show no dates, and retain their DOM elements and scroll position when selection changes.
  Only execution activity shows a spinner. Completion while another session or a hidden tab is
  selected leaves a small unread dot, cleared when reading that session; history loading and read
  completions have no icon. Unread markers persist in this browser. The four most recently visited
  pages retain their component owners, transcript, history pagination, scroll position and disclosures.
  Their SSE connections remain open across navigation, preserving uncommitted streamed text;
  revisiting a retained actor does not issue another resume request. Other known active roots refresh
  their state every two seconds while the page is visible. Evicting a browser page never closes its actor.
  Project headings share one hover/focus surface with their compact + action; it appears on hover
  or keyboard focus and stays visible on touch devices. They have no session counts or remove
  buttons. The + action and Alt+N open a browser draft; only the first nonempty send creates an actor.
  Drafts persist per project across navigation/reload and stay outside the session list. Opening a saved
  session restores its actor and journal. Project/session context menus support right click, long press,
  Shift+F10, arrow keys and Escape. Project removal lives in that menu and only removes navigation.
- Settled history and the active turn, with streaming text/thoughts, committed steps, and expandable
  tool arguments/results. Markdown headings/lists/quotes, safe links and fenced code have dedicated
  typography. Reasoning stays open while it streams, showing the latest six lines in a tail that pauses when the reader scrolls up, and folds when text or a tool starts. Tools stay
  collapsed until explicitly opened; manual expansion survives subsequent updates and commits.
  Copy buttons support code, replies, tool results and Agent IDs, including LAN HTTP.
  Turn footers show recorded token usage and model generation time. Enter submits; Shift+Enter inserts a newline; IME composition never submits.
  A Kobalte model picker lives in the composer footer. Drafts choose the application default without
  creating an actor; idle sessions use `App::select_model`, preserving history and remembering the
  selection and recent models in `state.json`. Busy sessions disable switching; backend conflicts and
  persistence warnings remain visible. Provider configuration stays in `model.yaml`, without a runtime
  selection field. Runtime preferences only use `state.json`; `ash.yaml` and `model.json` are not read.
  Model choices display the configured name and provider; the routing ID stays internal.
  Suggestions fill the draft without auto-submitting; existing-session drafts persist independently.
  Alt+N opens a draft, and the sidebar opens a keyboard help dialog.
  New messages can queue behind a running turn. The send button becomes Stop during execution when
  the input is empty; typing switches it to queue a message, and stopping shows a disabled progress
  indicator. The header has no repeated usage/status subtitle; those details live in the Agent panel.
  Manual compaction lives
  in the session context menu. The composer has no duplicate project/status strip. Runtime close remains
  an API operation; the Web has no close-session control. Navigation and browser disconnects preserve
  server actors and accepted work; server shutdown drains them.
  One bounded transcript scrollport keeps the composer visible. Settled DOM nodes remain mounted
  during streaming; reader anchors survive prepending history and reconnecting. Following pauses
  when reading earlier content; Back to bottom resumes it. Long drafts grow up to a capped height.
- Root/direct-child states, queue counts, recent results and current inputs. Current root activity
  distinguishes waiting/thinking/generating/tool execution; a context usage meter uses runtime values.
  Message records link back to the owning turn in the transcript. Message records come
  from turn inputs and committed tool output `messages`; only those tool facts show consumption.
  Queued message contents are not invented from queue counts. Child execution deltas are not yet
  aggregated into the root stream. These details live in the default **信息** tab, with a compact message stream below the Agent information.
- Resizable/collapsible sidebars. Drag either divider, use arrow keys on a focused divider,
  or double-click/Home to reset its width. Dimensions persist locally and adjust to preserve
  the conversation width. On smaller screens the same panels become modal drawers.
- Right-side **信息**, **文件** and **Git** tabs. File, web and diff details open within their owning section, with a back button to the retained list and no per-file top-level tabs. Explorer reads folders lazily and keeps
  expanded folders across tab switches and refreshes; reopening a folder reuses its cached entries.
  Explorer and Git share a virtualized file tree adapted from OpenCode v2.0.28, with local file-type
  icons, selection, directory guides and arrow-key navigation. Git separates working-tree and staged
  changes, including individual untracked files, with tree/list views and change-status badges.
  Diff previews use `@pierre/diffs` for virtualized, syntax-highlighted line numbers, word changes,
  and unified/split views. Themes and every highlighting asset are bundled locally; OpenCode's MIT
  notice is included at `/licenses/opencode.txt`. Refresh reloads status. Clicking files, Markdown paths/HTTP links or
  paths in tool results opens its inline detail view. Four recent resources per section retain reading mode and scroll; switching sections and returning to the list preserve tree state. Edit calls expose their exact replacement-fragment
  diffs, including proposed changes for running/failed calls. Source uses local syntax highlighting;
  Markdown can switch between source and reading views; supported images render locally.
  Binary files show a placeholder; reads and Git output are capped at 2 MiB with 10-second deadlines.
  Web pages load in a sandboxed iframe; sites that forbid embedding can be opened externally.
- The center workspace has a resizable bottom **终端** panel with independent, closable terminal tabs.
  Opening the panel or creating a tab starts an interactive shell in the selected project using
  xterm.js and a real PTY. Input, UTF-8, terminal resizing and Ctrl+C reach the shell. Switching
  terminal tabs or hiding the panel keeps the socket and shell alive; closing a terminal tab ends it. Closing/reloading the browser or switching projects closes the connection
  and ends that shell; this is separate from the persistent agent/session lifecycle. Shell exit closes
  its tab; the last exit hides the panel. Connection failures offer retry.
  Terminal scrollback is bounded, and the server permits at most eight connections.
  Terminal colors follow the same system/light/dark appearance. The panel is closed initially.
  Ctrl+` toggles the terminal, Ctrl+J toggles the bottom panel, Ctrl+Shift+` or Ctrl+Alt+T creates
  a terminal, Ctrl+B toggles the left sidebar, and Ctrl+Alt+B toggles the right sidebar.
  On macOS the panel/sidebar shortcuts use Command. Shortcuts are listed in the sidebar menu.
- Left, conversation and right headers share a compact 40px height and aligned bottom borders (48px on touch/narrow screens).
  Resource toolbars match the 40px desktop / 48px touch header height and button sizes, with a
  subtle background and rounded selections distinguishing them from the main tabs. Git refresh aligns to the right. The terminal has a
  single tab row with no repeated status/actions; connection feedback appears only when needed,
  and shell exit removes its tab automatically.

The default appearance follows `prefers-color-scheme`, including system changes while the page is
open. Appearance settings offer a system/light/dark dropdown; explicit overrides persist in local storage and sync
between browser tabs. `theme.js` applies the preference before CSS paints. Semantic CSS color tokens
derive both built-in appearances from the supplied palette and cover native controls and code/tool cards.
Both palettes and their semantic roles live in `src/theme-config.ts`; `src/theme.ts` applies them as CSS variables.
Thinking uses a subdued text role, including Markdown headings. Tool details prioritize results,
with arguments folded behind a separate disclosure.
Appearance only exposes this dropdown and two searchable font multiselects, using installed system fonts.
There is no manual theme editor or separate syntax palette setting. Mobile navigation exposes the same project
and Agent panels with local conversation controls. No persistent connection status label is shown;
errors remain actionable notices. Drawers isolate background controls, trap keyboard focus,
and return focus to the opener on dismissal. Escape dismisses the topmost dialog before a drawer.
Touch controls use at least 44px targets; narrow landscape layouts cap drafts to preserve transcript
space. Agent/project/message updates retain the active control's focus and unchanged markup.
The welcome screen hides the empty workspace column. A selected project can use its workspace
tools before the first message creates a session. Agent information and message records share one scrollport.

Interface labels, reply text, code, tool payloads, file previews and terminals share the configured
English and Chinese font fallback order. Replies support GFM
tables, nested/ordered/task lists, emphasis and fenced code. Table/code scrollports stay within
the message column. File references in prose, inline code and Markdown links open right-side previews;
line suffixes such as `src/main.rs:42` scroll to the referenced line. Relative paths resolve against
the current project; absolute paths retain their meaning. Bare and inline-code HTTP(S) URLs also
open within the Files panel, with an external browser action when embedding is unavailable. Code blocks stay
literal, raw model HTML is escaped, and images are rendered as alt text. Changed turns patch existing content and append text suffixes to preserve
unchanged selections, code scroll positions and focused controls during streaming. Settled text does not reparse on unrelated status updates. Marked handles GFM, Remend repairs
incomplete streaming syntax for display only, DOMPurify sanitizes browser HTML, and Shiki's
stream tokenizer reuses stable code lines. Rust, JS/TS/JSX/TSX, Python, shell, JSON, HTML/CSS,
Markdown, TOML/YAML and diff grammars load from embedded chunks; unknown languages retain
plain code. Light/dark syntax colors switch without a network request. Inter's license is in
`public/fonts/OFL.txt`; npm versions and integrity hashes are in `package-lock.json`.

## Transport contract

| HTTP operation | Runtime source |
| --- | --- |
| `GET /api/projects?directory=...` | Explicit project lookup, `App::list_sessions`, `App::active_sessions` |
| `POST /api/projects` | `App::create_project` |
| `GET /api/models` | `App::current_model`, `ModelCatalog::choices` |
| `POST /api/models` | `App::select_default_model` (no actor creation) |
| `GET /api/sessions/:id/model` | `Session::configuration`, `ModelCatalog::choices` |
| `POST /api/sessions/:id/model` | `App::select_model` |
| `POST /api/sessions` | `App::new_session` |
| `POST /api/sessions/:id/resume` | `App::resume_session` |
| `GET /api/sessions/:id/view` | `App::view` |
| `GET /api/sessions/:id/events` | `Session::observe`, `App::view` |
| `POST /api/sessions/:id/messages` | `Session::submit_once` |
| `POST /api/sessions/:id/cancel` | `Session::cancel_current` |
| `POST /api/sessions/:id/compact` | `Session::compact` |
| `POST /api/sessions/:id/close` | `App::close_session` |

A project list request without a directory returns `[]`; unrelated projects are never scanned.
Project registration requires an existing directory and accepts `{"directory":"/absolute/path","name":null}`. Create/resume bodies
contain `{"directory":"/absolute/project/path"}` and require a registered project. Message bodies
contain `{"submission_id":"client-key","input":{"content":[{"Text":"inspect this project"}]}}`.
Reusing the same ID/input is safe; changing input returns HTTP 409. If a send response is lost, the
client retains the key and draft so retrying that message does not submit it twice. Opening a
session held by another process returns HTTP 409 with an actionable message. EventSource is closed
before retrying; connection recovery has at most three attempts and stops on client errors.

SSE starts with `baseline` (`view`, `summary`, settled `turns`, active input/committed steps).
Structured `session` events use a snake-case `kind` and preserve runtime payloads, including sender,
tool results and final turns. `snapshot` events replace root/child status projections, polled every
250 ms because child actors have independent notifications. A lagged stream emits `resync_required`
and closes. Reconnect replaces browser history before applying deltas; it does not cancel execution.
The frontend routes retained subscriptions to their own transcripts while switching sessions, and
closes subscriptions when a page is evicted or disconnected. It clears uncommitted previews on retry,
replaces previews with committed facts, and fetches a fresh baseline after manual compaction.

Browser requests must come from the same origin. This remains a local service without remote
authentication.

## Verification

- `npm --prefix web run typecheck` and `npm --prefix web run format:check`: strict TS and source formatting.
- `npm --prefix web test`: Vitest protocol reducer regressions (retry, duplicate commits, reconnect,
  canonical completion, compaction and consumed-message provenance).
- `cargo test -p ash-web`: HTTP, session lifetime, idempotency, SSE and project registration tests.
- Browser fixture without credentials or external model calls:
  `cargo test -p ash-web serves_browser_fixture -- --ignored --nocapture` (port 8092).
  It prints a temporary project directory; pass it as `ASH_WEB_TEST_PROJECT` to the browser test.
- With that fixture running, `npm --prefix web run test:browser` exercises themes, real API/history,
  child state, reload, safe text rendering, retry/queue/stop, compaction, close/resume, occupied
  sessions, manual project add/remove, long history anchors, streaming while reading and mobile panels.
  Install dev dependencies and a Playwright Chromium browser first. `ASH_WEB_BROWSER_PATH` can select
  an existing browser executable; `ASH_WEB_TEST_URL` can override the fixture URL. Browser screenshots
  are written under `tmp/` and remain outside version control.
- With the same fixture, `npm --prefix web run test:ui` checks project errors/loading/cancellation,
  deferred first-send creation, draft reload, creation/message failure recovery, compact desktop rows,
  project/session context menus (right click, touch hold or Shift+F10; ordinary clicks never open menus), keyboard access, stable sidebar selection,
  keyboard focus during live updates, drawer isolation and focus return, nested Escape behavior,
  light/dark text token contrast, 44px touch targets, 320/375px phones, landscape, larger text and
  reduced motion. See [UI review](UI_REVIEW.md) for findings and remaining gaps.
- `npm --prefix web run test:render` verifies the actual embedded font, GFM rendering, inert
  HTML/images, table/code scrolling and keyboard access, with light/dark/mobile screenshots. It renders real Solid replies and blocks all non-origin requests, including dynamically loaded syntax resources.
- `npm --prefix web run test:workspace` uses a temporary project to exercise drag/keyboard
  resizing, collapse, retained explorer, source/Markdown/path previews, edit/Git diffs and real
  terminal input, resizing, Ctrl+C, tab keepalive, reconnect, exit and shell cleanup. It also checks
  responsive drawers and message links. Use a fresh browser fixture for each complete suite run.

## Global settings and commands

Use Ctrl+K (Cmd+K on macOS) to search commands and recent sessions. Arrow keys select a
result, Enter runs it, and Escape closes the palette. Project refresh and terminal actions
are available here. Ctrl+, (Cmd+, on macOS), the sidebar's settings entry, and the app menu
open global settings with appearance, shortcut reference, model management and extensions.

Model management adds/removes providers, updates their API root URL and key, fetches available
models, and edits each model's protocol, display name, context window and native JSON options.
API roots follow the existing adapter convention: Ash appends `/v1/...`.
The server saves `model.yaml` in Ash's data directory. Reading settings returns `has_api_key`
instead of the saved key; a blank key field preserves existing credentials. Explicit
`{env:NAME}` references remain supported. Provider model discovery runs on the server with
a timeout and uses either the edited key or saved credentials.

Extensions save `extensions.json` in the same directory. The MCP editor supports stdio
servers with a command, JSON argument array and environment variables, enabling/disabling,
and importing the common `mcpServers` JSON format. Enabled servers connect while assembling
a project environment; their tools share the runtime's MCP connection lifetime. Skills
are discovered from built-ins, `~/.agents/skills` and the selected project's `.agents/skills`;
the settings panel controls which skill names are disabled globally. Install a skill by placing
its directory containing `SKILL.md` in one of those locations.

Restart Ash to apply model and extension configuration consistently to all sessions.
Appearance changes apply immediately and persist in the current browser. Closing settings
cancels pending browser requests; switching categories preserves form edits within that window.

Appearance includes separate English and Chinese font selections, each allowing multiple choices
in fallback order. Defaults are Cascadia Code and Microsoft YaHei. All font choices use locally
installed fonts; the app bundles and downloads no fonts. Font changes retain message nodes and sync
between browser tabs. `npm --prefix web run test:fonts` verifies these behaviors and mobile layouts.

`npm --prefix web run test:settings` exercises commands, keyboard focus, model/provider saves,
credential masking, MCP/skill settings and light/dark layouts at desktop, phone and landscape
sizes against an isolated browser fixture. `ASH_WEB_FIXTURE_ADDR=127.0.0.1:8096` can select a
fixture address when the default port is occupied; use the same address in `ASH_WEB_TEST_URL`.


Run `npm --prefix web run test:theme` with `ASH_WEB_TEST_URL` set to the dev server or browser
fixture to check compact tool output, keyboard argument disclosure, thinking colors, palette
switching, cross-tab synchronization and mobile layouts. The suite mocks API traffic and produces
light/dark and mobile screenshots in `tmp/ui-review/`.
