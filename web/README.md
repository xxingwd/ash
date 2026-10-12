# Ash Web UI prototype

This directory contains the first interaction prototype for the planned local Web client. It is a
standalone static page so the information hierarchy can be reviewed before the HTTP/SSE transport is
added. The mock state mirrors the current runtime vocabulary:

- `SessionPhase`: idle, running, cancelling, compacting, closing, and closed.
- `AgentState`: the collaboration projection of a child session.
- `queued`: messages accepted by a session but not yet consumed by ordinary FIFO execution.
- `message_status`: whether `wait_agent` consumed messages for a selected target.
- message flow stages: accepted, queued, running, delivered, and consumed.

The page has three coordinated regions:

1. The left rail navigates projects and root sessions.
2. The center renders the conversation and the current tool trajectory.
3. The right rail shows the root and child-agent execution state. Its Messages tab shows the
   selected agent's accepted and consumed messages, including abnormal System notifications.

Open `index.html` directly or serve `web/` with a static file server. The controls are intentionally
local mock interactions. The future adapter should replace the state in `app.js` with App snapshots,
SSE events, and HTTP commands without changing the layout contract.

## Runtime adapter boundary

The planned transport stays thin and maps directly to existing App and Session operations:

| Web operation | Runtime source | UI projection |
| --- | --- | --- |
| `GET /api/projects` | `App::projects`, `App::list_sessions` | left project/session tree |
| `GET /api/sessions/:id/view` | `App::view` | root and child Agent rows |
| `GET /api/sessions/:id/events` | `Session::observe` followed by `changes` | conversation stream and state updates |
| `POST /api/sessions/:id/messages` | `Session::submit_once` | accepted → queued → started flow |
| `POST /api/sessions/:id/cancel` | `Session::cancel_current` | cancelling / stopped state |
| `POST /api/sessions/:id/compact` | `Session::compact` | compacting state and result |
| `POST /api/sessions/:id/close` | `App::close_session` | closing → closed state |
| `GET /api/projects/:id/files` | planned `ash-app` Explorer API | right Explorer tab |
| `GET /api/projects/:id/git` | planned `ash-app` Git API | right Git tab |

The baseline response must be sent before incremental SSE events. On reconnect the browser replaces
its local projection with the new baseline, then applies later events. A disconnected browser does
not cancel an accepted submission. The current runtime exposes queue counts and agent snapshots;
individual message-flow rows will be backed by durable acceptance records and `MessageStart` /
`InboxStep` facts when the Web controller is added.
