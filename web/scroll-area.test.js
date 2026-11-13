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
    document.addEventListener(
      'wheel',
      (event) => {
        window.fixtureWheels.push({
          event,
          target: event.target.closest('.scroll-thumb')
            ? 'thumb'
            : event.target.closest('.scroll-track')
              ? 'track'
              : 'content',
        });
      },
      { capture: true, passive: true },
    );
  });
  await frames(page);
}

async function checkMotion(page) {
  await page.emulateMedia({ reducedMotion: 'no-preference' });
  const track = page.locator('.scroll-track');
  assert.equal(
    await track.evaluate((node) => getComputedStyle(node).transitionProperty),
    'opacity',
    'Scrollbar motion only fades visibility, never its position or size',
  );
  await page.evaluate(() => document.documentElement.style.setProperty('--motion-fast', '73ms'));
  assert.equal(
    await track.evaluate((node) => getComputedStyle(node).transitionDuration),
    '0.073s',
    'Scrollbar visibility consumes the shared motion timing',
  );
  await page.evaluate(() => document.documentElement.style.removeProperty('--motion-fast'));
  assert.deepEqual(
    await page.locator('.scroll-thumb').evaluate((node) => {
      const style = getComputedStyle(node);
      return {
        transition: style.transitionDuration,
        scroll: getComputedStyle(node.closest('.scroll-viewport')).scrollBehavior,
      };
    }),
    { transition: '0s', scroll: 'auto' },
    'Thumb position and native scrolling remain immediate',
  );
  await page.emulateMedia({ reducedMotion: 'reduce' });
  assert.equal(
    await track.evaluate((node) => getComputedStyle(node).transitionDuration),
    '0s',
    'Reduced motion disables the visibility transition',
  );
  await page.emulateMedia({ reducedMotion: 'no-preference' });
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
  const events = await page.evaluate(() =>
    window.fixtureWheels.map(({ event, target }) => ({
      trusted: event.isTrusted,
      canceled: event.defaultPrevented,
      target,
    })),
  );
  assert.equal(events.length, 10);
  assert.ok(
    events.every((event) => event.trusted && !event.canceled && event.target === target),
    `${target} receives trusted native wheel input without cancellation`,
  );
}

async function mountNested(page) {
  await page.goto(`${process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5173'}/scroll-area-fixture`);
  await page.evaluate(async () => {
    const { render } = await import('/node_modules/.vite/deps/solid-js_web.js');
    const { ScrollArea } = await import('/src/components/scroll-area.tsx');
    await import('/src/styles.css');
    const style = document.createElement('style');
    // No fixture overflow rule: every viewport must use ScrollArea's native default.
    style.textContent = `
      #app { width: min(500px, calc(100vw - 40px)); height: 360px; margin: 20px; }
      #app > .scroll-area { height: 100%; }
      #nested-inner { height: 120px; }
      #nested-short { height: 40px; }
    `;
    document.head.append(style);
    const content = (height) => {
      const node = document.createElement('div');
      node.style.height = `${height}px`;
      node.textContent = 'Nested native scroll content';
      return node;
    };
    window.nestedWheelState = { parent: 0, events: [] };
    document.addEventListener('wheel', (event) => window.nestedWheelState.events.push(event), {
      capture: true,
      passive: true,
    });
    render(
      () =>
        ScrollArea({
          id: 'nested-outer',
          onWheel: () => window.nestedWheelState.parent++,
          get children() {
            return [
              content(200),
              ScrollArea({ id: 'nested-inner', children: content(600) }),
              content(120),
              ScrollArea({ id: 'nested-short', children: content(20) }),
              content(500),
            ];
          },
        }),
      document.getElementById('app'),
    );
  });
  await frames(page);
}

async function checkNestedWheel(page, { target, direction, edge, outerMoves }) {
  await page.evaluate(
    async ({ target, edge }) => {
      const { assignScroll } = await import('/src/reading.ts');
      const outer = document.getElementById('nested-outer');
      const inner = document.getElementById(target);
      assignScroll(outer, target === 'nested-short' ? 360 : 100);
      assignScroll(inner, edge === 'top' ? 0 : edge === 'bottom' ? inner.scrollHeight : 200);
      window.nestedWheelState = { parent: 0, events: [] };
    },
    { target, edge },
  );
  await frames(page);
  const before = await page.evaluate((target) => {
    const inner = document.getElementById(target);
    return { outer: document.getElementById('nested-outer').scrollTop, inner: inner.scrollTop };
  }, target);
  const viewport = page.locator(`#${target}`);
  const box = await viewport.boundingBox();
  // Each wheel call starts a new native gesture at the already-established boundary;
  // mid-gesture latching and leftover deltas are intentionally browser-owned.
  await page.mouse.move(box.x + 40, box.y + box.height / 2);
  await page.mouse.wheel(0, direction * 60);
  await page.waitForFunction(
    ({ target, before, direction, outerMoves }) => {
      const node = document.getElementById(outerMoves ? 'nested-outer' : target);
      return (node.scrollTop - (outerMoves ? before.outer : before.inner)) * direction > 20;
    },
    { target, before, direction, outerMoves },
    { timeout: 3000 },
  );
  await frames(page);
  const after = await page.evaluate(
    (target) => ({
      outer: document.getElementById('nested-outer').scrollTop,
      inner: document.getElementById(target).scrollTop,
      parentWheels: window.nestedWheelState.parent,
      parentActive: document.getElementById('nested-outer').parentElement.classList.contains('scroll-active'),
      innerActive: document.getElementById(target).parentElement.classList.contains('scroll-active'),
      events: window.nestedWheelState.events.map((event) => ({
        trusted: event.isTrusted,
        canceled: event.defaultPrevented,
      })),
    }),
    target,
  );
  const label = `${target}, ${edge ?? 'middle'}, ${direction < 0 ? 'up' : 'down'}`;
  assert.equal(
    outerMoves ? after.inner : after.outer,
    outerMoves ? before.inner : before.outer,
    `${label}: only the scrollport with room moves`,
  );
  assert.equal(
    after.parentWheels,
    outerMoves ? 1 : 0,
    `${label}: parent reading intent receives wheel only at the inner boundary`,
  );
  assert.equal(after.parentActive, outerMoves, `${label}: only outer scrolling wakes the parent thumb`);
  if (!outerMoves) assert.equal(after.innerActive, true, `${label}: inner scrolling wakes its own thumb`);
  assert.deepEqual(
    after.events,
    [{ trusted: true, canceled: false }],
    `${label}: native wheel input is never canceled`,
  );
}

async function checkNested(page) {
  await mountNested(page);
  assert.deepEqual(
    await page.evaluate(() =>
      ['nested-outer', 'nested-inner', 'nested-short'].map((id) => {
        const node = document.getElementById(id);
        return [getComputedStyle(node).overflowY, node.scrollHeight > node.clientHeight];
      }),
    ),
    [
      ['auto', true],
      ['auto', true],
      ['auto', false],
    ],
    'Real nested ScrollAreas share native overflow defaults, including short content',
  );
  for (const direction of [-1, 1]) {
    await checkNestedWheel(page, { target: 'nested-inner', direction, outerMoves: false });
    await checkNestedWheel(page, {
      target: 'nested-inner',
      direction,
      edge: direction < 0 ? 'top' : 'bottom',
      outerMoves: true,
    });
    await checkNestedWheel(page, { target: 'nested-short', direction, outerMoves: true });
  }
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
      await checkMotion(page);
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
      for (const width of [900, 375]) {
        await page.setViewportSize({ width, height: 812 });
        await checkNested(page);
      }
      assert.deepEqual(errors, []);
    } finally {
      await page.close();
    }
  }
  console.log(
    'ScrollArea native fractional wheel, geometry, drag, short content and nested boundary chaining pass in light/dark',
  );
} finally {
  await browser.close();
}
