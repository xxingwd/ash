import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite-plus';
import { waitForApp } from './test-helpers.js';
import { mockTextConversation } from './test-fixtures/conversation.js';

// This suite owns its Vite server and intercepts every resource/RPC boundary: no real
// backend, configuration writes, external images or already-running service is used.
const dialogEntry = fileURLToPath(new URL('./image-preview-dialog-fixture.tsx', import.meta.url));
const server = await createServer({
  plugins: [
    {
      name: 'image-preview-dialog-test',
      resolveId: (id) => (id === 'virtual:image-preview-dialog.tsx' ? dialogEntry : undefined),
      load: (id) =>
        id === dialogEntry
          ? `
      import { render } from 'solid-js/web';
      import * as Dialog from '@kobalte/core/dialog';
      import { Markdown } from '/src/components/markdown.tsx';
      export function mount() {
        const host = document.createElement('div');
        document.body.append(host);
        const dispose = render(() => <Dialog.Root defaultOpen>
          <Dialog.Portal><Dialog.Overlay />
            <Dialog.Content style={{ position: 'fixed', top: '10vh', left: '10vw', width: '80vw', 'max-height': '80vh', overflow: 'auto', 'z-index': 60, background: 'var(--surface)' }}>
              <Dialog.Title>嵌套预览测试</Dialog.Title>
              <Markdown text="![nested](https://image-preview.invalid/nested.svg)" />
              <Dialog.CloseButton aria-label="关闭外层弹窗">关闭外层弹窗</Dialog.CloseButton>
            </Dialog.Content>
          </Dialog.Portal>
        </Dialog.Root>, host);
        window.disposePreviewDialog = () => { dispose(); host.remove(); };
      }
    `
          : undefined,
    },
  ],
  root: fileURLToPath(new URL('.', import.meta.url)),
  configFile: fileURLToPath(new URL('./vite.config.ts', import.meta.url)),
  server: { host: '127.0.0.1', port: 0, open: false },
});
const imageUrl = (name) => `https://image-preview.invalid/${name}.svg`;
const markdownImage = (name) => `![${name}](${imageUrl(name)})`;
const errors = [];
let browser;

async function settle(page) {
  await page.evaluate(
    () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
  );
}

async function imageReady(image, broken = false) {
  await image.waitFor();
  await image.evaluate((node) => {
    if (node.complete) return;
    return new Promise((resolve) => {
      node.addEventListener('load', resolve, { once: true });
      node.addEventListener('error', resolve, { once: true });
    });
  });
  assert.equal(await image.evaluate((node) => node.naturalWidth > 0), !broken);
}

async function currentImage(page, name) {
  const image = page.locator('.pswp__item[aria-hidden="false"] img.pswp__img:not(.pswp__img--placeholder)');
  await page.waitForFunction((url) => {
    const image = document.querySelector(
      '.pswp__item[aria-hidden="false"] img.pswp__img:not(.pswp__img--placeholder)',
    );
    return (
      (image?.src === url ||
        (url.includes('attachment-') &&
          image?.src.includes(`content_index=${url.includes('attachment-one') ? 0 : 1}`))) &&
      image.complete &&
      image.naturalWidth > 0
    );
  }, imageUrl(name));
  return image;
}

async function openPreview(page, image, activation = 'click') {
  await image.scrollIntoViewIfNeeded();
  await image.focus();
  if (activation === 'click') await image.click();
  else await page.keyboard.press(activation);
  const dialog = page.getByRole('dialog', { name: '图片预览', exact: true });
  await dialog.waitFor();
  assert.equal(await page.locator('.pswp').count(), 1, `${activation} opens exactly one gallery`);
  await page.waitForFunction(() => document.querySelector('.pswp')?.contains(document.activeElement));
  assert.ok(await dialog.evaluate((node) => node.contains(document.activeElement)), 'Focus enters preview');
  return dialog;
}

async function closePreview(page, image, action = 'Escape') {
  if (action === 'Escape') await page.keyboard.press('Escape');
  else if (action === 'button') await page.locator('.pswp button[title="关闭预览"]').click();
  else {
    // The wide fixture leaves a real empty strip below the fitted image in both viewports.
    const wrap = page.locator('.pswp__scroll-wrap');
    const box = await wrap.boundingBox();
    await wrap.click({ position: { x: box.width / 2, y: box.height - 12 } });
  }
  await page.locator('.pswp').waitFor({ state: 'detached' });
  assert.ok(
    await image.evaluate((node) => node === document.activeElement),
    'Close restores the thumbnail focus',
  );
}

async function assertPalette(dialog) {
  const palette = await dialog.evaluate((node) => {
    const style = getComputedStyle(node);
    const probe = document.createElement('span');
    probe.style.backgroundColor = 'var(--canvas)';
    node.append(probe);
    const canvas = getComputedStyle(probe).backgroundColor;
    probe.remove();
    return {
      token: style.getPropertyValue('--pswp-bg').trim(),
      canvasToken: style.getPropertyValue('--canvas').trim(),
      canvas,
      background: getComputedStyle(node.querySelector('.pswp__bg')).backgroundColor,
      icon: getComputedStyle(node.querySelector('.pswp__button--close .pswp__icn')).color,
    };
  });
  assert.equal(
    palette.token,
    palette.canvasToken,
    'Lazy vendor CSS cannot override the viewer background token',
  );
  assert.equal(palette.background, palette.canvas, 'The actual PhotoSwipe backdrop follows the app theme');
  const luminance = (color) => {
    assert.match(color, /^rgb\(/);
    const [red, green, blue] = color.match(/[\d.]+/g).map((channel) => {
      const value = Number(channel) / 255;
      return value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4;
    });
    return 0.2126 * red + 0.7152 * green + 0.0722 * blue;
  };
  const background = luminance(palette.background);
  const icon = luminance(palette.icon);
  assert.ok(
    (Math.max(background, icon) + 0.05) / (Math.min(background, icon) + 0.05) >= 4.5,
    'Preview icons contrast with the real themed background by at least 4.5:1',
  );
}

async function readingPosition(image) {
  return image.evaluate((node) => {
    const scroll = [];
    for (let parent = node.parentElement; parent; parent = parent.parentElement)
      if (parent.scrollHeight > parent.clientHeight) scroll.push(parent.scrollTop);
    const { x, y } = node.getBoundingClientRect();
    return { scroll, x, y };
  });
}

async function retainImage(image) {
  await image.evaluate((node) => {
    window.previewRetained = { node, removed: false };
    const observer = new MutationObserver((records) => {
      if (
        records.some((record) =>
          [...record.removedNodes].some((item) => item === node || item.contains(node)),
        )
      )
        window.previewRetained.removed = true;
    });
    observer.observe(node.closest('.markdown'), { subtree: true, childList: true });
  });
}

async function assertRetained(image) {
  assert.deepEqual(
    await image.evaluate((node) => ({
      same: node === window.previewRetained.node && node.isConnected,
      removed: window.previewRetained.removed,
    })),
    { same: true, removed: false },
    'Streaming preserves the original image without even an intermediate removal',
  );
}

try {
  await server.listen();
  browser = await chromium.launch({
    executablePath: process.env.ASH_WEB_BROWSER_PATH,
    args: ['--no-sandbox'],
  });
  for (const width of [1440, 375])
    for (const colorScheme of ['light', 'dark'])
      for (const reducedMotion of ['no-preference', 'reduce']) {
        const label = `${width}px/${colorScheme}/${reducedMotion}`;
        const page = await browser.newPage({
          viewport: { width, height: width === 375 ? 812 : 960 },
          colorScheme,
          reducedMotion,
          hasTouch: width === 375,
          isMobile: width === 375,
        });
        page.on('pageerror', (error) => errors.push(`${label}: ${error.message}`));
        let releaseDelayed;
        const delayed = new Promise((resolve) => {
          releaseDelayed = resolve;
        });
        try {
          await page.route('**/api/**', (route) => {
            const url = new URL(route.request().url());
            if (url.pathname === '/api/session/attachment')
              return route.fulfill({
                contentType: 'image/svg+xml',
                body: '<svg xmlns="http://www.w3.org/2000/svg" width="2400" height="1000"><rect width="2400" height="1000" fill="#467ba6"/></svg>',
              });
            return route.abort();
          });
          await page.route('https://image-preview.invalid/**', async (route) => {
            if (route.request().url() === imageUrl('delayed')) await delayed;
            if (route.request().url() === imageUrl('broken'))
              return route.fulfill({ status: 404, contentType: 'text/plain', body: 'Missing fixture image' });
            return route.fulfill({
              contentType: 'image/svg+xml',
              body: '<svg xmlns="http://www.w3.org/2000/svg" width="2400" height="1000"><rect width="2400" height="1000" fill="#467ba6"/><circle cx="1200" cy="500" r="300" fill="#f4d06f"/></svg>',
            });
          });
          const update = await mockTextConversation(
            page,
            'An unrelated Markdown gallery.\n\n' +
              markdownImage('outside') +
              '\n\n' +
              'Earlier conversation text.\n\n'.repeat(30),
            {
              id: 'preview-session',
              streaming: true,
              liveId: 'preview-stream',
              history: [
                {
                  id: 'preview-input',
                  kind: 'message',
                  source: { kind: 'user' },
                  reply_to: null,
                  break_before: true,
                  submission: {
                    original_branch_id: 'branch',
                    original_mode: 'followup',
                    queue_order: '2',
                    created_at: '2026-12-08T00:00:00Z',
                  },
                  content: ['attachment-one', 'attachment-two'].map((alt, content_index) => ({
                    kind: 'image',
                    alt,
                    content_index,
                    media_type: 'image/svg+xml',
                  })),
                },
                ...[
                  ['preview-broken', markdownImage('broken')],
                  ['preview-delayed', markdownImage('ready') + '\n\n' + markdownImage('delayed')],
                ].map(([id, text]) => ({
                  id,
                  kind: 'message',
                  source: { kind: 'assistant' },
                  reply_to: null,
                  submission: null,
                  content: [{ kind: 'text', text, truncated: false }],
                })),
              ],
            },
          );
          await page.goto(`${server.resolvedUrls.local[0]}sessions/preview-session`);
          await waitForApp(page);
          assert.equal(await page.locator('html').getAttribute('data-theme'), colorScheme);
          assert.equal(
            await page.evaluate(() => matchMedia('(prefers-reduced-motion: reduce)').matches),
            reducedMotion === 'reduce',
          );
          let source = `Image preview regression.\n\n${markdownImage('first')}\n\n${markdownImage('second')}\n\nStreaming tail.`;
          update(source);
          const root = page.locator('[data-item="preview-stream"]');
          const first = root.locator('img[data-image-preview][alt="first"]');
          const second = root.locator('img[data-image-preview][alt="second"]');
          await imageReady(first);
          await imageReady(second);
          for (const { image, alt } of [
            { image: first, alt: 'first' },
            { image: second, alt: 'second' },
          ]) {
            assert.equal(await image.getAttribute('tabindex'), '0');
            assert.equal(await image.getAttribute('role'), 'button');
            assert.equal(await image.getAttribute('aria-label'), `预览图片：${alt}`);
          }

          await first.hover();
          const scrolling = await readingPosition(first);
          await page.mouse.wheel(0, -120);
          await page.waitForFunction((previous) => {
            const image = document.querySelector('[data-item="preview-stream"] img[data-image-preview]');
            const scroll = [];
            for (let parent = image.parentElement; parent; parent = parent.parentElement)
              if (parent.scrollHeight > parent.clientHeight) scroll.push(parent.scrollTop);
            return scroll.some((top, index) => top !== previous[index]);
          }, scrolling.scroll);
          await first.scrollIntoViewIfNeeded();
          await first.focus();
          await settle(page);
          const before = await readingPosition(first);
          await retainImage(first);
          const dialog = await openPreview(page, first);
          await assertPalette(dialog);
          assert.equal(await dialog.getAttribute('aria-modal'), 'true');
          if (process.env.ASH_WEB_TEST_SCREENSHOTS && reducedMotion === 'no-preference') {
            const directory = '/tmp/ash-image-preview-review';
            await mkdir(directory, { recursive: true });
            await currentImage(page, 'first');
            await page.screenshot({ path: `${directory}/${width}-${colorScheme}.png` });
          }
          for (const title of ['关闭预览', '缩放图片', '上一张', '下一张']) {
            const button = dialog.locator(`button[title="${title}"]`);
            assert.equal(await button.count(), 1, `${title} is labeled in ${label}`);
            if (width === 1440 || !['上一张', '下一张'].includes(title)) {
              assert.ok(await button.isVisible(), `${title} is visible in ${label}`);
              const box = await button.boundingBox();
              assert.ok(box.width >= 44 && box.height >= 44, 'Preview controls keep touch-sized targets');
            }
          }
          const active = await currentImage(page, 'first');
          await page.keyboard.press('Control+,');
          await page.keyboard.press('Meta+,');
          assert.equal(
            await page.locator('#settings-dialog').isVisible(),
            false,
            'Preview blocks background settings shortcuts',
          );
          assert.ok(await dialog.isVisible());
          const fitted = await active.boundingBox();
          await dialog.locator('button[title="缩放图片"]').click();
          await page.waitForFunction(() =>
            document.querySelector('.pswp')?.classList.contains('pswp--zoomed-in'),
          );
          await page.waitForFunction((fittedWidth) => {
            const image = document.querySelector(
              '.pswp__item[aria-hidden="false"] img.pswp__img:not(.pswp__img--placeholder)',
            );
            return image && image.getBoundingClientRect().width > fittedWidth + 20;
          }, fitted.width);
          await dialog.locator('button[title="缩放图片"]').click();
          await page.waitForFunction(
            () => !document.querySelector('.pswp')?.classList.contains('pswp--zoomed-in'),
          );
          if (width === 1440) await dialog.locator('button[title="下一张"]').click();
          else await page.keyboard.press('ArrowRight');
          await currentImage(page, 'second');
          await page.keyboard.press('ArrowLeft');
          await currentImage(page, 'first');
          await page.keyboard.press('ArrowRight');
          await currentImage(page, 'second');
          if (width === 1440) await dialog.locator('button[title="上一张"]').click();
          else await page.keyboard.press('ArrowLeft');
          await currentImage(page, 'first');
          assert.match(
            await dialog.locator('.pswp__counter').textContent(),
            /^1\s*\/\s*2$/,
            'Gallery excludes a different Markdown instance',
          );

          // A background append must not replace either the thumbnail or the open gallery.
          const galleryNode = await dialog.elementHandle();
          source += `\n\n${markdownImage('third')}\n\nAppended while previewing.`;
          update(source);
          await root.getByText('Appended while previewing.', { exact: true }).waitFor();
          await assertRetained(first);
          assert.ok(
            await galleryNode.evaluate(
              (node) => node.isConnected && node === document.querySelector('.pswp'),
            ),
          );
          await currentImage(page, 'first');
          await closePreview(page, first);
          await settle(page);
          const after = await readingPosition(first);
          assert.deepEqual(
            after.scroll,
            before.scroll,
            'Preview and streaming preserve conversation scroll offsets',
          );
          assert.ok(
            Math.abs(after.x - before.x) <= 1 && Math.abs(after.y - before.y) <= 1,
            'The original reading anchor does not jump',
          );

          update(source, true);
          await root
            .getByRole('button', { name: '复制', exact: true })
            .first()
            .waitFor({ state: 'attached' });
          await assertRetained(first);
          await openPreview(page, second, 'Enter');
          await currentImage(page, 'second');
          await page.keyboard.press('ArrowRight');
          await currentImage(page, 'third');
          assert.match(await page.locator('.pswp__counter').textContent(), /^3\s*\/\s*3$/);
          await closePreview(page, second, 'button');
          await openPreview(page, first, 'Space');
          await currentImage(page, 'first');
          await closePreview(page, first, 'background');

          // Native user Message Item content drives InputPart attachments.
          const attachments = page.locator('[data-item="preview-input"] img[data-image-preview]');
          const attachment = attachments.first();
          await imageReady(attachment);
          assert.equal(await attachments.count(), 2);
          assert.equal(await attachment.getAttribute('aria-label'), '预览图片：attachment-one');
          assert.equal(await attachment.getAttribute('tabindex'), '0');
          assert.equal(await attachment.getAttribute('role'), 'button');
          await openPreview(page, attachment, 'Enter');
          await currentImage(page, 'attachment-one');
          await page.keyboard.press('ArrowRight');
          await currentImage(page, 'attachment-two');
          assert.match(
            await page.locator('.pswp__counter').textContent(),
            /^2\s*\/\s*2$/,
            'Input gallery contains only its own attachments',
          );
          await closePreview(page, attachment);

          const broken = page.locator('[data-item="preview-broken"] img[data-image-preview]');
          await imageReady(broken, true);
          await openPreview(page, broken);
          await page.locator('.pswp__item[aria-hidden="false"] .pswp__error-msg').waitFor();
          assert.equal(
            await page.locator('.pswp__item[aria-hidden="false"] .pswp__error-msg').textContent(),
            '图片加载失败',
          );
          await closePreview(page, broken, 'button');
          // A failed image cannot poison the lazy-loaded preview or its global listeners.
          await openPreview(page, first);
          await currentImage(page, 'first');
          await closePreview(page, first);

          // Open before the thumbnail has dimensions; the real decode must size the slide.
          const pending = page.locator(
            '[data-item="preview-delayed"] img[data-image-preview][alt="delayed"]',
          );
          await pending.waitFor({ state: 'attached' });
          assert.equal(await pending.evaluate((node) => node.naturalWidth), 0);
          const ready = page.locator('[data-item="preview-delayed"] img[data-image-preview][alt="ready"]');
          await imageReady(ready);
          await openPreview(page, ready);
          await page.keyboard.press('ArrowRight');
          releaseDelayed();
          const decoded = await currentImage(page, 'delayed');
          await page.waitForFunction(() => {
            const image = document.querySelector(
              '.pswp__item[aria-hidden="false"] img.pswp__img:not(.pswp__img--placeholder)',
            );
            return image && image.getBoundingClientRect().width > 100;
          });
          const decodedBox = await decoded.boundingBox();
          assert.ok(
            Math.abs(decodedBox.width / decodedBox.height - 2.4) < 0.02,
            'Delayed image uses its real aspect ratio',
          );
          await closePreview(page, ready);

          // Real Kobalte dismissal/focus boundaries must not consume the viewer's Escape.
          await page.evaluate(async () => {
            const fixture = await import('/@id/virtual:image-preview-dialog.tsx');
            fixture.mount();
          });
          const outer = page.getByRole('dialog', { name: '嵌套预览测试', exact: true });
          await outer.waitFor();
          const nested = outer.locator('img[data-image-preview]');
          await imageReady(nested);
          const nestedDialog = await openPreview(page, nested, 'Enter');
          const nestedBox = await nestedDialog.boundingBox();
          const viewport = page.viewportSize();
          assert.deepEqual(
            nestedBox,
            { x: 0, y: 0, width: viewport.width, height: viewport.height },
            'Nested preview covers the viewport',
          );
          assert.ok(
            await nestedDialog.evaluate((node) => !!node.parentElement.closest('[role="dialog"]')),
            'Preview stays in the enclosing dialog boundary',
          );
          await closePreview(page, nested);
          assert.ok(await outer.isVisible(), 'Escape closes only the image preview');
          await outer.getByRole('button', { name: '关闭外层弹窗' }).click();
          await outer.waitFor({ state: 'detached' });
          await page.evaluate(() => window.disposePreviewDialog());

          // Activation and owner disposal share one task, before an entrance frame.
          await page.evaluate(async () => {
            const fixture = await import('/@id/virtual:image-preview-dialog.tsx');
            fixture.mount();
          });
          await outer.waitFor();
          await imageReady(outer.locator('img[data-image-preview]'));
          await outer.locator('img[data-image-preview]').evaluate(
            (image) =>
              new Promise((resolve) => {
                const observer = new MutationObserver(() => {
                  if (!document.querySelector('.pswp')) return;
                  observer.disconnect();
                  window.disposePreviewDialog();
                  resolve();
                });
                observer.observe(document.body, { childList: true, subtree: true });
                image.click();
              }),
          );
          await settle(page);
          assert.equal(
            await page.locator('.pswp').count(),
            0,
            'Unmounting the owner immediately removes the viewer',
          );
          await first.evaluate(
            (image) =>
              new Promise((resolve) => {
                const observer = new MutationObserver(() => {
                  const viewer = document.querySelector('.pswp');
                  if (!viewer) return;
                  observer.disconnect();
                  viewer.dispatchEvent(
                    new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }),
                  );
                  resolve();
                });
                observer.observe(document.body, { childList: true, subtree: true });
                image.click();
              }),
          );
          await page.locator('.pswp').waitFor({ state: 'detached' });
          assert.ok(
            await first.evaluate((image) => image === document.activeElement),
            'Immediate Escape closes and restores focus',
          );
          await openPreview(page, first);
          await closePreview(page, first);
          assert.equal(
            await page.evaluate(() => document.documentElement.scrollWidth > innerWidth),
            false,
            'No horizontal page overflow',
          );
          console.log(`Image preview passes: ${label}`);
        } finally {
          releaseDelayed();
          await page.close();
        }
      }
  assert.deepEqual(errors, []);
  console.log(
    'PhotoSwipe click/keyboard, close/background, zoom, scoped galleries, streaming DOM, focus/scroll, broken images and responsive theme/motion matrix pass.',
  );
} finally {
  await browser?.close();
  await server.close();
}
