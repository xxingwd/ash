import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { setTimeout as delay } from 'node:timers/promises';
import {
  makeTurnSession,
  mockTurnRpc,
  turnSnapshot,
  openSettings,
  waitForApp,
  waitForRecoveryValue,
} from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5207';
const context = await browser.newContext({
  permissions: ['notifications'],
  viewport: { width: 1440, height: 960 },
});
const page = await context.newPage();
const errors = [],
  calls = [],
  observations = new Map();
page.on('pageerror', (error) => errors.push(error.message));
const project = {
  id: 'notifications',
  directory: '/fixture/notifications',
  name: 'Notifications',
  archived: false,
};
const sessions = ['a', 'b', 'child'].map((id) =>
  makeTurnSession(id, project.id, {
    title: `Task ${id}`,
    parent_id: id === 'child' ? 'a' : null,
    root_id: id === 'child' ? 'a' : id,
    last_result: { kind: 'stopped', reason: 'end_turn' },
  }),
);
let registration = 0;
await page.addInitScript(() => {
  localStorage.setItem('ash.last-session', JSON.stringify({ id: 'a' }));
  Object.defineProperty(document, 'hasFocus', { value: () => true });
  window.permissionRequests = 0;
  const request = Notification.requestPermission.bind(Notification);
  Notification.requestPermission = () => {
    window.permissionRequests++;
    return request();
  };
  window.notificationDeliveries = [];
  const show = ServiceWorkerRegistration.prototype.showNotification;
  ServiceWorkerRegistration.prototype.showNotification = function (title, options) {
    window.notificationDeliveries.push({ title, ...options });
    return show.call(this, title, options);
  };
});
const handleRpc = (call, socket) => {
  calls.push(call);
  if (call.method === 'initialize') {
    observations.clear();
    return { protocol_version: 19, instance_id: 'fixture-instance' };
  }
  if (call.method === 'model/defaults') return { model: 'fixture/coding', child_model: null };
  if (call.method === 'model/list') return { current: 'fixture/coding', choices: [] };
  if (call.method === 'subscription/unsubscribe') {
    observations.delete(call.params.subscription_id);
    return null;
  }
  if (call.method === 'subscription/subscribe') {
    const scope = call.params.scope,
      id = String(++registration);
    observations.set(id, { scope, socket });
    return {
      subscription_id: id,
      snapshot: turnSnapshot(scope, [project], sessions),
    };
  }
  throw new Error(`Unexpected notification RPC ${call.method}`);
};
await mockTurnRpc(page, handleRpc, { initialize: false });
async function emit(id, patch) {
  const index = sessions.findIndex((session) => session.id === id);
  const view = (sessions[index] = {
    ...sessions[index],
    ...patch,
    revision: String(Number(sessions[index].revision) + 1),
  });
  for (const [subscription_id, { scope, socket }] of observations)
    if (scope.kind === 'project' || (scope.kind === 'session' && scope.session_id === id))
      socket.send(
        JSON.stringify({
          jsonrpc: '2.0',
          method: 'event',
          params: { subscription_id, event: { kind: 'session', view } },
        }),
      );
  if (id === 'child') return; // The collapsed child has no visible status row.
  await page.waitForFunction(
    ({ id, active }) => {
      // The status indicator observes the same project events as notification delivery.
      const row = document.querySelector(`.session-row[data-session="${id}"]`);
      return row && !!row.querySelector('.session-state.loading') === !!active;
    },
    { id, active: view.active_turn_id },
  );
}
const run = (id) => emit(id, { active_turn_id: `${id}-${crypto.randomUUID()}`, last_result: null });
const finish = (id, result = { kind: 'stopped', reason: 'end_turn' }) =>
  emit(id, { active_turn_id: null, last_result: result });
async function notifications() {
  return page.evaluate(async () => {
    const registration = await navigator.serviceWorker.getRegistration();
    return registration
      ? (await registration.getNotifications()).map((n) => ({
          title: n.title,
          body: n.body,
          data: n.data,
          tag: n.tag,
        }))
      : [];
  });
}
async function waitForNotifications(matches) {
  const deadline = Date.now() + 10000;
  let current;
  do {
    current = await notifications();
    if (matches(current)) return current;
    await delay(20);
  } while (Date.now() < deadline);
  assert.fail(`Notifications did not match: ${JSON.stringify(current)}`);
}
const waitForCount = (count) => waitForNotifications((current) => current.length === count);
const readySession = (id) => page.locator(`.conversation-pane[data-session="${id}"][data-ready="true"]`);
const clear = () =>
  page.evaluate(async () => {
    for (const n of await (await navigator.serviceWorker.ready).getNotifications()) n.close();
  });
try {
  await page.goto(base);
  await waitForApp(page);
  await readySession('a').waitFor();
  await page.locator('.session-row[data-session="b"]').first().waitFor();
  await page.waitForFunction(() => localStorage.getItem('ash.notifications') === 'true');
  assert.equal(await page.evaluate(() => window.permissionRequests), 0, 'Existing permission is reused');
  assert.equal(await page.evaluate(() => navigator.serviceWorker.getRegistration().then(Boolean)), true);
  assert.deepEqual(await notifications(), [], 'Historical results do not notify');
  await run('a');
  await finish('a');
  await run('b');
  await finish('b');
  const [completed] = await waitForCount(1);
  assert.equal(completed.title, 'Task b');
  await finish('b');
  await run('b');
  await finish('b', { kind: 'failed', error: 'private error details' });
  await waitForNotifications((current) => current[0]?.body.includes('失败'));
  assert.equal(
    (await notifications()).length,
    1,
    'Shared scopes and repeated runs reuse the session notification tag',
  );
  assert.ok(!(await notifications())[0].body.includes('private error details'));
  await clear();
  await run('b');
  await finish('b', { kind: 'cancelled' });
  await run('child');
  await finish('child');
  await run('b');
  await finish('b', { kind: 'yielded' });
  await run('b');
  await emit('b', {
    active_turn_id: null,
    selected_branch_id: 'b-preserved-branch',
    last_result: { kind: 'stopped', reason: 'end_turn' },
  });
  await run('b');
  await emit('b', {
    active_turn_id: null,
    last_result: { kind: 'stopped', reason: 'end_turn' },
    queued: 1,
    dispatch_enabled: true,
  });
  assert.deepEqual(
    await notifications(),
    [],
    'Cancellation, preserved history, child Agents, yielding and continuing queues stay quiet',
  );

  const connections = calls.filter((call) => call.method === 'initialize').length;
  await page.evaluate(() => {
    Object.defineProperty(document, 'hidden', { configurable: true, value: true });
    document.dispatchEvent(new Event('visibilitychange'));
  });
  await run('a');
  await finish('a');
  await waitForCount(1);
  assert.equal((await notifications())[0].title, 'Task a', 'The background conversation still notifies');
  assert.equal(calls.filter((call) => call.method === 'initialize').length, connections);
  await page.evaluate(() => {
    Object.defineProperty(document, 'hidden', { configurable: true, value: false });
    document.dispatchEvent(new Event('visibilitychange'));
  });
  await page.locator('.session-row[data-session="b"]').first().click();
  const draft = readySession('b').locator('#message-input');
  await draft.fill('Keep draft B');
  await draft.blur();
  await waitForRecoveryValue(page, `ash.input.${project.id}/b`, (value) => value?.text === 'Keep draft B');
  const documentToken = await page.evaluate(() => (window.notificationDocument = crypto.randomUUID()));
  const worker = context.serviceWorkers()[0];
  await worker.evaluate(async () => {
    const [notification] = await self.registration.getNotifications();
    // Exercise the actual worker click handler without depending on the OS notification tray.
    const event = new Event('notificationclick');
    let completion;
    Object.defineProperties(event, {
      notification: { value: notification },
      waitUntil: {
        value: (promise) => {
          completion = promise;
        },
      },
    });
    self.dispatchEvent(event);
    await completion.catch(() => {}); // Synthetic events cannot grant native window-focus activation.
  });
  await page.waitForURL('**/sessions/a');
  await waitForCount(0);
  assert.equal(
    await page.evaluate(() => window.notificationDocument),
    documentToken,
    'Notification clicks reuse the router without reloading',
  );
  await page.locator('.session-row[data-session="b"]').first().click();
  await page.waitForFunction(
    () =>
      document.querySelector('.conversation-pane[data-session="b"] #message-input')?.value === 'Keep draft B',
  );
  assert.equal(await draft.inputValue(), 'Keep draft B');

  await run('a');
  sessions[0] = {
    ...sessions[0],
    active_turn_id: null,
    last_result: { kind: 'stopped', reason: 'end_turn' },
  };
  await page.keyboard.press('Control+k');
  await page.getByRole('option').filter({ hasText: '刷新状态' }).click();
  await page
    .locator('.session-row[data-session="a"] .session-state.loading')
    .first()
    .waitFor({ state: 'detached' });
  await waitForCount(1);
  assert.equal(
    (await notifications())[0].title,
    'Task a',
    'A reconnect snapshot detects a task that finished while disconnected',
  );
  assert.equal(
    await page.evaluate(() => window.notificationDeliveries.length),
    4,
    'Repeated scopes do not call the notification API twice',
  );
  await clear();
  await openSettings(page, '通知');
  const notificationToggle = page.getByRole('button', { name: '关闭任务通知', exact: true });
  assert.equal(await notificationToggle.getAttribute('aria-pressed'), 'true');
  assert.equal(await notificationToggle.evaluate((node) => node.hasAttribute('data-pressed')), true);
  await notificationToggle.focus();
  await notificationToggle.press('Enter');
  assert.equal(
    await page.getByRole('button', { name: '开启任务通知', exact: true }).getAttribute('aria-pressed'),
    'false',
  );
  await page.locator('#close-settings').click();
  await run('a');
  await finish('a');
  assert.deepEqual(await notifications(), [], 'Turning notifications off takes effect immediately');
  assert.equal(
    calls.filter(
      (call) =>
        call.method === 'subscription/subscribe' &&
        call.params.scope.kind === 'session' &&
        call.params.scope.session_id === 'child',
    ).length,
    0,
    'Notifications never open child detail subscriptions',
  );
  await openSettings(page, '通知');
  const artifacts = new URL('../tmp/ui-review/notifications/', import.meta.url);
  await mkdir(artifacts, { recursive: true });
  for (const [width, height, theme] of [
    [1440, 960, 'light'],
    [1440, 960, 'dark'],
    [375, 812, 'light'],
    [320, 568, 'dark'],
  ]) {
    await page.setViewportSize({ width, height });
    await page.evaluate(
      (theme) => window.dispatchEvent(new CustomEvent('ash-set-theme', { detail: theme })),
      theme,
    );
    const content = page.locator('#settings-dialog');
    // Responsive scroll viewports finish their ResizeObserver update before paint.
    await page.waitForFunction(() => {
      const node = document.getElementById('settings-dialog');
      return node && node.scrollWidth <= node.clientWidth + 1;
    });
    assert.ok(
      await content.evaluate((node) => node.scrollWidth <= node.clientWidth + 1),
      'Settings fit the viewport',
    );
    await page.screenshot({ path: new URL(`${width}-${theme}.png`, artifacts).pathname });
  }
  await context.grantPermissions([], { origin: new URL(base).origin });
  await page.evaluate(() => window.dispatchEvent(new Event('focus')));
  await page.getByText('通知已被浏览器阻止，请先在网站权限中允许通知。', { exact: true }).waitFor();
  assert.equal(await page.getByRole('button', { name: '开启任务通知', exact: true }).isDisabled(), true);
  // The toggle models the saved preference, including disabling it after browser permission is revoked.
  await page.evaluate(() => {
    localStorage.setItem('ash.notifications', 'true');
    window.dispatchEvent(new Event('focus'));
  });
  const revokedToggle = page.getByRole('button', { name: '关闭任务通知', exact: true });
  assert.equal(await revokedToggle.getAttribute('aria-pressed'), 'true');
  assert.equal(await revokedToggle.isEnabled(), true);
  await revokedToggle.focus();
  await revokedToggle.press('Space');
  assert.equal(
    await page.getByRole('button', { name: '开启任务通知', exact: true }).getAttribute('aria-pressed'),
    'false',
  );
  assert.equal(await page.getByRole('button', { name: '开启任务通知', exact: true }).isDisabled(), true);
  assert.equal(
    await page.evaluate(() => window.permissionRequests),
    0,
    'Denied permission is never requested repeatedly',
  );
  const unsupported = await context.newPage();
  unsupported.on('pageerror', (error) => errors.push(error.message));
  await unsupported.addInitScript(() => Object.defineProperty(window, 'Notification', { value: undefined }));
  await mockTurnRpc(unsupported, handleRpc, { initialize: false });
  await unsupported.goto(base);
  await waitForApp(unsupported);
  await openSettings(unsupported, '通知');
  await unsupported
    .getByText('当前环境不支持系统通知，请使用支持通知的浏览器并通过 HTTPS 或 localhost 访问。', {
      exact: true,
    })
    .waitFor();
  assert.equal(
    await unsupported.getByRole('button', { name: '开启任务通知', exact: true }).isDisabled(),
    true,
  );
  // Browser decisions are the only simulated boundary; the first-open request, preferences and worker stay real.
  for (const result of ['granted', 'denied', 'default', 'blocked', 'error']) {
    const onboardingContext = await browser.newContext({ permissions: ['notifications'] });
    const onboarding = await onboardingContext.newPage();
    onboarding.on('pageerror', (error) => errors.push(error.message));
    await onboarding.addInitScript((result) => {
      let permission = result === 'blocked' ? 'denied' : 'default';
      window.permissionRequests = 0;
      Object.defineProperty(Notification, 'permission', { get: () => permission });
      Notification.requestPermission = async () => {
        window.permissionRequests++;
        if (result === 'error') throw new Error('permission unavailable');
        permission = result;
        return permission;
      };
    }, result);
    await mockTurnRpc(onboarding, handleRpc, { initialize: false });
    await onboarding.goto(new URL('/sessions/a', base).href);
    await waitForApp(onboarding);
    await onboarding.mouse.click(5, 5); // Supply the user activation required by permission prompts.
    await onboarding.waitForFunction(
      (expected) => localStorage.getItem('ash.notifications') === expected,
      String(result === 'granted'),
    );
    assert.equal(
      await onboarding.evaluate(() => window.permissionRequests),
      result === 'blocked' ? 0 : 1,
      'First open requests permission once unless the browser already blocked it',
    );
    await onboarding.reload();
    await waitForApp(onboarding);
    assert.equal(await onboarding.evaluate(() => window.permissionRequests), 0, 'Reload never asks again');
    if (result === 'default') {
      await openSettings(onboarding, '通知');
      await onboarding.getByRole('button', { name: '开启任务通知', exact: true }).click();
      assert.equal(
        await onboarding.evaluate(() => window.permissionRequests),
        1,
        'Settings can request permission after the first request is dismissed',
      );
    }
    if (result === 'blocked') {
      await openSettings(onboarding, '通知');
      assert.equal(
        await onboarding.getByRole('button', { name: '开启任务通知', exact: true }).isDisabled(),
        true,
      );
      assert.equal(
        await onboarding.evaluate(() => window.permissionRequests),
        0,
        'An already blocked permission is not requested again',
      );
    }
    await onboardingContext.close();
  }
  const failed = await browser.newContext({ permissions: ['notifications'] });
  const failedPage = await failed.newPage();
  failedPage.on('pageerror', (error) => errors.push(error.message));
  await failedPage.addInitScript(() => {
    const stored = sessionStorage.getItem('notificationPermission');
    let permission = stored || 'default';
    window.permissionRequests = 0;
    Object.defineProperty(Notification, 'permission', { get: () => permission });
    Notification.requestPermission = async () => {
      window.permissionRequests++;
      permission = 'granted';
      sessionStorage.setItem('notificationPermission', permission);
      return permission;
    };
    const register = navigator.serviceWorker.register.bind(navigator.serviceWorker);
    navigator.serviceWorker.register = (...args) => {
      const attempts = Number(sessionStorage.getItem('workerAttempts') || 0) + 1;
      sessionStorage.setItem('workerAttempts', String(attempts));
      return attempts === 1 ? Promise.reject(new Error('worker unavailable')) : register(...args);
    };
  });
  await mockTurnRpc(failedPage, handleRpc, { initialize: false });
  await failedPage.goto(base);
  await waitForApp(failedPage);
  await failedPage.mouse.click(5, 5);
  await failedPage.waitForFunction(() => sessionStorage.getItem('workerAttempts') === '1');
  assert.equal(
    await failedPage.evaluate(() => localStorage.getItem('ash.notifications')),
    null,
    'Registration failure does not count as a decline',
  );
  await failedPage.reload();
  await waitForApp(failedPage);
  await failedPage.waitForFunction(() => localStorage.getItem('ash.notifications') === 'true');
  assert.equal(
    await failedPage.evaluate(() => window.permissionRequests),
    0,
    'Retry uses the granted permission without asking again',
  );
  await failed.close();
  assert.deepEqual(errors, []);
  console.log(
    'Notifications: first-open permission, real worker delivery, background connection, deduplication, quiet cases, click routing, draft retention, snapshot recovery, denied/unsupported environments and responsive settings pass',
  );
} finally {
  await context.close();
  await browser.close();
}
