import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite-plus';

// Exercise real Drawer/Kobalte lifecycles without a backend or configuration writes.
const entry = fileURLToPath(new URL('./drawer-motion-fixture.tsx', import.meta.url));
const server = await createServer({
  root: fileURLToPath(new URL('.', import.meta.url)),
  configFile: fileURLToPath(new URL('./vite.config.ts', import.meta.url)),
  plugins: [
    {
      name: 'drawer-motion-test',
      resolveId: (id) => (id === 'virtual:drawer-motion-test.tsx' ? entry : undefined),
      load: (id) =>
        id === entry
          ? `
import { createSignal } from 'solid-js';
import { render } from 'solid-js/web';
import { Button } from '@kobalte/core/button';
import { Drawer } from '/src/components/drawer.tsx';
import { openDrawer, closeDrawer } from '/src/overlays.ts';
import '/src/theme';
import '/src/styles.css';
function Fixture() {
  const [label, setLabel] = createSignal('original');
  window.drawerFixture = { update: () => setLabel('updated') };
  return <>
    <Button id="toggle-projects" onClick={() => openDrawer('projects')}>Projects</Button>
    <Button id="toggle-agents" onClick={() => openDrawer('agents')}>Agents</Button>
    <input id="background" aria-label="Background" />
    <Drawer name="projects" class="fixture-rail" label="Projects drawer">
      <Button id="close-projects" data-close-drawer onClick={() => closeDrawer()}>Close projects</Button>
      <input id="draft-projects" aria-label="Project draft" />
      <span>{label()}</span>
    </Drawer>
    <Drawer name="agents" class="fixture-rail" label="Agents drawer">
      <Button id="close-agents" data-close-drawer onClick={() => closeDrawer()}>Close agents</Button>
      <input id="draft-agents" aria-label="Agent draft" />
      <span>{label()}</span>
    </Drawer>
  </>;
}
render(() => <Fixture />, document.getElementById('fixture'));
`
          : undefined,
      configureServer(server) {
        server.middlewares.use('/__drawer-motion-test', (_request, response) => {
          response.setHeader('Content-Type', 'text/html');
          response.end(
            '<!doctype html><html><head><style>.fixture-rail { background:var(--canvas);color:var(--text); } .fixture-rail:not(.drawer-panel) { display:none; }</style></head><body><div id="fixture"></div><script type="module" src="/@id/virtual:drawer-motion-test.tsx"></script></body></html>',
          );
        });
      },
    },
  ],
  server: { host: '127.0.0.1', port: 0, open: false },
});

async function checkDrawer(page, name, reducedMotion, width) {
  const panel = page.locator(`.drawer-${name}`);
  const draft = await page.locator(`#draft-${name}`).elementHandle();
  await draft.evaluate((node) => {
    node.value = 'preserved draft';
  });
  await page.locator(`#toggle-${name}`).focus();
  // Pause on the same task as opening so even fast CI captures the actual entry.
  const entry = await page.evaluate((name) => {
    document.getElementById(`toggle-${name}`).click();
    const panel = document.querySelector(`.drawer-${name}`);
    const backdrop = document.getElementById('drawer-backdrop');
    for (const node of [panel, backdrop]) {
      for (const animation of node.getAnimations()) {
        animation.pause();
        animation.currentTime = 0;
      }
    }
    const style = getComputedStyle(panel);
    return {
      names: style.animationName,
      duration: style.animationDuration,
      easing: style.animationTimingFunction,
      backdrop: getComputedStyle(backdrop).animationName,
      x: new DOMMatrix(style.transform).m41,
      opacity: Number(style.opacity),
      width: panel.getBoundingClientRect().width,
      normal: style.getPropertyValue('--motion-normal').trim(),
      ease: style.getPropertyValue('--motion-ease-enter').trim(),
    };
  }, name);
  await panel.waitFor({ state: 'visible' });
  assert.equal(await panel.getAttribute('aria-modal'), 'true');
  assert.equal(
    await panel.getAttribute('aria-label'),
    `${name === 'projects' ? 'Projects' : 'Agents'} drawer`,
  );
  assert.equal(entry.backdrop, reducedMotion ? 'none' : 'ash-fade-in');
  assert.equal(entry.width, width <= 700 ? width : 500);
  if (reducedMotion) {
    assert.equal(entry.names, 'none');
    assert.equal(entry.x, 0);
    assert.equal(entry.opacity, 1);
  } else {
    assert.match(entry.names, /^ash-fade-in, .*drawer-enter/);
    assert.equal(entry.normal, '180ms');
    assert.equal(entry.duration, '0.18s, 0.18s');
    assert.equal(entry.easing, `${entry.ease}, ${entry.ease}`);
    assert.equal(entry.x, name === 'projects' ? -12 : 12, 'Entry comes from the corresponding edge');
    assert.equal(entry.opacity, 0);
    const middle = await panel.evaluate((node) => {
      node.getAnimations().forEach((animation) => {
        animation.currentTime = 90;
      });
      const style = getComputedStyle(node);
      return { x: new DOMMatrix(style.transform).m41, opacity: Number(style.opacity) };
    });
    assert.ok(Math.abs(middle.x) > 0 && Math.abs(middle.x) < 12);
    assert.ok(middle.opacity > 0 && middle.opacity < 1);
  }
  assert.ok(await draft.evaluate((node) => node.isConnected && node.value === 'preserved draft'));
  await page.waitForFunction((name) => document.activeElement?.id === `close-${name}`, name);
  await page.keyboard.press('Tab');
  assert.equal(await page.evaluate(() => document.activeElement?.id), `draft-${name}`);
  await page.keyboard.press('Tab');
  assert.equal(
    await page.evaluate(() => document.activeElement?.id),
    `close-${name}`,
    'Focus stays in drawer',
  );
  assert.equal(
    await page.locator('#background').evaluate((node) => {
      node.focus();
      return document.activeElement === node;
    }),
    false,
    'Background cannot take focus while modal',
  );

  const panelNode = await panel.elementHandle();
  await page.evaluate(() => window.drawerFixture.update());
  assert.ok(
    await panelNode.evaluate((node) => node.isConnected && node === document.querySelector('.drawer-panel')),
  );
  if (!reducedMotion) {
    assert.ok(
      await panel.evaluate((node) => node.getAnimations().every((animation) => animation.currentTime === 90)),
      'Unrelated updates do not replay entry',
    );
  }
  // Close while entry is paused: unmount and focus-lock release must not wait for animationend.
  assert.ok(
    await page.evaluate((name) => {
      document.getElementById(`close-${name}`).click();
      return !document.querySelector('.drawer-panel') && !document.getElementById('drawer-backdrop');
    }, name),
    'Close removes panel and backdrop synchronously',
  );
  await page.waitForFunction((name) => document.activeElement?.id === `toggle-${name}`, name);
  assert.ok(await draft.evaluate((node) => node.isConnected && node.value === 'preserved draft'));
  assert.ok(
    await page.locator('#background').evaluate((node) => {
      node.focus();
      return document.activeElement === node;
    }),
    'Closing releases the focus lock',
  );

  // A second opening still has the same child node and ends at the unchanged layout position.
  await page.locator(`#toggle-${name}`).click();
  await panel.waitFor({ state: 'visible' });
  await panel.evaluate((node) => node.getAnimations().forEach((animation) => animation.finish()));
  const bounds = await panel.boundingBox();
  assert.deepEqual(bounds, { x: width <= 700 ? 0 : width - 500, y: 0, width: entry.width, height: 812 });
  assert.ok(
    await draft.evaluate(
      (node) => node.isConnected && node === document.querySelector('.drawer-panel input'),
    ),
  );
  await page.keyboard.press('Escape');
  await panel.waitFor({ state: 'detached' });
  await page.waitForFunction((name) => document.activeElement?.id === `toggle-${name}`, name);
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
}

let browser;
try {
  await server.listen();
  browser = await chromium.launch({
    executablePath: process.env.ASH_WEB_BROWSER_PATH,
    args: ['--no-sandbox'],
  });
  for (const theme of ['light', 'dark']) {
    for (const reducedMotion of [false, true]) {
      for (const width of [375, 812]) {
        const page = await browser.newPage({
          viewport: { width, height: 812 },
          colorScheme: theme,
          reducedMotion: reducedMotion ? 'reduce' : 'no-preference',
        });
        const errors = [];
        page.on('pageerror', (error) => errors.push(error.message));
        try {
          await page.goto(`${server.resolvedUrls.local[0]}__drawer-motion-test`);
          await page.waitForFunction(() => !!window.drawerFixture);
          await page.evaluate((theme) => {
            document.documentElement.dataset.theme = theme;
          }, theme);
          for (const name of width <= 700 ? ['projects', 'agents'] : ['agents']) {
            await checkDrawer(page, name, reducedMotion, width);
          }
          assert.deepEqual(errors, []);
        } finally {
          await page.close();
        }
      }
    }
  }
  console.log(
    'Drawer motion passes: left/right 12px entry + shared fade, backdrop, immediate close, focus lock/restore, child identity/drafts, both themes, phone/tablet and reduced motion.',
  );
} finally {
  await browser?.close();
  await server.close();
}
