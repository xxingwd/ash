import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { botRestView, makeSession, mockRpc, waitForApp } from './test-helpers.js';

// Layout-only fixture: every API request is intercepted, and configuration writes are forbidden.
const base = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5301';
const screenshots = new URL('../tmp/ui-review/', import.meta.url);
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const botSession = makeSession('style-bot', 'render-project', {
  title: 'Style fixture Bot',
  bot_enabled: true,
  workspace_id: 'render-project',
  revision: '1',
  model: 'fixture/coding',
  profile: 'bot',
});
const bot = {
  session: { ...botSession, revision: 1 },
  configuration: {
    name: 'Style fixture Bot',
    model: 'fixture/coding',
    profile: {
      description: 'Style fixture profile',
      instructions: '',
      tools: [],
      skills: ['review'],
      mcp_servers: [],
    },
    allowed_projects: [],
    enabled: true,
  },
  workspace: {
    id: 'render-project',
    name: 'Render fixture',
    directory: '/fixture/render',
    archived: false,
  },
};
const ordinary = makeSession('style-session', bot.workspace.id);
const errors = [];
const requests = [];

async function geometry(locator) {
  return locator.evaluate((node) => {
    const style = getComputedStyle(node);
    return {
      height: node.getBoundingClientRect().height,
      padding: style.padding,
      radius: style.borderRadius,
      fontSize: parseFloat(style.fontSize),
    };
  });
}

async function assertPlainField(input, button, touch, label) {
  const field = await geometry(input);
  const action = await geometry(button);
  if (touch) {
    assert.ok(field.height >= 44, `${label}: touch inputs retain a 44px target`);
    assert.ok(field.fontSize >= 16, `${label}: touch input text avoids focus zoom`);
    assert.ok(action.height >= 44, `${label}: primary actions retain a 44px target`);
  } else {
    assert.equal(field.height, 36, `${label}: ordinary fields retain their pre-Bot height`);
    assert.equal(field.padding, '7px 10px', `${label}: ordinary field padding is isolated`);
    assert.equal(field.radius, '7px', `${label}: ordinary field radius is isolated`);
    assert.equal(action.height, 32, `${label}: ordinary primary actions retain their height`);
    assert.equal(action.padding, '6px 12px', `${label}: primary action padding is isolated`);
    assert.equal(action.radius, '7px', `${label}: primary action radius is isolated`);
  }
  const before = await input.boundingBox();
  await input.focus();
  assert.deepEqual(await input.boundingBox(), before, `${label}: focusing does not alter geometry`);
}

async function openSidebar(page, touch) {
  if (touch) {
    await page.locator('#toggle-projects').click();
    await page.locator('.drawer-projects').waitFor({ state: 'visible' });
  }
}

async function assertNavigation(page, touch) {
  const navigation = page.getByRole('navigation', { name: '导航模式', exact: true });
  const metrics = await navigation.evaluate((node) => ({
    width: node.closest('.left-rail').getBoundingClientRect().width,
    overflowing: node.scrollWidth > node.clientWidth,
    links: [...node.querySelectorAll('a')].map((link) => {
      const range = document.createRange();
      range.selectNodeContents(link);
      return {
        text: link.textContent,
        height: link.getBoundingClientRect().height,
        width: link.getBoundingClientRect().width,
        lines: range.getClientRects().length,
        overflowing: link.scrollWidth > link.clientWidth,
      };
    }),
  }));
  if (!touch) assert.equal(metrics.width, 200, 'The saved legal minimum sidebar width is exercised');
  assert.equal(metrics.overflowing, false, 'Mode navigation stays inside the sidebar');
  assert.equal(metrics.links.length, 3);
  for (const link of metrics.links) {
    assert.equal(link.lines, 1, `${link.text} remains on one line`);
    assert.equal(link.overflowing, false, `${link.text} fits its navigation slot`);
    if (touch) {
      assert.ok(link.width >= 44 && link.height >= 44, `${link.text} has a usable touch target`);
    } else {
      assert.equal(link.height, 30, `${link.text} keeps the desktop 30px navigation rhythm`);
    }
  }
}

async function assertNavigationZoom(page) {
  for (const size of [20, 32]) {
    const overflow = await page.evaluate((size) => {
      const root = document.documentElement;
      const original = root.style.fontSize;
      root.style.fontSize = `${size}px`;
      try {
        const navigation = document.querySelector('.mode-switch');
        const links = [...navigation.querySelectorAll('a')];
        return links.some((link, index) => {
          const box = link.getBoundingClientRect();
          return (
            link.scrollWidth > link.clientWidth ||
            box.right > navigation.getBoundingClientRect().right ||
            links.slice(index + 1).some((other) => {
              const next = other.getBoundingClientRect();
              return box.x < next.right && next.x < box.right && box.y < next.bottom && next.y < box.bottom;
            })
          );
        });
      } finally {
        root.style.fontSize = original;
      }
    }, size);
    assert.equal(overflow, false, `Navigation labels do not overlap or clip at ${size / 16}x text size`);
  }
}

async function assertFormField(input, touch) {
  const root = input.locator('..');
  const metrics = await root.evaluate((node) => {
    const label = node.querySelector('label');
    const before = getComputedStyle(label).margin;
    const insideDisplay = getComputedStyle(node).display;
    const parent = node.parentNode;
    const next = node.nextSibling;
    const host = document.createElement('div');
    document.body.append(host);
    try {
      // The real mounted FormField must retain its own label/layout without a dialog ancestor.
      host.append(node);
      const style = getComputedStyle(node);
      return {
        insideMargin: before,
        insideDisplay,
        outsideMargin: getComputedStyle(label).margin,
        outsideDisplay: style.display,
        outsideGap: style.rowGap,
        outsideHasDialog: Boolean(node.closest('.dialog-content')),
      };
    } finally {
      parent.insertBefore(node, next);
      host.remove();
    }
  });
  assert.equal(metrics.insideMargin, '0px', 'FormField labels do not inherit ordinary dialog margins');
  assert.equal(metrics.outsideMargin, '0px', 'FormField labels own their margin without a dialog');
  assert.equal(metrics.outsideHasDialog, false, 'The probe actually leaves the dialog ancestor');
  assert.equal(
    metrics.outsideDisplay,
    metrics.insideDisplay,
    'FormField keeps its own layout without settings/dialog',
  );
  assert.equal(metrics.outsideGap, '4px', 'FormField owns its label gap without settings/dialog');
  const field = await geometry(input);
  assert.equal(field.height, touch ? 44 : 30, 'Bot FormFields use the shared compact/touch controls');
  if (touch) assert.ok(field.fontSize >= 16, 'Touch FormFields avoid input focus zoom');
}

async function assertTokenContract(page, dialog, input, touch) {
  const detail = page.locator('section[aria-label="Bot 详情"]');
  const selection = dialog.getByRole('region', { name: '额外项目', exact: true });
  const field = input.locator('..');
  const typography = [
    [detail.locator('h2'), '--font-size-body'],
    [detail.locator(':scope > dl'), '--font-size-label'],
    [detail.locator(':scope > dl + p'), '--font-size-caption'],
    [selection.locator('strong'), '--font-size-label'],
    [field.locator('label'), '--font-size-label'],
  ];
  const spacing = [
    [detail.locator(':scope > dl'), 'rowGap', '--space-1'],
    [detail.locator('dl > div').first(), 'columnGap', '--space-2'],
    [selection, 'paddingTop', '--space-2'],
    [selection, 'paddingLeft', '--space-3'],
    [field, 'rowGap', '--space-1'],
    [dialog.locator('[aria-label="Bot 配置"]'), 'rowGap', '--space-3'],
  ];
  const defaults = {
    '--font-size-caption': 12,
    '--font-size-label': 13,
    '--font-size-body': 14,
    '--space-1': 4,
    '--space-2': 8,
    '--space-3': 12,
    '--space-4': 16,
  };
  const changed = {
    '--font-size-caption': 14,
    '--font-size-label': 15,
    '--font-size-body': 16,
    '--space-1': 5,
    '--space-2': 10,
    '--space-3': 15,
    '--space-4': 20,
  };
  async function assertMetrics(tokens) {
    for (const [element, token] of typography)
      assert.equal(
        await element.evaluate((node) => parseFloat(getComputedStyle(node).fontSize)),
        tokens[token],
        `${token}: Bot-owned and shared field typography use the public scale`,
      );
    for (const [element, property, token] of spacing)
      assert.equal(
        await element.evaluate((node, property) => parseFloat(getComputedStyle(node)[property]), property),
        tokens[token],
        `${token}: Bot composition and shared field spacing use their own public scale`,
      );
    assert.equal(
      (await geometry(input)).fontSize,
      touch ? 16 : tokens['--font-size-body'],
      'Shared field inherits body size on desktop and retains the 16px touch minimum',
    );
  }
  await assertMetrics(defaults);
  const original = await page.evaluate((tokens) => {
    const root = document.documentElement.style;
    const before = Object.fromEntries(
      Object.keys(tokens).map((token) => [token, root.getPropertyValue(token)]),
    );
    for (const [token, value] of Object.entries(tokens)) root.setProperty(token, `${value}px`);
    return before;
  }, changed);
  try {
    await assertMetrics(changed);
  } finally {
    await page.evaluate((tokens) => {
      const root = document.documentElement.style;
      for (const [token, value] of Object.entries(tokens)) {
        if (value) root.setProperty(token, value);
        else root.removeProperty(token);
      }
    }, original);
  }
  await assertMetrics(defaults);
  // Allow the shared ScrollArea's resize measurements to settle after restoring the scale.
  await page.evaluate(
    () => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))),
  );
}

async function assertScrollOwnership(dialog) {
  const body = dialog.locator('.scroll-viewport').first();
  const metrics = await body.evaluate((node) => {
    const track = node.querySelector(':scope > .scroll-overlay > .scroll-track');
    return {
      scrollbarWidth: getComputedStyle(node).scrollbarWidth,
      trackPosition: getComputedStyle(track).position,
      width: node.clientWidth,
      borderlessWidth: node.getBoundingClientRect().width,
    };
  });
  assert.equal(metrics.scrollbarWidth, 'none', 'Bot forms hide native scrollbar columns');
  assert.equal(metrics.trackPosition, 'absolute', 'The shared thumb overlays the existing gutter');
  assert.equal(metrics.width, metrics.borderlessWidth, 'The scrollbar does not consume form width');
}

async function assertKeyboardLayout(page, dialog, input, viewport) {
  const original = await input.inputValue();
  await input.fill(`${original} keyboard draft`);
  const field = await input.elementHandle();
  const save = await dialog.locator('.dialog-actions .primary-button').elementHandle();
  const height = Math.min(420, viewport.height - 190);
  const offset = 18;
  try {
    // Use the app's visualViewport bridge, not overlay-specific CSS injections.
    await page.evaluate(
      ({ height, offset }) => {
        Object.defineProperties(visualViewport, {
          height: { configurable: true, value: height },
          offsetTop: { configurable: true, value: offset },
        });
        visualViewport.dispatchEvent(new Event('resize'));
      },
      { height, offset },
    );
    await page.waitForFunction(() => document.documentElement.hasAttribute('data-keyboard'));
    const box = await dialog.boundingBox();
    assert.ok(box.y >= offset && box.y + box.height <= offset + height, 'Dialog fits above the keyboard');
    for (const control of [dialog.locator('.dialog-actions'), dialog.getByRole('heading').first()]) {
      const rect = await control.boundingBox();
      assert.ok(rect.y >= box.y && rect.y + rect.height <= box.y + box.height, 'Header/actions stay visible');
    }
    assert.ok(
      await field.evaluate((node) => node.isConnected && node === document.activeElement),
      'Keyboard layout changes retain input identity and focus',
    );
    assert.equal(await input.inputValue(), `${original} keyboard draft`, 'Keyboard layout retains the draft');
    const body = dialog.locator('.scroll-viewport').first();
    const heading = await dialog.getByRole('heading').first().boundingBox();
    const saveBox = await save.boundingBox();
    await body.evaluate((node) => {
      node.scrollTop = node.scrollHeight;
    });
    assert.ok(await body.evaluate((node) => node.scrollTop > 0), 'Long forms remain scrollable');
    assert.deepEqual(await save.boundingBox(), saveBox, 'Content scrolling does not move the save action');
    assert.deepEqual(await dialog.getByRole('heading').first().boundingBox(), heading);
    assert.ok(await save.evaluate((node) => node.isConnected), 'Keyboard layout retains the save control');
  } finally {
    await page.evaluate(() => {
      delete visualViewport.height;
      delete visualViewport.offsetTop;
      visualViewport.dispatchEvent(new Event('resize'));
    });
  }
  await page.waitForFunction(() => !document.documentElement.hasAttribute('data-keyboard'));
  await input.fill(original);
  await dialog
    .locator('.scroll-viewport')
    .first()
    .evaluate((node) => {
      node.scrollTop = 0;
    });
}

async function botSnapshot(dialog) {
  return dialog.evaluate((node) => {
    const properties = [
      'display',
      'color',
      'backgroundColor',
      'fontSize',
      'fontWeight',
      'lineHeight',
      'padding',
      'margin',
      'gap',
      'borderRadius',
      'minHeight',
      'gridTemplateColumns',
    ];
    return [
      ...node.querySelectorAll(
        'label, .field-label, input, textarea, button, section, h2, h3, p, .form-field',
      ),
    ].map((element) => {
      const style = getComputedStyle(element);
      return {
        tag: element.tagName,
        label: element.getAttribute('aria-label') ?? element.textContent,
        styles: Object.fromEntries(properties.map((property) => [property, style[property]])),
      };
    });
  });
}

try {
  await mkdir(screenshots, { recursive: true });
  for (const theme of ['light', 'dark']) {
    for (const { viewport, hasTouch } of [
      { viewport: { width: 1440, height: 960 }, hasTouch: false },
      { viewport: { width: 375, height: 812 }, hasTouch: true },
      { viewport: { width: 320, height: 568 }, hasTouch: true },
      { viewport: { width: 812, height: 375 }, hasTouch: true },
    ]) {
      const touch = hasTouch || viewport.width <= 1050;
      const context = await browser.newContext({ viewport, hasTouch, colorScheme: theme });
      const page = await context.newPage();
      const label = `${viewport.width}px ${theme}`;
      console.log(`Checking Bot styles: ${label}`);
      page.on('pageerror', (error) => errors.push(`${label}: ${error.message}`));
      page.on('response', (response) => {
        if (response.status() >= 400 && ['script', 'stylesheet'].includes(response.request().resourceType()))
          errors.push(`${label}: ${response.status()} ${response.url()}`);
      });
      await page.addInitScript((theme) => {
        localStorage.setItem('ash.color-scheme', theme);
        localStorage.setItem('ash:width:left', '200');
      }, theme);
      let subscription = 0;
      await mockRpc(page, (call) => {
        const snapshot = (scope) => ({
          scope,
          projects: scope.kind === 'projects' ? [bot.workspace] : [],
          sessions:
            scope.kind === 'project'
              ? [ordinary, botSession]
              : scope.kind === 'session'
                ? [scope.session_id === ordinary.id ? ordinary : botSession]
                : [],
          turns: [],
          items: [],
          history: null,
          queue_range_id: null,
          queue_next: null,
          communications: { entries: [], before: null },
          branches:
            scope.kind === 'session'
              ? [{ id: `${scope.session_id}-branch`, session_id: scope.session_id, fork: null, head: null }]
              : [],
        });
        switch (call.method) {
          case 'initialize':
            return { protocol_version: 15, instance_id: 'bot-styles-fixture' };
          case 'model/list':
            return { current: botSession.model, choices: [] };
          case 'terminal/list':
            return [];
          case 'session/read':
            return snapshot({ kind: 'session', session_id: call.params.session_id });
          case 'subscription/unsubscribe':
            return null;
          case 'subscription/subscribe':
            return { subscription_id: String(++subscription), snapshot: snapshot(call.params.scope) };
          default:
            throw new Error(`Unexpected Bot styles RPC: ${call.method}`);
        }
      });
      await page.route('**/api/**', async (route) => {
        const request = route.request();
        const path = new URL(request.url()).pathname;
        requests.push({ method: request.method(), path });
        assert.equal(request.method(), 'GET', 'Layout checks must never write configuration');
        let json;
        if (path === '/api/bots') json = { bots: [botRestView(bot)] };
        else if (path === '/api/channels') json = [];
        else if (path.endsWith('/accounts')) json = { accounts: [] };
        else if (path === '/api/bots/style-bot/deliveries') json = { items: [], next: null };
        else if (path === '/api/settings/models') json = {};
        else throw new Error(`Unexpected fixture request: ${request.method()} ${path}`);
        await route.fulfill({ json });
      });
      await page.goto(`${base}/sessions/${ordinary.id}`);
      await waitForApp(page);
      await page.evaluate(() => document.fonts.ready);
      await openSidebar(page, viewport.width <= 700);
      await assertNavigation(page, touch);
      if (!touch) await assertNavigationZoom(page);

      await page.locator('#add-project').click({ force: true });
      const projectDialog = page.locator('#project-dialog');
      await projectDialog.waitFor({ state: 'visible' });
      await assertPlainField(
        page.locator('#project-directory'),
        page.locator('#save-project'),
        touch,
        `Project ${label}`,
      );
      await page.locator('#cancel-project').click();
      await projectDialog.waitFor({ state: 'hidden' });
      await page.waitForFunction(() => document.activeElement?.id === 'add-project');

      const ordinaryRow = page.locator('.session-row.selected').first();
      const ordinaryRowGeometry = await geometry(ordinaryRow);
      await ordinaryRow.click({ button: 'right' });
      const renameAction = page.getByRole('menuitem', { name: '重命名', exact: true });
      await renameAction.waitFor({ state: 'visible' });
      await renameAction.press('Enter');
      const renameDialog = page.locator('#rename-session-dialog');
      await renameDialog.waitFor({ state: 'visible' });
      await assertPlainField(
        renameDialog.getByRole('textbox', { name: '会话名称', exact: true }),
        renameDialog.getByRole('button', { name: '保存', exact: true }),
        touch,
        `Rename ${label}`,
      );
      await renameDialog.getByRole('button', { name: '取消', exact: true }).click();
      await renameDialog.waitFor({ state: 'hidden' });

      await page.getByRole('link', { name: 'Bot', exact: true }).click();
      const botRow = page.locator(`[data-bot="${botSession.id}"]`);
      const botRowGeometry = await geometry(botRow);
      assert.equal(
        botRowGeometry.fontSize,
        ordinaryRowGeometry.fontSize,
        'Bot and session rows share typography',
      );
      assert.equal(
        botRowGeometry.height,
        ordinaryRowGeometry.height,
        'Bot and session rows share row height',
      );
      await botRow.click();
      if (viewport.width <= 1050) await page.locator('#toggle-agents').click();
      await page.getByRole('tab', { name: '信息', exact: true }).click();
      const accountButton = page
        .getByRole('region', { name: '渠道配置' })
        .getByRole('button', { name: '添加渠道' });
      await accountButton.click();
      const accountDialog = page.getByRole('dialog', { name: '添加渠道', exact: true });
      await accountDialog.waitFor({ state: 'visible' });
      await assertFormField(accountDialog.getByRole('textbox', { name: '飞书 App ID', exact: true }), touch);
      await assertScrollOwnership(accountDialog);
      const accountBox = await accountDialog.boundingBox();
      assert.ok(
        accountBox.x >= 0 && accountBox.x + accountBox.width <= viewport.width,
        `${label}: Account form fits horizontally`,
      );
      if (touch)
        await assertKeyboardLayout(
          page,
          accountDialog,
          accountDialog.getByRole('textbox', { name: '飞书 App ID', exact: true }),
          viewport,
        );
      await accountDialog.getByRole('button', { name: '取消', exact: true }).click();
      await accountDialog.waitFor({ state: 'hidden' });
      assert.ok(
        await accountButton.evaluate((node) => document.activeElement === node),
        'Closing account settings restores the opener',
      );
      const detail = page.getByRole('region', { name: 'Bot 详情', exact: true });
      const editBot = detail.getByRole('button', { name: '编辑 Bot 配置', exact: true });
      await editBot.click();
      const botDialog = page.locator('#bot-dialog');
      await botDialog.waitFor({ state: 'visible' });
      await botDialog.evaluate((node) =>
        Promise.all(node.getAnimations().map((animation) => animation.finished)),
      );
      const botInput = botDialog.getByRole('textbox', { name: 'Bot 名称', exact: true });
      await assertFormField(botInput, touch);
      await assertTokenContract(page, botDialog, botInput, touch);
      await assertScrollOwnership(botDialog);
      if (viewport.width > 800) {
        const nameBox = await botInput.boundingBox();
        const modelBox = await botDialog.locator('button[aria-label="模型"]').boundingBox();
        assert.equal(nameBox.y, modelBox.y, `${label}: Bot name and model controls align on the first row`);
      }
      const before = await botSnapshot(botDialog);
      const disabled = await page.evaluate(() => {
        const owners = [...document.querySelectorAll('style[data-vite-dev-id]')].filter((node) =>
          /\/settings(?:\.css|-.*\.module\.css)$/.test(node.dataset.viteDevId),
        );
        for (const owner of owners) owner.sheet.disabled = true;
        return owners.map((owner) => owner.dataset.viteDevId);
      });
      assert.ok(disabled.length > 0, 'Use a Vite test URL so settings stylesheet isolation is exercised');
      assert.deepEqual(
        await botSnapshot(botDialog),
        before,
        `${label}: Bot form appearance/layout does not depend on settings-owned styles`,
      );
      await assertFormField(botInput, touch);
      const box = await botDialog.boundingBox();
      assert.ok(box.x >= 0 && box.x + box.width <= viewport.width, `${label}: Bot dialog fits horizontally`);
      if (touch) await assertKeyboardLayout(page, botDialog, botInput, viewport);
      await page.screenshot({
        path: fileURLToPath(new URL(`bot-style-${viewport.width}-${theme}.png`, screenshots)),
      });
      await botDialog.getByRole('button', { name: '取消', exact: true }).click();
      await botDialog.waitFor({ state: 'hidden' });
      await page.waitForFunction(
        () => document.activeElement?.getAttribute('aria-label') === '编辑 Bot 配置',
      );

      assert.equal(
        await page.evaluate(() => document.documentElement.scrollWidth > innerWidth),
        false,
        `${label}: no page-level horizontal overflow`,
      );
      await context.close();
    }
  }
  assert.deepEqual(errors, []);
  assert.ok(requests.length > 0);
  assert.ok(requests.every((request) => request.method === 'GET'));
  console.log(
    'Bot style isolation: public typography/spacing tokens, overlay scrollbars, ordinary dialog baselines, 200px/touch navigation, independent forms, keyboard reachability and focus pass at 1440/375/320/812 in both themes',
  );
} finally {
  await browser.close();
}
