/// <reference types="vite/client" />
/** @jsxImportSource solid-js */
import { Show, createSignal } from 'solid-js';
import { render } from 'solid-js/web';
import { Route, Router } from '@solidjs/router';
import { followup, submitMessage } from '../src/session-submission';
import { RpcClient } from '../src/rpc-client';
import { bindSession } from '../src/session-client';
import { SessionTranscript } from '../src/components/session-transcript';
import { readingFor } from '../src/pane-state';
import { createWorkspace } from '../src/panels';
import { WorkspaceContext } from '../src/workspace-context';
import '../src/styles.css';

type BrowserFixture = { png: string; tools: boolean; compact: boolean };
type CatalogRow = { id: string; selected_branch_id: string };
const config = (window as Window & { sessionFixture?: BrowserFixture }).sessionFixture;
const rpc = new RpcClient();
const directory = '/tool-fixture';
const workspace = createWorkspace(() => 'session', directory);
function bind(row: CatalogRow) {
  return {
    row,
    session: bindSession(rpc, { session_id: row.id, branch_id: row.selected_branch_id }),
  };
}
const [selected, select] = createSignal(
  config ? undefined : bind({ id: 'session', selected_branch_id: 'branch' }),
);

async function discover() {
  let watchId: string | undefined;
  let resolveRow!: (row: CatalogRow) => void;
  const row = new Promise<CatalogRow>((resolve) => {
    resolveRow = resolve;
  });
  const unsubscribe = rpc.listenNotifications((method, params) => {
    if (method !== 'watch.events') return;
    const batch = params as { watch_id: string; events: { type: string; sessions?: CatalogRow[] }[] };
    if (batch.watch_id !== watchId) return;
    for (const event of batch.events) {
      if (event.type === 'sessions.updated' && event.sessions?.[0]) resolveRow(event.sessions[0]);
    }
  });
  try {
    const catalog = await rpc.call<{
      watch_id: string;
      projects: { id: string; archived: boolean }[];
      sessions: CatalogRow[];
    }>('watch/open', { kind: 'catalog' }, (snapshot) => {
      watchId = snapshot.watch_id;
      if (snapshot.sessions[0]) resolveRow(snapshot.sessions[0]);
    });
    if (catalog.sessions.length === 0) {
      const project = catalog.projects.find(({ archived }) => !archived);
      if (!project) throw new Error('Missing fixture project');
      await rpc.call<null>('session/create', { session_id: crypto.randomUUID(), project_id: project.id });
    }
    return await row;
  } finally {
    unsubscribe();
  }
}
const reading = readingFor('primary', 'flat-fixture');
const png =
  config?.png ??
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+a1V0AAAAASUVORK5CYII=';
async function connect() {
  await rpc.connect();
  const binding = selected() ?? bind(await discover());
  select(binding);
  await binding.session.open();
}
const branch = () => selected()!.row.selected_branch_id;
const sendText = (text: string) =>
  submitMessage(rpc, followup(branch(), { content: [{ kind: 'text', text }] }));
const prepare = () =>
  followup(branch(), {
    content: [
      { kind: 'text', text: config?.tools ? 'hello from RPC' : 'first slot' },
      { kind: 'image', media_type: 'image/png', data: png },
      { kind: 'text', text: 'last slot' },
    ],
  });
let pending: ReturnType<typeof prepare> | undefined;
const send = () =>
  submitMessage(rpc, (pending ??= prepare())).then(
    () => 'accepted',
    (error: { kind: string }) => error.kind,
  );
Object.assign(window, {
  fixture: {
    connect,
    panel: () => workspace.find(workspace.active())?.spec,
    send,
    sendText,
    compact: () => {
      const state = selected()?.session.state();
      if (!state) throw new Error('Missing current session revision');
      return rpc.call<null>('session/compact', {
        session_id: state.session.id,
        expected_revision: state.revision,
      });
    },
    idle: () => {
      const state = selected()?.session.state();
      return state?.session.status === 'idle' && state.tail_closed;
    },
    recall: () => sendText('recall the sums'),
    connected: () => rpc.connected,
    readHistory: (through: string) => {
      const { row } = selected()!;
      return rpc.call('session/history', { session_id: row.id, branch_id: row.selected_branch_id, through });
    },
    closeDetail: (watch_id: string) => rpc.call<null>('watch/close', { watch_id }),
  },
});
function TranscriptFixture() {
  return (
    <WorkspaceContext.Provider value={() => workspace}>
      <Show when={selected()} keyed>
        {({ row, session }) => (
          <>
            <output>
              {session
                .state()
                ?.queue.entries.map(({ id }) => id)
                .join(',')}
            </output>
            <SessionTranscript
              inputReading={reading.inputs}
              rows={session.rows}
              coverage={session.coverage}
              running={() => session.state()?.tail_closed === false}
              message={session.message}
              copy={session}
              reasoning={session.reasoning}
              tool={session.tool}
              hostResources={rpc.hostResources()}
              directory={directory}
              summary={session.summary}
              sessionId={row.id}
              agentName={(id) => session.state()?.members.find((member) => member.id === id)?.name}
              isDirectChild={(id) =>
                session.state()?.members.some((member) => member.id === id && member.parent_id === row.id) ??
                false
              }
            />
          </>
        )}
      </Show>
    </WorkspaceContext.Provider>
  );
}
render(
  () => (
    <Router>
      <Route path="*all" component={TranscriptFixture} />
    </Router>
  ),
  document.body,
);
