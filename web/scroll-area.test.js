import { chromium } from 'playwright';
import assert from 'node:assert/strict';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const frames = (page) =>
  page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));

async function mount(page) {
  await page.route('**/scroll-area-fixture', (route) =>
    route.fulfill({ contentType: 'text/html', body: '<div id="app"></div>' }),
  );
  await page.goto(`${process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5173'}/scroll-area-fixture`);
  await page.evaluate(async () => {
    const { render } = await import('/node_modules/.vite/deps/solid-js_web.js');
    const { ScrollArea } = await import('/src/components/scroll-area.tsx');
    const { placedScroll } = await import('/src/reading.ts');
    await import('/src/styles.css');
    const style = document.createElement('style');
    style.textContent = `
      #app { display: block; width: min(500px, calc(100vw - 40px)); height: 300px; margin: 20px; }
      #app > .scroll-area { height: 100%; }
      .fixture-viewport { overflow: auto; display: flex; flex-direction: column; gap: 12px; padding: 16px 20px 24px; }
      #fixture-content { flex: none; width: 1400px; height: 1200px; }
    `;
    document.head.append(style);
    const content = document.createElement('div');
    content.id = 'fixture-content';
    content.textContent = 'Native ScrollArea content';
    render(
      () =>
        ScrollArea({
          class: 'fixture-viewport',
          children: content,
          onScroll: (event) => {
            if (window.fixturePlacements) window.fixturePlacements.push(placedScroll(event.currentTarget));
          },
        }),
      document.getElementById('app'),
    );
    window.fixtureWheels = [];
    document.addEventListener('wheel', (event) => {
      window.fixtureWheels.push({
        trusted: event.isTrusted,
        canceled: event.defaultPrevented,
        target: event.target.closest('.scroll-thumb')
          ? 'thumb'
          : event.target.closest('.scroll-track')
            ? 'track'
            : 'content',
      });
    });
  });
  await frames(page);
}

async function checkGeometry(page) {
  const geometry = await page.locator('.scroll-track').evaluate((track) => {
    const viewport = track.closest('.scroll-viewport');
    const outer = viewport.getBoundingClientRect();
    const rect = track.getBoundingClientRect();
    return {
      top: rect.top - outer.top,
      right: rect.right - outer.right,
      height: rect.height - viewport.clientHeight,
      contentHeight: viewport.scrollHeight,
    };
  });
  assert.ok(Math.abs(geometry.top) <= 1, `Track stays at viewport top: ${JSON.stringify(geometry)}`);
  assert.ok(Math.abs(geometry.right) <= 1, `Track stays at viewport right: ${JSON.stringify(geometry)}`);
  assert.ok(Math.abs(geometry.height) <= 1, `Track fills viewport height: ${JSON.stringify(geometry)}`);
  assert.equal(geometry.contentHeight, 1240, 'Overlay adds neither content height nor an extra flex gap');
}

async function checkFractionalWheel(page, target, delta) {
  const viewport = page.locator('.fixture-viewport');
  await viewport.evaluate((node) => {
    node.scrollTop = 100;
    node.scrollLeft = 0;
    window.fixtureWheels = [];
  });
  await frames(page);
  const point = await page
    .locator(target === 'content' ? '#fixture-content' : `.scroll-${target}`)
    .evaluate((node, target) => {
      const rect = node.getBoundingClientRect();
      const viewport = node.closest('.scroll-viewport').getBoundingClientRect();
      return {
        x: target === 'content' ? viewport.left + 40 : rect.left + rect.width / 2,
        y: target === 'content' ? viewport.top + viewport.height / 2 : rect.top + rect.height / 2,
      };
    }, target);
  await page.mouse.move(point.x, point.y);
  for (let index = 0; index < 10; index++) await page.mouse.wheel(0, delta);
  const expected = 100 + delta * 10;
  await page.waitForFunction(
    (expected) => document.querySelector('.fixture-viewport').scrollTop === expected,
    expected,
    { timeout: 3000 },
  );
  await frames(page);
  assert.equal(
    await page.locator('.scroll-area').evaluate((node) => node.classList.contains('scroll-active')),
    true,
    'User scrolling shows the scrollbar',
  );
  const events = await page.evaluate(() => window.fixtureWheels);
  assert.equal(events.length, 10);
  assert.ok(
    events.every((event) => event.trusted && !event.canceled && event.target === target),
    `${target} receives trusted native wheel input without cancellation`,
  );
}

try {
  for (const colorScheme of ['light', 'dark']) {
    const page = await browser.newPage({
      viewport: { width: 900, height: 800 },
      colorScheme,
      hasTouch: true,
    });
    try {
      const errors = [];
      page.on('pageerror', (error) => errors.push(error.message));
      await mount(page);
      await checkGeometry(page);
      await page.evaluate(async () => {
        const { assignScroll } = await import('/src/reading.ts');
        window.fixturePlacements = [];
        assignScroll(document.querySelector('.fixture-viewport'), 50);
      });
      await page.waitForFunction(() => window.fixturePlacements.length === 1);
      assert.deepEqual(
        await page.evaluate(() => window.fixturePlacements),
        [true],
        'The later reading listener recognizes a placed scroll after the capture listener runs',
      );
      await page.evaluate(() => {
        window.fixturePlacements = undefined;
      });
      await page.evaluate(async () => {
        const { assignScroll } = await import('/src/reading.ts');
        const viewport = document.querySelector('.fixture-viewport');
        assignScroll(viewport, 100);
      });
      await frames(page);
      assert.equal(
        await page.evaluate(async () => {
          const { isPlacedScroll } = await import('/src/reading.ts');
          return isPlacedScroll(document.querySelector('.fixture-viewport'));
        }),
        false,
        'A scrollport without a reading listener releases its unclaimed placement',
      );
      assert.equal(
        await page.locator('.scroll-area').evaluate((node) => node.classList.contains('scroll-active')),
        false,
        'Programmatic follow does not show the scrollbar',
      );
      for (const target of ['content', 'track', 'thumb'])
        for (const delta of [0.3, 0.6]) await checkFractionalWheel(page, target, delta);

      const viewport = page.locator('.fixture-viewport');
      await viewport.evaluate((node) => {
        node.scrollTop = 500;
        node.scrollLeft = 150;
      });
      await frames(page);
      await checkGeometry(page);
      await page.setViewportSize({ width: 375, height: 812 });
      await frames(page);
      await checkGeometry(page);

      await viewport.evaluate((node) => {
        node.scrollTop = 100;
        node.scrollLeft = 0;
      });
      await frames(page);
      const thumb = await page.locator('.scroll-thumb').boundingBox();
      await page.mouse.move(thumb.x + thumb.width / 2, thumb.y + thumb.height / 2);
      await page.mouse.down();
      await page.mouse.move(thumb.x + thumb.width / 2, thumb.y + thumb.height / 2 + 40, { steps: 4 });
      await frames(page);
      assert.ok(
        await viewport.evaluate((node) => node.scrollTop > 150),
        'Pointer dragging moves the native viewport',
      );
      await page.mouse.up();
      assert.equal(
        await page.locator('.scroll-area').evaluate((node) => node.classList.contains('scroll-dragging')),
        false,
      );
      const track = await page.locator('.scroll-track').boundingBox();
      const beforeClick = await viewport.evaluate((node) => node.scrollTop);
      await page.mouse.click(track.x + track.width / 2, track.y + track.height - 20);
      await frames(page);
      assert.ok(
        await viewport.evaluate((node, before) => node.scrollTop > before, beforeClick),
        'Clicking the track seeks toward the pointer',
      );

      await viewport.evaluate((node) => {
        node.scrollTop = 100;
      });
      await frames(page);
      const touchThumb = await page.locator('.scroll-thumb').boundingBox();
      const session = await page.context().newCDPSession(page);
      const touchPoint = { x: touchThumb.x + touchThumb.width / 2, y: touchThumb.y + touchThumb.height / 2 };
      await session.send('Input.dispatchTouchEvent', { type: 'touchStart', touchPoints: [touchPoint] });
      await session.send('Input.dispatchTouchEvent', {
        type: 'touchMove',
        touchPoints: [{ ...touchPoint, y: touchPoint.y + 40 }],
      });
      await frames(page);
      assert.ok(
        await viewport.evaluate((node) => node.scrollTop > 150),
        'A genuine touch drag retains thumb interaction',
      );
      await session.send('Input.dispatchTouchEvent', { type: 'touchEnd', touchPoints: [] });
      await session.detach();
      assert.equal(
        await page.locator('.scroll-area').evaluate((node) => node.classList.contains('scroll-dragging')),
        false,
      );

      await page.locator('#fixture-content').evaluate((node) => {
        node.style.height = '40px';
        node.style.width = '100%';
      });
      await frames(page);
      assert.ok(
        await viewport.evaluate(
          (node) => node.scrollHeight === node.clientHeight && node.scrollWidth === node.clientWidth,
        ),
        'Short content has no overlay-induced overflow despite padding and flex gap',
      );
      assert.equal(await page.locator('.scroll-track').isHidden(), true);
      assert.deepEqual(errors, []);
    } finally {
      await page.close();
    }
  }
  console.log(
    'ScrollArea native fractional wheel, padded overlay geometry, resize, mouse/touch drag and short content pass in light/dark',
  );
} finally {
  await browser.close();
}
