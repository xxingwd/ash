# Ash Web client

The browser and Ash Desktop use the same workspace, routes and RPC connection.
Only the Tauri window mounts window controls and subscribes to native update status.
The sidebar shows an update action next to Settings only when a build is available
or an update is in progress. Download confirmation and signature checks stay in Rust.

New project sessions use the current directory by default. The branch and model pickers
share a non-modal popover layout. The first row of the branch menu starts a new worktree
and becomes an inline branch name field. The second row selects the base from local and
remote-tracking refs loaded on open. Its submenu opens to the right, aligned to the
bottom of the parent menu, or above it when space is tight. Choosing a base opens the name editor and focuses it. Right and left arrows open and close the submenu without selecting. The base defaults to the current branch, or HEAD in a detached
checkout. Enter or the check button stores the base and new name in the draft.
Only drafts with a new branch show the action to return to the current branch. A missing saved base requires an explicit replacement.
Escape or clicking outside discards unsaved edits. The first `session/start` requests
the new Git worktree from the selected ref without fetching. Retries preserve the selection.
Once the session exists, its summary supplies the branch label and worktree directory for files and
Git views, including after reload. History branches remain independent.

Run `npm run check` and `npm run test:flat` from this directory for the current Item client.
The browser tests use isolated Chromium pages and intercepted RPC. See [Verification](#verification)
for the tests that also run a real App and SQLite database.

The Solid client in `web` is used by development tasks and embedded builds.
The experimental React client has been moved out of the repository.

The Web entry requires RPC 25. Inputs with source `{"kind":"plugin"}` carry the label
“自动续跑” in the queue and history. It uses Catalog and Session watches and renders Item history. Each
user or scheduled input starts a visual section. Incoming Agent messages and
completion reports join the surrounding process, including replies between
consecutive Agent handoffs. The final reply stays visible outside the
process. Expanding the process shows collaboration in Item order, with a link
to each sender and a disclosure for the full message.
The initial context baseline is private. Each later change batch contributes one process row.
Display the server-provided `context.text` as plain text in both live events and history.
History paging is independent of presentation boundaries.

In an idle ordinary root session with an empty queue, “撤回输入” moves the original
input ahead of any existing draft and focuses the end of the composer. The transcript
shows the preceding history while editing. Clearing all text and attachments restores
the original history. Only sending commits the replacement.
“重新生成” resubmits the original input when the latest completed reply and its
input are loaded together. “从这里新建会话” copies through a completed reply into
an independent session. The UI follows the catalog selection without showing a
branch picker. These operations leave files and other tool effects in place.

In the flat transcript, `Working` uses the observed active execution start. A proven
close adds the stored execution duration to the last loaded process heading.
A process spanning Agent handoffs sums the known execution durations only when
all its durations are available. A close recovered without its original monotonic clock shows
`执行耗时未知`. Reasoning durations and session timestamps cannot replace it.
Process headings show loaded collaboration message and tool call counts or describe other groups as
`思考`, `上下文压缩`, `上下文更新`, or `执行过程` for mixed content. Incomplete
groups are marked `已加载`. Confirmed successful `edit` or `write` calls with
no trusted file-effect identity show `编辑文件数未知`; arguments, previews, and
free-text results are not effect receipts.
Trusted successful write and edit receipts deduplicate by resolved file destination; an unrecorded
receipt keeps the count unknown. File and Diff actions use the current project directory.
Web previews can open without a directory. Reconnecting RPC to the same instance keeps
the selected project's resource tabs and live PTY attachment mounted.

The current isolated browser regression commands are:

- `npm run test:composer`: actual App project-to-session submission, selected model, plus the Item composer fixtures for IME, attachments, cancel, queue promotion and uncertain-write recovery.
- `npm run test:messages`: actual App historical copy, focus and streaming selection continuity, plus Item transcript history, process, reconnect and tool detail fixtures.
- `npm run test:history`: fixed-cut older Item pages while a newer response is arriving, with the same reading anchor retained.
- `npm run test:history-order`: live Item order and DOM identity survive reconnect and one fixed-cut read of the missing history, even with newer Items arriving.
- `npm run test:queue`: revision-bound pages, stale reply rejection, withdrawal without overwriting an existing draft, and promotion/recovery with the Item composer fixtures.
- `npm run test:layout`: actual `index.html` with theme and viewport initialization; light/dark, panel width persistence, keyboard resize, 150% scale, responsive breakpoints and simulated touch.
- `npm run test:mobile-overlays`: standard App with an isolated settings fixture; responsive settings, keyboard viewport, compact confirmations, Escape and focus restoration, and draft continuity.

These commands use the bundled application and intercepted Catalog/Session RPC in Chromium, not the running developer or production backend. The separate real Axum fixtures cover committed persistence and cross-window propagation. Other legacy browser commands have not all been migrated to the Item protocol.

## Session data and reading

See the [RPC contract](../PROTOCOL.md) and [wire types](src/session-wire.ts).
The workspace opens a catalog watch for projects, sessions and Bots. A session watch
binds to an exact session and branch. Reopening it replaces the observation baseline.
The overview displays the collaboration member tree. Incoming messages and completion
reports appear in the receiving session's queue and Item history.

[The client](src/session-client.ts) reads confirmed history through the observed
`history_head` and applies live events in sequence. Keep the fixed upper bound when
paging backwards. On reconnect, restore the session from the new snapshot and fetch
the missing interval. A sequence gap or overloaded session watch reopens only that
watch on a healthy connection, with up to three retries before a further valid batch.
During initial sync or catch-up, an overloaded history page is retried up to three
times on the same watch at the same cut. Exhaustion releases the watch and reports
the error. Access errors and unavailable storage stop recovery. Avoid replaying writes. Discard late results from a previous watch.

[Process groups](src/process-groups.ts) combine adjacent non-body Items.
Script notifications and background results use the existing input label 脚本 and
carry the source `parent_tool_id` in queue and history. A background child may
arrive in a later process group after the original tool has finished.
Each Code Mode child call has its own tool row and detail. Its optional `parent_tool_id`
refers to the enclosing `exec` Item ID. An expanded child shows the parent preview
from the session index. It marks an unloaded parent until its history page arrives,
preserving the child's position, focus and detail without fetching parent details.
While running, the process opens and follows its tail. Scrolling up or selecting text
pauses following. Completion folds the process and keeps its summary and the reply
visible. The last tool's name and preview identify active tool work. Tool inputs,
results and reasoning details load on demand. The process uses its own bounded
scroll area and overlay scrollbar. Individual details expand naturally inside it.
Headings, rows and expanded details share the transcript's left edge and spacing.
Reopening a completed process starts at its first loaded row. Large groups render
a window of rows while retaining focused content.

The main transcript and process viewport each own their reading position.
Load older content at the relevant reading boundary. Preserve the visible anchor
when prepending history. Offer a retry on failure. Even a small scroll away from the
bottom pauses following. Returning to the bottom resumes it. A background update must preserve the selected text and draft.

## Components

`web/` is a SolidJS + strict TypeScript client built with project-local Vite+ (Vite and Rolldown). Kobalte supplies unstyled
accessible buttons, text and number fields, file pickers, menus, dialogs/drawers, collapsibles, tabs,
toggles, alerts, toasts and the context meter; Lucide icons are compiled as inline SVG. Component CSS
Modules and semantic CSS variables preserve the custom appearance and system/light/dark themes.
The favicon and `AshLogo` share the A path in `public/favicon.svg#ash-mark`. Pending file attachments
reuse the workspace's `FileIcon`; image attachments retain thumbnails. Markdown task checks use a
trusted Lucide Check SVG without altering source text or allowing model-authored HTML. Run
`npm run test:icon-consistency` against an isolated Vite or preview URL to check these marks,
attachment removal and the distinct terminal hide/close icons in both themes and viewport sizes.
App-authored controls use Kobalte and the existing shared wrappers (`IconButton`, `FormField`,
`SelectField`, `CheckField`, `Tooltip`) rather than parallel native controls or hand-written interaction
protocols. Style shared semantic classes/variables for global appearance changes; Kobalte itself is
unstyled. Browser-only plumbing (such as clipboard fallback elements) and specialized virtual trees,
node-preserving transcript placement and resize/scroll mechanics remain separate from generic controls.

Shared UI metrics live in `src/styles.css`'s `:root`, separately from the color themes:

| Tokens | Default / role |
| --- | --- |
| `--font-size-body` / `--font-size-label` / `--font-size-caption` / `--font-size-title` | 14 / 13 / 12 / 16px at the default root size; expressed in rem |
| `--transcript-unit` / `--transcript-row-height` / `--step-gap` | One text-scaled vertical unit (`0.25rem`); ordinary assistant prose and compact row boxes use six units, with one unit between steps on narrow screens and two on desktop |
| `--control-height-compact` / `--control-height` / `--control-height-touch` | 30 / 30 / 44px minimum heights; desktop controls share the workspace's compact rhythm and content may grow |
| `--control-radius` / `--control-padding` | Compact field radius (6px) and padding (4px 8px) |
| `--field-height` / `--field-radius` / `--field-padding` | Regular inputs: 36px minimum height, 7px radius, 7px 10px padding |
| `--action-height` | Ordinary primary/secondary actions retain their 32px minimum height |
| `--field-gap` / `--space-1` … `--space-4` | Label-to-field gap; 4 / 8 / 12 / 16px spacing scale |

Use the shared size for ordinary copy, compact labels, captions and titles instead of restating its
length. Markdown headings and touch text fields keep their own roles; code uses the compact label
size with the monospace family. The transcript unit controls layout, not the manual scroll step.

Shared form composition is registered in `src/form-controls.css`. Explicit `.text-input` controls
and the input/textarea slots of the shared `.form-field` / `.dialog-field` roots own their skin;
bare native inputs (including Kobalte hidden inputs) do not receive text-field appearance. The public `.form-field` root
owns compact Kobalte input/textarea slots, the `.field-label` slot and touch sizes for `FormField`, labeled
`SelectField` and `NumberField`; `.dialog-field` owns regular short-dialog field layout. Pages must
not restyle their nested labels or inputs. Ordinary project/rename inputs retain their regular
size rather than inheriting the compact settings/Bot density. Touch inputs remain at least 44px.
Save feedback stays outside the Bot/channel body scroller, above the actions. The shared viewport bridge
keeps an already-open keyboard frame through blur until the visible viewport recovers, so actions do not
move between press and release; the application entry installs it once.
Bot feedback and input-source labels own CSS Modules;
they do not consume settings-private classes.

`SelectField` owns its trigger in `select-field.module.css`: default fields, filled `filter`
controls, submenu triggers and `outlined` compact selectors are semantic variants.
Caller classes only arrange its root.
The shared busy-text effect in `motion.css` serves execution, tool and summary labels with the same
reduced-motion and forced-color fallback. Icon buttons use their ordinary shared dimensions in settings,
without settings-ancestor appearance overrides. `IconButton.class` is additive and only arranges its
root: arbitrary layout classes retain the default `icon` skin. Existing special adapters select the
explicit `action`, `copy`, `tab` or `floating` variant instead of replacing the base skin through `class`.
These map to the established step-action, code-copy, tab-close and return-button styles; tab/floating
hosts retain their existing presence/placement ownership. This compatibility contract does not grant
arbitrary caller skin overrides. `npm run test:control-styles` runs an isolated
real-component fixture for these boundaries, live shimmer, focus geometry and reduced-motion/forced-color
fallbacks; it requires no backend.

Shared form controls, select/font menu items and settings fields consume these metrics; settings
layout stays in `src/settings.css`. Use the same tokens for the same UI roles instead of adding
page-specific size literals. Specialized transcript, code and terminal metrics retain their own
layout rules. Settings use label size (13px) for navigation, fields, item names and actions,
matching sidebar project/session names and shared buttons. Auxiliary copy uses the existing
`--font-size-caption` (12px) and `--quiet` color tokens together: settings section descriptions,
FormField descriptions, field hints, notification explanations, Skill row summaries, extension
counts, archived-session metadata, provider counts and model ID/protocol metadata. Sidebar and
welcome keyboard hints, command descriptions/footer hints, model-option provider labels and
session-group counts use the same pair. These tokens are the shared definition; consume them
in each owning component, without local opacity or
mixed-color overrides. Changing the caption scale in `styles.css` or the quiet color in
`theme-config.ts` updates consumers together. Caption-sized action buttons remain controls,
not auxiliary copy, and retain their control colors. Expanded Skill descriptions and feedback
remain 13px. Settings headings use body size (14px), while the font-preview prose retains the
conversation's 14px body size at the default scale. **Appearance → Text size (文字大小)** defaults
to 100% and accepts 50–150% with one decimal place. In-range values apply and save as you
type, including in other open tabs. Enter or leaving the field clamps out-of-range values. Type 100
to reset. Shared font sizes and the transcript row unit follow the browser's
base font size; fixed layout dimensions, touch minimums, and terminal cell sizing remain independent.
At 100%, narrow-screen settings inputs use at least 16px text; touch targets stay at least 44px.
Desktop settings keep 13px interface text and compact 30px fields (ordinary primary/secondary
actions remain 32px), but distinguish control density from
layout spacing: field labels use a 4px internal gap, field grids own 12px row / 16px column gaps,
and fields do not add outer margins. Expanded editors have 8px top / 12px bottom insets;
item rows add 4px on each side without enlarging their controls. Section headings separate
independent groups by 24px. Extension lists share light row dividers.
Desktop panels use 16px gutters (12px on phones); appearance rows use 12px vertical padding
and share a 720px maximum width with the preview. Shortcut rows use 8px vertical padding;
notification copy and actions form a 12px stack. These layout rules belong to each structure's
owner, not page-specific control-height overrides.

Model management keeps provider connections and models in one shallow group. The provider's
connection fields and model list share a left edge, separated by an 8px layout gap rather than
stacked list margins. A model heading owns discover/add actions; model editors use only an 8px
inner inset. Common model fields are ID, display name, protocol and context window. The optional
full request endpoint lives under Advanced settings with JSON parameters; a non-empty override
is also indicated in the model row, even while collapsed. Provider/model serialization, masked
keys and the explicit save contract are unchanged. These private layout rules live in
`src/components/settings-models.module.css`; shared field grids and control styles retain their
existing owners.

Extension management uses Skills and MCP tabs, defaulting to Skills. Counts live in the tab labels;
actions align to the toolbar's right edge, with Refresh followed by Add at the far right.
Refresh reads only the active tab: Skills rescans the current project's skill list without
changing enablement, connection or installer drafts; MCP rereads server configuration while
preserving same-name row identities and expansion. MCP refresh is disabled while server edits
are unsaved, but pending skill enablement does not block it or get marked saved by it.
Requests keep the existing list mounted and disable controls until completion; failures leave
the current list and drafts intact. Both panels stay mounted
while switching tabs so connection drafts, import text, the Git installer and expanded details
are retained. One shared save action persists skill enablement and MCP service configuration,
with an unsaved-changes hint until the current draft is saved; skill installation remains an
immediate operation. Skills and MCP services share `ExtensionRow`: the name/summary area
expands details and the trailing `SwitchField` independently controls enablement. MCP rows show
just the name, with configuration and removal inside the expanded body. Skills use two lines
on both desktop and phones: name/chevron and the independent switch on the first line,
followed by a single-line, ellipsized description on the second. The name and summary share
one details trigger; clicking either opens the full description below. Summary text consumes
the shared caption/quiet tokens, names use the label scale, and layout uses shared spacing
and control-height tokens: 8px vertical padding, 12px column gaps and a 4px name/summary gap.
There is no separate Expand button, and disabled skills remain readable and expandable.
Metadata updates preserve rows by skill name. Source paths, full SKILL.md content and per-tool
MCP controls are not exposed by this frontend-only layout. Private tab, toolbar, row and description styles belong to
`src/components/settings-extensions.module.css`; `SwitchField` owns its Kobalte control skin,
keyboard/focus states and touch targets in `src/components/switch-field.module.css`.
The shared save bar is portalled into the dialog's footer slot with an explicit HTML form
association, keeping it visible outside the content scroller. Switching settings categories hides
that slot without recreating the action or discarding the draft. Run
`npm --prefix web run test:extensions-refresh` against an isolated Vite or preview URL to check
refresh scope, draft/identity retention, failure handling and toolbar alignment with mocked reads.

On phones (up to 700px), settings and the project/resource modal panels fill the available viewport
without outer margins or rounded corners. Settings keep their heading and footer outside the one
content scroller; category tabs become horizontal at the same breakpoint used for keyboard navigation.
Panel geometry belongs to `src/components/drawer.module.css`, while settings own their layout in
`src/settings.css`. Both reuse the app's visible-viewport variables and safe-area insets; the keyboard
removes the bottom safe-area gap. Larger screens retain desktop dialogs and tablet side panels;
short confirmations and renaming dialogs stay compact. Run `npm --prefix web run test:mobile-overlays`
from the repository root against `ASH_WEB_TEST_URL` to check this layout with mocked RPC/settings
responses and no configuration writes.

Navigation uses Solid Router with resource paths: `/` is the workspace home, `/projects/:id`
represents a project's local draft, and `/sessions/:id` identifies a durable conversation.
The router owns browser history and direct page entry. The session directory addresses one content
store per `SessionId`, available to direct reads before draft recovery. `SessionView` shares that
store and draft/operation state across panes; scroll, disclosure and focus stay pane-local.
Writes validate their own target and prerequisites without waiting for an observation snapshot. The Rust asset fallback serves the embedded
application shell for these page paths while keeping API and asset errors as 404 responses.
A direct conversation route uses its own observation metadata, including the listed owning project,
without waiting for the sidebar registry or other project session lists. The pane takes over the same
subscription and shares the target session's direct history queries. Missing sessions stay at their requested
URL with an empty state; transport errors provide a retry. The board mounts before its saved preview
is ready. Project session lists load independently, as direct reads. The selected project is
derived from the current `SessionView`; it has no separate selection state.
Sidebar preferences are browser-local: project collapse and manually expanded Agent trees use
separate per-entity keys. The displayed session count is temporary and resets to six on collapse. Each sidebar owns its interaction state and
restores saved preferences when mounted; changes are not synchronized between tabs. Confirmed
session deletions remove their preferences, while archived projects and sessions retain theirs.
The selected Agent's ancestry can be revealed without changing the saved expansion preference.

Desktop sidebars can be resized up to 35% of the viewport on the left and 50% on the right.
Minimum widths remain 200px and 280px, and the shared width budget leaves the conversation at least
360px. Default widths are still 240px and 360px. Saved pixel widths are clamped when the window
resizes; narrow-screen drawers do not overwrite desktop preferences. Run `npm run test:layout`
for the isolated browser regression covering these limits and draft continuity.

All runtime resources are local: scripts, CSS, selected Shiki grammars and both code
themes, xterm.js and its fit/link/WebGL addons. Terminals prefer WebGL, with DOM rendering
as a fallback, and distribute the unused cell space evenly through dynamic padding.
There are no CDN imports, remote icon/font requests or WASM downloads. Rust's build
script builds the frontend and embeds every generated asset (including lazy chunks) in the
binary. Running the binary needs neither Node nor a checkout/resource directory.
Cargo stages frontend sources and installs dependencies under its own `OUT_DIR/frontend`, leaving
the development server's `web/node_modules` untouched. An installation stamp contains both package
manifests; missing or changed contents trigger `npm ci`, including after a lockfile switch.

Frontend development uses Node 26 (matching CI) and npm. The pinned tools also support
Node ^22.22.2 or ^24.15.0. `npm ci` installs the exact lockfile; no global `vp` is needed.
Vite+ supplies dev/build/preview, Vitest, Oxlint with type-aware checking, and Oxfmt.
Stylelint remains the CSS checker. Keep the `vite` alias/override aligned with `vite-plus`
and the `vitest` override aligned with `vp toolchain vitest`. Source imports use `vite-plus`
and `vite-plus/test`; do not install separate formatter, TypeScript CLI or test-runner versions.

### Local checks and CI

Run from the repository root:

```sh
npm ci --prefix web
npm --prefix web run lint          # Oxlint + component boundaries + Stylelint
npm --prefix web run format:check  # Oxfmt, read-only
npm --prefix web run check         # lint + format + unit/rule tests + typecheck/build
```

`npm --prefix web run format` applies formatting; lint never rewrites files. The npm `check`
script combines `vp check --deny-warnings`, CSS lint, unit/rule tests and production build.
`npm run typecheck` is a direct alias for `vp check --no-fmt --no-lint --deny-warnings`.
Run checks in the source checkout, not Cargo's gitignored staging directory. `npm run build`
and Cargo's embedded-UI build only run `vp build`: they transpile and bundle without a TS
quality gate. Run `npm --prefix web run check` before merging or publishing; both PR and release
workflows execute that command in the source checkout. Formatting settings and lint/type-check
options live in `vite.config.ts`, with no custom type-check wrapper or parallel formatter config.

Correctness and type-aware lint rules are enabled. The scoped `no-unassigned-vars` exemption
for TSX recognizes compiler-assigned Solid refs; enumerated tests exempt `unbound-method`
where assertions inspect mocks or save prototype methods for an explicit `.call(this)`.
Other exceptions must remain local and justified, not broaden these scopes.

`lint/component-rules.js` rejects cross-component private CSS Module imports, business imports
from the explicitly registered shared controls, and inline appearance declarations. Inline styles
are restricted to enumerated dynamic geometry, with a local virtual-tree indentation exception;
`DiffViewer.style` is a domain layout prop, not CSS. Register new shared controls in that rule's
classification rather than assuming the flat component directory establishes a boundary.
`stylelint.config.js` rejects literal theme colors (including functions/named colors), unauthorized
`!important`, module ID selectors and invalid CSS. Declaration-level exceptions specify their
file, selector, property, value and at-rule scope. Drawer geometry no longer requires display
`!important` overrides. Do not expand exceptions to silence new errors.
CSS disable comments cannot bypass these policies.

These checks do not infer all CSS ownership, detect every class-based penetration or validate
spacing Token usage; those still require review. Existing global component styles and module
`:global` class hooks have not been fully migrated. Runtime styles hidden in prop spreads or
imperative DOM/library APIs also require review. Rule regression tests run with `npm test`.

`.github/workflows/frontend.yml` is reusable and runs for PRs or manual dispatch. It executes
the same `check` script, embedded-build staging tests and real Chromium Solid HMR, Select and
ScrollArea regressions. On main pushes, the release workflow calls it instead of starting a
duplicate standalone frontend run.
These browser fixtures use isolated temporary/local servers and no backend data. HMR preserves
the document and unedited parent state; edited components reinitialize local state according to
Solid Refresh semantics. Run `npm --prefix web run test:toolchain` to exercise this contract.
Other backend/browser suites remain explicit, not implicitly covered by `check`. The release
job depends on the reusable frontend job succeeding, including its browser regressions; failure
or cancellation prevents Rust tests, packaging and publishing. To block merges, configure GitHub's
branch rules to require **Frontend / check**; a workflow file alone does not enable branch protection.


### Development and build

The equivalent manual commands (run Vite and Cargo in separate terminals) are:

```sh
npm --prefix web ci
npm --prefix web run dev       # 0.0.0.0:5173, proxies /api and /rpc to 127.0.0.1:8081
npm --prefix web run check     # format/lint/type checks, tests and production build
npm --prefix web run build     # bundle only: production assets in ignored web/dist/
npm --prefix web run preview   # serves web/dist and proxies the same API
cargo run -p ash-cli -- --data-dir /path/to/new-data web --port 8081
```

Cargo automatically runs the frontend build when sources/configuration change; on a clean
checkout it runs `npm ci` first. Vite development has hot reload; embedded production updates
require rebuilding/restarting Ash. Cargo builds its embedded assets in its own OUT_DIR,
so independent frontend builds cannot delete Rust compilation inputs. Runtime asset responses restrict resources to this origin,
revalidate HTML/bootstrap, and cache content-hashed chunks immutably.

The Web client uses the [generated types](src/protocol.ts) and
[session types](src/session-wire.ts). Vite proxies `/rpc` and `/api` to the backend.

Never point write-capable browser tests at a user data directory or running user service.

The workspace owns project and branch drafts. Each pane owns its reading position.
The browser persists only `flatDraft` and `copy` records in IndexedDB. Old keys remain untouched.
Before sending, the draft stores the exact start or send request with its input identity.
Unknown outcomes require an explicit retry using that request. Reconnecting does not replay it.

Each write checks the revision and updates one record in one transaction. A stale page must
reconcile its changes before saving. A confirmed session deletion clears that session's branch
drafts and copy request while preserving revision markers. Project drafts remain independent.

Run `npm run test:recovery` to exercise competing writers and deletion in Chromium.
`src/recovery.test.ts` covers transaction aborts, quota errors, corruption and large attachments.

Project drafts store the main model and optional child model even before the user types.
The first `session/start` freezes both choices for retries and applies them before any tool runs.
Successful submission clears the session-specific child choice and keeps the project's main choice.
Model settings offer separate ordinary and optional child defaults, persisted in
SQLite preferences through `model/defaults` / `model/setDefault` / `model/setChildDefault`, not duplicated
in provider YAML. Clearing the child choice follows the ordinary default. Saving defaults does not
rewrite existing ordinary sessions or children. A new child resolves the child default independently
of its parent's chosen model.

The composer opens one model menu. Project drafts, ordinary roots and Bots have adjacent main and child tabs with
one visible list. Both tabs reserve six option rows, capped by the available viewport height.
Only the list scrolls. With more than six models both tabs support filtering by model and provider. The branch submenu likewise offers a search field above six options. When there are existing children, the session name and the child selector
occupy the same space above their respective lists. The child tab sets the root's default for future agents through
`session/setChildModel` or targets one existing direct child through `session/setModel` after
checking its own revision. A null child choice restores the global policy. Changing the Bot's
main model persists an explicit override. Bot management can reset `configuration.model` to
null to follow the ordinary default on the next execution. A pending injected completion
report alone leaves the picker available in idle sessions.
Creating a view does not import application state; rendering only reads prepared views.
If transferring an input to its server session fails, the original input and creation request remain
available; navigation reports the failure and restores the address to the current pane.
The composer uses CSS `field-sizing: content` with responsive height limits, so existing text
resizes with its pane without JavaScript measurements.

The session and Agent board surfaces have separate layouts under the shared project navigation.
The sidebar has two collapsible sections: “最近” lists sessions globally, while “项目” groups
sessions by project. Sidebar headings omit status counts. Individual sessions show activity and unread indicators.
Ordinary session titles use up to 100 characters of the first nonblank user text. A manual rename takes precedence.
The board shows recent cards above project groups. Project headings retain a new-session `+` entry
(including empty projects) and share the sidebar's project context menu. New sessions open the same
per-project draft and `SessionPane` in the board's right sidebar at `/board/projects/:id`, without
leaving the board. First send promotes that view in place to `/board/sessions/:id`; switching to the
session list or reloading retains the shared draft. Recent and project cards share
the sidebar's rename, copy, archive and delete context menu, including keyboard access via Shift+F10.
Run `npm run test:board` for workspace navigation and shared menus with controlled RPC.
Recent sections initially show six sessions with a more button, as do project lists.
In the sidebar's project groups, a root session's context menu can archive it and all roots below it
in the complete project list, including rows behind “更多会话”. The confirmation fixes the IDs and
revisions before submission; `session/archiveBatch` commits them together or leaves them unchanged.
The action neither crosses project boundaries nor archives child Agents. Archived sessions can be
restored individually in Settings.
Each group resets its displayed range to six when collapsed. The sidebar's “最近” follows
activity, not selection: opening an older session in a project neither adds it here nor expands
its Agent tree here. If activity pushes a focused Recent row out of range, it keeps its slot during updates
while focused. Project lists and board groups still keep the selected session in range.
Extra rows are not restored after remount. The
sidebar and the board use the same ordering:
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
expansion, split ratio and preview mode) remains with its panel instance. The transcript cache
does not keep background workspace panels, Composer instances, or terminal docks. Layout widths remain application preferences;
PTYs retain their existing project lifecycle.

History loads older Items through a fixed upper bound. `npm run test:history` checks
that new replies leave the visible anchor in place during pagination.

The primary conversation scrolls vertically. Keep panel and modal scrolling local.
Use overlay scrollbars so a change in scroll range leaves content width unchanged.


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

## Raw file preview and downloads

Conversation file links support Chinese names in prose, inline code and Markdown links.
Markdown and HTML open in reading mode by default. A `path:line` or `path:line:column` link
opens source at the requested line, ignoring the column. Repeated jumps reuse the same file tab
and content. Manual scrolling stops position adjustments for wrapped lines.

`workspace-api.ts` uses one encoded URL builder for `/api/workspace/file`. Preview returns raw bytes,
not JSON/Base64: text is bounded to 2 MiB by declared and actually read bytes, with strict UTF-8/binary
recognition and cancellation on overflow. Images use direct URLs after a header probe; the server
enforces the same actual preview limit on the image request too. Both responses use no-store, so an
explicit refresh can reload mutable content; zero duplicate transfer is not promised.

HTML preview remains in a sandboxed iframe. Raw HTML/SVG responses additionally carry CSP sandbox
without allow-same-origin and nosniff, preventing trusted app-origin execution even when navigated.
Failed, binary and oversized previews still offer native downloads. `download=1` keeps original bytes,
a safe UTF-8 filename and length, and streams bounded chunks without the preview size or overall
10-second deadline; open timeout, shutdown cancellation and disconnect release remain enforced.

The preview ResourceHeader, Explorer file-row action and Kobalte file menu share `FileDownload` /
`FileDownloadMenu`. Browser anchors own streaming and save/cancel UI; the app never buffers a complete
download into a Blob. Downloading does not select a different file or rebuild a ready preview/tree,
and pointer activation preserves the current text selection and focus. Ready detail entries retain
nodes/reading state; switching away from unfinished details removes those entries and aborts their
request, while selecting the same target does not start redundant IO.

Registered project validation and existing path semantics are shared: absolute/outside paths and
ordinary symlinks remain allowed; directories, FIFOs and devices are rejected, not treated as a
sandbox. Directory ZIP, Range, multi-select download management and a browser full-file cache are
not part of this change. The raw response replaces the previous HTTP JSON contract, so deploy frontend
and backend together. Run `npm run test:file-download` against an isolated browser fixture for actual
saved bytes/filenames, sandbox, loading cancellation, DOM/focus/selection, keyboard and touch targets.

## Host and client semantics

A Windows Tauri window loads the same frontend and `/rpc` connection as the browser. The embedded
service defaults to `127.0.0.1:8787` and accepts its listen address as Host. To serve it behind a proxy,
configure `--proxy-host` with the public hostname and port, if present. Standalone `ash web` defaults
to `0.0.0.0:8080` and relies on the deployment's access controls.
Both modes require an HTTP(S) Origin matching Host when Origin is present and reject
`Sec-Fetch-Site: cross-site`. The reverse proxy preserves Host and Origin and authenticates HTTP
and WebSocket clients. Vite's `allowedHosts` applies to its development server.
See [Ash Desktop](../crates/ash-desktop/README.md).

Projects and Session facts live in the host's SQLite database and are shared across clients.
Open an existing server directory to register it. Removing it archives navigation; reopening its
canonical path restores the registration. A new conversation stays a per-project browser draft
until the first nonempty send. The client saves draft, create/copy destination identity and exact
submission MessageId and BranchId before network calls; reconnect does not automatically submit business commands.

One service host owns each data directory. Use `--connect` to open a desktop window for an existing
host. Drafts and preferences saved in browser storage are scoped to the client profile and origin.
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
waits for execution to finish, then publishes the selected branch metadata; observing clients read the new path.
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
Adjacent Read calls are grouped from their running state, not merged only on completion. Each path
keeps its own stable call identity, busy/failure state and click target for that call's input/output/error.
Only failed paths turn red. Other resource tools retain their file, diff or web targets; failed calls
expand their details. Group labels keep the same plain text appearance while expanded.
WebFetch labels decode Unicode URL text while preserving the navigation target.
Edit paths open an independent diff of that call's replacement fragments. Git status controls
belong to the navigation pane; the adjacent diff owns its own header and display controls.
Diff line counts appear in that header alongside the file title, outside the scrolling content.
Diff titles show project-relative paths with counts immediately after the filename. Headers stay
on one line; paths clip beneath the statistics and actions when space is limited. The diff scope
label stays vertically aligned with the action buttons.

Kobalte handles menus, dialogs and focus. Markdown uses Marked, Remend, DOMPurify and local Shiki
chunks. HTTP(S) Markdown images and sent image attachments open the same lazy-loaded PhotoSwipe
viewer, with zoom/pan, message-local navigation, keyboard controls and focus restoration without
scrolling. Markdown image requests (including the viewer) use `no-referrer`; remote images still
contact their host. Raw HTML and non-HTTP(S) Markdown image sources remain inert; local file paths
are not resolved as browser-relative image URLs. The viewer's triggers and third-party theme/icon
adapter belong to `components/image-preview.module.css`; PhotoSwipe owns runtime slide geometry.
Run `npm run test:image-preview` for an isolated, mocked browser regression (no backend needed).
Each Markdown instance projects top-level blocks: stable verbatim prefixes at blank-line
boundaries are retained, while two content tokens remain available for tail grammar changes. Lists
and quotes remain atomic during lexing. Active top-level lists reuse the sanitized HTML of unchanged
items; changes to list looseness, links or markup are still reflected. Definitions trigger full-document
lexing so forward and nested references resolve immediately. Remend still runs on the original whole source (its repairs can cross blank
lines); a changed repaired prefix invalidates the frozen projection. Completion performs a final
unrepaired parse without remounting unchanged blocks. Long active lists/code blocks and documents
with reference definitions may still require whole-tail/document parsing; this is not a fully
incremental CommonMark parser or an all-input linear-time guarantee.
Solid keeps the semantic block nodes as direct children of `.markdown`, without layout wrappers.
Only changed block HTML enters the prefix-preserving DOM patcher. Typing animation runs after parsing
and sanitizing each received text update. It appends graphemes to the last prose text run without
reparsing Markdown on animation frames. Structural changes render with the received update; history,
replacements, completion and reduced motion do not wait for typing. Code blocks own their copy controls,
serialized async highlighter and optional diagram, including inside lists/quotes; grammar changes
replace only that code card. The highlighter updates newly stable code and the unfinished tail without
walking already stable spans. An append keeps the raw suffix readable while highlighting catches up.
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
model/provider and MCP/skill configuration. Saved models update the live catalog; later executions use the new model and extension configuration while active executions retain their current environment. Skills can be installed from Git into the current project or user skill directory.

## Motion

Motion timing and easing live alongside the shared metrics in `src/styles.css`:

| Tokens | Default / role |
| --- | --- |
| `--motion-fast` | 120ms for hover feedback and opacity transitions |
| `--motion-normal` | 180ms for state movement and entrances |
| `--motion-ease-standard` | `ease` for reversible state transitions |
| `--motion-ease-enter` | `cubic-bezier(0.2, 0, 0, 1)` for entrances |
| `--motion-ease-exit` | `ease-in` for exits |

Components consume these tokens instead of defining their own interaction timing. Effect rules and
keyframes belong to the owning component's CSS Module; existing global component rules remain in
place until their owning styles are migrated. `src/motion.css`, imported by `styles.css`, owns the
shared opacity-only `--motion-fade-in` / `--motion-fade-out` animation presets and their keyframes.
Using complete animation presets also lets CSS Modules reference shared keyframes without local name
rewriting. Do not prebuild unused animation utilities or a wrapper framework.
Continuous indicators (spinner, status breathing and text shimmer) retain their own component-specific
cycles rather than using interaction durations.

The global `prefers-reduced-motion` policy disables CSS animations and transitions. Components still
own any necessary static presentation, such as readable shimmer text. JS/WAAPI effects read the same
tokens through `src/motion.ts`, honor reduced motion and cancel on cleanup. Never apply global smooth
scrolling or ease the thumb position: native input, streaming follow, history anchors and reading
restoration stay immediate. The conversation uses Item IDs for reading anchors.
`src/reading.ts` handles scroll placement and selection preservation.
Live message completion updates the existing status text without replaying an entrance animation.
A fresh local submission moves only its confirmed input bubble upward by one spacing step, without
fading or changing the message layout. History loads and incoming stream updates do not replay it.
A successful edit withdrawal briefly highlights the composer edge as focus returns to the draft.
The return-to-bottom button fades without moving;
its hidden state is immediately inert and disabled. Tooltip and Toast presence use Kobalte's animation
lifecycle, without JS unmount timers. The existing shared Kobalte menu/dialog adapters in `styles.css`
own their public state rules: menus and dialogs fade in but close immediately. In particular, modal
exit animations would retain Kobalte's focus lock during the exit, delaying the user's return to the
composer. Advanced-settings chevrons rotate without animating disclosure height.

Manual transcript and process-group disclosures slide open and closed using a fractional grid track.
The surrounding transcript follows the changing height; the inner scroll viewport keeps its own cap.
Exiting content stays mounted for the short slide but does not accept input. Automatic disclosure
changes and ordinary streaming updates do not replay those fades. Running executions do not add a
second loading row while the initial directory read is pending. Manual disclosures pause following
in the main transcript; expanding does not scroll to reveal details there. If closing would clamp the
reader's scroll offset, the main transcript adds only the missing space at its tail. Execution completion
uses the same protection, but leaves the process open while its reader is scrolled away, selecting
text or focused inside. The final reply remains outside the process viewport. The padded tail
still counts as the bottom for the return button. Content growth or scrolling up consumes unused
space; scrolling down remains native and does not snap to the real end.
Process scrolling pauses for reader gestures. Streaming updates should preserve
mounted content, including selected text and focused controls.


`DetailContent` adapts Kobalte presence for tool results, Thinking, summaries and context details.
Its CSS Module animates a fractional grid track and opacity rather than a cached pixel height, so
late results participate in the same layout without restarting the effect. Closing marks the
content inert and hidden from assistive technology immediately; Kobalte releases it after the
short exit. Initial live Thinking and streaming text updates do not replay the entrance.
Agent tree arrows share the reversible timing, with opacity-only subtree entrances that preserve
retained rows and instant hiding on collapse. Mobile drawers enter 12px from their corresponding
edge with a fading backdrop, but close immediately to release the modal focus lock.
Queue motion is local to the keyed pending rows: live additions fade in, and remaining rows settle
into gaps after removal. Canceled or executing inputs leave immediately without ghost copies;
initial observations, session/branch switches and paginated queue loads establish a new baseline.
The queue's measured transforms are runtime geometry, do not change row skin, and are disabled
for reduced motion and active text selection.

`src/list-motion.ts` owns the repeated keyed-list effect shared by pending inputs, composer attachments
and resource tabs: silent initial/scope baselines, opacity-only additions, and two-axis survivor
placement after removal. Geometry includes the host's screen movement while accounting for its own
scroll offset: a bottom-anchored composer shrinking must not animate stationary attachments, and
horizontal tab reveal must not become artificial displacement. Lists keep their real nodes and remove
items immediately. Sequential additions retain each other's entrances. Reader gestures, selection,
reduced-motion changes and cleanup cancel owned effects; pressing an interactive control freezes
its placement until release so the hit region cannot slide away during the click. Restoring attachment
drafts and switching workspaces do not replay entrances. Call `beforeUpdate(scope, ids)` before
keyed reconciliation so old positions are still measurable. `bind(host)` attaches the shared
pointer/touch/wheel handlers to an explicit real container and returns its cleanup; register that
cleanup with the container's owner, including conditional mount/unmount. Callers keep business scope,
extra keyboard cancellation and container resize policy; the helper never infers them from the DOM.
Resource tabs also crossfade their selection colors, without animating or remounting file, Diff or
terminal contents.

Message copy buttons show a check for 1.5 seconds only after a successful copy. This is confirmation
state, not animation timing; the icon entrance uses the shared fade preset. Repeated success renews
the confirmation, failures never show success, and stale asynchronous results cannot update an
unmounted or changed button. Clipboard actions return a success boolean; existing toast messages
and fallback copying remain available.

Run `npm --prefix web run test:motion` for isolated real-component Chromium fixtures covering
return-button accessibility, popup presence and focus restoration, disclosure drafts, both themes,
desktop/narrow widths and reduced motion. The suite also runs detail presence,
Agent tree, drawer and queue fixtures. `npm --prefix web run test:motion-feedback` runs just the
copy, attachment and resource-tab fixtures. No backend is required.
`npm --prefix web run test:flat` checks node, selection and focus continuity during streaming and completion.
It also checks deferred offscreen layout and full selection of a million-character reply,
then exercises a 5,000-row process with another 1,000 individually delivered updates.
## Verification

Run these commands from the repository root with the Web dependencies and Playwright Chromium installed.

```sh
npm --prefix web run check
npm --prefix web run test:flat
npm --prefix web run test:motion
npm --prefix web run test:image-preview
```

Run `node web/test-fixtures/catalog-benchmark.js` to measure updates to one visible
session in a 10,000-session Chromium fixture. Each case warms up with 10 events
and reports the median, p95 and total milliseconds for 100 events. Timing covers
the synchronous WebSocket handler, including JSON parsing and reactive updates.
It excludes network delay, server work and subsequent browser paint. The fixture
also checks focus, row identity and searching for an updated title.

The Item suite covers navigation, history pagination, queue revisions, composer identity,
Markdown streaming, workspace tabs across reconnects and IndexedDB conflicts. The motion and image
suites check focus, selection and retained nodes across different motion preferences.

For real WebSocket, SQLite, Bot and terminal checks on Linux, run this command with a private shell.
The browser fixtures create their own data directories.

```sh
ASH_PROJECT_TERMINAL_SHELL=/bin/sh ENV= cargo test -p ash-web --lib chromium_ -- --ignored --test-threads=1
```

### Persistent project terminals

Terminals use a native PTY owned by the App. Refresh, connection loss and project switches preserve
live shells. New shells in a worktree session start in its verified directory. Switching sessions leaves existing shells alone. The terminal tab's `结束` action ends it; hiding the dock detaches the view only. A
natural shell exit removes the terminal. Projects keep their own terminal list across Agent sessions;
project archive preserves it. Restarting Ash ends these shells and does not replay commands.

The browser stores only selected terminal and dock preferences. Reconnect attaches to the same live
identity and restores the host's bounded screen and scrollback. A disconnected attachment offers
`重新连接`. The last attached browser proposes size; all views render the host geometry. Terminal
output is not shared with Agent command sessions.

Use `cargo test -p ash-web --test terminal_protocol` for the isolated real Linux WebSocket fixture.
`node terminal.test.js` exercises the mock browser attachment contract; `terminal-persistence.test.js`
uses a real isolated backend to exercise refresh, two attachments, reconnect and explicit stop.
