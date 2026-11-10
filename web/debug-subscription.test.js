import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { makeSession, makeBranch, mockRpc, waitForApp } from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
try {
  const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  const project = {
    id: 'debug-retry-project',
    directory: '/fixture/debug-retry',
    name: 'Debug retry',
    archived: false,
  };
  const session = makeSession('debug-retry-session', project.id);
  let failObservation = true;
  let observations = 0;
  let indexes = 0;
  const sockets = await mockRpc(page, (call) => {
    switch (call.method) {
      case 'initialize':
        return { protocol_version: 11, instance_id: 'debug-retry' };
      case 'model/list':
        return { current: '', choices: [] };
      case 'subscription/unsubscribe':
        return null;
      case 'subscription/subscribe': {
        const scope = call.params.scope;
        if (scope.kind === 'session') {
          observations++;
          if (failObservation) throw new Error('Observation unavailable');
        }
        return {
          subscription_id: JSON.stringify(scope),
          snapshot: {
            scope,
            projects: [project],
            sessions: [session],
            branches: [makeBranch(session.id)],
            messages: [],
          },
        };
      }
      case 'session/debugMessages':
        indexes++;
        return { messages: [], before: null };
      default:
        throw new Error(`Unexpected debug retry RPC: ${call.method}`);
    }
  });
  await page.goto(`${process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092'}/sessions/${session.id}`);
  await waitForApp(page);
  await page.getByRole('tab', { name: '调试', exact: true }).click();
  const panel = page.getByRole('region', { name: '会话调试', exact: true });
  await panel.getByRole('alert').filter({ hasText: 'Observation unavailable' }).waitFor();
  assert.equal(indexes, 0, 'Index reads wait for the session observation');
  const failedAttempts = observations;
  failObservation = false;
  await panel.getByRole('button', { name: '重试', exact: true }).click();
  await panel.getByText('暂无消息', { exact: true }).waitFor();
  assert.equal(observations, failedAttempts + 1, 'Retry establishes the failed observation');
  assert.equal(indexes, 1, 'Recovery loads the index exactly once');
  assert.equal(
    sockets.calls.filter((call) => call.method === 'initialize').length,
    1,
    'Recovery does not require reconnecting',
  );
  console.log('Debug observation retry: same-connection recovery and one index read passed');
} finally {
  await browser.close();
}
