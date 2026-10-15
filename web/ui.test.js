import { waitForApp, setTheme, openSettings } from "./test-helpers.js";
import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';

const artifacts = new URL('../tmp/ui-review/', import.meta.url);
await mkdir(artifacts, { recursive: true });
const browser = await chromium.launch({ executablePath: process.env.ASH_WEB_BROWSER_PATH, args: ['--no-sandbox'] });
const context = await browser.newContext({ viewport: { width: 1440, height: 960 }, colorScheme: 'light' });
const page = await context.newPage();
const errors = [];
page.on('pageerror', error => errors.push(error.message));
const directory = process.env.ASH_WEB_TEST_PROJECT;
assert.ok(directory, 'Set ASH_WEB_TEST_PROJECT to the isolated browser fixture directory');
const until = fn => page.waitForFunction(fn);
async function fits() {
  assert.deepEqual(await page.evaluate(() => {
    const composer = document.querySelector('#composer').getBoundingClientRect();
    return { horizontal: document.documentElement.scrollWidth > innerWidth, vertical: document.documentElement.scrollHeight > innerHeight,
      composerOutside: composer.top < 0 || composer.bottom > innerHeight, transcriptCollapsed: document.querySelector('#conversation').clientHeight < 70 };
  }), { horizontal: false, vertical: false, composerOutside: false, transcriptCollapsed: false });
}
async function touchTargets() {
  const small = await page.evaluate(() => [...document.querySelectorAll('button:not(:disabled), select:not(:disabled), summary')]
    .filter(node => node.checkVisibility() && !node.closest('[inert], [aria-hidden="true"]') && node.id !== 'drawer-backdrop')
    .map(node => ({ name: node.getAttribute('aria-label') || node.textContent.trim().slice(0, 25), width: node.getBoundingClientRect().width, height: node.getBoundingClientRect().height }))
    .filter(node => node.width < 44 || node.height < 44));
  assert.deepEqual(small, [], 'Touch controls must be at least 44 × 44 CSS pixels');
}
async function drawer(name) {
  const panel = page.locator(name === 'projects' ? '.left-rail' : '.right-rail');
  await page.locator(`#toggle-${name}`).click();
  await page.waitForFunction(name => document.querySelector(name === 'projects' ? '.left-rail' : '.right-rail')?.getAttribute('aria-modal') === 'true', name);
  await panel.locator('[data-close-drawer]').waitFor({ state: 'visible' });
  assert.equal(await panel.getAttribute('aria-modal'), 'true');
  await until(() => Boolean(document.querySelector('#main-content').closest('[aria-hidden="true"]')));
  assert.ok(await panel.locator('[data-close-drawer]').evaluate(n => n === document.activeElement));
  await touchTargets();
  for (let i = 0; i < 30; i++) {
    await page.keyboard.press(i % 2 ? 'Shift+Tab' : 'Tab');
    assert.ok(await panel.evaluate(n => n.contains(document.activeElement)), 'Keyboard focus must stay in drawer');
  }
  await page.keyboard.press('Escape');
  await until(() => !document.querySelector('#main-content').closest('[aria-hidden="true"]'));
  assert.equal(await page.locator('#main-content').evaluate(node => Boolean(node.closest('[aria-hidden="true"]'))), false);
  assert.ok(await page.locator(`#toggle-${name}`).evaluate(n => n === document.activeElement));
}
try {
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await waitForApp(page);
  assert.equal(await page.locator('.topbar,#connection,#theme-select,#project-path').count(), 0);
  assert.ok(await page.locator('.sidebar-header').evaluate(node => Boolean(node.closest('.left-rail'))));
  assert.equal(await page.locator('.conversation-header').isVisible(), false, 'Desktop welcome has no session title header');
  assert.equal(await page.locator('#main-content').evaluate(node => node.getBoundingClientRect().top), 0);
  await openSettings(page);
  assert.equal(await page.getByLabel('配色', { exact: true }).inputValue(), 'system');
  await page.getByLabel('配色', { exact: true }).selectOption('dark');
  await until(() => document.documentElement.dataset.theme === 'dark');
  await page.keyboard.press('Escape');
  await page.locator('#settings-dialog').waitFor({ state: 'hidden' });
  await until(() => document.querySelector('#show-settings') === document.activeElement);
  await setTheme(page, 'system');
  const sibling = await page.context().newPage();
  await sibling.goto(page.url()); await waitForApp(sibling);
  await openSettings(page);
  await setTheme(sibling, 'dark');
  await until(() => document.documentElement.dataset.themePreference === 'dark');
  assert.equal(await page.getByLabel('配色', { exact: true }).inputValue(), 'dark', 'Open appearance settings follow changes made in another tab');
  await page.keyboard.press('Escape');
  await sibling.close(); await setTheme(page, 'system');
  assert.equal(await page.locator('.right-rail').isVisible(), false, 'Welcome screen should not reserve empty Agent sidebar');
  await page.locator('#add-project').click();
  await page.locator('#project-directory').fill('/ash-ui-review-directory-does-not-exist');
  await page.locator('#save-project').click();
  await until(() => document.querySelector('#project-directory').getAttribute('aria-invalid') === 'true');
  assert.ok(await page.locator('#project-directory').evaluate(n => n === document.activeElement));
  await page.locator('#project-directory').fill(directory);
  assert.equal(await page.locator('#project-directory').getAttribute('aria-invalid'), null);
  // Pause transport so loading and cancellation are checked before any server mutation.
  let heldRoute;
  await page.route('**/api/projects', route => {
    if (route.request().method() === 'POST') heldRoute = route;
    else return route.continue();
  });
  await page.locator('#save-project').click();
  await until(() => document.querySelector('#save-project').textContent === '正在打开…');
  assert.equal(await page.locator('#project-form').getAttribute('aria-busy'), 'true');
  assert.ok(await page.locator('#project-directory').isDisabled());
  await page.locator('#cancel-project').click();
  await page.locator('#project-dialog').waitFor({ state: 'hidden' });
  await heldRoute.fulfill({ status: 500, json: { error: 'fixture cancelled response' } }).catch(() => {});
  await page.unroute('**/api/projects');
  assert.equal(await page.locator('.project-group').count(), 0);
  await page.locator('#add-project').click();
  await page.locator('#save-project').click();
  await page.locator('#project-dialog').waitFor({ state: 'hidden' });
  assert.equal(await page.locator('.project-count, .remove-project, .composer-topline, #compact, #close-session, #session-search, .path-separator').count(), 0);
  assert.equal(await page.locator('.project-label svg').count(), 0);
  assert.equal(await page.locator('.project-label').first().getAttribute('aria-expanded'), 'true');
  assert.ok(await page.locator('.new-session').first().evaluate(n => Boolean(n.closest('.project-heading'))));
  assert.equal(await page.locator('.session-row > svg').count(), 0, 'Session rows have no leading logo');
  await page.locator('#conversation').hover();
  await until(() => getComputedStyle(document.querySelector('.new-session')).opacity === '0');
  await page.locator('.project-label').first().focus();
  await until(() => getComputedStyle(document.querySelector('.new-session')).opacity === '1');
  await page.locator('#conversation').focus();
  await page.locator('.project-label').first().evaluate(node => { window.projectLabel = node; window.projectRows = [...node.closest('.project-group').querySelectorAll('.session-row')]; });
  const initialRows = await page.locator('.session-row').count();
  await page.locator('.more-sessions').first().click();
  assert.ok(await page.locator('.session-row').count() > initialRows);
  await page.locator('.project-label').first().click();
  assert.equal(await page.locator('#context-menu').isVisible(), false, 'Left click must not open a project menu');
  assert.equal(await page.locator('.project-label').first().getAttribute('aria-expanded'), 'false');
  assert.equal(await page.locator('.session-list').first().isVisible(), false);
  assert.ok(await page.evaluate(() => window.projectLabel.isConnected && window.projectRows.every(node => node.isConnected)), 'Collapse must retain the project and session elements');
  await page.locator('.project-label').first().click();
  assert.equal(await page.locator('.session-row').count(), initialRows, 'Reopening starts at the initial page size');
  await page.locator('.more-sessions').first().waitFor();
  await page.locator('.project-label').first().click();
  await page.reload();
  await page.locator('.project-label').first().waitFor();
  assert.equal(await page.locator('.project-label').first().getAttribute('aria-expanded'), 'false', 'Project collapse must persist across reload');
  await page.locator('.new-session').first().hover();
  await until(() => getComputedStyle(document.querySelector('.project-heading')).backgroundColor === 'rgb(237, 237, 240)');
  assert.ok(await page.locator('.new-session').first().evaluate(node => {
    const action = node.getBoundingClientRect(), heading = node.closest('.project-heading').getBoundingClientRect();
    return action.left >= heading.left && action.right <= heading.right && action.top >= heading.top && action.bottom <= heading.bottom;
  }), 'The new-session action must be inside the shared project hover surface');
  await page.screenshot({ path: new URL('project-row-hover.png', artifacts).pathname });
  assert.equal(await page.locator('.session-date, .session-row time').count(), 0);
  const created = [], sent = [];
  page.on('request', request => {
    const url = new URL(request.url());
    if (request.method() === 'POST' && url.pathname === '/api/sessions') created.push(request.postDataJSON());
    if (request.method() === 'POST' && url.pathname.endsWith('/messages')) sent.push(url.pathname);
  });
  await page.locator('.new-session').first().click();
  assert.equal(await page.locator('.project-label').first().getAttribute('aria-expanded'), 'true', 'The + action expands its project without toggling it closed');
  assert.equal(await page.locator('.project-label').first().getAttribute('title'), directory);
  assert.equal(await page.locator('.conversation-header').isVisible(), true);
  assert.equal(await page.locator('#session-title').textContent(), '新会话');
  assert.equal(await page.locator('.conversation-heading svg,.conversation-header .brand-word').count(), 0);
  await page.locator('.model-trigger').waitFor();
  assert.equal(await page.locator('.model-trigger svg').count(), 0, 'The model trigger does not show a dropdown arrow');
  assert.ok(!/Enter|Shift/.test(await page.locator('.composer-footer').textContent()), 'The composer omits keyboard hints');
  await page.locator('.model-trigger').click();
  assert.deepEqual(await page.locator('.model-option-text').evaluateAll(rows => rows.map(row => [...row.children].map(node => node.textContent))), [['test', 'test'], ['other', 'test']], 'Model choices show the name followed by the provider');
  assert.ok(await page.locator('.model-option-provider').evaluateAll(nodes => { const edges = nodes.map(node => node.getBoundingClientRect().right); return Math.max(...edges) - Math.min(...edges) < 1; }), 'Provider names align consistently even when the selection indicator is present');
  await page.getByRole('option', { name: 'other', exact: true }).click();
  await until(() => document.querySelector('.model-trigger')?.textContent.includes('other') && !document.querySelector('.model-trigger').disabled);
  assert.equal((await (await page.request.get(new URL('/api/models', page.url()).href)).json()).current, 'other');
  assert.equal(created.length, 0, 'Choosing a draft model must not create a session');
  await page.locator('#message-input').fill('unsent project draft');
  await page.screenshot({ path: new URL('desktop-draft.png', artifacts).pathname });
  await page.locator('.new-session').first().click();
  await page.keyboard.press('Alt+n');
  assert.equal(await page.locator('.session-row.selected').count(), 0);
  assert.equal(await page.locator('#message-input').inputValue(), 'unsent project draft');
  assert.equal(created.length, 0);
  await page.reload();
  await until(() => !document.querySelector('#message-input').disabled);
  assert.equal(created.length, 0);
  assert.equal(await page.locator('.session-row.selected').count(), 0);
  assert.equal(await page.locator('#message-input').inputValue(), 'unsent project draft');
  await page.locator('#message-input').fill('   ');
  await page.locator('#message-input').press('Enter');
  assert.equal(created.length, 0);
  await page.locator('#message-input').fill('first draft message');
  await page.route('**/api/sessions', route => route.fulfill({ status: 500, json: { error: 'fixture creation unavailable' } }));
  await page.locator('#message-input').press('Enter');
  await until(() => document.querySelector('#notice').textContent.includes('fixture creation unavailable'));
  await until(() => !document.querySelector('#send').disabled);
  assert.equal(await page.locator('.session-row.selected').count(), 0);
  assert.equal(await page.locator('#message-input').inputValue(), 'first draft message');
  await page.unroute('**/api/sessions');
  await page.route('**/messages', route => route.abort());
  await page.locator('#message-input').press('Enter');
  await until(() => document.querySelector('#notice').textContent.includes('发送结果尚未确认'));
  await until(() => !document.querySelector('#send').disabled);
  const firstId = await page.locator('.session-row.selected').getAttribute('data-session');
  assert.equal(created.length, 2); // One failed request and one actual creation.
  assert.equal(await page.locator('#message-input').inputValue(), 'first draft message');
  await page.unroute('**/messages');
  await page.locator('#message-input').press('Enter');
  await until(() => document.querySelector('.assistant-message')?.getAttribute('aria-busy') === 'false');
  assert.equal(created.length, 2, 'Retrying a failed first message must reuse its created session');
  assert.deepEqual(sent, [`/api/sessions/${firstId}/messages`, `/api/sessions/${firstId}/messages`]);
  await page.request.post(new URL(`/api/sessions/${firstId}/messages`, page.url()).href, {
    data: { submission_id: `ui-switch-${Date.now()}`, input: { content: [{ Text: 'hold' }] } }
  });
  await until(() => document.querySelector('#composer').dataset.phase === 'running');
  assert.equal(await page.locator('.model-trigger').isDisabled(), true, 'A running request cannot switch model');
  await page.locator('.new-session').first().click();
  assert.equal((await (await page.request.get(new URL(`/api/sessions/${firstId}/view`, page.url()).href)).json()).phase, 'running', 'Opening a draft must keep the previous actor running');
  assert.equal(created.length, 2);
  await page.request.post(new URL(`/api/sessions/${firstId}/cancel`, page.url()).href);
  await page.waitForFunction(id => document.querySelector(`[data-session="${id}"] .session-state`)?.getAttribute('aria-label') === '执行结束，有未读消息', firstId);
  await page.locator(`[data-session="${firstId}"]`).click();
  await until(() => document.querySelector('#composer').dataset.phase === 'idle');
  assert.equal(await page.locator('.session-row.selected .session-state').count(), 0, 'Opening completed output clears its unread dot');
  await page.locator('.model-trigger').click();
  await page.getByRole('option', { name: 'test', exact: true }).click();
  await until(() => document.querySelector('.model-trigger')?.textContent.includes('test') && !document.querySelector('.model-trigger').disabled);
  assert.equal((await (await page.request.get(new URL(`/api/sessions/${firstId}/model`, page.url()).href)).json()).current, 'test');
  await page.locator('.session-row.selected').focus();
  await page.keyboard.press('Shift+F10');
  await until(() => document.querySelector('#context-menu')?.contains(document.activeElement));
  assert.equal(await page.locator('#context-menu').getAttribute('aria-label'), '会话操作');
  await page.keyboard.press('End');
  assert.equal(await page.evaluate(() => document.activeElement.dataset.menuAction), 'copy-id');
  await page.keyboard.press('Escape');
  await until(() => document.activeElement.matches('.session-row.selected'));
  assert.ok(await page.locator('.session-row.selected').evaluate(n => n === document.activeElement));
  await page.locator('.project-label').first().click({button:'right'});
  await until(() => document.querySelector('#context-menu')?.contains(document.activeElement));
  assert.equal(await page.locator('#context-menu').getAttribute('aria-label'), '项目操作');
  assert.equal(await page.locator('[data-menu-open] .project-heading').count(), 1);
  assert.equal(await page.locator('[data-menu-action=remove]').textContent(), '移出项目列表');
  await page.keyboard.press('Escape');
  assert.equal(await page.locator('[data-menu-open]').count(), 0);
  assert.ok(await page.locator('.session-row').first().evaluate(n => n.getBoundingClientRect().height >= 34 && n.getBoundingClientRect().height <= 38), 'Desktop session rows should have slightly more room');
  console.log('Drafts persist without creation; first send creates once; creation/message failures preserve input; retries reuse actor; project/session menus support keyboard');
  const history = page.locator('.session-row').filter({hasText:'browser fixture history'});
  while (!await history.count() && await page.locator('.more-sessions').count()) await page.locator('.more-sessions').first().click();
  await page.evaluate(() => {
    window.navigationNodes = [...document.querySelectorAll('.project-group, .project-heading, .project-label, .session-list, .session-row')];
    window.navigationOrder = [...document.querySelectorAll('.session-row')].map(node => node.dataset.session);
  });
  const projectRequests = [];
  const trackProjectRequest = request => { if (request.method() === 'GET' && new URL(request.url()).pathname === '/api/projects') projectRequests.push(request.url()); };
  page.on('request', trackProjectRequest);
  let resumeRoute;
  await page.route('**/api/sessions/*/resume', route => { resumeRoute = route; });
  await history.click();
  await until(() => document.querySelector('#project-list').getAttribute('aria-busy') === 'true');
  assert.equal(await history.locator('.session-state').count(), 0, 'History loading is not an execution state');
  assert.ok(resumeRoute);
  assert.equal(await page.locator('.session-row:disabled').count(), 0, 'Opening a session must not dim the entire list');
  await resumeRoute.continue();
  await until(() => !document.querySelector('#message-input').disabled);
  await until(() => document.querySelector('#project-list').getAttribute('aria-busy') === 'false');
  await page.unroute('**/api/sessions/*/resume');
  page.off('request', trackProjectRequest);
  assert.deepEqual(projectRequests, [], 'Opening a session must not refetch the project list');
  assert.ok(await page.evaluate(() => window.navigationNodes.every(node => node.isConnected)), 'Session switching must preserve sidebar elements');
  assert.deepEqual(await page.locator('.session-row').evaluateAll(nodes => nodes.map(node => node.dataset.session)), await page.evaluate(() => window.navigationOrder), 'Reading a session must preserve recent-update ordering');
  assert.equal(await page.locator('.conversation-header').isVisible(), true);
  assert.equal(await page.locator('#session-title').textContent(), 'browser fixture history');
  await page.locator('.project-label').first().click();
  await page.locator('.project-label').first().click();
  assert.ok(await page.locator('.session-row').count() <= 9, 'Pagination resets and still pins the selected older session');
  assert.equal(await history.isVisible(), true);
  await history.click();
  assert.equal(await page.locator('#context-menu').isVisible(), false, 'Left click opens the session, not its menu');
  await page.locator('.agent-row').last().focus();
  await page.keyboard.press('Enter');
  assert.ok(await page.locator('.agent-row').last().evaluate(n => n === document.activeElement), 'Selecting an Agent must retain focus');
  const focusedAgent = await page.locator('.agent-row').last().getAttribute('data-agent');
  const session = await page.locator('.session-row.selected').getAttribute('data-session');
  await page.request.post(new URL(`/api/sessions/${session}/messages`, page.url()).href, {
    data: { submission_id: `ui-focus-${Date.now()}`, input: { content: [{ Text: 'stream fixture' }] } }
  });
  await until(() => document.querySelector('.turn:last-child .assistant-message')?.textContent.includes('stream line 5'));
  await page.evaluate(() => {
    window.streamingTurn = document.querySelector('.turn:last-child');
    window.streamingParagraph = window.streamingTurn.querySelector('.assistant-message .markdown p');
    const range = document.createRange();
    range.setStart(window.streamingParagraph.firstChild, 0); range.setEnd(window.streamingParagraph.firstChild, 13);
    const selection = getSelection(); selection.removeAllRanges(); selection.addRange(range);
  });
  await until(() => document.querySelector('.turn:last-child .assistant-message')?.textContent.includes('stream line 39') && document.querySelector('#composer').dataset.phase === 'idle');
  assert.ok(await page.evaluate(() => window.streamingTurn.isConnected && window.streamingParagraph.isConnected), 'Streaming must preserve the existing turn and paragraph');
  assert.equal(await page.evaluate(() => getSelection().toString()), 'stream line 0', 'A selected text prefix must survive streaming and completion');
  await page.evaluate(() => getSelection().removeAllRanges());
  assert.equal(await page.evaluate(() => document.activeElement.dataset.agent), focusedAgent, 'Streaming and status updates must retain selected Agent keyboard focus');
  assert.equal(await page.locator('#cancel,#session-meta,.session-subtitle').count(), 0, 'Repeated header statistics and separate stop controls are removed');
  assert.equal(await page.locator('.session-row.selected .session-state').count(), 0, 'Read completions have no status icon');
  for (const prompt of ['thinking fixture', 'tool fixture']) {
    await page.locator('#message-input').fill(prompt);
    await page.locator('#send[data-action=send]').click();
    const thinking = page.locator('.turn:last-child .thought-block');
    await page.evaluate(() => {
      delete window.thoughtTail;
    });
    await until(() => {
      const node = document.querySelector('.turn:last-child .thought-stream[data-streaming]');
      if (!node || node.scrollHeight <= node.clientHeight + 24) return false;
      if (window.thoughtTail) return true;
      const atEnd = node.scrollHeight - node.clientHeight - node.scrollTop < 4;
      if (!atEnd) return false;
      const style = getComputedStyle(node);
      const line = parseFloat(style.lineHeight);
      window.thoughtTail = {
        maxHeight: parseFloat(style.maxHeight),
        clientHeight: node.clientHeight,
        line,
        overflow: style.overflowY,
        atEnd,
      };
      node.scrollTop = 0;
      return true;
    });
    const tail = await page.evaluate(() => window.thoughtTail);
    assert.ok(Math.abs(tail.maxHeight - tail.line * 6) < 1, `Live reasoning scrolls within six lines (${tail.maxHeight} vs ${tail.line * 6})`);
    assert.ok(Math.abs(tail.clientHeight - tail.maxHeight) < 20, 'The six-line cap is the visible viewport');
    assert.equal(tail.overflow, 'auto');
    assert.equal(tail.atEnd, true, 'Live reasoning follows the latest lines');
    assert.equal(
      await page.locator('.turn:last-child .assistant-message .message-copy').count(),
      0,
      'Incomplete replies do not show copy',
    );
    assert.equal(await page.locator('#send').getAttribute('data-action'), 'stop');
    assert.equal(await page.locator('.session-row.selected .session-state').getAttribute('aria-label'), '运行中');
    assert.ok(await thinking.textContent().then(text => text.includes('检查协议状态')));
    if (prompt === 'thinking fixture') {
      await until(() => document.querySelector('.turn:last-child .thought-block')?.textContent.includes('思考内容逐步可见'));
      assert.equal(
        await thinking.locator('.thought-stream').evaluate(node => node.scrollTop < 8),
        true,
        'Reading earlier reasoning is not pulled back to the tail',
      );
      assert.equal(await thinking.evaluate(node => node.hasAttribute('data-expanded')), true);
      await thinking.locator('.disclosure-trigger').click();
      await until(() => document.querySelector('.turn:last-child .thought-block')?.textContent.includes('后续思考不会重新展开'));
      assert.equal(await thinking.evaluate(node => node.hasAttribute('data-expanded')), false, 'Manual collapse survives subsequent reasoning deltas');
    }
    await until(() => document.querySelector('.turn:last-child .thought-block .disclosure-trigger')?.textContent === '思考过程');
    assert.equal(await thinking.evaluate(node => node.hasAttribute('data-expanded')), false, 'Text and tool starts automatically collapse reasoning');
    await thinking.locator('.disclosure-trigger').click();
    assert.equal(
      await thinking.locator('.thought-stream').evaluate(node => node.hasAttribute('data-streaming') ? getComputedStyle(node).maxHeight : 'none'),
      'none',
      'Finished reasoning expands in full instead of staying in the live tail',
    );
    if (prompt === 'tool fixture') {
      const tool = page.locator('.turn:last-child .tool-card');
      assert.equal(await tool.locator('.disclosure-trigger').evaluate(node => getComputedStyle(node).display), 'inline-flex');
      await tool.waitFor();
      assert.equal(await tool.evaluate(node => node.hasAttribute('data-expanded')), false, 'Running tools never auto-expand');
      assert.ok(await tool.locator('.tool-card-header').textContent().then(text => text.includes('执行中')));
      assert.equal(await tool.locator('.tool-card-header > svg, .tool-status').count(), 0);
      assert.equal(await tool.locator('.tool-card-header strong').textContent(), 'Fixture_tool');
      await tool.locator('.disclosure-trigger').click();
      await until(() => document.querySelector('.turn:last-child .tool-card-header')?.textContent.includes('已完成'));
      assert.equal(await tool.locator('.tool-status').count(), 0);
      assert.equal(await tool.evaluate(node => node.hasAttribute('data-expanded')), true, 'Manual tool expansion survives completion and commit');
    }
    await until(() => document.querySelector('.turn:last-child .assistant-message')?.getAttribute('aria-busy') === 'false' && document.querySelector('#composer').dataset.phase === 'idle');
    const copy = page.locator('.turn:last-child .assistant-message .message-copy');
    assert.equal(await copy.count(), 1, 'Completed replies show copy');
    assert.equal(await copy.isDisabled(), false);
    assert.equal(await thinking.evaluate(node => node.hasAttribute('data-expanded')), true, 'Manual expansion after reasoning ends survives commit and finish');
    assert.equal(await page.locator('.session-row.selected .session-state').count(), 0, 'Read completions have no status icon');
    assert.equal(await page.locator('#send').getAttribute('data-action'), 'send');
  }
  await page.evaluate(() => {
    window.retainedTurn = document.querySelector('.turn:last-child');
    window.retainedThought = window.retainedTurn.querySelector('.thought-block');
    window.retainedTool = window.retainedTurn.querySelector('.tool-card');
  });
  const revisits = [];
  const trackResume = request => { if (request.url().endsWith('/resume')) revisits.push(request.url()); };
  page.on('request', trackResume);
  await page.locator('.new-session').first().click();
  assert.equal(await page.evaluate(() => window.retainedTurn.isConnected), false, 'Inactive pages detach from the visible document');
  await page.locator(`[data-session="${session}"]`).click();
  await until(() => !document.querySelector('#message-input').disabled);
  assert.deepEqual(revisits, [], 'A retained actor needs no redundant resume request');
  page.off('request', trackResume);
  assert.ok(await page.evaluate(() => window.retainedTurn === document.querySelector('.turn:last-child') && window.retainedThought.isConnected && window.retainedTool.isConnected), 'Returning preserves the same turn, reasoning and tool elements');
  assert.equal(await page.evaluate(() => window.retainedThought.hasAttribute('data-expanded') && window.retainedTool.hasAttribute('data-expanded')), true);
  await page.locator('#message-input').fill('stream fixture');
  await page.locator('#send').click();
  await until(() => document.querySelector('.turn:last-child .assistant-message')?.textContent.includes('stream line 5'));
  const livePrefix = await page.locator('.turn:last-child .markdown').textContent();
  await page.locator('.new-session').first().click();
  await page.locator(`[data-session="${session}"]`).click();
  assert.ok((await page.locator('.turn:last-child .markdown').textContent()).startsWith(livePrefix.trimEnd()), 'Switching during generation must retain the uncommitted stream prefix');
  await until(() => document.querySelector('#composer').dataset.phase === 'idle');
  await page.evaluate(() => Object.defineProperty(document, 'hidden', {configurable:true, value:true}));
  await page.request.post(new URL(`/api/sessions/${session}/messages`, page.url()).href, {
    data: {submission_id:`hidden-${Date.now()}`, input:{content:[{Text:'stream fixture'}]}}
  });
  await until(() => document.querySelector('#composer').dataset.phase === 'running');
  await until(() => document.querySelector('#composer').dataset.phase === 'idle');
  assert.equal(await page.locator('.session-row.selected .session-state').getAttribute('aria-label'), '执行结束，有未读消息', 'A hidden selected page has not read its completion');
  await page.evaluate(() => { delete document.hidden; document.dispatchEvent(new Event('visibilitychange')); });
  assert.equal(await page.locator('.session-row.selected .session-state').count(), 0);
  console.log('Retained DOM, disclosures and live stream prefixes; background/hidden unread; draft/session model switching; live reasoning and send/stop controls');
  await page.locator('.project-label').focus();
  await page.keyboard.press('Enter');
  assert.equal(await page.locator('#context-menu').isVisible(), false, 'A normal click must not open the project context menu');
  assert.equal(await page.locator('.project-label').getAttribute('aria-expanded'), 'false');
  await page.keyboard.press('Shift+F10');
  await until(() => document.querySelector('#context-menu')?.contains(document.activeElement));
  assert.equal(await page.locator('#context-menu').isVisible(), true);
  await page.keyboard.press('Escape');
  await until(() => document.activeElement.matches('.project-label'));
  assert.ok(await page.locator('.project-label').evaluate(n => n === document.activeElement), 'Project menu must return focus');
  await page.keyboard.press('Enter');
  assert.equal(await page.locator('.project-label').getAttribute('aria-expanded'), 'true');
  await page.keyboard.press('ArrowLeft');
  assert.equal(await page.locator('.project-label').getAttribute('aria-expanded'), 'false');
  await page.keyboard.press('ArrowRight');
  assert.equal(await page.locator('.project-label').getAttribute('aria-expanded'), 'true');
  assert.ok(await page.locator('.project-label').evaluate(node => node === document.activeElement), 'Disclosure keyboard controls must retain focus');
  assert.equal(await page.locator('#agent-detail').isVisible(), true);
  assert.equal(await page.locator('#messages-panel').isVisible(), true);
  assert.equal(await page.locator('#messages-panel').evaluate(node => node.getBoundingClientRect().top > document.querySelector('#agents-panel').getBoundingClientRect().bottom), true, 'Messages follow Agent information in the same scrollport');

  await page.evaluate(() => {
    Object.defineProperty(navigator, 'clipboard', { configurable: true, value: { writeText: async () => { throw new Error('fixture permission denied'); } } });
    document.execCommand = command => {
      if (command !== 'copy') return false;
      window.fallbackCopied = document.querySelector('.clipboard-field').value; return true;
    };
  });
  await page.locator('.turn').filter({ hasText: 'stream line 39' }).last().locator('.assistant-message').hover();
  await page.locator('.turn').filter({ hasText: 'stream line 39' }).last().locator('[data-copy-turn]').click();
  await until(() => document.querySelector('#toast').textContent === '已复制到剪贴板');
  assert.ok((await page.evaluate(() => window.fallbackCopied)).includes('stream line 39'));
  assert.equal(await page.locator('.clipboard-field').count(), 0);

  function luminance(rgb) {
    const values = rgb.match(/[\d.]+/g).slice(0,3).map(v => Number(v) / 255).map(v => v <= .04045 ? v / 12.92 : ((v + .055) / 1.055) ** 2.4);
    return values[0] * .2126 + values[1] * .7152 + values[2] * .0722;
  }
  const ratios = {};
  for (const theme of ['light', 'dark']) {
    await setTheme(page, theme);
    const pairs = await page.evaluate(() => {
      const probe = document.createElement('span'); document.body.append(probe);
      const pairs = [];
      for (const foreground of ['text', 'muted', 'subtle', 'success']) for (const background of ['canvas', 'surface', 'surface-3']) {
        probe.style.color = `var(--${foreground})`; probe.style.backgroundColor = `var(--${background})`;
        const style = getComputedStyle(probe); pairs.push({ name: `${foreground}/${background}`, color: style.color, background: style.backgroundColor });
      }
      probe.style.color = 'var(--quiet)'; probe.style.backgroundColor = 'var(--surface)';
      const quiet = getComputedStyle(probe); pairs.push({ name: 'quiet/surface', color: quiet.color, background: quiet.backgroundColor });
      probe.remove(); return pairs;
    });
    const rowColors = await page.locator('.session-row.selected').evaluate(node => {
      const row = getComputedStyle(node), title = getComputedStyle(node.querySelector('.session-title'));
      return { color: title.color, background: row.backgroundColor };
    });
    const textLuminance = luminance(rowColors.color), backgroundLuminance = luminance(rowColors.background);
    assert.ok((Math.max(textLuminance, backgroundLuminance) + .05) / (Math.min(textLuminance, backgroundLuminance) + .05) >= 4.5, 'Switching themes must keep actual selected-row text readable immediately');
    ratios[theme] = pairs.map(pair => {
      const a = luminance(pair.color), b = luminance(pair.background), ratio = (Math.max(a,b) + .05) / (Math.min(a,b) + .05);
      assert.ok(ratio >= 4.5, `${theme} ${pair.name} contrast ${ratio.toFixed(2)} < 4.5`);
      return { pair: pair.name, ratio: Number(ratio.toFixed(2)) };
    });
    await page.screenshot({ path: new URL(`desktop-${theme}.png`, artifacts).pathname });
  }
  console.log('Text token contrast:', JSON.stringify(ratios));
  for (const size of [{width:375,height:812},{width:320,height:568},{width:812,height:375},{width:1024,height:768}]) {
    await page.setViewportSize(size); await page.emulateMedia({ reducedMotion:'reduce' });
    await fits(); await touchTargets();
    if (size.width <= 700) await drawer('projects');
    await drawer('agents');
    if (size.width === 375) {
      await page.locator('#toggle-projects').click();
      await touchTargets();
      await setTheme(page, 'dark');
      await page.locator('#toggle-projects').click();
      const node = page.locator('.project-label').first();
      const bounds = await node.boundingBox();
      const cdp = await page.context().newCDPSession(page);
      await cdp.send('Input.dispatchTouchEvent', { type:'touchStart', touchPoints:[{x:bounds.x+30,y:bounds.y+20}] });
      await page.locator('#context-menu').waitFor({state:'visible'});
      await cdp.send('Input.dispatchTouchEvent', {type:'touchEnd',touchPoints:[]});
      await cdp.detach();
      assert.equal(await page.locator('#context-menu').getAttribute('aria-label'), '项目操作');
      await touchTargets();
      const menuBounds = await page.locator('#context-menu').boundingBox();
      assert.ok(menuBounds.x >= 0 && menuBounds.x + menuBounds.width <= 375 && menuBounds.y + menuBounds.height <= 812);
      await page.screenshot({ path: new URL('project-menu-mobile.png', artifacts).pathname });
      await page.keyboard.press('Escape');
      assert.equal(await page.locator('.left-rail').getAttribute('aria-modal'), 'true');
      await page.locator('#add-project').click();
      await page.keyboard.press('Escape');
      assert.equal(await page.locator('.left-rail').getAttribute('aria-modal'), 'true', 'Escape should only dismiss the topmost dialog');
      await page.keyboard.press('Escape');
      await page.locator('#toggle-agents').click();
      await page.screenshot({ path:new URL('mobile-drawer.png',artifacts).pathname });
      await page.locator('#drawer-backdrop').click({position:{x:5,y:300}});
      // Copying an earlier streaming turn above deliberately paused following.
      if (await page.locator('#scroll-bottom').isVisible()) await page.locator('#scroll-bottom').click();
      await page.evaluate(() => document.documentElement.style.fontSize = '20px');
      await until(() => { const n = document.querySelector('#conversation'); return n.scrollHeight - n.clientHeight - n.scrollTop < 24; });
      await fits(); await touchTargets();
      await page.screenshot({ path:new URL('mobile-large-text.png',artifacts).pathname });
      await page.evaluate(() => document.documentElement.style.fontSize = '');
    }
    await page.screenshot({path:new URL(`${size.width}x${size.height}.png`,artifacts).pathname});
  }
  assert.deepEqual(errors, []);
  console.log('UI review passed: keyboard focus, drawer isolation/return, nested Escape, validation, themes, 44px targets, 320/375px, landscape, larger text, reduced motion');
} finally { await browser.close(); }
