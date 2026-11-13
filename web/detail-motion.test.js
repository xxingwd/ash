import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite-plus';
import {
  makeMessage,
  textPart,
  toolPart,
  toolPreview,
  mockConversation,
  waitForApp,
  zeroUsage,
} from './test-helpers.js';

const server = await createServer({
  root: fileURLToPath(new URL('.', import.meta.url)),
  configFile: fileURLToPath(new URL('./vite.config.ts', import.meta.url)),
  server: { host: '127.0.0.1', port: 0, open: false },
});
const frames = (page) =>
  page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
const finish = (node) =>
  node.evaluate((element) => {
    for (const animation of element.getAnimations()) animation.finish();
  });
async function liveDisclosureFollowing(page, fixture, reduced) {
  const messageId = 'live-detail-motion';
  await page.evaluate(async (id) => {
    const { readingFor } = await import('/src/pane-state.ts');
    // Remember before mounting so the real host updates this accessible reading.
    readingFor('primary', 'render-project/render-session').messages.set(id, { scrolls: new Map() });
  }, messageId);
  let message = makeMessage(
    messageId,
    'render-session',
    [
      ...Array.from({ length: 30 }, (_, index) =>
        toolPart({
          id: `live-detail-tool-${index}`,
          name: 'bash',
          input: { command: `echo ${index}` },
          preview: toolPreview(`echo ${index}`),
          result: { kind: 'ok', text: Array(80).fill(`Tool output ${index}`).join('\n'), attachments: [] },
        }),
      ),
      textPart('live-detail-answer', 'Streaming answer'),
    ],
    {
      parent_id: 'detail-motion',
      execution: { kind: 'running', started_at: new Date().toISOString(), usage: zeroUsage },
    },
  );
  fixture.emit(message);
  const entry = page.locator(`#message-${messageId}`);
  const viewport = entry.locator('.process-window');
  await entry.locator('button.tool-block').last().waitFor();
  await viewport.evaluate((node) => {
    node.scrollIntoView({ block: 'center' });
    node.scrollTop = node.scrollHeight;
  });
  await frames(page);
  await page.evaluate(
    async ({ messageId, reduced }) => {
      const { readingFor } = await import('/src/pane-state.ts');
      const viewport = document.querySelector(`#message-${messageId} .process-window`);
      window.liveDetailFollowing = [];
      window.sampleLiveDetail = () =>
        window.liveDetailFollowing.push(
          readingFor('primary', 'render-project/render-session').messages.get(messageId).process.following,
        );
      [...viewport.querySelectorAll('button.tool-block')].at(-1).click();
      if (!reduced) {
        // Freeze the opening track. Resizing the bounded viewport causes a native
        // bottom clamp, not a reader scroll or a test scrollTop assignment.
        for (const animation of viewport.getAnimations({ subtree: true })) {
          animation.pause();
          animation.currentTime = 0;
        }
        const before = viewport.scrollTop;
        viewport.style.maxHeight = `${viewport.clientHeight + 32}px`;
        window.liveDetailClamp = { before, after: viewport.scrollTop };
      }
      window.sampleLiveDetail();
      window.sampleLiveDetailActive = true;
      const sample = () => {
        window.sampleLiveDetail();
        if (window.sampleLiveDetailActive) requestAnimationFrame(sample);
      };
      requestAnimationFrame(sample);
    },
    { messageId, reduced },
  );
  await frames(page);
  if (!reduced) {
    const clamp = await page.evaluate(() => window.liveDetailClamp);
    assert.ok(clamp.after < clamp.before, 'Disclosure sizing exercises a browser-native scroll clamp');
  }
  await viewport.evaluate((node) => {
    for (const animation of node.getAnimations({ subtree: true })) animation.finish();
    node.style.removeProperty('max-height');
  });
  await frames(page);
  const position = () =>
    viewport.evaluate((node) => {
      const bounds = node.getBoundingClientRect();
      const part = [...node.querySelectorAll('[data-part]')].find((part) => {
        const rect = part.getBoundingClientRect();
        return rect.top < bounds.bottom && rect.bottom > bounds.top;
      });
      return {
        top: node.scrollTop,
        part: part.dataset.part,
        offset: part.getBoundingClientRect().top - bounds.top,
      };
    });
  const before = await position();
  message = { ...message, execution: { ...message.execution, usage: { ...zeroUsage, output_tokens: 16 } } };
  fixture.emit(message);
  await entry.getByText('16 out', { exact: true }).waitFor({ state: 'attached' });
  await frames(page);
  assert.deepEqual(await position(), before, 'Metadata preserves the process reading anchor');
  message = {
    ...message,
    parts: [...message.parts, textPart('live-detail-growth', 'Later output. '.repeat(80))],
  };
  fixture.emit(message);
  await entry.locator('[data-part="live-detail-growth"]').waitFor({ state: 'attached' });
  await frames(page);
  assert.deepEqual(await position(), before, 'Later output does not resume process following');
  const following = await page.evaluate(() => {
    window.sampleLiveDetail();
    window.sampleLiveDetailActive = false;
    return window.liveDetailFollowing;
  });
  assert.ok(
    following.length >= 5 && following.every((value) => value === false),
    `Following stays paused through every disclosure frame and update: ${JSON.stringify(following)}`,
  );
}
let browser;
try {
  await server.listen();
  browser = await chromium.launch({
    executablePath: process.env.ASH_WEB_BROWSER_PATH,
    args: ['--no-sandbox'],
  });
  for (const width of [1440, 375])
    for (const colorScheme of ['light', 'dark'])
      for (const reduced of [false, true]) {
        const page = await browser.newPage({
          viewport: { width, height: 960 },
          colorScheme,
          reducedMotion: reduced ? 'reduce' : 'no-preference',
        });
        const errors = [];
        page.on('pageerror', (error) => errors.push(error.message));
        try {
          const fixture = await mockConversation(page, 'Earlier answer');
          await page.goto(server.resolvedUrls.local[0]);
          await waitForApp(page);
          await page.evaluate(() => {
            document.documentElement.style.setProperty('--motion-normal', '2s');
            document.documentElement.style.setProperty('--motion-fast', '2s');
          });
          const text = Array(12).fill('Stable detail paragraph.').join('\n\n');
          const message = makeMessage(
            'detail-motion',
            'render-session',
            [
              { id: 'detail-thought', body: { kind: 'reasoning', text, elapsed_seconds: 2, finished: true } },
              {
                id: 'detail-summary',
                body: {
                  kind: 'summary',
                  progress: { kind: 'finished', text, elapsed_seconds: 1, covered_through: 'input-entry' },
                },
              },
              toolPart({
                id: 'detail-tool',
                name: 'bash',
                input: { command: 'pwd' },
                preview: toolPreview('pwd'),
                result: { kind: 'ok', text, attachments: [] },
              }),
              textPart('detail-final', 'Final answer'),
            ],
            { parent_id: 'output-entry' },
          );
          fixture.emit(message);
          const entry = page.locator('#message-detail-motion');
          await entry.locator('.message-status').click();
          await entry.locator('[data-part="detail-tool"]').waitFor();
          await entry.locator('.transcript').evaluate((node) => {
            for (const animation of node.getAnimations()) animation.finish();
          });
          for (const [id, controlSelector] of [
            ['detail-thought', '.disclosure-trigger'],
            ['detail-summary', '.disclosure-trigger'],
            ['detail-tool', '.tool-name'],
          ]) {
            const block = entry.locator(`[data-part="${id}"]`);
            const control = block.locator(controlSelector);
            await control.evaluate((node) => node.click());
            const contentId = await control.getAttribute('aria-controls');
            const content = page.locator(`[id="${contentId}"]`);
            await content.waitFor({ state: 'attached' });
            const root = await content.elementHandle();
            const geometry = await content.evaluate((node) => {
              const animation = node.getAnimations()[0];
              if (!animation) return null;
              animation.pause();
              animation.currentTime = 0;
              const start = node.getBoundingClientRect().height;
              animation.currentTime = Number(animation.effect.getTiming().duration) / 2;
              const middle = node.getBoundingClientRect().height;
              animation.currentTime = Number(animation.effect.getTiming().duration);
              const end = node.getBoundingClientRect().height;
              // A late result changes the natural track endpoint, not a cached pixel height.
              const child = node.firstElementChild;
              const extra = document.createElement('p');
              extra.textContent = 'Late arriving detail';
              extra.style.height = '120px';
              child.append(extra);
              const grown = node.getBoundingClientRect().height;
              extra.remove();
              animation.finish();
              return { start, middle, end, grown };
            });
            if (reduced) assert.equal(geometry, null);
            else {
              assert.ok(
                geometry.middle > geometry.start && geometry.middle < geometry.end,
                `${id} interpolates real disclosure height`,
              );
              assert.ok(
                geometry.grown > geometry.end + 100,
                'Late results are not clipped by a stale animation endpoint',
              );
            }
            await frames(page);
            assert.equal(await control.getAttribute('aria-expanded'), 'true');
            if (
              !reduced &&
              id === 'detail-thought' &&
              ((width === 375 && colorScheme === 'light') || (width === 1440 && colorScheme === 'dark'))
            ) {
              await page.screenshot({
                path: fileURLToPath(
                  new URL(`../tmp/ui-review/detail-motion-${width}-${colorScheme}.png`, import.meta.url),
                ),
              });
            }
            const originalText = await content.locator('.markdown-host, .tool-text').first().elementHandle();
            await control.focus();
            await control.press('Enter');
            assert.equal(await control.getAttribute('aria-expanded'), 'false');
            if (!reduced) {
              assert.equal(await content.getAttribute('inert'), '');
              assert.equal(await content.getAttribute('aria-hidden'), 'true');
              assert.ok(
                await root.evaluate((node) => node.isConnected),
                'Kobalte retains exit content until animation ends',
              );
              // Reverse before exit ends: preserve the content rather than remounting its body.
              await control.press('Enter');
              assert.ok(await originalText.evaluate((node) => node.isConnected));
              await finish(content);
              await frames(page);
              await control.press('Enter');
              await finish(content);
            }
            await content.waitFor({ state: 'detached' });
            assert.ok(
              await control.evaluate((node) => node === document.activeElement),
              'Closing retains trigger focus',
            );
          }
          await liveDisclosureFollowing(page, fixture, reduced);
          assert.deepEqual(errors, []);
        } finally {
          await page.close();
        }
      }
  console.log(
    'Detail motion passes: Thinking/summary/tool height interpolation, late results, Kobalte presence, inert exits, rapid reversal, focus, paused live-process following and reduced motion in both themes/sizes.',
  );
} finally {
  await browser?.close();
  await server.close();
}
