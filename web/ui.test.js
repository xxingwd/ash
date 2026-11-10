import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import {
  makeMessage,
  makeBranch,
  makeSession,
  mockRpc,
  textPart,
  zeroUsage,
  mockConversation,
  waitForApp,
  setTheme,
} from './test-helpers.js';
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } }),
  errors = [];
page.on('pageerror', (e) => errors.push(e.message));
try {
  await mockConversation(page, 'Responsive conversation\n\n```rust\nfn main() {}\n```');
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await waitForApp(page);
  await page.locator('.conversation-step[data-step="text"]').waitFor();
  assert.equal(
    await page.locator('.sidebar-header .ash-logo').count(),
    1,
    'Navigation uses the shared Ash mark',
  );
  const composer = page.locator('.composer');
  const before = await composer.boundingBox();
  assert.equal(before.height, 94, 'The desktop composer has two shorter input rows and one control row');
  await page.locator('#message-input').click();
  const focused = await page.locator('#message-input').evaluate((node) => {
    const input = getComputedStyle(node),
      shell = getComputedStyle(node.closest('.composer'));
    return {
      inputOutline: input.outlineStyle,
      inputBorder: input.borderWidth,
      shellOutline: shell.outlineStyle,
      shellBorder: shell.borderWidth,
    };
  });
  assert.deepEqual(
    focused,
    { inputOutline: 'none', inputBorder: '0px', shellOutline: 'none', shellBorder: '0px' },
    'Focusing the composer adds no border or outline',
  );
  assert.deepEqual(await composer.boundingBox(), before, 'Focusing does not shift the composer');
  await page.locator('#message-input').press('Tab');
  assert.ok(
    await page.evaluate(
      () =>
        document.activeElement.matches(':focus-visible') &&
        getComputedStyle(document.activeElement).outlineStyle !== 'none',
    ),
    'Keyboard navigation retains a visible control focus',
  );
  await page.locator('#message-input').fill(Array(12).fill('A multiline draft').join('\n'));
  await page.waitForFunction(() => document.querySelector('#message-input').clientHeight > 100);
  await page.locator('#message-input').fill('');
  await page.waitForFunction(() => document.querySelector('#composer').clientHeight === 94);

  await page.keyboard.press('Control+,');
  const tabs = page.locator('.settings-nav');
  assert.equal(await tabs.getAttribute('aria-orientation'), 'vertical');
  await page.getByRole('tab', { name: '外观', exact: true }).focus();
  await page.keyboard.press('ArrowDown');
  assert.equal(
    await page.getByRole('tab', { name: '通知', exact: true }).getAttribute('aria-selected'),
    'true',
  );
  await page.keyboard.press('ArrowDown');
  assert.equal(
    await page.getByRole('tab', { name: '快捷键', exact: true }).getAttribute('aria-selected'),
    'true',
  );
  await page.setViewportSize({ width: 375, height: 812 });
  await page.waitForFunction(
    () => document.querySelector('.settings-nav').getAttribute('aria-orientation') === 'horizontal',
  );
  await page.getByRole('tab', { name: '外观', exact: true }).focus();
  await page.keyboard.press('ArrowRight');
  assert.equal(
    await page.getByRole('tab', { name: '通知', exact: true }).getAttribute('aria-selected'),
    'true',
  );
  await page.keyboard.press('ArrowRight');
  assert.equal(
    await page.getByRole('tab', { name: '快捷键', exact: true }).getAttribute('aria-selected'),
    'true',
  );
  await page.keyboard.press('Escape');
  assert.equal(
    await page.locator('#toggle-agents').getAttribute('aria-expanded'),
    'false',
    'Narrow layout exposes the actual drawer state',
  );

  for (const width of [1440, 812, 375, 320]) {
    await page.setViewportSize({ width, height: 812 });
    assert.equal(
      await page.evaluate(() => document.documentElement.scrollWidth > innerWidth),
      false,
      `No page overflow at ${width}px`,
    );
    const input = page.locator('#message-input');
    await input.fill('line one\nline two');
    const geometry = await page.locator('.composer').boundingBox();
    assert.ok(geometry.y >= 0 && geometry.y + geometry.height <= 812);
    await input.press('Shift+Enter');
    assert.equal((await input.inputValue()).split('\n').length, 3);
    await input.evaluate((node) => {
      node.dispatchEvent(new CompositionEvent('compositionstart', { bubbles: true }));
      node.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', isComposing: true, bubbles: true }));
      node.dispatchEvent(new CompositionEvent('compositionend', { bubbles: true }));
    });
    assert.ok((await input.inputValue()).includes('line one'));
  }
  await setTheme(page, 'dark');
  assert.equal(await page.locator('html').getAttribute('data-theme'), 'dark');
  await page.reload();
  await waitForApp(page);
  assert.equal(await page.locator('html').getAttribute('data-theme'), 'dark');
  await page.keyboard.press('Control+k');
  await page.locator('#command-palette').waitFor();
  await page.locator('#command-search').fill('不存在的命令');
  await page.getByText('没有匹配的命令或会话').waitFor();
  await page.keyboard.press('Escape');
  await page.locator('#command-palette').waitFor({ state: 'hidden' });
  const streamPage = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  const fixture = await mockConversation(
    streamPage,
    Array(100).fill('Long conversation history.').join('\n\n'),
  );
  await streamPage.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await waitForApp(streamPage);
  const atBottom = () => {
    const node = document.querySelector('#conversation');
    return node.scrollHeight - node.clientHeight - node.scrollTop <= 1;
  };
  await streamPage.waitForFunction(atBottom);
  const history = streamPage.locator('#conversation');
  await history.evaluate((node) => {
    node.scrollTop = 100;
  });
  await streamPage.locator('#scroll-bottom').waitFor({ state: 'visible' });
  const preview = makeMessage(
    'live-entry',
    'render-session',
    [textPart('live-text', 'New streaming output')],
    { parent_id: 'output-entry', execution: { kind: 'running', started_at: '', usage: zeroUsage } },
  );
  const emit = (message) => fixture.emit(message);
  emit(preview);
  await streamPage.locator('#message-live-entry .conversation-step').waitFor();
  assert.equal(
    await history.evaluate((node) => node.scrollTop),
    100,
    'Streaming does not interrupt reading earlier messages',
  );
  await history.evaluate((node) => {
    node.scrollTop = node.scrollHeight;
  });
  await streamPage.locator('#scroll-bottom').waitFor({ state: 'hidden' });
  emit({
    ...preview,
    parts: [textPart('live-text', Array(30).fill('Continuing the response.').join('\n\n'))],
  });
  await streamPage.locator('#message-live-entry .markdown p').nth(29).waitFor();
  await streamPage.waitForFunction(atBottom);
  await history.focus();
  await history.press('Home');
  await streamPage.locator('#scroll-bottom').waitFor({ state: 'visible' });
  await streamPage.locator('#scroll-bottom').click();
  await streamPage.waitForFunction(atBottom);
  await streamPage.close();
  const sendPage = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  sendPage.on('pageerror', (error) => errors.push(error.message));
  const sendProject = {
    id: 'render-project',
    directory: '/fixture/render',
    name: 'Render fixture',
    archived: false,
  };
  const sendSession = makeSession('render-session', sendProject.id, {
    last_result: { kind: 'stopped', reason: 'end_turn' },
  });
  const sendHistory = Array.from({ length: 40 }, (_, index) => `History line ${index}`).join('\n\n');
  const sendMessages = [
    makeMessage('input-entry', 'render-session', [textPart('input-text', '检查渲染效果')], {
      role: 'user',
      queue_order: '1',
      queue: { kind: 'claimed', by: 'output-entry' },
      execution: null,
    }),
    makeMessage('output-entry', 'render-session', [textPart('output-text', sendHistory)], {
      parent_id: 'input-entry',
    }),
  ];
  await sendPage.addInitScript(
    ({ project, id }) => {
      localStorage.setItem('ash.last-session', JSON.stringify({ project: project.id, id }));
    },
    { project: sendProject, id: 'render-session' },
  );
  const sendSubs = new Map();
  let releaseSend = () => {};
  let extendReply = () => {};
  await mockRpc(sendPage, async (call, socket) => {
    switch (call.method) {
      case 'initialize':
        return { protocol_version: 11, instance_id: 'fixture-instance' };
      case 'model/list':
        return {
          current: 'fixture/coding',
          choices: [
            { id: 'fixture/coding', name: 'Fixture', provider: 'fixture', current: true, recent: true },
          ],
        };
      case 'subscription/unsubscribe':
        sendSubs.delete(call.params.subscription_id);
        return null;
      case 'subscription/subscribe': {
        const scope = call.params.scope;
        const subscription_id = String(sendSubs.size + 1);
        sendSubs.set(subscription_id, { socket, scope });
        return {
          subscription_id,
          snapshot: {
            scope,
            projects: scope.kind === 'projects' ? [sendProject] : [],
            sessions: scope.kind === 'projects' ? [] : [sendSession],
            messages: scope.kind === 'session' ? sendMessages : [],
            branches: scope.kind === 'session' ? [makeBranch('render-session', 'output-entry')] : [],
          },
        };
      }
      case 'session/send': {
        const messageId = call.params.message_id;
        const text = call.params.input.content[0].text;
        await new Promise((resolve) => {
          releaseSend = resolve;
        });
        const sent = makeMessage(messageId, 'render-session', [textPart(`${messageId}-text`, text)], {
          role: 'user',
          parent_id: 'output-entry',
          queue_order: '2',
          queue: { kind: 'claimed', by: `${messageId}-reply` },
          execution: null,
        });
        const reply = makeMessage(
          `${messageId}-reply`,
          'render-session',
          [textPart(`${messageId}-reply-text`, `Reply ${text}\n\n`.repeat(12))],
          {
            parent_id: messageId,
            execution: { kind: 'running', started_at: '', usage: zeroUsage },
          },
        );
        const publish = (message) => {
          for (const [subscription_id, item] of sendSubs) {
            if (item.scope.kind !== 'session') continue;
            for (const event of [
              { kind: 'message_baseline', range_id: 'fixture-live', message },
              { kind: 'branch', branch: makeBranch('render-session', message.id) },
            ])
              item.socket.send(
                JSON.stringify({ jsonrpc: '2.0', method: 'event', params: { subscription_id, event } }),
              );
          }
        };
        publish(sent);
        publish(reply);
        extendReply = () =>
          publish({
            ...reply,
            parts: [textPart(`${messageId}-reply-text`, `${reply.parts[0].body.text}\n\nLater stream`)],
          });
        return null;
      }
      default:
        throw new Error(`Unexpected fixture RPC: ${call.method}`);
    }
  });
  await sendPage.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await waitForApp(sendPage);
  await sendPage.waitForFunction(atBottom);
  await sendPage.locator('#message-input').fill('Jump after send');
  await sendPage.locator('#conversation').evaluate((node) => {
    node.scrollTop = 80;
  });
  await sendPage.locator('#scroll-bottom').waitFor({ state: 'visible' });
  await sendPage.locator('#send').click();
  await sendPage.waitForTimeout(50);
  assert.equal(
    await sendPage.locator('#conversation').evaluate((node) => node.scrollTop),
    80,
    'A pending send stays put until accepted content changes the transcript',
  );
  releaseSend();
  await sendPage.getByText('Reply Jump after send').first().waitFor();
  await sendPage.waitForFunction(atBottom);
  assert.equal(
    await sendPage.locator('#scroll-bottom').getAttribute('class'),
    'scroll-bottom hidden',
    'Sending returns to the conversation tail, including the new AI output',
  );
  await sendPage.locator('#conversation').evaluate((node) => {
    node.scrollTop = 40;
    node.dispatchEvent(new Event('scroll'));
  });
  extendReply();
  await sendPage.getByText('Later stream', { exact: true }).waitFor();
  assert.equal(
    await sendPage.locator('#conversation').evaluate((node) => node.scrollTop),
    40,
    'Reading upward after sending still pauses tail following',
  );
  await sendPage.close();
  assert.deepEqual(errors, []);
  console.log(
    'Desktop/mobile layout, IME-safe Enter, multiline drafts, theme persistence, keyboard palette and send-to-tail pass',
  );
} finally {
  await browser.close();
}
