import { waitForApp, setTheme, openSettings } from './test-helpers.js';
import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
const artifacts = new URL('../tmp/', import.meta.url);
await mkdir(artifacts, { recursive: true });

const browser = await chromium.launch({
  headless: true,
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const context = await browser.newContext({ viewport: { width: 1440, height: 960 }, colorScheme: 'light' });
const page = await context.newPage();
const errors = [];
page.on('pageerror', (error) => errors.push(error.message));
const projectDirectory = process.env.ASH_WEB_TEST_PROJECT;
assert.ok(projectDirectory, 'Set ASH_WEB_TEST_PROJECT to the directory printed by the browser fixture');
async function openProject(directory, name = '') {
  await page.locator('#add-project').click();
  await page.locator('#project-directory').fill(directory);
  await page.locator('#project-label').fill(name);
  await page.locator('#save-project').click();
  await page.locator('#project-dialog').waitFor({ state: 'hidden' });
}
async function sessionRow(title) {
  const row = page.locator('.session-row').filter({ hasText: title });
  while (!(await row.count()) && (await page.locator('.more-sessions').count()))
    await page.locator('.more-sessions').first().click();
  assert.ok(await row.count(), `Missing session: ${title}`);
  return row.first();
}
async function findSession(title) {
  await (await sessionRow(title)).click();
  await until(() => !document.querySelector('#message-input').disabled);
}
async function viewportFits() {
  const geometry = await page.evaluate(() => {
    const composer = document.querySelector('.composer').getBoundingClientRect();
    const pane = document.querySelector('.conversation-pane').getBoundingClientRect();
    return {
      composerTop: composer.top,
      composerBottom: composer.bottom,
      paneBottom: pane.bottom,
      height: innerHeight,
      documentHeight: document.documentElement.scrollHeight,
      width: innerWidth,
      documentWidth: document.documentElement.scrollWidth,
    };
  });
  assert.ok(geometry.composerTop >= 0 && geometry.composerBottom <= geometry.height);
  assert.ok(geometry.paneBottom <= geometry.height);
  assert.ok(geometry.documentHeight <= geometry.height && geometry.documentWidth <= geometry.width);
}
async function readerAnchor() {
  return page.evaluate(() => {
    const host = document.querySelector('#conversation'),
      top = host.getBoundingClientRect().top;
    const node = [...host.querySelectorAll('[data-turn]')].find(
      (n) => n.getBoundingClientRect().bottom > top,
    );
    return { id: node.dataset.turn, top: node.getBoundingClientRect().top - top };
  });
}
async function assertAnchor(anchor) {
  const top = await page.evaluate((id) => {
    const host = document.querySelector('#conversation');
    return (
      host.querySelector(`[data-turn="${id}"]`).getBoundingClientRect().top - host.getBoundingClientRect().top
    );
  }, anchor.id);
  assert.ok(Math.abs(top - anchor.top) < 2, `Reader anchor moved by ${top - anchor.top}px`);
}
async function until(fn) {
  await page.waitForFunction(fn, null, { timeout: 10000 });
}
try {
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await waitForApp(page);
  assert.equal(await page.locator('.project-group').count(), 0);
  await openProject(projectDirectory);
  await page.locator('.session-row').first().waitFor();
  await viewportFits();
  assert.equal(await page.locator('html').getAttribute('data-theme-preference'), 'system');
  assert.equal(await page.locator('html').getAttribute('data-theme'), 'light');
  assert.equal(
    await page.evaluate(() => getComputedStyle(document.body).backgroundColor),
    'rgb(255, 255, 255)',
  );
  await page.emulateMedia({ colorScheme: 'dark' });
  await until(() => document.documentElement.dataset.theme === 'dark');
  assert.equal(await page.evaluate(() => getComputedStyle(document.body).backgroundColor), 'rgb(22, 22, 24)');
  await setTheme(page, 'light');
  await page.reload();
  await page.locator('.session-row').first().waitFor();
  assert.equal(await page.locator('html').getAttribute('data-theme'), 'light');
  await setTheme(page, 'system');
  await until(() => document.documentElement.dataset.theme === 'dark');
  await findSession('browser fixture history');
  await waitForApp(page);
  await page.locator('#conversation').getByText('browser fixture history', { exact: true }).waitFor();
  assert.equal(await page.locator('.agent-row').count(), 2);
  await page.locator('.agent-row').nth(1).click();
  await page.locator('.current-task').getByText('hold', { exact: true }).waitFor();
  await page.screenshot({ path: new URL('ash-web-dark.png', artifacts).pathname, fullPage: true });
  await setTheme(page, 'light');
  await until(
    () =>
      getComputedStyle(document.querySelector('.session-row.selected')).backgroundColor ===
      'rgb(227, 227, 232)',
  );
  await page.screenshot({ path: new URL('ash-web-light.png', artifacts).pathname, fullPage: true });
  console.log(
    'Themes: system changes, explicit override and reload persistence OK; real history and child state OK',
  );

  await page.locator('.new-session').first().click();
  await until(() => document.querySelector('#session-title').textContent === '新会话');
  await page.locator('#message-input').waitFor({ state: 'visible' });
  await until(() => !document.querySelector('#message-input').disabled);
  assert.equal(await page.locator('.session-row.selected').count(), 0);
  await page.locator('#message-input').fill('unsent project draft');
  await page.reload();
  await until(() => !document.querySelector('#message-input').disabled);
  assert.equal(await page.locator('.session-row.selected').count(), 0);
  assert.equal(await page.locator('#message-input').inputValue(), 'unsent project draft');
  await page.locator('#message-input').fill('<script>window.ashXss = true</script>');
  await page.locator('#message-input').press('Enter');
  await page.getByText('<script>window.ashXss = true</script>', { exact: true }).first().waitFor();
  await until(
    () =>
      document.querySelectorAll('.assistant-message').length === 1 &&
      document.querySelector('.assistant-message').getAttribute('aria-busy') === 'false',
  );
  assert.equal(await page.evaluate(() => window.ashXss), undefined);
  assert.equal(await page.locator('.user-message').count(), 1);
  const emptyId = await page.locator('.session-row.selected').getAttribute('data-session');
  await page.waitForFunction((id) => document.querySelector('.session-row')?.dataset.session === id, emptyId);
  await page.reload();
  await until(() => !document.querySelector('#message-input').disabled);
  assert.equal(
    await page.locator('.session-row').first().getAttribute('data-session'),
    emptyId,
    'Recent writes must lead the list after reload',
  );

  const ids = [];
  let failOnce = true;
  await page.route('**/messages', async (route) => {
    const data = route.request().postDataJSON();
    ids.push(data.submission_id);
    if (failOnce) {
      failOnce = false;
      await route.abort();
    } else await route.continue();
  });
  await page.locator('#message-input').fill('retry browser message');
  await page.locator('#message-input').press('Enter');
  await until(() => document.querySelector('#notice').textContent.includes('发送结果尚未确认'));
  await until(() => !document.querySelector('#send').disabled);
  await page.locator('#message-input').press('Enter');
  await until(
    () =>
      document.querySelectorAll('.assistant-message').length === 2 &&
      document.querySelector('#message-input').value === '',
  );
  assert.equal(ids.length, 2);
  assert.equal(ids[0], ids[1]);
  assert.equal(await page.locator('.user-message').count(), 2);
  await page.unroute('**/messages');

  await page.locator('#message-input').fill('hold');
  await page.locator('#message-input').press('Enter');
  await until(
    () =>
      document.querySelector('#send').dataset.action === 'stop' && !document.querySelector('#send').disabled,
  );
  await page.locator('#message-input').fill('queued after hold');
  await until(() => !document.querySelector('#send').disabled);
  assert.equal(await page.locator('#send').getAttribute('data-action'), 'send');
  assert.equal(await page.locator('#send').getAttribute('aria-label'), '添加到执行队列');
  await page.locator('#message-input').press('Enter');
  await until(() => document.querySelector('#queue-hint').textContent.includes('1 条'));
  assert.equal(await page.locator('#send').getAttribute('data-action'), 'stop');
  let cancelRoute;
  await page.route('**/api/sessions/*/cancel', (route) => {
    cancelRoute = route;
  });
  await page.locator('#send[data-action=stop]').click();
  await until(() => document.querySelector('#send').getAttribute('aria-label') === '正在停止');
  assert.ok(cancelRoute);
  await page.locator('#message-input').fill('draft retained while stopping');
  assert.equal(await page.locator('#send').isDisabled(), true);
  assert.equal(await page.locator('#send').getAttribute('data-action'), 'stop');
  await page.locator('#message-input').press('Enter');
  assert.equal(
    await page.locator('#composer').getAttribute('aria-busy'),
    'false',
    'Enter must respect the disabled stop-in-progress action',
  );
  await cancelRoute.continue();
  await until(
    () =>
      document.querySelectorAll('.assistant-message').length === 4 &&
      document.querySelector('#composer').dataset.phase === 'idle',
  );
  await page.unroute('**/api/sessions/*/cancel');
  assert.equal(await page.locator('#message-input').inputValue(), 'draft retained while stopping');
  assert.equal(await page.locator('#send').getAttribute('data-action'), 'send');
  await page.locator('#message-input').fill('');
  assert.equal(await page.locator('.user-message').count(), 4);
  await page.getByText('已取消', { exact: true }).first().waitFor();
  await page.locator('#messages-panel').scrollIntoViewIfNeeded();
  assert.equal(await page.locator('.inbox-card').count(), 4);
  await page.locator('[data-filter="agent"]').click();
  assert.equal(await page.locator('.inbox-card').count(), 0);
  await page.locator('[data-filter="all"]').click();
  console.log(
    'Unsent draft reload, first-send creation, safe rendering, idempotent retry, FIFO queue/cancel and message filters OK',
  );

  await findSession('browser fixture history');
  const retainedRoot = await page.locator('.session-row.selected').getAttribute('data-session');
  await page.locator(`[data-session="${emptyId}"]`).click();
  await until(() => !document.querySelector('#message-input').disabled);
  const compactStreams = [];
  const trackCompactStream = (request) => {
    if (request.url().endsWith('/events')) compactStreams.push(request.url());
  };
  page.on('request', trackCompactStream);
  await page.locator('.session-row.selected').click({ button: 'right' });
  await page.locator('[data-menu-action=compact]').click();
  await page.locator('.summary-card').waitFor();
  assert.equal(await page.locator('.user-message').count(), 0);
  await findSession('browser fixture history');
  assert.equal(
    compactStreams.filter((url) => url.includes(retainedRoot)).length,
    0,
    'Compacting one session must retain other sessions and their streams',
  );
  await page.locator(`[data-session="${emptyId}"]`).click();
  await until(() => !document.querySelector('#message-input').disabled);
  page.off('request', trackCompactStream);
  await page.locator('#message-input').fill('after compaction');
  await page.locator('#message-input').press('Enter');
  await until(() => document.querySelector('.assistant-message')?.getAttribute('aria-busy') === 'false');
  assert.equal(await page.locator('#close-session').count(), 0);
  // Closing an actor remains a runtime API operation, independent from browser navigation.
  assert.equal(
    (await page.request.post(new URL(`/api/sessions/${emptyId}/close`, page.url()).href)).status(),
    204,
  );
  await page.reload();
  await until(() => !document.querySelector('#message-input').disabled);
  await page.getByText('after compaction', { exact: true }).first().waitFor();
  console.log('Compaction baseline refresh, close and persisted session restore OK');

  await page.locator('#add-project').click();
  await page.locator('#project-directory').fill(projectDirectory + '/does-not-exist');
  await page.locator('#save-project').click();
  await page.locator('#project-error').filter({ hasText: '无法打开项目目录' }).waitFor();
  await page.locator('#cancel-project').click();
  await openProject(projectDirectory + '/browser-added-project', 'Browser added project');
  await page.locator('.project-name').filter({ hasText: 'Browser added project' }).waitFor();
  assert.equal(await page.locator('.project-group').count(), 2);
  await page.locator('.new-session').first().click();
  await page.locator('#message-input').fill('root project draft');
  await page
    .locator('.project-group')
    .filter({ hasText: 'Browser added project' })
    .locator('.new-session')
    .click();
  await page.locator('#message-input').fill('added project draft');
  await page.locator('.new-session').first().click();
  assert.equal(await page.locator('#message-input').inputValue(), 'root project draft');
  await page
    .locator('.project-group')
    .filter({ hasText: 'Browser added project' })
    .locator('.new-session')
    .click();
  assert.equal(await page.locator('#message-input').inputValue(), 'added project draft');
  await page
    .locator('.project-group')
    .filter({ hasText: 'Browser added project' })
    .locator('.project-label')
    .click({ button: 'right' });
  await page.locator('[data-menu-action=remove]').click();
  await page.reload();
  await page.locator('.session-row').first().waitFor();
  assert.equal(await page.locator('.project-group').count(), 1);
  assert.ok((await page.locator('.session-row').count()) <= 9);
  await viewportFits();
  console.log(
    'Manual project add/remove persists; nonexistent directory gives a useful error; session list is bounded',
  );

  await (await sessionRow('locked fixture')).click();
  await page.locator('#notice-text').filter({ hasText: '另一个 Ash 进程' }).waitFor();
  assert.equal(
    await page
      .locator('#notice-text')
      .textContent()
      .then((t) => t.includes('internal server error')),
    false,
  );
  await page.locator('#dismiss-notice').click();
  await findSession('scroll fixture 0');
  await until(() => document.querySelector('#conversation')?.textContent?.includes('scroll fixture 64'));
  const mountedTurns = () => page.locator('#conversation [data-turn]').count();
  assert.ok(
    (await mountedTurns()) > 0 && (await mountedTurns()) < 24,
    `long history stays windowed (${await mountedTurns()})`,
  );
  assert.equal(await page.locator('#conversation .user-message', { hasText: 'scroll fixture 0' }).count(), 0);
  await viewportFits();
  await page.evaluate(() => {
    document.querySelector('#conversation').scrollTop = 0;
  });
  await page.locator('#conversation .user-message', { hasText: 'scroll fixture 0' }).waitFor();
  assert.ok((await mountedTurns()) < 24, `earlier history stays windowed (${await mountedTurns()})`);
  await page.locator('#scroll-bottom').waitFor({ state: 'visible' });
  const originalNode = await page.locator('#conversation [data-turn]').first().elementHandle();
  const anchor = await readerAnchor();
  await page.locator('#refresh-status').click();
  assert.equal(await originalNode.evaluate((node) => node.isConnected), true);
  await assertAnchor(anchor);
  const retainedSession = await page.locator('.session-row.selected').getAttribute('data-session');
  const retainedAnchor = await readerAnchor();
  await page.locator('.new-session').first().click();
  await page.locator(`[data-session="${retainedSession}"]`).click();
  await until(() => !document.querySelector('#message-input').disabled);
  assert.equal(
    await originalNode.evaluate((node) => node.isConnected),
    true,
    'Revisiting retains the same rendered history',
  );
  await assertAnchor(retainedAnchor);
  // Drive actual HTTP/SSE deltas while the reader is away from the tail.
  const selectedId = await page.locator('.session-row.selected').getAttribute('data-session');
  await page.request.post(new URL(`/api/sessions/${selectedId}/messages`, page.url()).href, {
    data: { submission_id: 'scroll-stream-' + Date.now(), input: { content: [{ Text: 'stream fixture' }] } },
  });
  await until(() => document.querySelector('#conversation').textContent.includes('stream line 4'));
  await assertAnchor(anchor);
  await until(
    () =>
      document.querySelector('#conversation').textContent.includes('stream line 39') &&
      document.querySelector('#composer').dataset.phase === 'idle',
  );
  await assertAnchor(anchor);
  await page.locator('#scroll-bottom').click();
  await until(() => {
    const host = document.querySelector('#conversation');
    return host.scrollHeight - host.clientHeight - host.scrollTop < 2;
  });
  // Reply formatting and copy behavior on the same real session transport.
  const repliesBeforeDetail = await page.locator('.assistant-message').count();
  await page.locator('#message-input').fill('detail fixture');
  await page.locator('#message-input').press('Enter');
  await page.waitForFunction(
    (count) => document.querySelectorAll('.assistant-message').length > count,
    repliesBeforeDetail,
  );
  await page
    .locator('.assistant-message')
    .last()
    .locator('.markdown h2')
    .filter({ hasText: 'Implementation notes' })
    .waitFor();
  await page.locator('.assistant-message').last().locator('[data-copy-turn]').waitFor();
  await until(() => document.querySelector('#composer').dataset.phase === 'idle');
  const reply = page.locator('.assistant-message').last();
  assert.equal(await reply.locator('ul li').count(), 3);
  assert.equal(await reply.locator('blockquote').count(), 1);
  assert.equal(await reply.locator('code').count(), 2);
  assert.equal(
    await reply.getByRole('link', { name: 'Documentation', exact: true }).getAttribute('rel'),
    'noopener noreferrer',
  );
  assert.equal(await page.evaluate(() => window.ashXss), undefined);
  await page.evaluate(() => {
    window.copiedText = '';
    Object.defineProperty(navigator, 'clipboard', { value: undefined, configurable: true });
    document.execCommand = (command) => {
      if (command === 'copy') window.copiedText = document.querySelector('.clipboard-field').value;
      return true;
    };
  });
  await reply.locator('[data-copy-code]').click();
  assert.equal(await page.evaluate(() => window.copiedText), 'fn main() {\n    println!("Hello, Ash");\n}');
  await page.locator('#toast').filter({ hasText: '已复制到剪贴板' }).waitFor();
  await reply.hover();
  await reply.locator('[data-copy-turn]').click();
  assert.ok(await page.evaluate(() => window.copiedText.includes('# Implementation notes')));
  await page.locator('#messages-panel').scrollIntoViewIfNeeded();
  await page.locator('.message-jump').first().click();
  await page.locator('.turn-highlight').waitFor();
  assert.equal(await page.locator('.turn-highlight').count(), 1);
  await page.locator('#agents-panel').scrollIntoViewIfNeeded();
  assert.equal(await page.locator('.session-date, .session-row time').count(), 0);
  await openSettings(page, '快捷键');
  await page.locator('#settings-dialog').waitFor({ state: 'visible' });
  await page.keyboard.press('Escape');
  assert.equal(await page.locator('#session-search').count(), 0);
  await page.locator('#message-input').fill('my unsent draft');
  await page.reload();
  await until(() => !document.querySelector('#message-input').disabled);
  assert.equal(await page.locator('#message-input').inputValue(), 'my unsent draft');
  await page.keyboard.press('Alt+n');
  await until(() => document.querySelector('#session-title').textContent === '新会话');
  await until(() => !document.querySelector('#message-input').disabled);
  assert.equal(await page.locator('#message-input').inputValue(), 'root project draft');
  assert.equal(await page.locator('.suggestion').count(), 3);
  await page.locator('.suggestion').first().click();
  assert.ok((await page.locator('#message-input').inputValue()).includes('梳理'));
  await page.locator('#message-input').fill('');
  await findSession('scroll fixture 0');
  assert.equal(await page.locator('#message-input').inputValue(), 'my unsent draft');
  if (await page.locator('#scroll-bottom').isVisible()) await page.locator('#scroll-bottom').click();
  await page.screenshot({ path: new URL('ash-web-details-light.png', artifacts).pathname });
  await setTheme(page, 'dark');
  await until(
    () =>
      getComputedStyle(document.querySelector('.session-row.selected')).backgroundColor === 'rgb(48, 48, 53)',
  );
  await page.screenshot({ path: new URL('ash-web-details-dark.png', artifacts).pathname });
  await setTheme(page, 'light');
  console.log(
    'Safe Markdown, code/reply copying, message navigation, keyboard help and per-session draft restoration OK',
  );
  // Long drafts cap their own height without moving the composer out of view.
  await page
    .locator('#message-input')
    .fill(Array.from({ length: 40 }, (_, n) => `draft line ${n}`).join('\n'));
  assert.ok(
    await page
      .locator('#message-input')
      .evaluate((n) => n.scrollHeight > n.clientHeight && n.clientHeight <= 240),
  );
  await viewportFits();
  await page.locator('#message-input').fill('');
  await page.screenshot({ path: new URL('ash-web-scroll.png', artifacts).pathname });
  console.log(
    'Occupied session returns 409; viewport height, settled DOM identity, windowed reader anchors and draft cap OK',
  );

  await page.setViewportSize({ width: 375, height: 812 });
  await page.emulateMedia({ reducedMotion: 'reduce' });
  await page.locator('#toggle-projects').click();
  await page.locator('.left-rail').waitFor({ state: 'visible' });
  await page.keyboard.press('Escape');
  await page.locator('#toggle-agents').click();
  await page.locator('.right-rail').waitFor({ state: 'visible' });
  await page.keyboard.press('Escape');
  await viewportFits();
  await page.screenshot({ path: new URL('ash-web-mobile.png', artifacts).pathname, fullPage: true });
  assert.deepEqual(errors, []);
  console.log(
    '375px mobile navigation, reduced motion, no horizontal or vertical overflow, no browser exceptions OK',
  );

  await page.setViewportSize({ width: 1440, height: 960 });
  let streamAttempts = 0,
    resumeAttempts = 0;
  await page.route('**/events', (route) => {
    streamAttempts++;
    return route.abort();
  });
  await page.route('**/resume', (route) => {
    resumeAttempts++;
    return streamAttempts
      ? route.fulfill({
          status: 409,
          contentType: 'application/json',
          body: JSON.stringify({ error: '此会话正在另一个 Ash 进程中打开。' }),
        })
      : route.continue();
  });
  await page.reload();
  await page.locator('#notice-text').filter({ hasText: '另一个 Ash 进程' }).waitFor();
  await new Promise((resolve) => setTimeout(resolve, 2200));
  assert.equal(streamAttempts, 1);
  assert.equal(resumeAttempts, 2);
  await page.unroute('**/resume');
  streamAttempts = 0;
  resumeAttempts = 0;
  await page.route('**/resume', (route) => {
    resumeAttempts++;
    return streamAttempts
      ? route.fulfill({
          status: 500,
          contentType: 'application/json',
          body: JSON.stringify({ error: 'fixture server unavailable' }),
        })
      : route.continue();
  });
  await page.reload();
  await page.locator('#notice-text').filter({ hasText: '无法重新连接' }).waitFor({ timeout: 15000 });
  assert.equal(streamAttempts, 1);
  assert.equal(resumeAttempts, 4);
  await page.unroute('**/events');
  await page.unroute('**/resume');
  await page.locator('#refresh-status').click();
  await until(() => !document.querySelector('#message-input').disabled);
  assert.ok((await page.locator('#conversation [data-turn]').count()) < 24);
  assert.deepEqual(errors, []);
  console.log(
    'Connection recovery stops on 409, caps server-error retries at three and supports manual retry',
  );
} finally {
  await context.close();
  await browser.close();
}
