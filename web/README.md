# Ash Web client

The Solid client in `web` is used by development tasks and embedded builds.
The experimental React client has been moved out of the repository.

The client uses Turn/Item with shared Branch cursors.
Architecture is in [DESIGN.md](../DESIGN.md). The breaking data boundary is in [MIGRATING.md](../MIGRATING.md).

Project and session subscriptions deliver change hints; directory and collaboration queries return
flat session summaries. The left sidebar lists root sessions in Recent and project groups. Opening a
child Agent highlights its root in the sidebar. The session subscription supplies the collaboration
tree in the right pane and the names used in transcript links. The first history read starts before
the collaboration query. Member changes refresh by ID.
Absence from a project query is not a deletion: only a deletion hint or a
`NotFound` for that session can clear its local draft and recovery records. A branch list is installed
only for the session revision against which it was read. The Agent tree, board and Bot
overview share a parent-to-children index derived from the summaries. The index rebuilds
only when a visible parent-child relation changes, and the board computes descendant counts once
for all cards. Each view keeps its own order and disclosure state. Bot configuration and channel
threads keep their separate API.
The Agent tree links to member sessions; collaboration inputs are read in the receiving session's
queue or history, not in a second history list in the overview.

Transient request indicators wait one second before appearing. This delay applies only to the
visual feedback: requests, results, errors, accessibility busy states and duplicate-action guards
are immediate. Retain valid same-target results through refreshes; show an empty state only after
that target has returned a successful empty result. `Working` and other actual execution states
are not request indicators.

The transcript has three independent read levels, without changing Turn/Item storage:

- A collapsed Turn uses the history input and its actual final assistant Text, when present. It does
  not request a timeline, group members or tool details. Running Turns open automatically; finished
  Turns collapse by default. Explicit pane choices remain local.
- Opening the Turn reads the server-owned, paged `session/timeline` directory. Assistant Text and
  user Steer/promoted Followup remain direct rows; other adjacent public content forms process groups.
  Private position gaps and directory page boundaries do not split a logical group. Group headings use
  server range statistics, not counts inferred from loaded members or copied from the whole Turn.
- Opening a group reads only its bounded `session/groupItems` pages. Opening one tool reads its
  `session/itemDetail`. Expanded groups virtualize against the Turn’s shared process viewport.
  Closing a group removes cold members; focused, selected and reading-anchor members retain their
  identity. Thinking, summaries and tool input/output use natural height and share that one vertical
  scrollport, without their own vertical cap.

Transcript inputs use the same bubble as user messages, with a muted source label for non-user
inputs. Only input from a verified direct child delivered into an existing Turn uses the compact
source link and one-line excerpt. Expanding it shows original text and attachments and reads long
detail only when needed. Turn starters, queue rows, and process grouping keep their existing placement.
Context compaction shows one
compact row: status text while running or cancelled, a collapsed `上下文摘要` with a trailing chevron
when complete, and `上下文压缩失败` with expandable error details on failure. Expanding the row reads
its detail without changing the Turn or group disclosure.

The completed Turn's copy action uses the selected history range's last assistant Text identity, even
when a tool or image follows it. Blank final Text has no copy action. Clicking loads the target through
a direct detail query; a delayed result after a branch switch does not write to the clipboard.
This does not change which rows render when the Turn is collapsed.

The outer status shows the execution state, elapsed time, and available per-Turn statistics. The
server supplies counts of confirmed tool calls and deduplicated files successfully edited or written
through the selected branch's visible cutoff. The client omits zero counts, labels unknown file
counts and marks partial statistics as Loaded (`已加载`). These statistics come from the history page. A `turn_changed` hint refreshes the affected Turn
through an anchored history query; opening or paging through the directory, group or Debug does not calculate
the outer counts. Canonical token usage remains available for execution accounting, not in the status.

The outer status remains one control with a small trailing chevron when its process can be opened.
An active group uses the same single-line header and left-to-right shimmer as a tool call,
with a chevron immediately after the text, outside the overflow fade. It previews the last tool by item position without loading
members, then replaces the preview with group statistics when all members settle. Text fades only
when it overflows; the chevron never wraps or fades. Once the directory proves there is no folded content, the status has no disclosure and the empty process adds
no spacing. Debug retains its separate scope-specific `DebugTurn.stats`.

Compact status, group, tool, loading and step headers use the same text-scaled row unit and
transcript spacing across screen sizes. Standalone controls such as copy and send retain their touch
sizes. The process viewport grows with its content up to 54dvh, without counting rows or snapping
scroll positions. The same cap applies to running and completed Turns.

Cold opens request `latest`. The directory supplies the exact group `start`/`end` cursors to
`session/groupItems`; each result supplies `before`/`after` for edge reads. No extra cursor is needed
in the per-Turn statistics. Opening a group keeps its heading and disclosure control at the reading position; the loaded rows
appear below it. Group and directory edges page against the shared viewport. Upward reads prepend
through the returned cursor and retain the visible Item and offset.

Directory and group pages are direct results retained in bounded client windows; no read
registers a server lease. `timeline_changed` refreshes directory metadata. `items_changed` carries only Item IDs; the client batches visible preview reads through `session/itemOverviews` and refreshes open details separately. Body-only previews of existing
assistant or reasoning Items notify only the mounted readers of those Item IDs in the existing frame batch;
direct detail refreshes also bypass the directory and visible-membership projection. New membership,
placement, confirmation and display eligibility
still invalidate the transcript structure. Overlapping groups inherit pane disclosure identity,
while ItemId always owns member identity; connected host moves preserve focus and precise selection.
Each Turn’s shared process viewport remembers its reading anchor within the pane. The pane also owns the single
manual disclosure choice per Turn or group and execution phase. Groups remain collapsed until opened
explicitly, including during an active run. After reconnect to the same instance and branch, completed transcript
history stays visible while ordinary reads revalidate the reading anchor and current tail. Disconnected
windows are not displayed as adjacent: normal forward pagination at the reading boundary loads the
intervening Turns, without a background gap traversal. Old reading windows are local and read-only
while the new scope is verified. Fully visible completed Turns can retain
already-read directory and group pages as bounded fixed content. Confirmed Item details belong to
one session's detail store, keyed by branch and Item. Recent details survive closing a reader or
switching sessions; reopening shows cached content immediately, with loading shown only when no
content is available. Panes share data, not expansion, scroll, or focus. A change hint can trigger
revalidation while the current detail remains visible. Temporary details are not retained after the
last reader closes or across disconnects; a removed Item invalidates its cache entries.
`history-reader.ts` owns `session/history` for initial load, reconnect, Turn refresh and paging.
Panes requesting the same page share one read and install; each pane keeps its own reading anchor.
In `web/`, run `node history-reconnect.test.js` to verify a disconnected tail, preserved selection,
and forward paging; set `ASH_WEB_TEST_PHASE=forward-error` to exercise retry. Run
`node tool-reconnect.test.js` with the isolated SQLite/RPC fixture for the tool and offline cancellation
regression.

`timeline-reader.ts` owns directory/member requests and explicit retries; a failed tail refresh
never proceeds to its optional anchor read, and its error remains visible even after the Turn
collapses. `item-placement.tsx` owns stable node moves; `process-viewport.ts` owns group virtualization
and group paging edges, not subscriptions. `turn-process-scroll.ts` owns the shared viewport’s reading anchor.
Markdown details select the component's `detail` variant for compact, naturally sized code blocks;
process/tool ancestors do not override code-block internals.

Run `npm --prefix web run test:timeline` for isolated real-component directory regressions, including
partial directory reads, group merging and final-text migration; `turn-cutover.test.js` uses a separate
real SQLite/App/RPC browser fixture. Neither suite needs the user's database.

Details and verification receipts are in [the timeline rendering delivery record](../docs/timeline-rendering.md).

The session sidebar's Debug tab keeps its branch filter, disclosures and scroll position with the
owning workspace. Its read-only `session/debugTurns` index covers all branches and detached
inputs, in bounded pages. Expanding a Turn reads confirmed public Items using direct Debug RPC results; Item details load on disclosure. Provider continuation, context baselines
and image bytes remain outside these public facts. New messages offer an explicit refresh without
moving the current reader. Run `npm --prefix web run test:debug` against an isolated browser fixture
seeded by `turn-cutover.test.js`; set `ASH_WEB_TEST_URL` and `ASH_WEB_TEST_SESSION` to that fixture.

Tool headers use the bounded `ItemOverview.body.description` (up to 160 Unicode characters) when
there is no resource label, so commands, search patterns and MCP summaries remain visible without
fetching full arguments. A file, edit, URL or session resource keeps its existing navigation target.
Expanding a tool reads one `session/itemDetail` for both input and output; text, reasoning and tools
share the same visible-detail lifecycle. Tool results use `{Ok:{text,attachments,...}}` or `{Err:string}`:
the UI renders output/error text, webfetch Markdown and attachment resources, not the Result envelope.
Run `npm --prefix web run test:tools` for the current Turn/Item real-component regression; it starts
an isolated Vite server and needs no user database or external model.

Debug index pages retain server order rather than sorting by client timestamps. Refresh reads through
to the already loaded range before merging, preserving its oldest cursor and disclosing read failures. The Debug
reader owns fixed index entries. A live execution can advance the displayed lifecycle without
replacing the selected Debug scope's cutoff, statistics, or item counts.

Bot mode lists the web session and each native external session by its Session ID. A direct external
URL resolves its owning Bot and existing workspace. The external transcript is read-only on the web;
its information panel uses the exact session binding for the reply destination and delivery history.
The web session retains its composer. Configure platform accounts under Channel configuration in the Bot's
Information panel. Anyone who can privately message a configured platform account can use the Bot.
Removing an account stops incoming and outgoing messages, but keeps existing history. The client only reads native thread
channel metadata; it does not create manual bindings. Run `npm run test:bot-sessions` from
`web/` for the isolated browser regression (mock RPC and REST, real frontend).
The Bot web session’s Information panel also has [Scheduled tasks](../docs/bots.md#bot-定时任务):
edit fixed-interval tasks, confirm script writes, refresh results, and page run history. Scripts use Bash;
the schema 47 migration preserves old script text and history but disables former `sh` tasks until reviewed.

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
`npm run test:bot-styles` uses a Vite URL (`ASH_WEB_TEST_URL`) with mocked API reads to verify
ordinary dialog baselines, minimum-width navigation, field alignment and Bot/channel appearance
with all settings-owned styles disabled. It also checks 44px touch navigation, text zoom,
landscape forms, keyboard-visible headers/actions and draft/focus continuity through the existing
visualViewport bridge. `npm run test:bot-feedback` intercepts all HTTP requests and checks the first
keyboard-visible save tap, visible local/HTTP errors, retained drafts and unconfirmed creation guidance.
Save feedback stays outside the Bot/channel body scroller, above the actions. The shared viewport bridge
keeps an already-open keyboard frame through blur until the visible viewport recovers, so actions do not
move between press and release; the application entry installs it once.
Bot feedback and input-source labels own CSS Modules;
they do not consume settings-private classes.

`SelectField` owns its trigger in `select-field.module.css`: default fields, filled `filter`
controls and `outlined` compact selectors are semantic variants; caller classes only arrange its root.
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
Run `npm --prefix web run test:session-route` against an isolated Vite URL to check these boundaries.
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

With [go-task](https://taskfile.dev/docs/installation) installed, run `task dev` from the
repository root. It installs dependencies when the package manifests change, then starts
the Rust API on `127.0.0.1:8081` and Vite on `0.0.0.0:5179`. Open
`http://127.0.0.1:5179`; Vite proxies API and WebSocket requests to the backend. Press
Ctrl+C to stop both services. Frontend changes hot reload; restart after Rust changes.
To start them separately, run `task dev:backend` and `task dev:frontend`.
For a breaking schema switch, pass
`DATA_DIR=/path/to/new-data` to `task dev` / `task dev:backend`.

`task preview` builds and serves only the production frontend on `0.0.0.0:5178`.
It proxies `/api` and `/rpc` to the existing API on `127.0.0.1:8081` and does not
start the backend. It can run alongside `task dev` without port overrides.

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

The source stays flat: `protocol.ts` is generated from the explicit Rust DTOs in
`ash-web/src/dto.rs` and imported directly. `state.ts` routes directory metadata; `SessionContent` owns each session’s content.
`rpc.ts` owns one JSON-RPC WebSocket. `subscriptions.ts` shares and releases scoped invalidation subscriptions.
History and draft can be used while a subscription retries; a ready subscription is not a read or send gate. `controller.ts` owns selection and
business operations; selecting a conversation performs no network request itself. `actions.ts` connects components to those operations. There is no session REST/SSE fallback
or periodic status query. Vite proxies both `/rpc` and resource `/api` requests, including PTYs.

`npm run test:observation-lifecycle` checks real observation ownership against an isolated Vite/host
fixture (set `ASH_WEB_TEST_URL`; the test uses Vite's `/src/rpc.ts` module for the second client's
explicit actions). It withholds a real history reply through send acknowledgement, then switches the
branch during IndexedDB submission persistence: the old target is rejected, the draft remains intact,
and a new send commits to the selected branch. It also delays real subscribe acknowledgements until
their pane is disposed, verifies late unsubscribe acknowledgement and mounted-scope-only restoration,
then uses two independent browser contexts for Withdraw/Stop/offline recovery/page destruction. Confirmed DOM identity, selection endpoints,
draft, reading anchor and server execution/queue/Goal facts must remain intact; a retained queued input
cannot be consumed and Active alone cannot arm continuation. Metadata, history, and queue are read
separately; their business facts must not change as a result of reconnecting.

This Linux desktop Chromium regression complements `test:reconnect`, `test:session`, App observer budget
and cancellation tests, and real WebSocket teardown tests. `test:messages` separately exercises temporary
output removal/confirmation with protocol fixtures; mock packets are not live-provider evidence.
COMPAT-08 is closed for this tested scope, not a claim that every browser suite, physical touch device or
CHECK-04 receipt-concurrency scenario has passed. No component/CSS behavior is changed by these tests.
Never point write-capable browser tests at a user data directory or running user service.

`session-view.ts` creates in-memory state for visited project inputs and server sessions.
Each project has one new-session input; its SessionId is null until creation succeeds.
Inputs are stored by `project/sessionId`, with an empty session segment for the project's
new-session input. Only the first send allocates a SessionId and an Input ItemId. The Web client
persists the draft and exact `session/start` request together, then sends once; the server atomically
creates the session, initial branch and queued first input. The receipt does not require a snapshot.
Unknown outcomes can only retry the saved request, even if model defaults change. An older `ash.create`
record without a first input is retained for manual reconciliation and never replayed. It blocks the
affected project input recovery, but does not prevent unrelated existing sessions from opening. Acknowledgement moves
the same view and workspace to the server session, clears the submitted draft if unchanged, and frees
the project's new-session slot. If the destination was already opened, its separate draft remains intact.
Each view owns its input and pending operations; reading position belongs to its pane, and
a single `SessionContent` owns server content for each SessionId. Each mounted pane keeps up to six
recent transcripts, including the active one. Switching detaches the old transcript DOM without
unmounting its components if history has loaded. Cached transcripts retain their session observation,
but do not start pagination or detail reads while detached. Returning reuses their nodes and current
observation; branch changes and reconnects still revalidate. Least-recently-used eviction releases
the pane's observation and DOM, but can leave confirmed history in the existing bounded data cache.
Sending requires the connected, exact session and branch target, not a completed history refresh.
Drafting remains available offline. Model catalogs load
on connection and when opening the model selector; changing a session's selected model does not reload the catalog. Default-model and
model-configuration changes do not broadcast to other clients; they read on their next load or selector open.
Submissions keep their originating session when the user navigates away; navigation only controls
which pane receives route and feedback updates.
When the session target is known, its scope registration and history reads start concurrently with local draft and
pending-request restoration. The view is published after its local preparation; concurrent preparation
of the same target shares the same view/workspace. Session mutations lock only their affected session IDs. Obsolete
navigation cannot publish an older target, and deleted views reject pending restores and saves.
Drafts use `ash.input.<project>/<session>` keys in the IndexedDB `ash-recovery` database (version 1,
`recovery` object store). Legacy `ash.draft.*` keys are neither restored nor deleted. The other record
kinds are `ash.uncertain.*`, `ash.create.*`, `ash.copy.*`, and `ash.branch.*`; they keep the exact original
operation identities and parameters. `recovery.ts` owns these typed records through `idb`.
Branch recovery validates the per-action parameters and checks that their target matches the saved
intent before the request can be retried. Draft and creation records accept only their current fields.
An older IndexedDB creation containing only session, project and model opens the project draft in a blocked state; after checking the named session, the operator can explicitly clear only that record with a revision-checked confirmation. It is never replayed and the draft is retained.
Records carrying unknown fields (including the removed ACP `engine_id`) are retained for manual
recovery and are never retried as native requests. Valid native records keep their shape and parameters.
`preferences.ts` only handles optional lightweight localStorage preferences such as theme and layout.
The last-session preference only needs a session ID; extra fields in older preferences are ignored,
and malformed preferences fall back to project selection.

Recovery reads only IndexedDB; the app neither imports nor deletes old localStorage recovery records.
Submission recovery requires an explicit original mode and never guesses a mode for an old request.
If upgrading from a localStorage-only version, copy unsaved drafts and reconcile uncertain operations
before switching. See [MIGRATING.md](../MIGRATING.md) for upgrade details.

Every update compares an opaque persisted revision in its write transaction. Another tab's newer
save or cleanup produces a visible conflict instead of overwriting it; copy the unsaved text before
refreshing to reconcile. Tombstones prevent a stale writer from resurrecting a cleared record.
Operations are persisted before their RPC is sent, and transaction failure prevents that new RPC.
For a new ordinary submission, the current draft and exact request are saved in one CAS transaction;
retrying an uncertain submission preserves its original identity and parameters.
First-send acknowledgement transfers any newer draft and clears its source/request in one transaction. Successful send
confirmation clears uncertain identity and its unchanged draft together; an edit/fork result draft
is persisted with the branch acknowledgement before changing the composer. New text or attachments
are not cleared by an older confirmation. Unknown outcomes retain their original records; reconnect
does not add automatic offline replay. Duplicate deletion notifications share cleanup work.

Draft saves are debounced, with required saves awaited at submit boundaries. Visibility/pagehide
only attempt best-effort saving: closing a page is not a guaranteed final commit. Quota, unavailable
storage, upgrade/blocked connections, corruption and conflicts are reported; there is no localStorage
fallback. The browser may still evict its data: IndexedDB is recovery storage, not a durable server
backup. Run `npm run test:recovery` for real-browser IndexedDB failure, multi-tab, large-attachment
and local-model regressions. With an isolated `browser_fixture` backend and a Vite server proxying to
it, run `npm run test:recovery-real` to verify lost-acknowledgement identity reuse and cross-tab
conflicts against production RPC/SQLite. Run `node branch-recovery.test.js` with `ASH_WEB_TEST_URL`
pointing to an isolated Vite server for real IndexedDB branch retries with mocked RPC v22: explicit
confirmation reuses the stored parameters, unknown outcomes retain them, and known conflicts unlock
the composer without clearing the draft. `src/recovery.test.ts` and `src/session-recovery.test.ts`
test the real request/transaction boundaries with fake-indexeddb.

New-project model selection belongs to that draft (`DraftInput.model`), including an otherwise empty
draft. It no longer calls `model/setDefault` or changes another project's default. A first submission
freezes the resolved local-or-global choice in `CreateRequest.model`; an existing session still uses
`session/setModel`. Model settings offer separate ordinary and optional child defaults, persisted in
SQLite preferences through `model/defaults` / `model/setDefault` / `model/setChildDefault`, not duplicated
in provider YAML. Clearing the child choice follows the ordinary default. Saving defaults does not
rewrite existing ordinary sessions or children. A new child resolves the child default independently
of its parent's chosen model.

Bot management uses nullable `model_override`, not the resolved session model, to display and edit
“跟随普通默认”. Following is resolved at the next execution, while explicit overrides remain independent.
Older Bots migrate to their current explicit model under schema 22; the original creation identity
is not used to infer current follow intent. Generic Bot session model changes set an explicit override.
Unresolved catalog references stay visible for correction; new invalid settings are rejected. The
protocol v12 client and server must upgrade together. Run `npm run test:model-defaults` for default
settings, failure/disable/reload behavior, local draft isolation and Bot follow persistence.
Creating a view does not import application state; rendering only reads prepared views.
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
In the sidebar's project groups, a root session's context menu can archive it and all roots below it
in the complete project list, including rows behind “更多会话”. The confirmation fixes the IDs and
revisions before submission; `session/archiveBatch` commits them together or leaves them unchanged.
The action neither crosses project boundaries nor archives child Agents. Archived sessions can be
restored individually in Settings. Run `npm run test:archive-batch` against an isolated browser fixture
with `ASH_WEB_TEST_PROJECT` set to verify the batch behavior.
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
The transcript and process viewports share tail proximity and drag/selection checks in `reading.ts`.
They keep separate near-tail tolerances (24 and 1 CSS px), anchors, and paging policies.
One animation frame reads the latest target and applies pending message navigation before restoration
or passive following. `Conversation` only calculates pagination cursors near a paging boundary, and
gets both cursors from the same ordered history projection. Before committing a page, the message list
captures the current viewport anchor, then compensates for the inserted history and removed loading row
together. Reconnect recovery follows indexed
Turn IDs and parents between loaded pages; disconnected windows stay separate. `Conversation` loads
the required history range and discards navigation targets absent from a loaded path;
`MessageList.mount` materializes the target without scrolling. The controller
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

## Raw file preview and downloads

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

The client registers project-directory, project, and session scopes. Registration replies contain no
facts. The client loads session headers, branches, collaboration and project lists using ordinary
RPC and combines invalidations received while queries are in flight. History and queue never depend
on a subscription snapshot. The history query can include the
visible active head; process and detail reads are separate. `history_changed` and `queue_changed`
request revalidation, including when a read is already in flight.

One client owner manages subscriptions for current and bound Agent panels and shares identical
scopes. Reconnection uses ordinary latest and anchored queries; unchanged confirmed nodes keep
their identities, and old connection or old branch responses cannot replace the current path.
Live overview hints identify changed Items; bounded direct queries return current facts. Public attachment references are
complete; image bytes, private provider continuation and credentials stay on the host. Queue order
fields use decimal strings and BigInt.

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

Each message uses one chronological timeline and one scroll window. A Part keeps the same parent
when it completes; folding changes visibility, not placement or typography. Only the completed prefix
before the earliest mandatory Step may fold. From an unfinished tool/thought/summary or the trailing
Text onward, the whole suffix stays visible, even if a later parallel call has already finished.
The final Text remains mandatory after its own output ends until later content makes it intermediate.
Initial loading follows `overview.outside`; user receipts there are loading facts, not mandatory output.
A grouped tool stays mandatory if any member is unfinished.

The open window has a soft cap of `max(min(18lh, 54dvh), R)`, where R is the natural height of the
retained suffix, including its gaps. Short current content shares the normal cap with completed
history; long current content grows the same window instead of being clipped or moved elsewhere.
Folding hides only the prefix, leaving retained content at natural height. There is no automatic
fold/unfold loop driven by a second container's remaining budget. Completion defaults the process to
folded without moving the final Text or changing its height.

During execution, loaded Steps and their process demand survive folds. Finished historical messages
release folded process pages normally. A selection or focus in live process content temporarily retains
its continuous suffix across folding and completion; clearing it releases the local hold without requiring
another stream update. Offscreen messages remain subject to MessageList's DOM window and shared cache
limits; this is not an unbounded hidden history cache. Each pane keeps its window reading position and
anchor; reader activity alone selects restoration anchors. Paging pauses window following. Reader
input cancels pending anchor restoration, so a late page cannot override a newer reading position.
Manual choices survive updates and remounts within the same execution state.
All Text uses the same body Markdown typography and code-block layout, regardless of fold eligibility.
`data-process` only identifies fold membership and offscreen intrinsic sizing; it never changes Text
appearance. The timeline layout and measured retained-height variable belong to `conversation.module.css`.
Selection endpoints and focus survive stable-ID updates and page insertion. Text stops streaming
Markdown repair as soon as its own block completes. Opening a process reveals its tail.
Both manual and automatic compaction show the same live summary block and elapsed timer. Success
folds the summary; its Markdown content is indented like internal Thinking content while keeping
summary-specific status styling. Failure and cancellation keep a visible result. Summary progress is not a percentage,
and unsuccessful compaction never discards history. These describe the retired process layout; for the current implementation see [Turn rendering](../docs/timeline-rendering.md).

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
restoration stay immediate. Only the explicit return-to-bottom button animates scroll placement, with
per-frame programmatic-scroll markers and cancellation on reader gestures, selection or navigation.
`src/scroll-motion.ts` owns only the animation clock and interpolation. `conversation-scroll.ts`
still owns follow/anchor policy, permission to continue, and the placement callback; the executor
never changes reading state and reads the controller's latest target each frame.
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
changes and ordinary streaming updates do not replay those fades. Running Turns do not add a
second loading row while the initial directory read is pending. Manual disclosures pause following
in the main transcript; expanding does not scroll to reveal details there. If closing would clamp the
reader's scroll offset, the main transcript adds only the missing space at its tail. Turn completion
uses the same protection, but leaves the process open while its reader is scrolled away, selecting
text or focused inside. The final reply remains outside the process viewport. The padded tail
still counts as the bottom for the return button. Content growth or scrolling up consumes unused
space; scrolling down remains native and does not snap to the real end.
`item-placement.tsx` owns connected node moves; `turn-process-scroll.ts` preserves process anchors
and pauses tail-follow on reader gestures. Streaming updates, group merges and completion do not
transform or clone Step shells. The unused transcript WAAPI module and clipping rules are removed.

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
desktop/narrow widths and reduced motion. The suite also runs explicit-scroll, detail presence,
Agent tree, drawer and queue fixtures. `npm --prefix web run test:motion-feedback` runs just the
copy, attachment and resource-tab fixtures. No backend is required.
`npm --prefix web run test:timeline` covers node, selection and focus continuity when a live Turn completes.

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
`test:reconnect` withdraws queued input through another client while offline and verifies ordinary re-reads preserve the transcript, selection and draft.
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

`test:branches` checks branch receipt/invalidation ordering, retained history nodes and reading position,
draft restoration, blocked concurrent submissions, deletion before a delayed reply, newer observed
history, and failed or uncertain requests with mocked RPC.

Regenerate the browser contract after editing Rust DTOs:

```sh
cargo run -p ash-web --example export_protocol
```

The exporter formats its output with the locked Vite+ Oxfmt version. The Rust contract test formats
the generated declarations and compares the complete file with checked-in `protocol.ts`.

For a small concurrency/idle smoke measurement, start the fixture with `--release`, then run
`npm --prefix web run test:concurrency` with the same URL/project variables. It opens 1 and 10
clients with independent Sessions, waits for terminal events and checks that idle scopes stay silent.
On Linux, `ASH_WEB_FIXTURE_PID` additionally reports host RSS and idle CPU ticks. These local
measurements include the fixture model's deliberate delay and are not a production latency SLA.

`test:composer`, `test:controller`, `test:board-navigation`, `test:promotion`, `test:receipt` (the
stream case) and `test:scroll-area` use Vite source-module imports for internal state checks.
Run these against a Vite development URL; an embedded production server does not serve `/src/*.ts`.
For suites that require real backend IO, point `ASH_WEB_API_URL` at the isolated fixture before
starting Vite. Mock-only suites need no backend. Other browser suites can use the embedded fixture
URL directly. Run `test:settings` after suites that depend on the fixture model catalog, because it
intentionally edits that isolated catalog.

New browser tests use `mockTurnRpc` from `test-fixtures/rpc.js` with Turn/Item data from
`test-fixtures/turn.js`. Subscription acknowledgements return `null`; provide identity invalidations
and direct metadata, history, queue, process and detail results as described by [PROTOCOL.md](../PROTOCOL.md).
For static transcript rendering, use `mockTextConversation` or pass native Turns, Items and details to
`mockTurnConversation`. Stream and race scenarios send explicit events rather than diff fixture messages.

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

客户端与服务端须同步升级。当前协议和数据库版本、启动迁移范围、预检及备份见
[MIGRATING.md](../MIGRATING.md)。

### 历史记录：v12 / schema 23

以下描述当时的协议与迁移方式，不代表当前行为。

工具详情使用协议 v12：历史和流式消息只含 ToolPreview；点击工具名展开完整参数与输出，点击旁边资源打开文件、历史 Edit、网页或 Agent。无独立详情箭头。
输入/输出分别由 session/toolInput、session/toolResult 获取，共享并发、容量与 Part 生命周期校验；折叠不请求，合并 Read 按行可见性加载。
Preparing 已有完整调用和有界预览；展开显示等待执行，尚不读取完整输入。执行阶段不等于参数生成阶段。
归档使用 `session/setArchived { session_id, archived, expected_revision }`，旧 `setMark` 不再接受。
Context 支持 instructions、skill_catalog、active_skill、mcp_catalog、section 与 environment。
Section 以 source/key 标识，null 撤销、空字符串保留为空正文；Environment 展示宿主记录的历史环境。
内部 frozen ContextRecord、baseline system 和 ResponseEnd/ContinuationReset 不进入公开 DTO。
历史 schema 23 正常启动不接受旧库。停止使用目标数据目录的所有 Ash 进程后，先运行
`python3 scripts/migrate-schema23.py --data-dir /path/to/data` 预览 22 → 23，再显式加 `--apply` 应用。
更早版本按 18 → 19 → 20 → 21 → 22 → 23 顺序离线迁移；完整备份、锁与历史信息重建限制见 [MIGRATING.md](../MIGRATING.md)。
旧 Agents 概览仅由历史 schema 16 离线迁移保留为 Text。

Run `node web/prompt-context.test.js` against an isolated Vite URL (`ASH_WEB_TEST_URL`) to check
Section/Environment disclosures, historical environment values and retained context DOM/focus after later replies.

### Unified input

Inputs expose a typed source and submit mode; provider role `user` does not imply a human author.
`session/send` requires an explicit mode (followup, steer or inject); `session/promote` promotes
a queued followup within the current execution. `updated_at` follows only new Followup and Steer
inputs (any source): it is set to the later of the stored and enqueue times, never
recalculated from history. Inject, execution completion, recovery and reads leave it unchanged.
The input lead uses the source and submit mode: a human followup has none, a human steer is labeled
补充, and Agent reports and cancellations link back to the source session. Placement does not add
another label. Collaborator inputs appear in the recipient’s pending queue or execution transcript,
not in a separate right-sidebar history. The session overview shows the Agent tree and status. Tool
results contain only tool output and metadata. Context updates are process summaries, not user bubbles.
See [COLLABORATION.md](../COLLABORATION.md) for the tool contracts.

### Conversation process pagination

Current Turn/Item timeline and group pagination are covered by `npm run test:timeline` and the
isolated real fixture `turn-cutover.test.js`. Reconnect coverage includes `history-reconnect.test.js`
and `tool-reconnect.test.js`. Future session behavior is tracked in the [roadmap](../ROADMAP.md).

### Persistent project terminals

Terminals use a native PTY owned by the App. Refresh, connection loss and project switches preserve
live shells. The terminal tab's `结束` action ends it; hiding the dock detaches the view only. A
natural shell exit removes the terminal. Projects keep their own terminal list across Agent sessions;
project archive preserves it. Restarting Ash ends these shells and does not replay commands.

The browser stores only selected terminal and dock preferences. Reconnect attaches to the same live
identity and restores the host's bounded screen and scrollback. A disconnected attachment offers
`重新连接`. The last attached browser proposes size; all views render the host geometry. Terminal
output is not shared with Agent command sessions.

Use `cargo test -p ash-web --test terminal_protocol` for the isolated real Linux WebSocket fixture.
`node terminal.test.js` exercises the mock browser attachment contract; `terminal-persistence.test.js`
uses a real isolated backend to exercise refresh, two attachments, reconnect and explicit stop.
