// Real components and an isolated RPC fixture; no user service or data.
import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite-plus';
import { conversationTurn, messageItem, mockTurnConversation, waitForApp } from './test-helpers.js';

const server = await createServer({
  root: fileURLToPath(new URL('.', import.meta.url)),
  configFile: fileURLToPath(new URL('./vite.config.ts', import.meta.url)),
  server: { host: '127.0.0.1', port: 0, open: false, watch: { ignored: '**/*' } },
});
let browser;
let release;
const held = new Promise((resolve) => (release = resolve));
let releaseSend;
const heldSend = new Promise((resolve) => (releaseSend = resolve));
try {
  await server.listen();
  browser = await chromium.launch({
    executablePath: process.env.ASH_WEB_BROWSER_PATH,
    args: ['--no-sandbox'],
  });
  const reduced = process.argv.includes('--reduced-motion');
  const page = await browser.newPage({ reducedMotion: reduced ? 'reduce' : 'no-preference' });
  await page.addInitScript(() => {
    const animate = Element.prototype.animate;
    window.sentAnimations = [];
    Element.prototype.animate = function (frames, options) {
      const animation = animate.call(this, frames, options);
      if (options?.id === 'sent-message') window.sentAnimations.push({ node: this, animation });
      return animation;
    };
  });
  const previous = conversationTurn('previous');
  const turns = [previous];
  const items = [messageItem(previous.id, 'previous-answer', 0, 'An earlier answer')];
  let timelineStarted;
  const timelineRequest = new Promise((resolve) => (timelineStarted = resolve));
  let sent;
  const sendRequest = new Promise((resolve) => (sent = resolve));
  const fixture = await mockTurnConversation(page, {
    turns,
    items,
    handle: async (call) => {
      if (call.method === 'session/send') {
        sent(call.params);
        await heldSend;
        return null;
      }
      if (call.method === 'session/timeline') {
        timelineStarted();
        await held;
      }
    },
  });
  await page.goto(`${server.resolvedUrls.local[0]}sessions/render-session`);
  await waitForApp(page);
  const oldAnswer = page.getByText('An earlier answer', { exact: true });
  await oldAnswer.waitFor();
  const oldNode = await oldAnswer.elementHandle();
  await page.locator('#message-input').fill('Investigate the issue');
  await page.locator('#message-input').press('Enter');
  const request = await sendRequest;
  const send = page.locator('#send');
  assert.equal(await send.isDisabled(), true, 'send is disabled immediately while the write is pending');
  assert.equal(await send.locator('.loading-spinner').count(), 0, 'quick sends do not flash a spinner');
  await send.locator('.loading-spinner').waitFor();
  assert.equal(await send.isDisabled(), true, 'slow sends remain disabled');
  releaseSend();
  const turn = conversationTurn('new-turn', { running: true });
  turns.push(turn);
  items.push(
    messageItem(turn.id, request.input_item_id, 0, 'Investigate the issue', { source: { kind: 'user' } }),
  );
  fixture.event({ kind: 'history_changed', session_id: 'render-session' });
  await timelineRequest;
  const assistant = page.locator('[data-turn="new-turn"] .assistant-message');
  await assistant.waitFor();
  const status = assistant.getByText('Working', { exact: true });
  await status.waitFor();
  const statusNode = await status.elementHandle();
  const sentMotion = await page.evaluate(() =>
    window.sentAnimations.map(({ node, animation }) => {
      animation.pause();
      animation.currentTime = 0;
      const start = getComputedStyle(node).translate;
      animation.currentTime = animation.effect.getTiming().duration;
      return {
        id: node.querySelector('[data-item]')?.dataset.item,
        start,
        end: getComputedStyle(node).translate,
        changesOpacity: animation.effect.getKeyframes().some((frame) => 'opacity' in frame),
      };
    }),
  );
  assert.deepEqual(
    sentMotion,
    reduced ? [] : [{ id: request.input_item_id, start: '0px 8px', end: 'none', changesOpacity: false }],
  );
  assert.equal(
    await assistant.getByText('正在加载…', { exact: true }).count(),
    0,
    'sending must not flash a separate transcript loading row while the running directory is pending',
  );
  assert.ok(await oldNode.evaluate((node) => node.isConnected), 'previous answer remains mounted');
  release();
  await page.waitForFunction(
    () => document.querySelector('[data-turn="new-turn"] .message-status')?.disabled,
  );
  assert.ok(
    await statusNode.evaluate((node) => node.isConnected),
    'the running status survives the directory response',
  );
  assert.ok(
    await oldNode.evaluate((node) => node.isConnected),
    'previous answer survives the directory response',
  );
  console.log('Sending does not flash transcript loading in the assistant area');
} finally {
  release();
  releaseSend();
  await browser?.close();
  await server.close();
}
