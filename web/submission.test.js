import assert from 'node:assert/strict';
import { chromium } from 'playwright';
import { makeSession, makeMessage, makeBranch, textPart, mockRpc, waitForApp } from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const project = { id: 'p', directory: '/fixture', name: 'Fixture', archived: false };
const session = makeSession('s', project.id);
const text = '需要确认的原始正文';
const input = { content: [{ kind: 'text', text }] };
const pending = {
  id: 'same-id',
  session: session.id,
  branch: `${session.id}-branch`,
  text,
  input,
  mode: 'followup',
};
const frame = (page) =>
  page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
const gate = () => {
  let release;
  const promise = new Promise((resolve) => (release = resolve));
  return { promise, release };
};

async function scenario({
  name,
  restored = true,
  effectiveMode = 'followup',
  storedMode = 'followup',
  branch = pending.branch,
  outcome = 'success',
  slow = false,
  firstUnknown = false,
  legacy = false,
}) {
  const page = await browser.newPage();
  page.setDefaultTimeout(10000);
  const delayed = gate();
  let started;
  const sending = new Promise((resolve) => (started = resolve));
  let calls = 0;
  const requests = [];
  let message = makeMessage(pending.id, session.id, [textPart('input-text', text)], {
    role: 'user',
    branch_id: branch,
    mode: effectiveMode,
    execution: null,
  });
  await page.addInitScript(
    ({ project, session, pending, restored }) => {
      localStorage.setItem('ash.last-session', JSON.stringify({ project: project.id, id: session.id }));
      if (restored) localStorage.setItem(`ash.uncertain.${session.id}`, JSON.stringify(pending));
    },
    { project, session, pending: legacy ? { ...pending, mode: undefined } : pending, restored },
  );
  const sockets = await mockRpc(page, async (call) => {
    switch (call.method) {
      case 'initialize':
        return { protocol_version: 10, instance_id: `submission-${name}` };
      case 'model/list':
        return { current: '', choices: [] };
      case 'subscription/unsubscribe':
        return null;
      case 'subscription/subscribe': {
        const scope = call.params.scope;
        return {
          subscription_id: JSON.stringify(scope),
          snapshot: {
            scope,
            projects: scope.kind === 'projects' ? [project] : [],
            sessions: scope.kind === 'projects' ? [] : [session],
            messages: scope.kind === 'session' && restored ? [message] : [],
            branches: scope.kind === 'session' ? [makeBranch(session.id, restored ? message.id : null)] : [],
          },
        };
      }
      case 'session/send': {
        calls++;
        if (!restored && calls === 1) message = { ...message, id: call.params.message_id };
        requests.push(call.params);
        started();
        if (slow) await delayed.promise;
        if (outcome === 'conflict' || call.params.branch_id !== branch || call.params.mode !== storedMode)
          throw Object.assign(new Error('fixture identity conflict'), { kind: 'Conflict' });
        if (outcome === 'unknown' || (firstUnknown && calls === 1))
          throw Object.assign(new Error('fixture outcome unknown'), { kind: 'OutcomeUnknown' });
        return null;
      }
      default:
        throw new Error(`Unexpected RPC ${call.method}`);
    }
  });
  try {
    await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5176');
    await waitForApp(page);
    if (!restored) {
      await page.locator('#message-input').fill(text);
      await page.locator('#message-input').press('Enter');
    }
    await sending;
    if (slow) {
      const subscription = JSON.stringify({ kind: 'session', session_id: session.id });
      for (const socket of sockets) {
        for (let i = 0; i < 3; i++) sockets.emitMessage(socket, message, subscription);
      }
      await frame(page);
      assert.equal(calls, 1, `${name}: repeated baselines while sending do not cause a second send`);
      assert.equal(await page.locator('#message-input').inputValue(), text);
      delayed.release();
    }
    if (outcome === 'unknown') {
      await page.getByText('fixture outcome unknown', { exact: false }).waitFor();
      const subscription = JSON.stringify({ kind: 'session', session_id: session.id });
      for (const socket of sockets)
        for (let i = 0; i < 3; i++) sockets.emitMessage(socket, message, subscription);
      await frame(page);
      assert.equal(calls, 1, `${name}: unknown verification is not retried on later updates`);
      assert.ok(await page.evaluate((id) => localStorage.getItem(`ash.uncertain.${id}`), session.id));
      assert.equal(await page.locator('#message-input').inputValue(), text);
    } else if (
      outcome === 'conflict' ||
      pending.branch !== branch ||
      (legacy ? 'steer' : pending.mode) !== storedMode
    ) {
      await page.getByText('fixture identity conflict', { exact: false }).waitFor();
      assert.equal(
        await page.evaluate((id) => localStorage.getItem(`ash.uncertain.${id}`), session.id),
        null,
      );
      assert.equal(
        await page.locator('#message-input').inputValue(),
        text,
        `${name}: conflict preserves the draft`,
      );
    } else {
      await page.waitForFunction((id) => localStorage.getItem(`ash.uncertain.${id}`) === null, session.id);
      await page.waitForFunction(() => document.querySelector('#message-input')?.value === '');
      assert.equal(calls, firstUnknown ? 2 : 1);
    }
    for (const request of requests)
      assert.deepEqual(request, {
        branch_id: pending.branch,
        message_id: restored ? pending.id : message.id,
        input,
        mode: legacy ? 'steer' : 'followup',
      });
    console.log(`PASS ${name}`);
  } finally {
    delayed.release();
    await page.close();
  }
}

try {
  await scenario({ name: 'same ID and body, different branch', branch: 'other-branch' });
  await scenario({ name: 'same ID and body, different original mode', storedMode: 'steer' });
  await scenario({ name: 'promoted followup confirms its original mode', effectiveMode: 'steer' });
  await scenario({
    name: 'legacy missing mode retries as steer',
    legacy: true,
    storedMode: 'steer',
    effectiveMode: 'steer',
  });
  await scenario({ name: 'slow confirmation and repeated updates', slow: true });
  await scenario({ name: 'unknown confirmation does not loop', outcome: 'unknown' });
  await scenario({ name: 'normal send with baseline in flight', restored: false, slow: true });
  await scenario({
    name: 'unknown send with an already received baseline',
    restored: false,
    slow: true,
    firstUnknown: true,
  });
} finally {
  await browser.close();
}
