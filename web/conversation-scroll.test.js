import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite-plus';

const entry = fileURLToPath(new URL('./conversation-scroll-fixture.tsx', import.meta.url));
const server = await createServer({
  root: fileURLToPath(new URL('.', import.meta.url)),
  configFile: fileURLToPath(new URL('./vite.config.ts', import.meta.url)),
  plugins: [
    {
      name: 'conversation-scroll-test',
      resolveId: (id) => (id === 'virtual:conversation-scroll-test.tsx' ? entry : undefined),
      load: (id) =>
        id === entry
          ? `
import { createSignal } from 'solid-js';
import { render } from 'solid-js/web';
import { ScrollArea } from '/src/components/scroll-area.tsx';
import { createConversationScroll } from '/src/conversation-scroll';
import { isPlacedScroll } from '/src/reading';
import '/src/styles.css';

// Control RAF timestamps without delays, while keeping native scroll events and layout.
let now = 0;
let serial = 0;
const pending = new Map();
window.requestAnimationFrame = callback => { pending.set(++serial, callback); return serial; };
window.cancelAnimationFrame = id => pending.delete(id);
performance.now = () => now;
function tick(elapsed) {
  now += elapsed;
  const callbacks = [...pending.values()];
  pending.clear();
  callbacks.forEach(callback => callback(now));
}
function Fixture() {
  let host;
  const makeReading = () => ({ scrollTop: 0, following: false, anchor: undefined, jumpTo: undefined });
  const [reading, setReading] = createSignal(makeReading());
  const scroll = createConversationScroll({
    reading,
    host: () => host,
    mountMessage: () => document.querySelector('#selection'),
    restoreAnchor: () => false,
    onScrollAway: () => {},
  });
  const placements = [];
  window.scrollFixture = {
    tick,
    schedule: scroll.schedule,
    pause: scroll.pause,
    drag: scroll.onDragChange,
    switchReading: () => setReading(makeReading()),
    following: () => reading().following,
    jump: () => { reading().following = false; reading().jumpTo = 'selection'; scroll.schedule(); },
    placements,
  };
  return <>
    <button id="bottom" onClick={scroll.toBottom}>Bottom</button>
    <ScrollArea ref={element => {
      host = element;
      const descriptor = Object.getOwnPropertyDescriptor(Element.prototype, 'scrollTop');
      Object.defineProperty(host, 'scrollTop', {
        get() { return descriptor.get.call(host); },
        set(top) {
          descriptor.set.call(host, top);
          placements.push({ top: host.scrollTop, placed: isPlacedScroll(host) });
        },
      });
    }} id="host" tabindex="0" onScroll={scroll.onScroll}
      onScrollDragChange={scroll.onDragChange} onSizeChange={scroll.schedule}
      onWheel={event => event.deltaY < 0 ? scroll.pause() : scroll.interrupt()}
      onTouchMove={scroll.pause}
      onKeyDown={event => ['ArrowUp', 'PageUp', 'Home'].includes(event.key) ? scroll.pause() : scroll.interrupt()}>
      <div id="content"><p id="selection">Selection cancels the return animation.</p></div>
    </ScrollArea>
  </>;
}
const dispose = render(() => <Fixture />, document.getElementById('fixture'));
window.scrollFixture.dispose = dispose;
`
          : undefined,
      configureServer(server) {
        server.middlewares.use('/__conversation-scroll-test', (_request, response) => {
          response.setHeader('Content-Type', 'text/html');
          response.end(
            '<!doctype html><html><head><style>#host { height: 200px; width: 400px; } #content { height: 2200px; }</style></head><body><div id="fixture"></div><script type="module" src="/@id/virtual:conversation-scroll-test.tsx"></script></body></html>',
          );
        });
      },
    },
  ],
  server: { host: '127.0.0.1', port: 0, open: false },
});

let browser;
try {
  await server.listen();
  browser = await chromium.launch({
    executablePath: process.env.ASH_WEB_BROWSER_PATH,
    args: ['--no-sandbox'],
  });
  const page = await browser.newPage();
  const errors = [];
  page.on('pageerror', (error) => errors.push(error.message));
  const url = `${server.resolvedUrls.local[0]}__conversation-scroll-test`;
  const tick = (elapsed = 16) => page.evaluate((elapsed) => window.scrollFixture.tick(elapsed), elapsed);
  const position = () =>
    page.locator('#host').evaluate((host) => ({
      top: host.scrollTop,
      end: host.scrollHeight - host.clientHeight,
    }));
  const reset = async () => {
    await page.goto(url);
    await page.waitForFunction(() => window.scrollFixture);
    await tick();
  };
  await reset();
  const duration = await page.locator('#host').evaluate((host) => {
    const value = getComputedStyle(host).getPropertyValue('--motion-normal').trim();
    return parseFloat(value) * (value.endsWith('ms') ? 1 : 1000);
  });
  await page.locator('#bottom').click();
  assert.equal((await position()).top, 0, 'An explicit return starts without jumping');
  await tick(duration / 4);
  const middle = await position();
  assert.ok(middle.top > 0 && middle.top < middle.end, 'A frame shows an intermediate reading position');
  await page.evaluate(() => {
    document.querySelector('#content').style.height = '2600px';
    window.scrollFixture.schedule();
  });
  await tick(duration / 4);
  const growing = await position();
  assert.ok(
    growing.top > middle.top && growing.top < growing.end,
    'Size notifications do not finish the animation',
  );
  await tick(duration / 2);
  const finished = await position();
  assert.ok(Math.abs(finished.end - finished.top) <= 1, 'The animation ends at the latest tail');
  assert.equal(await page.evaluate(() => window.scrollFixture.following()), true);
  await page.locator('#host').evaluate((host) => {
    host.dispatchEvent(new WheelEvent('wheel', { bubbles: true, deltaY: 1 }));
    host.dispatchEvent(new KeyboardEvent('keydown', { bubbles: true, key: 'PageDown' }));
  });
  assert.equal(
    await page.evaluate(() => window.scrollFixture.following()),
    true,
    'Downward gestures at the tail do not pause following when no animation is active',
  );
  assert.ok(
    await page.evaluate(() => window.scrollFixture.placements.every((placement) => placement.placed)),
    'Every animated frame is marked as a programmatic placement',
  );
  assert.equal(
    await page.locator('#host').evaluate((host) => host.parentElement.classList.contains('scroll-active')),
    false,
    'Programmatic animation does not activate the reader scrollbar',
  );
  await page.evaluate(() => {
    document.querySelector('#content').style.height = '2800px';
    window.scrollFixture.schedule();
  });
  await tick();
  const followed = await position();
  assert.ok(Math.abs(followed.end - followed.top) <= 1, 'Passive tail following remains immediate');

  for (const cancel of [
    'pause',
    'drag',
    'selection',
    'wheel',
    'touch',
    'keyboard',
    'switch',
    'jump',
    'dispose',
  ]) {
    await reset();
    await page.locator('#bottom').click();
    await tick(duration / 4);
    await page.evaluate((cancel) => {
      const fixture = window.scrollFixture;
      const host = document.querySelector('#host');
      if (cancel === 'pause') fixture.pause();
      if (cancel === 'drag') fixture.drag(true);
      if (cancel === 'selection') getSelection().selectAllChildren(document.querySelector('#selection'));
      if (cancel === 'wheel') host.dispatchEvent(new WheelEvent('wheel', { bubbles: true, deltaY: 1 }));
      if (cancel === 'touch') host.dispatchEvent(new Event('touchmove', { bubbles: true }));
      if (cancel === 'keyboard')
        host.dispatchEvent(new KeyboardEvent('keydown', { bubbles: true, key: 'PageDown' }));
      if (cancel === 'switch') fixture.switchReading();
      if (cancel === 'jump') fixture.jump();
      if (cancel === 'dispose') fixture.dispose();
    }, cancel);
    // A new session restores immediately; cleanup removes the viewport entirely.
    await tick();
    const writes = await page.evaluate(() => window.scrollFixture.placements.length);
    const paused = cancel === 'dispose' ? null : await position();
    await tick(duration * 2);
    assert.equal(
      await page.evaluate(() => window.scrollFixture.placements.length),
      writes,
      `${cancel} cancels subsequent animation frames`,
    );
    if (cancel === 'switch') assert.equal(paused.top, 0, 'Session restoration is immediate, not animated');
    if (cancel === 'jump')
      assert.equal(paused.top, 0, 'Message navigation supersedes the animation immediately');
    if (!['switch', 'dispose'].includes(cancel)) {
      assert.ok(paused.top < paused.end, `${cancel} leaves the reader away from the tail`);
      assert.equal(await page.evaluate(() => window.scrollFixture.following()), false);
    }
  }
  await reset();
  await page.locator('#host').evaluate((host) => {
    host.style.setProperty('--motion-normal', '0.4s');
    host.style.setProperty('--motion-ease-enter', 'linear');
  });
  await page.locator('#bottom').click();
  await tick(100);
  const linear = await position();
  assert.ok(
    Math.abs(linear.top - linear.end / 4) <= 1,
    'Duration in seconds and easing use shared CSS tokens',
  );
  await page.locator('#bottom').click();
  assert.equal((await position()).top, linear.top, 'A repeated click restarts from the current position');
  await tick(400);
  assert.equal((await position()).top, (await position()).end);
  await reset();
  await page.emulateMedia({ reducedMotion: 'reduce' });
  await page.locator('#bottom').click();
  const reduced = await position();
  assert.ok(Math.abs(reduced.end - reduced.top) <= 1, 'Reduced motion returns immediately without RAF');
  assert.deepEqual(errors, []);
  console.log(
    'Explicit return animation, placement markers, live growth, cancellation and reduced motion pass.',
  );
} finally {
  await browser?.close();
  await server.close();
}
