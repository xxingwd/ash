import { waitForApp, setTheme, mockConversation } from "./test-helpers.js";
import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';

const artifacts = new URL('../tmp/ui-review/', import.meta.url);
await mkdir(artifacts, { recursive: true });
const browser = await chromium.launch({ executablePath: process.env.ASH_WEB_BROWSER_PATH, args: ['--no-sandbox'] });
const page = await browser.newPage({ viewport: { width: 1440, height: 960 }, colorScheme: 'light' });
const errors = [], externalRequests = [], fontRequests = [];
page.on('request', request => { if (request.resourceType() === 'font') fontRequests.push(request.url()); });
const origin = new URL(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092').origin;
page.on('pageerror', error => errors.push(error.message));
page.on('request', request => { if (new URL(request.url()).origin !== origin) externalRequests.push(request.url()); });
const sample = '# 渲染与字体检查\n\nAsh 正文使用统一的界面字体，代码保持等宽。**重要结论**、*补充说明*和 ~~旧方案~~ 有清晰层级。\n\n## 当前进展\n\n- 项目导航\n  - 点击折叠，右键打开菜单\n  - 新会话保持草稿\n- [x] 字体和排版\n- [ ] 后续任务\n\n| 内容 | 行为 | 状态 |\n| --- | --- | --- |\n| `ash-web` | 流式更新保留已有文字 | 已完成 |\n| Markdown | 表格、嵌套列表和任务列表 | 已完成 |\n\n> 这是引用段落。\n>\n> 保持合适的行距，长内容不会把整个页面撑开。\n\n```rust\nfn main() {\n    println!("Hello, Ash");\n}\n```\n\n[协议文档](https://example.com/docs)\n\n![remote](https://remote.invalid/pixel)\n\n<script>window.ashXss = true</script>';
try {
  await page.route('**/*', route => new URL(route.request().url()).origin === origin ? route.continue() : route.abort());
  const render = await mockConversation(page, sample, {
    thought: '检查宽度、内部留白和悬停时的稳定性。',
    summary: '已压缩的历史内容也沿用相同的布局宽度。',
    tools: [
      { id: 'layout-tool', name: 'read', arguments: { path: 'web/src/styles.css' }, result: { Ok: 'Shared layout.' } },
      { id: 'layout-tool-next', name: 'read', arguments: { path: 'web/src/components/conversation.tsx' }, result: { Ok: 'Message layout.' } },
    ],
  });
  await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');
  await waitForApp(page);
  await page.locator('.markdown:visible').first().waitFor();
  await page.waitForFunction(() => document.querySelector('.code-block span[style]'));
  await page.evaluate(async () => {
    await document.fonts.ready;
  });
  assert.equal(await page.locator('.table-scroll table').count(), 1);
  assert.equal(await page.locator('.markdown ul ul').count(), 1);
  assert.equal(await page.locator('.task-check').count(), 2);
  assert.equal(await page.locator('#conversation img, #conversation script').count(), 0);
  assert.equal(await page.evaluate(() => window.ashXss), undefined);
  assert.deepEqual(externalRequests, []);
  const cdp = await page.context().newCDPSession(page);
  await cdp.send('DOM.enable');
  await cdp.send('CSS.enable');
  const { root } = await cdp.send('DOM.getDocument');
  const { nodeId } = await cdp.send('DOM.querySelector', { nodeId: root.nodeId, selector: '.message-body > .markdown-host .markdown p' });
  const { fonts } = await cdp.send('CSS.getPlatformFontsForNode', { nodeId });
  assert.ok(fonts.length && fonts.every(font => !font.isCustomFont), 'Replies use installed system fonts only');
  await cdp.detach();
  const fontStyles = await page.evaluate(() => ({
    text: getComputedStyle(document.querySelector('.message-body > .markdown-host .markdown p')).fontFamily,
    code: getComputedStyle(document.querySelector('.code-block code')).fontFamily,
    size: getComputedStyle(document.querySelector('.message-body > .markdown-host .markdown p')).fontSize,
  }));
  assert.equal(fontStyles.text, fontStyles.code);
  assert.equal(fontStyles.size, '14px');
  // Outer frames align with the composer; text and interactive surfaces have distinct insets.
  for (const viewport of [{ width: 1920, height: 1080 }, { width: 1440, height: 960 }, { width: 1024, height: 768 }, { width: 375, height: 812 }, { width: 320, height: 568 }]) {
    await page.setViewportSize(viewport);
    const bounds = await page.evaluate(() => {
      const composer = document.querySelector('#composer').getBoundingClientRect();
      return [...document.querySelectorAll('.turn, .summary-card')].map(node => {
        const content = node.getBoundingClientRect();
        return { left: content.left - composer.left, right: content.right - composer.right };
      });
    });
    assert.ok(bounds.length >= 2);
    assert.ok(bounds.every(({ left, right }) => Math.abs(left) < 1 && Math.abs(right) < 1), `Content/composer alignment at ${viewport.width}px: ${JSON.stringify(bounds)}`);
    const insets = await page.evaluate(() => {
      const turn = document.querySelector('.turn').getBoundingClientRect();
      const message = document.querySelector('.assistant-message').getBoundingClientRect();
      const tool = document.querySelector('.tool-card-header').getBoundingClientRect();
      const toolText = document.querySelector('.tool-card-header strong').getBoundingClientRect();
      const thought = document.querySelector('.thought-block .disclosure-trigger').getBoundingClientRect();
      const thoughtStyle = getComputedStyle(document.querySelector('.thought-block .disclosure-trigger'));
      return {
        messageLeft: message.left - turn.left,
        messageRight: turn.right - message.right,
        textAlignment: toolText.left - message.left,
        thoughtAlignment: thought.left + parseFloat(thoughtStyle.paddingLeft) - message.left,
        toolWidth: tool.width,
        messageWidth: message.width,
      };
    });
    assert.ok(insets.messageLeft >= 12 && insets.messageRight >= 12, 'Turn feedback needs space around its content');
    assert.ok(insets.toolWidth < insets.messageWidth - 8, 'Short tool summaries use their content width');
    assert.ok(Math.abs(insets.textAlignment) < 1 && Math.abs(insets.thoughtAlignment) < 1, 'Tool/thought text aligns with reply text');
    const outputGaps = () => page.locator('.assistant-message > .message-body').evaluate(body => {
      const blocks = [...body.children].filter(node => node.getBoundingClientRect().height > 0);
      return blocks.slice(1).map((node, index) => node.getBoundingClientRect().top - blocks[index].getBoundingClientRect().bottom);
    });
    const assertOutputGaps = async () => {
      const gaps = await outputGaps();
      assert.equal(gaps.length, 2, 'Consecutive reads collapse into one row');
      assert.equal(await page.locator('.tool-read .tool-file').count(), 2);
      assert.ok(gaps.every(gap => Math.abs(gap - 8) < 0.5), `Uniform output spacing at ${viewport.width}px: ${JSON.stringify(gaps)}`);
    };
    await assertOutputGaps();
    for (const selector of ['.tool-card-header', '.thought-block .disclosure-trigger', '.summary-card .disclosure-trigger', '.code-actions .copy-button']) {
      const control = page.locator(selector).first();
      await control.evaluate(node => node.scrollIntoView({ block: 'center', behavior: 'instant' }));
      await page.mouse.move(0, 0);
      const geometry = node => ({ left: node.offsetLeft, top: node.offsetTop, width: node.offsetWidth, height: node.offsetHeight });
      const before = await control.evaluate(geometry);
      const normal = await control.evaluate(node => getComputedStyle(node).backgroundColor);
      await control.hover();
      const hovered = await control.evaluate(node => ({ background: getComputedStyle(node).backgroundColor, left: parseFloat(getComputedStyle(node).paddingLeft), right: parseFloat(getComputedStyle(node).paddingRight) }));
      if (selector === '.code-actions .copy-button') assert.notEqual(hovered.background, normal);
      else assert.equal(hovered.background, normal, `${selector} has no hover surface`);
      assert.deepEqual(await control.evaluate(geometry), before, `${selector} must not move on hover`);
    }
    const header = page.locator('.tool-card-header').first();
    await header.evaluate(node => node.scrollIntoView({ block: 'center', behavior: 'instant' }));
    const blank = await header.evaluate(node => {
      const header = node.getBoundingClientRect(), body = node.closest('.message-body').getBoundingClientRect();
      return { x: body.right - 4, y: header.top + header.height / 2 };
    });
    await page.mouse.click(blank.x, blank.y);
    assert.notEqual(await header.getAttribute('aria-expanded'), 'true', 'Trailing whitespace does not expand tools');
    if ((await header.getAttribute('aria-expanded')) != null) {
      await header.focus();
      await page.keyboard.press('Enter');
      assert.equal(await header.getAttribute('aria-expanded'), 'true', 'Content trigger retains keyboard activation');
      await assertOutputGaps();
      await page.keyboard.press('Enter');
      assert.equal(await header.getAttribute('aria-expanded'), 'false');
    } else await assertOutputGaps();
    const thoughtTrigger = page.locator('.thought-block .disclosure-trigger').first();
    await thoughtTrigger.click();
    await assertOutputGaps();
    await thoughtTrigger.click();
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
  }
  await page.setViewportSize({ width: 1440, height: 960 });
  assert.equal(await page.locator('.user-message .message-label, .assistant-message .message-label').count(), 0);
  // Each message owns a permanent action row; revealing controls never changes geometry.
  const reply = page.locator('.assistant-message').first();
  const input = page.locator('.user-message').first();
  const replyCopy = reply.locator('.message-copy');
  await page.mouse.move(0, 0);
  await page.locator('#conversation').focus();
  const geometry = node => ({ width: node.offsetWidth, height: node.offsetHeight, top: node.offsetTop });
  const beforeHover = await reply.evaluate(geometry);
  const beforeActions = await reply.locator('.message-actions').boundingBox();
  assert.equal(await replyCopy.evaluate(node => getComputedStyle(node).opacity), '0');
  await reply.hover();
  assert.equal(await replyCopy.evaluate(node => getComputedStyle(node).opacity), '1');
  assert.equal(await input.locator('.message-copy').evaluate(node => getComputedStyle(node).opacity), '0');
  assert.deepEqual(await reply.evaluate(geometry), beforeHover);
  assert.equal((await reply.locator('.message-actions').boundingBox()).height, beforeActions.height);
  await page.mouse.move(0, 0);
  await replyCopy.focus();
  assert.equal(await replyCopy.evaluate(node => getComputedStyle(node).opacity), '1', 'Keyboard focus reveals actions');
  await page.evaluate(() => { window.copiedText = ''; navigator.clipboard.writeText = async text => window.copiedText = text; });
  await replyCopy.click();
  assert.equal(await page.evaluate(() => window.copiedText), sample);
  await input.hover();
  await input.locator('.message-copy').click();
  assert.equal(await page.evaluate(() => window.copiedText), '检查渲染效果');
  await page.setViewportSize({ width: 375, height: 812 });
  await page.mouse.move(0, 0);
  assert.equal(await replyCopy.evaluate(node => getComputedStyle(node).opacity), '1', 'Narrow/touch layouts keep copy discoverable');
  assert.ok((await reply.locator('.message-actions').boundingBox()).height >= 44);
  await page.setViewportSize({ width: 1440, height: 960 });
  // Message-flow navigation highlights the padded turn without shifting content.
  const turn = page.locator('.turn').first();
  const beforeJump = await turn.evaluate(node => ({ width: node.offsetWidth, height: node.offsetHeight }));
  await page.locator('.message-jump').first().click();
  await page.locator('.turn-highlight').waitFor();
  assert.deepEqual(await turn.evaluate(node => ({ width: node.offsetWidth, height: node.offsetHeight })), beforeJump);
  const highlight = await turn.evaluate(node => {
    const animation = node.getAnimations()[0];
    animation.pause();
    animation.currentTime = 0;
    const box = node.getBoundingClientRect();
    const first = node.querySelector('.message').getBoundingClientRect();
    const last = node.querySelector('.assistant-message').getBoundingClientRect();
    return { background: getComputedStyle(node).backgroundColor, top: first.top - box.top, bottom: box.bottom - last.bottom };
  });
  assert.notEqual(highlight.background, 'rgba(0, 0, 0, 0)');
  assert.ok(highlight.top >= 8 && highlight.bottom >= 8, 'Jump feedback surrounds the content vertically');
  await turn.evaluate(node => node.getAnimations()[0].finish());
  await page.waitForFunction(() => !document.querySelector('.turn-highlight'));
  await turn.evaluate(node => window.locatedTurn = node);
  // Both finished and interrupted navigation feedback must stay out of cached pages.
  for (const interrupt of [false, true]) {
    if (interrupt) {
      await page.locator('.message-jump').first().click();
      await turn.evaluate(node => node.getAnimations()[0].pause());
    }
    await page.locator('.new-session').first().click();
    assert.equal(await page.evaluate(() => window.locatedTurn.classList.contains('turn-highlight')), false, 'Leaving removes navigation feedback from the retained turn');
    await page.locator('[data-session="render-session"]').click();
    await turn.waitFor();
    assert.ok(await turn.evaluate(node => node === window.locatedTurn), 'Session navigation still retains the turn DOM');
    assert.equal(await turn.evaluate(node => node.classList.contains('turn-highlight') || node.getAnimations().length > 0), false, 'Returning never replays old navigation feedback');
  }
  await page.emulateMedia({ reducedMotion: 'reduce' });
  await page.locator('.message-jump').first().click();
  assert.equal(await turn.evaluate(node => node.classList.contains('turn-highlight')), false, 'Reduced-motion navigation leaves no animation state');
  await page.emulateMedia({ reducedMotion: 'no-preference' });
  for (const theme of ['light', 'dark']) {
    await setTheme(page, theme);
    await page.evaluate(() => document.querySelector('#conversation').scrollTop = 0);
    await page.screenshot({ path: new URL(`render-${theme}.png`, artifacts).pathname });
  }
  // Wide code and tables may scroll inside their own blocks, never the page.
  const long = 'very_long_column_name_'.repeat(12);
  await render(sample + `\n\n| ${long} | extra | source | result | state | owner |\n| --- | --- | --- | --- | --- | --- |\n| value | value | value | value | value | value |\n\n\`\`\`text\n${'0123456789'.repeat(30)}\n\`\`\``);
  await page.setViewportSize({ width: 375, height: 812 });
  assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
  assert.ok(await page.locator('.table-scroll').last().evaluate(node => node.scrollWidth > node.clientWidth));
  assert.ok(await page.locator('.code-block').last().evaluate(node => node.scrollWidth > node.clientWidth));
  assert.ok(await page.locator('.table-scroll, .code-block').evaluateAll(nodes => nodes.every(node => node.getBoundingClientRect().right <= innerWidth)));
  await page.locator('.table-scroll').last().focus();
  await page.keyboard.press('ArrowRight');
  await page.waitForFunction(() => [...document.querySelectorAll('.table-scroll')].at(-1).scrollLeft > 0);
  await page.evaluate(() => document.querySelector('#conversation').scrollTop = 0);
  await page.screenshot({ path: new URL('render-mobile.png', artifacts).pathname });

  // Main scrollports keep the full content width and retain native keyboard scrolling.
  const scrollport = page.locator('#conversation');
  const track = scrollport.locator('..').locator('.scroll-track');
  assert.equal(await scrollport.evaluate(node => node.offsetWidth - node.clientWidth), 0);
  await track.waitFor({ state: 'visible' });
  await scrollport.evaluate(node => node.scrollTop = 0);
  await page.waitForFunction(() => document.querySelector('#conversation').parentElement.querySelector('.scroll-thumb').getBoundingClientRect().top === document.querySelector('#conversation').getBoundingClientRect().top);
  const thumb = await track.locator('.scroll-thumb').boundingBox();
  await page.mouse.move(thumb.x + thumb.width / 2, thumb.y + thumb.height / 2);
  await page.mouse.down();
  await page.mouse.move(thumb.x + thumb.width / 2, thumb.y + thumb.height / 2 + 80, { steps: 8 });
  await page.mouse.up();
  await page.waitForFunction(() => document.querySelector('#conversation').scrollTop > 0);
  await scrollport.focus();
  await page.keyboard.press('Control+Home');
  await page.waitForFunction(() => document.querySelector('#conversation').scrollTop === 0);
  await page.keyboard.press('PageDown');
  await page.waitForFunction(() => document.querySelector('#conversation').scrollTop > 0);
  await page.emulateMedia({ reducedMotion: 'reduce' });
  assert.equal(await track.evaluate(node => getComputedStyle(node).transitionDuration), '0s');
  await page.emulateMedia({ forcedColors: 'active' });
  assert.equal(await scrollport.evaluate(node => getComputedStyle(node).scrollbarWidth), 'auto');
  assert.equal(await track.isVisible(), false, 'High contrast mode uses the system scrollbar');
  await page.emulateMedia({ reducedMotion: 'no-preference', forcedColors: 'none' });

  // Nested content consumes scrolling only while it can move in that direction.
  const lines = Array.from({ length: 80 }, (_, i) => `line ${i}`).join('\n');
  await mockConversation(page, `${'Before\n\n'.repeat(30)}| Column | Value |\n| --- | --- |\n| One | Two |\n\n\`\`\`text\nshort\n\`\`\`\n\n\`\`\`text\n${lines}\n\`\`\`\n\n${'After\n\n'.repeat(30)}`, {
    tools: [{ id: 'scroll-tool', name: 'shell', arguments: { command: lines }, result: { Ok: lines } }],
  });
  await page.reload();
  await waitForApp(page);
  await page.locator('.tool-card-header').click();
  await page.locator('.tool-output pre').waitFor();
  await page.locator('#conversation').evaluate(node => node.style.paddingBottom = '600px');
  for (const viewport of [{ width: 1440, height: 960 }, { width: 375, height: 812 }]) {
    await page.setViewportSize(viewport);
    for (const selector of ['.table-scroll', '.code-block', '.tool-card pre:visible']) {
      for (const node of await page.locator(selector).all()) {
        for (const delta of [-120, 120]) {
          await node.evaluate((node, delta) => {
            node.scrollIntoView({ block: 'center' });
            node.scrollTop = delta < 0 ? 0 : node.scrollHeight;
          }, delta);
          await node.hover();
          const before = await page.locator('#conversation').evaluate(node => node.scrollTop);
          await page.mouse.wheel(0, delta);
          await page.waitForFunction(({ before, delta }) =>
            (document.querySelector('#conversation').scrollTop - before) * delta > 0, { before, delta });
        }
        if (await node.evaluate(node => node.scrollHeight - node.clientHeight > 240)) {
          await node.evaluate(node => {
            node.scrollIntoView({ block: 'center' });
            node.scrollTop = 120;
          });
          await node.hover();
          const before = await page.locator('#conversation').evaluate(node => node.scrollTop);
          await page.mouse.wheel(0, 80);
          await page.waitForFunction(node => node.scrollTop > 120, await node.elementHandle());
          assert.equal(await page.locator('#conversation').evaluate(node => node.scrollTop), before);
        }
      }
    }
  }
  // The sidebar's ID selector must not override the shared overlay scrollbar.
  await mockConversation(page, 'Sidebar scroll review');
  await page.route('**/api/projects?**', route => route.fulfill({ json: [{
    directory: '/fixture/render', name: 'Render fixture', active_sessions: [],
    sessions: Array.from({ length: 28 }, (_, index) => ({
      session_id: index === 0 ? 'render-session' : `sidebar-${index}`,
      title: `Sidebar session ${index}`,
    })),
  }] }));
  for (const viewport of [{ width: 1440, height: 600 }, { width: 375, height: 812 }]) {
    await page.setViewportSize(viewport);
    await page.reload();
    await waitForApp(page);
    if (viewport.width < 700) await page.locator('#toggle-projects').click();
    const sidebar = page.locator('#project-list');
    const sidebarTrack = sidebar.locator('..').locator('.scroll-track');
    await page.locator('.more-sessions').click();
    await sidebarTrack.waitFor({ state: 'visible' });
    assert.equal(await sidebar.evaluate(node => getComputedStyle(node).scrollbarWidth), 'none');
    assert.equal(await sidebar.evaluate(node => node.offsetWidth - node.clientWidth), 0);
    const footerTop = await page.locator('.left-rail-footer').evaluate(node => node.getBoundingClientRect().top);
    await sidebar.evaluate(node => node.scrollTop = 0);
    await sidebar.hover();
    await page.mouse.wheel(0, 160);
    await page.waitForFunction(() => document.querySelector('#project-list').scrollTop > 0);
    assert.equal(await page.locator('.left-rail-footer').evaluate(node => node.getBoundingClientRect().top), footerTop);
    const thumb = sidebarTrack.locator('.scroll-thumb');
    const bounds = await thumb.boundingBox();
    const before = await sidebar.evaluate(node => node.scrollTop);
    await page.mouse.move(bounds.x + bounds.width / 2, bounds.y + bounds.height / 2);
    await page.mouse.down();
    await page.mouse.move(bounds.x + bounds.width / 2, bounds.y + bounds.height / 2 + 60, { steps: 8 });
    await page.mouse.up();
    await page.waitForFunction(before => document.querySelector('#project-list').scrollTop > before, before);
    await page.locator('.session-row').last().focus();
    assert.ok(await page.locator('.session-row').last().evaluate(node => {
      const row = node.getBoundingClientRect(), viewport = document.querySelector('#project-list').getBoundingClientRect();
      return row.top >= viewport.top && row.bottom <= viewport.bottom;
    }), 'Keyboard focus reveals the last sidebar session');
    await sidebar.evaluate(node => node.scrollTop = 0);
    await page.locator('.project-label').click();
    await sidebarTrack.waitFor({ state: 'hidden' });
    await page.locator('.project-label').click();
    await page.locator('.more-sessions').click();
    await sidebarTrack.waitFor({ state: 'visible' });
    await page.screenshot({ path: new URL(`sidebar-scroll-${viewport.width}.png`, artifacts).pathname });
    await page.emulateMedia({ forcedColors: 'active' });
    assert.equal(await sidebar.evaluate(node => getComputedStyle(node).scrollbarWidth), 'auto');
    assert.equal(await sidebarTrack.isVisible(), false);
    await page.emulateMedia({ forcedColors: 'none' });
  }
  assert.deepEqual(externalRequests, []);
  assert.deepEqual(fontRequests, [], "No font files are requested");
  assert.deepEqual(errors, []);
  console.log('Real Solid replies and sidebar: fonts, Markdown, nested scrolling, overlay drag, keyboard access, collapse and high contrast pass');
} finally {
  await browser.close();
}
