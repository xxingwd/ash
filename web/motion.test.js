import assert from 'node:assert/strict';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright';
import { createServer } from 'vite-plus';

// Solid's transform intentionally skips null-byte virtual modules; use a TSX path without writing it.
const entry = fileURLToPath(new URL('./motion-fixture.tsx', import.meta.url));
const server = await createServer({
  root: fileURLToPath(new URL('.', import.meta.url)),
  configFile: fileURLToPath(new URL('./vite.config.ts', import.meta.url)),
  plugins: [
    {
      name: 'motion-test',
      resolveId: (id) => (id === 'virtual:motion-test.tsx' ? entry : undefined),
      load: (id) =>
        id === entry
          ? `
import { createSignal } from 'solid-js';
import { render } from 'solid-js/web';
import * as Dialog from '@kobalte/core/dialog';
import { toaster } from '@kobalte/core/toast';
import { MessageStatus } from '/src/components/message-status.tsx';
import { ReturnToBottom } from '/src/components/return-to-bottom.tsx';
import { Tooltip, TooltipTrigger } from '/src/components/tooltip.tsx';
import { ToastRegion, toast } from '/src/components/feedback.tsx';
import { SelectField } from '/src/components/select-field.tsx';
import { SettingsAdvanced } from '/src/components/settings-advanced.tsx';
import '/src/theme';
import '/src/styles.css';
import '/src/settings.css';

function Fixture() {
  const [running, setRunning] = createSignal(true);
  const [visible, setVisible] = createSignal(false);
  const [value, setValue] = createSignal('a');
  const [elapsed, setElapsed] = createSignal('1s');
  const [dialogOpen, setDialogOpen] = createSignal(false);
  const usage = { input_tokens: 1, output_tokens: 2, generation_ms: 1000 };
  const execution = () => running()
    ? { kind: 'running', started_at: '2026-11-10T00:00:00Z', usage }
    : { kind: 'finished', started_at: '2026-11-10T00:00:00Z', finished_at: '2026-11-10T00:00:01Z', result: { kind: 'yielded' }, usage };
  window.motionFixture = {
    finish: () => setRunning(false),
    updateStats: () => setElapsed('2s'),
    showBottom: () => setVisible(true),
    hideBottom: () => setVisible(false),
    toast: () => toast('已复制'),
    closeToast: () => toaster.dismiss(),
  };
  return <>
    <div id="live"><MessageStatus label={running() ? 'Working' : 'Worked'} running={running()}
      failed={false} elapsed={elapsed()} execution={execution()} tools={0} toggle={false} open={false} onToggle={() => {}} /></div>
    <div id="history"><MessageStatus label="Worked" running={false} failed={false} elapsed="1s"
      execution={execution()} tools={0} toggle={false} open={false} onToggle={() => {}} /></div>
    <p id="body">正文节点与选区在状态完成后保留。</p>
    <div id="bottom-host"><ReturnToBottom id="bottom" visible={visible()} onClick={() => setVisible(false)} /></div>
    <Tooltip content="动效提示"><TooltipTrigger id="tooltip-trigger">提示</TooltipTrigger></Tooltip>
    <SelectField label="动效选择" options={[{value:'a',label:'选项 A'},{value:'b',label:'选项 B'}]} value={value()} onChange={setValue} />
    <SettingsAdvanced label="高级选项"><input aria-label="保留草稿" value="draft" /></SettingsAdvanced>
    <Dialog.Root open={dialogOpen()} onOpenChange={setDialogOpen}>
      <Dialog.Trigger id="open-dialog">打开弹窗</Dialog.Trigger>
      <Dialog.Portal>
        <Dialog.Overlay class="dialog-overlay" />
        <Dialog.Content id="motion-dialog" class="dialog-content">
          <Dialog.Title>动效检查</Dialog.Title>
          <Dialog.Description>保留焦点和正常关闭行为。</Dialog.Description>
          <Tooltip content="弹窗内提示"><TooltipTrigger id="dialog-tooltip">弹窗内按钮</TooltipTrigger></Tooltip>
          <Dialog.CloseButton id="close-dialog">关闭弹窗</Dialog.CloseButton>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
    <ToastRegion />
  </>;
}
render(() => <Fixture />, document.getElementById('fixture'));
`
          : undefined,
      configureServer(server) {
        server.middlewares.use('/__motion-test', (_request, response) => {
          response.setHeader('Content-Type', 'text/html');
          response.end(
            '<!doctype html><html><head><style>#fixture { padding: 20px; } #bottom-host { position:relative;height:80px; }</style></head><body><div id="fixture"></div><script type="module" src="/@id/virtual:motion-test.tsx"></script></body></html>',
          );
        });
      },
    },
  ],
  server: { host: '127.0.0.1', port: 0, open: false },
});

const animation = (locator) => locator.evaluate((node) => getComputedStyle(node).animationName);
const finishAnimations = (locator) =>
  locator.evaluate((node) => node.getAnimations().forEach((effect) => effect.finish()));

async function checkStatusAndBottom(page, reducedMotion) {
  assert.equal(
    await animation(page.locator('#history .message-result')),
    'none',
    'History does not replay completion',
  );
  const status = await page.locator('#live .message-result').elementHandle();
  const body = await page.locator('#body').elementHandle();
  await page.locator('#body').evaluate((node) => {
    const selection = window.getSelection();
    selection.selectAllChildren(node);
    window.beforeSelection = selection.toString();
  });
  await page.evaluate(() => window.motionFixture.finish());
  await page.waitForFunction(() => document.querySelector('#live .message-result').textContent === 'Worked');
  assert.equal(
    await animation(page.locator('#live .message-result')),
    reducedMotion ? 'none' : 'ash-fade-in',
  );
  assert.ok(
    await status.evaluate(
      (node) => node.isConnected && node === document.querySelector('#live .message-result'),
    ),
  );
  assert.ok(await body.evaluate((node) => node.isConnected && node === document.getElementById('body')));
  assert.ok(await page.evaluate(() => window.getSelection().toString() === window.beforeSelection));
  await finishAnimations(page.locator('#live .message-result'));
  await page.evaluate(() => window.motionFixture.updateStats());
  assert.equal(
    await page.locator('#live .message-result').evaluate((node) => node.getAnimations().length),
    0,
    'Stats updates do not replay completion',
  );
  await page.evaluate(() => window.getSelection().removeAllRanges());

  const bottom = page.locator('#bottom');
  assert.equal(await bottom.isVisible(), false);
  assert.equal(await bottom.isDisabled(), true);
  await page.evaluate(() => window.motionFixture.showBottom());
  await bottom.waitFor({ state: 'visible' });
  const bounds = await bottom.boundingBox();
  await bottom.focus();
  await page.keyboard.press('Enter');
  assert.equal(await bottom.getAttribute('aria-hidden'), 'true');
  assert.equal(await bottom.isDisabled(), true);
  assert.equal(await bottom.getAttribute('tabindex'), '-1');
  assert.ok(await bottom.evaluate((node) => node.inert));
  await bottom.waitFor({ state: 'hidden' });
  await page.evaluate(() => window.motionFixture.showBottom());
  await bottom.waitFor({ state: 'visible' });
  assert.deepEqual(await bottom.boundingBox(), bounds, 'Visibility does not move the button');
  // Quick reversals must use the same node and not leave it inert or disabled.
  const bottomNode = await bottom.elementHandle();
  await page.evaluate(() => {
    window.motionFixture.hideBottom();
    window.motionFixture.showBottom();
  });
  assert.ok(await bottomNode.evaluate((node) => node.isConnected && !node.inert && !node.disabled));
}

async function checkPopups(page, reducedMotion) {
  await page.locator('#tooltip-trigger').focus();
  const tooltip = page.getByRole('tooltip', { name: '动效提示', exact: true });
  await tooltip.waitFor({ state: 'visible' });
  assert.equal(await animation(tooltip), reducedMotion ? 'none' : 'ash-fade-in');
  await finishAnimations(tooltip);
  await page.keyboard.press('Escape');
  await tooltip.waitFor({ state: 'detached' });

  const select = page.getByRole('button', { name: '动效选择' });
  await select.click();
  const menu = page.locator('.select-menu');
  assert.equal(await animation(menu), reducedMotion ? 'none' : 'ash-fade-in');
  await finishAnimations(menu);
  await page.keyboard.press('ArrowDown');
  await page.keyboard.press('Enter');
  await menu.waitFor({ state: 'detached' });
  await page.waitForFunction(() => document.activeElement?.getAttribute('aria-label') === '动效选择');

  const advanced = page.getByRole('button', { name: '高级选项' });
  await advanced.click();
  assert.equal(await advanced.getAttribute('aria-expanded'), 'true');
  assert.equal(
    await page.locator('.disclosure-chevron').evaluate((node) => getComputedStyle(node).transitionDuration),
    reducedMotion ? '0s' : '0.18s',
  );
  const draft = page.getByRole('textbox', { name: '保留草稿' });
  await draft.fill('preserved');
  await advanced.click();
  await advanced.click();
  assert.equal(await draft.inputValue(), 'preserved');

  await page.locator('#open-dialog').click();
  const dialog = page.locator('#motion-dialog');
  await dialog.waitFor({ state: 'visible' });
  assert.equal(await animation(dialog), reducedMotion ? 'none' : 'ash-fade-in');
  await finishAnimations(dialog);
  await page.locator('#dialog-tooltip').focus();
  const innerTooltip = page.getByRole('tooltip', { name: '弹窗内提示' });
  await innerTooltip.waitFor({ state: 'visible' });
  assert.ok(await innerTooltip.evaluate((node) => !!node.closest('[role="dialog"]')));
  const tooltipNode = await innerTooltip.elementHandle();
  const tooltipBounds = await innerTooltip.boundingBox();
  await finishAnimations(innerTooltip);
  if (!reducedMotion)
    await page.evaluate(() => document.documentElement.style.setProperty('--motion-fast', '2s'));
  await page.keyboard.press('Escape');
  if (!reducedMotion) {
    await page.waitForFunction(() => document.querySelector('#motion-dialog [role="tooltip"][data-closed]'));
    assert.ok(
      await tooltipNode.evaluate((node) => node.isConnected && !!node.closest('#motion-dialog')),
      'The exiting tooltip keeps its node and modal positioning context',
    );
    assert.deepEqual(
      await tooltipNode.boundingBox(),
      tooltipBounds,
      'Exit must not jump to body coordinates',
    );
    await tooltipNode.evaluate((node) => node.getAnimations().forEach((effect) => effect.finish()));
  }
  await innerTooltip.waitFor({ state: 'detached' });
  await page.evaluate(() => document.documentElement.style.removeProperty('--motion-fast'));
  assert.equal(await dialog.isVisible(), true, 'Escape closes only the tooltip first');
  await page.locator('#close-dialog').click();
  await dialog.waitFor({ state: 'detached' });
  await page.waitForFunction(() => document.activeElement?.id === 'open-dialog');

  await page.evaluate(() => window.motionFixture.toast());
  const toast = page.locator('#toast');
  await toast.waitFor({ state: 'visible' });
  assert.equal(await animation(toast), reducedMotion ? 'none' : 'ash-fade-in');
  await finishAnimations(toast);
  if (!reducedMotion)
    await page.evaluate(() => document.documentElement.style.setProperty('--motion-fast', '2s'));
  await page.evaluate(() => window.motionFixture.closeToast());
  if (!reducedMotion) {
    await page.waitForFunction(() => document.getElementById('toast')?.hasAttribute('data-closed'));
    assert.equal(await animation(toast), 'ash-fade-out');
    await finishAnimations(toast);
  }
  await toast.waitFor({ state: 'detached' });
  await page.evaluate(() => document.documentElement.style.removeProperty('--motion-fast'));
}

let browser;
try {
  await server.listen();
  browser = await chromium.launch({
    executablePath: process.env.ASH_WEB_BROWSER_PATH,
    args: ['--no-sandbox'],
  });
  for (const width of [1440, 375]) {
    for (const theme of ['light', 'dark']) {
      for (const reducedMotion of [false, true]) {
        const page = await browser.newPage({
          viewport: { width, height: 960 },
          colorScheme: theme,
          reducedMotion: reducedMotion ? 'reduce' : 'no-preference',
        });
        const errors = [];
        page.on('pageerror', (error) => errors.push(error.message));
        try {
          await page.goto(`${server.resolvedUrls.local[0]}__motion-test`);
          await page.waitForFunction(() => !!window.motionFixture);
          await page.evaluate((theme) => {
            document.documentElement.dataset.theme = theme;
            window.dispatchEvent(new Event('ash-theme-change'));
          }, theme);
          await checkStatusAndBottom(page, reducedMotion);
          await checkPopups(page, reducedMotion);
          assert.deepEqual(errors, []);
        } finally {
          await page.close();
        }
      }
    }
  }
  console.log(
    'Motion passes: completion/history continuity, bottom button, popup presence/focus, disclosure drafts and reduced motion in both themes and viewport sizes.',
  );
} finally {
  await browser?.close();
  await server.close();
}
