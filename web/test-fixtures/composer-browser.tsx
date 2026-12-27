/// <reference types="vite/client" />
/** @jsxImportSource solid-js */
import { render } from 'solid-js/web';
import { Route, Router } from '@solidjs/router';
import { Conversation } from '../src/components/conversation';
import { createDraft } from '../src/session-draft';
import { bindSession } from '../src/session-client';
import { RpcClient } from '../src/rpc-client';
import '../src/styles.css';

const project = { id: 'project', name: 'Workspace fixture', directory: '/fixture', archived: false };
const rpc = new RpcClient();
const binding = bindSession(rpc, { session_id: 'session', branch_id: 'branch' });
const draft = createDraft('branch:session:branch');
Object.assign(window, {
  fixture: {
    async connect() {
      await rpc.connect();
      await binding.open();
    },
  },
});
function ComposerFixture() {
  return (
    <main class="center-workspace">
      <div class="conversation-pane">
        <Conversation
          paneId="primary"
          rpc={rpc}
          binding={binding}
          project={() => project}
          models={() => ({
            current: 'fixture/model',
            choices: [
              {
                id: 'fixture/model',
                name: 'Fixture model',
                provider: 'fixture',
                current: true,
                recent: true,
              },
              {
                id: 'fixture/other',
                name: 'Other model',
                provider: 'fixture',
                current: false,
                recent: false,
              },
            ],
          })}
          session={() => binding.state()?.session}
          draft={draft}
          onStart={() => undefined}
        />
      </div>
    </main>
  );
}
render(
  () => (
    <Router>
      <Route path="*all" component={ComposerFixture} />
    </Router>
  ),
  document.body,
);
