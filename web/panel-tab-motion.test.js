import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite-plus';

// Real resource tabs and viewers, isolated from the backend and user configuration.
const entry = fileURLToPath(new URL('./panel-tab-motion-fixture.tsx', import.meta.url));
const server = await createServer({
  root: fileURLToPath(new URL('.', import.meta.url)),
  configFile: fileURLToPath(new URL('./vite.config.ts', import.meta.url)),
  plugins: [
    {
      name: 'panel-tab-motion-test',
      resolveId: (id) => (id === 'virtual:panel-tab-motion-test.tsx' ? entry : undefined),
      load: (id) =>
        id === entry
          ? `
import { createSignal, Show } from 'solid-js';
import { render } from 'solid-js/web';
import { Tabs } from '@kobalte/core/tabs';
import { createWorkspace } from '/src/panels.ts';
import { WorkspaceTabs, WorkspaceContents } from '/src/components/workspace-panel.tsx';
import { PanelTab } from '/src/components/panel-tab.tsx';
import '/src/theme';
import '/src/styles.css';
import '/src/workspace.css';
window.tabAnimations = [];
const animate = Element.prototype.animate;
Element.prototype.animate = function (...args) {
  const animation = animate.apply(this, args);
  if (this.classList.contains('workspace-tab-item')) window.tabAnimations.push(animation);
  return animation;
};
function makeWorkspace() {
  const workspace = createWorkspace(() => null, '/fixture');
  for (let i = 0; i < 5; i++) {
    const id = workspace.open({ kind: 'web', url: location.origin + '/__tab-viewer/' + i });
    workspace.find(id).opened[1](true);
  }
  return workspace;
}
function Fixture() {
  const [workspace, setWorkspace] = createSignal(makeWorkspace());
  window.tabsFixture = {
    workspace,
    replace: () => setWorkspace(makeWorkspace()),
    dispose: () => setWorkspace(undefined),
  };
  return <Show when={workspace()} keyed>{current =>
    <Tabs id="tabs-host" class="workspace-tabs" value={current.active()} onChange={current.select}>
      <div class="workspace-panel-heading">
        <Tabs.List class="workspace-tab-list" aria-label="Resource tabs">
          <PanelTab value="conversation" title="对话" selected={current.active() === 'conversation'} />
          <WorkspaceTabs workspace={current} />
        </Tabs.List>
      </div>
      <WorkspaceContents workspace={current} renderInfo={() => <div>Workspace info</div>} />
    </Tabs>
  }</Show>;
}
render(() => <Fixture />, document.getElementById('fixture'));
`
          : undefined,
      configureServer(server) {
        server.middlewares.use('/__tab-viewer', (_request, response) => {
          response.setHeader('Content-Type', 'text/html');
          response.end('<!doctype html><input aria-label="Viewer draft" value="retained viewer">');
        });
        server.middlewares.use('/__panel-tab-motion-test', (_request, response) => {
          response.setHeader('Content-Type', 'text/html');
          response.end(
            '<!doctype html><html><head><style>#fixture{width:100%;height:600px}body{margin:0}#tabs-host{width:100%;max-width:900px}</style></head><body><div id="fixture"></div><script type="module" src="/@id/virtual:panel-tab-motion-test.tsx"></script></body></html>',
          );
        });
      },
    },
  ],
  server: { host: '127.0.0.1', port: 0, open: false },
});

async function checkTabs(page, reduced) {
  await page.waitForFunction(() => document.querySelectorAll('.web-preview').length === 5);
  await page.evaluate(() => new Promise(requestAnimationFrame));
  assert.equal(
    await page.evaluate(() => window.tabAnimations.length),
    0,
    'Initial tabs establish a baseline',
  );
  const viewer = await page.locator('.web-preview').last().elementHandle();
  await viewer.evaluate((node) => {
    window.savedViewer = node;
    window.viewerRemoved = false;
    window.viewerObserver = new MutationObserver((records) => {
      for (const record of records)
        for (const removed of record.removedNodes) {
          if (removed === node || removed.contains?.(node)) window.viewerRemoved = true;
        }
    });
    window.viewerObserver.observe(document.getElementById('fixture'), { childList: true, subtree: true });
  });

  const selection = await page.evaluate(() => {
    const workspace = window.tabsFixture.workspace();
    const resources = workspace.panels().filter((panel) => !panel.fixed);
    const find = (id) =>
      [...document.querySelectorAll('.workspace-tab-item')].find((node) => node.dataset.tabValue === id);
    const target = find(resources[3].id);
    void getComputedStyle(target).backgroundColor;
    workspace.select(resources[3].id);
    const style = getComputedStyle(target);
    const animations = target.getAnimations();
    animations.forEach((animation) => {
      animation.pause();
      animation.currentTime = 0;
    });
    return {
      properties: style.transitionProperty,
      duration: style.transitionDuration,
      count: animations.length,
    };
  });
  if (reduced) assert.equal(selection.count, 0, 'Reduced motion disables selected-color transitions');
  else {
    assert.match(selection.properties, /background-color/);
    assert.match(selection.properties, /color/);
    assert.ok(selection.count > 0, 'Selection crossfades rather than snapping');
    assert.match(selection.duration, /0.12s/);
  }
  await page.evaluate(() => {
    document
      .querySelectorAll('.workspace-tab-item')
      .forEach((node) => node.getAnimations().forEach((animation) => animation.finish()));
    const workspace = window.tabsFixture.workspace();
    workspace.select(workspace.panels().at(-1).id);
  });
  await page.evaluate(() => new Promise(requestAnimationFrame));
  const lastTab = page.locator('.workspace-tab').last();
  await lastTab.focus();
  await page.keyboard.press('ArrowLeft');
  assert.equal(await page.evaluate(() => document.activeElement?.getAttribute('role')), 'tab');
  assert.equal(
    await page.locator('.workspace-tab[data-selected]').count(),
    1,
    'Kobalte keyboard selection is preserved',
  );
  await page.keyboard.press('ArrowRight');
  assert.equal(await lastTab.evaluate((node) => document.activeElement === node), true);

  const close = await page.evaluate(async () => {
    const workspace = window.tabsFixture.workspace();
    const resources = workspace.panels().filter((panel) => !panel.fixed);
    const remove = resources[1].id;
    const survivor = [...document.querySelectorAll('.workspace-tab-item')].find(
      (node) => node.dataset.tabValue === resources[2].id,
    );
    const before = survivor.getBoundingClientRect().left + survivor.parentElement.scrollLeft;
    const start = window.tabAnimations.length;
    const closingTab = [...document.querySelectorAll('.workspace-tab-item')].find(
      (node) => node.dataset.tabValue === remove,
    );
    closingTab.querySelector('.tab-close').click();
    const removedImmediately = ![...document.querySelectorAll('.workspace-tab-item')].some(
      (node) => node.dataset.tabValue === remove,
    );
    await Promise.resolve();
    const animations = window.tabAnimations.slice(start);
    animations.forEach((animation) => {
      animation.pause();
      animation.currentTime = 0;
    });
    const style = getComputedStyle(survivor);
    const x = new DOMMatrix(style.transform).m41;
    return {
      removedImmediately,
      count: animations.length,
      x,
      visual: survivor.getBoundingClientRect().left + survivor.parentElement.scrollLeft,
      before,
      durations: animations.map((animation) => animation.effect.getTiming().duration),
      focus:
        document.activeElement === document.querySelector('.workspace-tab-item:last-child .workspace-tab'),
    };
  });
  assert.ok(
    close.removedImmediately,
    'Closing is synchronous, without ghost tabs or delayed content removal',
  );
  assert.ok(close.focus, 'Closing a background tab preserves the focused retained trigger');
  if (reduced) {
    assert.equal(close.count, 0);
    assert.equal(close.x, 0);
  } else {
    assert.ok(close.count > 0, `Retained tabs fill the gap with FLIP: ${JSON.stringify(close)}`);
    assert.ok(close.x > 1);
    assert.ok(
      Math.abs(close.before - close.visual) < 2,
      'The first FLIP frame preserves content coordinates despite scroll reveal',
    );
    assert.ok(close.durations.every((duration) => duration === 180));
  }
  assert.equal(
    await page.evaluate(() =>
      window.tabAnimations.some((animation) => animation.effect.target.dataset.tabValue === 'conversation'),
    ),
    false,
    'The board conversation sibling is outside workspace tab motion',
  );
  assert.ok(await viewer.evaluate((node) => node.isConnected && node === window.savedViewer));
  assert.equal(
    await page.evaluate(() => window.viewerRemoved),
    false,
    'Viewer never unmounts during tab updates',
  );

  const activeClose = await page.evaluate(async () => {
    document
      .querySelectorAll('.workspace-tab-item')
      .forEach((node) => node.getAnimations().forEach((animation) => animation.finish()));
    const workspace = window.tabsFixture.workspace();
    const resources = workspace.panels().filter((panel) => !panel.fixed);
    workspace.select(resources[1].id);
    const root = [...document.querySelectorAll('.workspace-tab-item')].find(
      (node) => node.dataset.tabValue === resources[1].id,
    );
    root.dispatchEvent(new MouseEvent('auxclick', { button: 1, bubbles: true }));
    await Promise.resolve();
    document
      .querySelectorAll('.workspace-tab-item')
      .forEach((node) => node.getAnimations().forEach((animation) => animation.finish()));
    return { active: workspace.active(), expected: resources[0].id, removed: !root.isConnected };
  });
  assert.equal(
    activeClose.active,
    activeClose.expected,
    'Closing the active tab selects its previous neighbor immediately',
  );
  assert.ok(activeClose.removed, 'Middle-click keeps the original immediate-close behavior');
  await page.evaluate(() => new Promise(requestAnimationFrame));
  assert.ok(
    await page.locator('.workspace-tab-item[data-selected]').evaluate((node) => {
      const tab = node.getBoundingClientRect(),
        list = node.parentElement.getBoundingClientRect();
      return tab.left >= list.left - 1 && tab.right <= list.right + 1;
    }),
    'Automatic reveal still places the selected tab inside its viewport',
  );

  if (!reduced) {
    const rapid = await page.evaluate(async () => {
      const workspace = window.tabsFixture.workspace();
      workspace.close(workspace.panels().find((panel) => !panel.fixed).id);
      await Promise.resolve();
      const old = window.tabAnimations.filter(
        (animation) => !['idle', 'finished'].includes(animation.playState),
      );
      old.forEach((animation) => {
        animation.pause();
        animation.currentTime = 90;
      });
      const start = window.tabAnimations.length;
      workspace.close(workspace.panels().find((panel) => !panel.fixed).id);
      await Promise.resolve();
      const next = window.tabAnimations.slice(start);
      next.forEach((animation) => animation.pause());
      return { oldCanceled: old.every((animation) => animation.playState === 'idle'), next: next.length };
    });
    assert.ok(rapid.oldCanceled, 'Rapid changes cancel stale effects');
    assert.ok(rapid.next > 0);
    await page.locator('#tabs-host').evaluate((node) => {
      node.style.width = '50%';
    });
    await page.waitForFunction(() =>
      window.tabAnimations.every((animation) => ['idle', 'finished'].includes(animation.playState)),
    );
    await page.evaluate(async () => {
      const workspace = window.tabsFixture.workspace();
      const id = workspace.open({ kind: 'web', url: location.origin + '/__tab-viewer/window-resize' });
      workspace.find(id).opened[1](true);
      await Promise.resolve();
      window.tabAnimations
        .filter((animation) => !['idle', 'finished'].includes(animation.playState))
        .forEach((animation) => animation.pause());
    });
    await page.setViewportSize({ width: page.viewportSize().width + 1, height: 960 });
    await page.waitForFunction(() =>
      window.tabAnimations.every((animation) => ['idle', 'finished'].includes(animation.playState)),
    );
    assert.equal(
      await page.evaluate(
        () =>
          window.tabAnimations.filter((animation) => !['idle', 'finished'].includes(animation.playState))
            .length,
      ),
      0,
    );
  }

  const countBeforeWorkspaceSwitch = await page.evaluate(() => window.tabAnimations.length);
  await page.evaluate(() => window.tabsFixture.replace());
  await page.waitForFunction(() => document.querySelectorAll('.web-preview').length === 5);
  assert.equal(
    await page.evaluate(() => window.tabAnimations.length),
    countBeforeWorkspaceSwitch,
    'A new workspace establishes a baseline without entrances',
  );
  if (!reduced) {
    await page.evaluate(async () => {
      const workspace = window.tabsFixture.workspace();
      workspace.close(workspace.panels().filter((panel) => !panel.fixed)[1].id);
      await Promise.resolve();
      window.tabAnimations
        .filter((animation) => !['idle', 'finished'].includes(animation.playState))
        .forEach((animation) => animation.pause());
    });
    await page.emulateMedia({ reducedMotion: 'reduce' });
    await page.waitForFunction(() =>
      window.tabAnimations.every((animation) => ['idle', 'finished'].includes(animation.playState)),
    );
  }
  const replacement = await page.evaluate(() => {
    const workspace = window.tabsFixture.workspace();
    const animationCount = window.tabAnimations.length;
    workspace.close(workspace.panels().filter((panel) => !panel.fixed)[1].id);
    window.tabsFixture.dispose();
    return animationCount;
  });
  await page.evaluate(() => new Promise(requestAnimationFrame));
  assert.equal(await page.locator('.workspace-tab-item').count(), 0);
  assert.equal(
    await page.evaluate(() => window.tabAnimations.length),
    replacement,
    'Cleanup cancels queued animation creation',
  );
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
}

let browser;
try {
  await server.listen();
  browser = await chromium.launch({
    executablePath: process.env.ASH_WEB_BROWSER_PATH,
    args: ['--no-sandbox'],
  });
  for (const colorScheme of ['light', 'dark'])
    for (const width of [1440, 375])
      for (const reduced of [false, true]) {
        const page = await browser.newPage({
          viewport: { width, height: 960 },
          colorScheme,
          reducedMotion: reduced ? 'reduce' : 'no-preference',
        });
        const errors = [];
        page.on('pageerror', (error) => errors.push(error.message));
        try {
          await page.goto(`${server.resolvedUrls.local[0]}__panel-tab-motion-test`);
          await page.evaluate((theme) => {
            document.documentElement.dataset.theme = theme;
            window.dispatchEvent(new Event('ash-theme-change'));
          }, colorScheme);
          await checkTabs(page, reduced);
          assert.deepEqual(errors, []);
        } finally {
          await page.close();
        }
      }
  console.log(
    'Panel tab motion passes: selected crossfade, immediate close and retained-neighbor FLIP, viewer identity, keyboard/focus, reveal coordinates, rapid changes, resize, workspace cleanup, reduced motion, light/dark and desktop/phone widths.',
  );
} finally {
  await browser?.close();
  await server.close();
}
