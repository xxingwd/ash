import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import {
  makeBranch,
  makeMessage,
  makeSession,
  mockRpc,
  mockConversation,
  textPart,
  toolPreview,
  waitForApp,
  expandProcesses,
} from './test-helpers.js';

const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092';
const frames = (page) =>
  page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));

async function historyErrors(browser) {
  const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  const project = { id: 'read-project', directory: '/fixture/read', name: 'Read', archived: false };
  const sessions = ['a', 'b', 'c'].map((id) => makeSession(id, project.id, { title: `Session ${id}` }));
  const history = Object.fromEntries(
    sessions.map((session) => [
      session.id,
      Array.from({ length: 30 }, (_, i) =>
        makeMessage(`${session.id}-${i}`, session.id, [textPart(`${session.id}-p${i}`, `short ${i}`)], {
          parent_id: i ? `${session.id}-${i - 1}` : null,
        }),
      ),
    ]),
  );
  const calls = [];
  let serial = 0,
    rangeSerial = 0,
    rejectB;
  function range(id, messages) {
    const start = history[id].indexOf(messages[0]);
    return {
      range_id: `r${++rangeSerial}`,
      branch_id: `${id}-branch`,
      path_head: `${id}-29`,
      start_depth: start,
      message_ids: messages.map((m) => m.id),
      before: start ? messages[0].id : null,
      after: null,
    };
  }
  await page.addInitScript(
    (project) => localStorage.setItem('ash.last-session', JSON.stringify({ project: project.id, id: 'a' })),
    project,
  );
  await mockRpc(page, async (call, socket) => {
    calls.push(call);
    switch (call.method) {
      case 'initialize':
        return { protocol_version: 10, instance_id: 'read-errors' };
      case 'model/list':
        return { current: '', choices: [] };
      case 'subscription/unsubscribe':
      case 'subscription/releaseRange':
        return null;
      case 'subscription/subscribe': {
        const scope = call.params.scope,
          id = scope.session_id;
        const messages = scope.kind === 'session' ? history[id].slice(-5) : [];
        return {
          subscription_id: String(++serial),
          snapshot: {
            scope,
            projects: scope.kind === 'projects' ? [project] : [],
            sessions: scope.kind === 'projects' ? [] : sessions,
            branches: scope.kind === 'session' ? [makeBranch(id, `${id}-29`)] : [],
            messages,
            history: scope.kind === 'session' ? range(id, messages) : null,
          },
        };
      }
      case 'session/history': {
        const id = call.params.branch_id[0];
        if (id === 'a') throw new Error('Session A read failed');
        if (id === 'b')
          await new Promise((_, reject) => {
            rejectB = reject;
          });
        const end = history[id].findIndex((message) => message.id === call.params.position.message_id);
        const messages = history[id].slice(Math.max(0, end - call.params.limit), end);
        socket.send(
          JSON.stringify({
            jsonrpc: '2.0',
            method: 'page',
            params: {
              subscription_id: call.params.subscription_id,
              request_id: call.params.request_id,
              page: {
                kind: 'history',
                range: range(id, messages),
                messages: messages.map((message) => ({
                  ...message,
                  parts: message.parts.map((part) => ({ ...part, durability: 'confirmed' })),
                })),
              },
            },
          }),
        );
        return null;
      }
      default:
        throw new Error(`Unexpected ${call.method}`);
    }
  });
  await page.goto(base);
  await waitForApp(page);
  await page.getByText('Session A read failed', { exact: true }).waitFor();
  await page.locator('.session-row[data-session="b"]').first().click();
  await page.waitForFunction(
    () =>
      document.querySelector('#conversation')?.dataset.session === 'b' &&
      document.querySelector('.history-load-button')?.getAttribute('aria-busy') === 'true',
  );
  assert.ok(rejectB, 'B fills its viewport despite A having failed');
  assert.equal(await page.getByText('Session A read failed', { exact: true }).count(), 0);
  await page.locator('.session-row[data-session="c"]').first().click();
  await page.locator('#message-c-29').waitFor();
  rejectB(new Error('Late session B failure'));
  await page.waitForFunction(
    () =>
      Number(document.querySelector('.conversation-list')?.dataset.messageCount) > 5 &&
      document.querySelector('.history-load-button')?.getAttribute('aria-busy') === 'false',
  );
  await frames(page);
  assert.equal(await page.getByText('Late session B failure', { exact: true }).count(), 0);
  assert.ok(calls.some((call) => call.method === 'session/history' && call.params.branch_id === 'c-branch'));
  await page.close();
}

async function latestEdit(browser) {
  const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  const project = { id: 'race-project', directory: '/fixture/read', name: 'Read', archived: false };
  const session = makeSession('race-session', project.id);
  const message = makeMessage(
    'race-message',
    session.id,
    ['a', 'b'].map((id) => ({
      id,
      durability: 'confirmed',
      body: {
        kind: 'tool',
        call_id: id,
        name: 'edit',
        progress: {
          kind: 'finished',
          preview: toolPreview(`${id}.txt`, { kind: 'edit', path: `${id}.txt` }),
          result: { success: true },
        },
      },
    })),
  );
  let releaseA,
    serial = 0;
  await page.addInitScript(
    ({ project, session }) =>
      localStorage.setItem('ash.last-session', JSON.stringify({ project: project.id, id: session.id })),
    { project, session },
  );
  await page.route('**/api/workspace/edit-diff', (route) =>
    route.fulfill({
      json: { path: route.request().postDataJSON().path, diff: '--- a\n+++ b\n@@ -1 +1 @@\n-old\n+new\n' },
    }),
  );
  await mockRpc(page, async (call) => {
    switch (call.method) {
      case 'initialize':
        return { protocol_version: 10, instance_id: 'read-race' };
      case 'model/list':
        return { current: '', choices: [] };
      case 'subscription/unsubscribe':
        return null;
      case 'subscription/subscribe': {
        const scope = call.params.scope;
        return {
          subscription_id: String(++serial),
          snapshot: {
            scope,
            projects: scope.kind === 'projects' ? [project] : [],
            sessions: scope.kind === 'projects' ? [] : [session],
            branches: scope.kind === 'session' ? [makeBranch(session.id, message.id)] : [],
            messages: scope.kind === 'session' ? [message] : [],
          },
        };
      }
      case 'session/toolInput': {
        if (call.params.part_id === 'a')
          await new Promise((resolve) => {
            releaseA = resolve;
          });
        return {
          kind: 'available',
          part_id: call.params.part_id,
          durability: 'confirmed',
          content: { path: `${call.params.part_id}.txt`, edits: [{ oldText: 'old', newText: 'new' }] },
        };
      }
      default:
        throw new Error(`Unexpected ${call.method}`);
    }
  });
  await page.goto(base);
  await waitForApp(page);
  await expandProcesses(page);
  await page.locator('[data-part="a"] .tool-file').click();
  assert.ok(releaseA);
  await page.locator('[data-part="b"] .tool-file').click();
  await page.locator('.diff-pane:visible .resource-title[title="b.txt"]').waitFor();
  releaseA();
  await frames(page);
  assert.equal(
    await page.locator('.diff-pane:visible .resource-title').getAttribute('title'),
    'b.txt',
    'Late A cannot override the later choice B',
  );
  await page.close();
}

async function wheelAndGrammar(browser) {
  const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  await mockConversation(page, 'Scroll', {
    tools: [
      {
        id: 'scroll-tool',
        name: 'bash',
        preview: toolPreview('echo x'),
        input: { command: 'echo x' },
        result: {
          kind: 'ok',
          text: Array.from({ length: 200 }, (_, i) => `line ${i}`).join('\n'),
          attachments: [],
        },
      },
    ],
  });
  await page.goto(base);
  await waitForApp(page);
  await expandProcesses(page);
  await page.locator('button.tool-name').click();
  await page.locator('.tool-output pre').waitFor({ state: 'attached' });
  const viewport = page.locator('.process-window');
  await viewport.waitFor();
  await frames(page);
  const track = viewport.locator(':scope > .scroll-overlay > .scroll-track');
  const synthetic = await track.evaluate(async (node) => {
    const viewport = node.closest('.scroll-viewport');
    viewport.scrollTop = 0;
    const events = [
      { deltaY: 50 },
      { deltaY: 2, deltaMode: 1 },
      { deltaY: 1, deltaMode: 2 },
      { deltaY: 50, ctrlKey: true },
    ].map((delta) => new WheelEvent('wheel', { ...delta, bubbles: true, cancelable: true }));
    for (const event of events) node.dispatchEvent(event);
    await new Promise((resolve) => requestAnimationFrame(resolve));
    return { canceled: events.some((event) => event.defaultPrevented), top: viewport.scrollTop };
  });
  assert.deepEqual(synthetic, { canceled: false, top: 0 }, 'Overlay wheel input is not handled by script');
  await viewport.evaluate((node) => (node.scrollTop = 100));
  await frames(page);
  const box = await track.boundingBox();
  await page.mouse.move(box.x + box.width / 2, box.y + box.height / 2);
  await page.mouse.wheel(0, 50);
  await page.waitForFunction(() => document.querySelector('.process-window').scrollTop > 120);
  const patterns = await page.evaluate(
    async () => (await import('/node_modules/@shikijs/langs/dist/emacs-lisp.mjs')).default[0].patterns.length,
  );
  assert.ok(patterns > 0, 'The real Lisp grammar is available to the diff viewer');
  await page.close();
}

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
try {
  await historyErrors(browser);
  await latestEdit(browser);
  await wheelAndGrammar(browser);
  console.log(
    'Read regressions passed: scoped history errors/busy state, latest Edit selection, native overlay wheel, real Lisp grammar',
  );
} finally {
  await browser.close();
}
