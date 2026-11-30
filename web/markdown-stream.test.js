import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { mockTurnConversation, conversationTurn, messageItem, waitForApp } from './test-helpers.js';

const url = process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5194';
const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const errors = [];
const fence = (language, source) => `\`\`\`${language}\n${source}\n\`\`\``;

async function conversation(id, source) {
  const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
  page.on('pageerror', (error) => errors.push(error.message));
  const earlier = conversationTurn('earlier');
  const turn = conversationTurn(id, { parent: { kind: 'end_of_turn', turn_id: earlier.id }, running: true });
  const item = messageItem(id, `${id}-text`, 0, source, {}, 'temporary');
  const fixture = await mockTurnConversation(page, {
    turns: [earlier, turn],
    items: [messageItem(earlier.id, 'earlier-text', 0, 'Earlier completed reply'), item],
  });
  await page.goto(url);
  await waitForApp(page);
  const root = page.locator(`[data-turn="${id}"]`);
  await root.locator('.markdown').waitFor();
  return {
    page,
    root,
    update(text, complete = false) {
      item.body.content[0].text = text;
      if (complete) item.durability = 'confirmed';
      fixture.event({ kind: 'item_update', update: { session_id: 'render-session', turn_id: id, item } });
      if (complete) {
        const state = conversationTurn(id, { parent: turn.state.parent }).state;
        fixture.event({
          kind: 'turn_update',
          update: {
            session_id: 'render-session',
            turn_id: id,
            state,
            has_output: true,
            copy_item_id: item.id,
          },
        });
      }
    },
  };
}

// Record intermediate removals too: matching final markup alone misses a rebuild.
async function retainPrefix(root, selectors) {
  await root.evaluate((host, selectors) => {
    const nodes = selectors.map((selector) => {
      const node = host.querySelector(selector);
      if (!node) throw new Error(`Missing retained node: ${selector}`);
      return node;
    });
    const text = nodes[0].firstChild;
    if (!(text instanceof Text)) throw new Error('Selected prefix must be a text node');
    const range = document.createRange();
    range.setStart(text, 0);
    range.setEnd(text, Math.min(6, text.length));
    const selection = getSelection();
    selection.removeAllRanges();
    selection.addRange(range);
    const focused = host.contains(document.activeElement) ? document.activeElement : null;
    window.markdownRetention = {
      nodes,
      focused,
      focusLost: false,
      selectors,
      text: selection.toString(),
      anchor: selection.anchorNode,
      anchorOffset: selection.anchorOffset,
      focus: selection.focusNode,
      focusOffset: selection.focusOffset,
      removed: false,
    };
    focused?.addEventListener(
      'focusout',
      () => {
        window.markdownRetention.focusLost = true;
      },
      { once: true },
    );
    // Connected moveBefore relocations produce removal records without disconnecting
    // the node; a true removal is still a regression even if final markup matches.
    const observer = new MutationObserver((records) => {
      if (
        records.some((record) =>
          [...record.removedNodes].some((removed) =>
            nodes.some((node) => (removed === node || removed.contains(node)) && !node.isConnected),
          ),
        )
      )
        window.markdownRetention.removed = true;
    });
    observer.observe(host, { childList: true, subtree: true });
  }, selectors);
}

async function assertRetained(root) {
  assert.deepEqual(
    await root.evaluate((host) => {
      const saved = window.markdownRetention;
      const selection = getSelection();
      return {
        nodes: saved.nodes.every(
          (node, index) => node.isConnected && node === host.querySelector(saved.selectors[index]),
        ),
        removed: saved.removed,
        focus: !saved.focusLost && (!saved.focused || document.activeElement === saved.focused),
        selection:
          selection.toString() === saved.text &&
          selection.anchorNode === saved.anchor &&
          selection.anchorOffset === saved.anchorOffset &&
          selection.focusNode === saved.focus &&
          selection.focusOffset === saved.focusOffset,
      };
    }),
    { nodes: true, removed: false, focus: true, selection: true },
    'Stable Markdown nodes and the exact selected prefix survive every update',
  );
}

try {
  {
    const source = `Stable paragraph for selection.\n\n${fence('javascript', 'const answer = 42;')}\n\nGrowing tail`;
    const { page, root, update } = await conversation('markdown-prefix', source);
    await root.locator('code[data-language="javascript"] span[style]').first().waitFor();
    await root.locator('[data-copy-code]').focus();
    await retainPrefix(root, ['.markdown p', '.code-card', '.code-card code', '[data-copy-code]']);
    update(`${source} appended`);
    await root.getByText('Growing tail appended', { exact: true }).waitFor();
    await assertRetained(root);
    update(`${source} appended\n\nFinal paragraph.`, true);
    await root.getByText('Final paragraph.', { exact: true }).waitFor();
    await root.locator('.message-actions').waitFor({ state: 'attached' });
    await assertRetained(root);
    assert.equal(await root.locator('.code-card code').textContent(), 'const answer = 42;');
    assert.equal(
      await root.locator('[data-copy-code]').evaluate((node) => node === document.activeElement),
      true,
      'Streaming and completion preserve the focused copy control',
    );
    await page.close();
  }

  {
    const source = 'Stable code prefix.\n\n```javascript\nconst answer = 42;\n';
    const { page, root, update } = await conversation('markdown-code-growth', source);
    await root.locator('code span[style]').first().waitFor();
    await retainPrefix(root, ['code span[style]', '.code-card', 'code', '[data-copy-code]']);
    const growing = `${source}const next = answer + 1;\n`;
    update(growing);
    await root.locator('code span[style]').filter({ hasText: 'next' }).waitFor();
    await assertRetained(root);
    update(`${growing}\`\`\`\n\nFinished code.`, true);
    await root.getByText('Finished code.', { exact: true }).waitFor();
    await assertRetained(root);
    await page.close();
  }

  {
    const diagram = 'flowchart LR\n  A[Start] --> B[Done]';
    const open = `Stable diagram prefix.\n\n\`\`\`mermaid\n${diagram}`;
    const { page, root, update } = await conversation('markdown-diagram', open);
    await root.locator('code[data-language="mermaid"]').waitFor();
    assert.equal(await root.locator('.mermaid-diagram').count(), 0, 'An open fence stays as source');
    const closed = `${open}\n\`\`\`\n\nThe same Text is still streaming`;
    update(closed);
    await root.locator('.mermaid-diagram').waitFor();
    assert.equal(
      await root.locator('.message-actions').count(),
      0,
      'A closed Mermaid fence renders before its containing Text completes',
    );
    const card = root.locator('.code-card');
    await card.getByRole('button', { name: '显示 Mermaid 源码' }).click();
    assert.equal(await card.locator('.code-block').isVisible(), true);
    await page.evaluate(() =>
      Object.defineProperty(navigator, 'clipboard', {
        configurable: true,
        value: { writeText: async (text) => (window.markdownCopied = text) },
      }),
    );
    await card.getByRole('button', { name: '复制代码' }).click();
    assert.equal(await page.evaluate(() => window.markdownCopied), diagram);
    await retainPrefix(root, [
      '.markdown p',
      '.code-card',
      '.mermaid-diagram',
      '.mermaid-toggle',
      '[data-copy-code]',
    ]);
    update(`${closed} with an appended suffix.`);
    await root
      .getByText('The same Text is still streaming with an appended suffix.', { exact: true })
      .waitFor();
    await assertRetained(root);
    assert.equal(await card.locator('.code-block').isVisible(), true, 'Source mode survives append');
    assert.equal(await card.locator('.mermaid-diagram').isVisible(), false);
    update(`${closed} with an appended suffix.`, true);
    await root.locator('.message-actions').waitFor({ state: 'attached' });
    await assertRetained(root);
    assert.equal(await card.locator('.code-block').isVisible(), true, 'Source mode survives completion');
    await page.evaluate(() => getSelection().removeAllRanges());
    await card.getByRole('button', { name: '显示 Mermaid 图表' }).click();
    assert.equal(await card.locator('.mermaid-diagram').isVisible(), true);
    assert.equal(await card.locator('.code-block').isVisible(), false);
    await page.close();
  }

  {
    let source = 'Stable structures.\n\nRead [guide][docs].\n\n| Feature | State |';
    const { page, root, update } = await conversation('markdown-structures', source);
    assert.equal(await root.locator('table').count(), 0);
    await retainPrefix(root, ['.markdown p']);
    source += '\n| --- | --- |\n| Streaming | Ready |\n\n- First item';
    update(source);
    await root.locator('table tbody td').first().waitFor();
    assert.deepEqual(await root.locator('table th').allTextContents(), ['Feature', 'State']);
    assert.deepEqual(await root.locator('table td').allTextContents(), ['Streaming', 'Ready']);
    await root.getByText('First item', { exact: true }).waitFor();
    await assertRetained(root);
    source += '\n- Second item\n  - Nested item\n\n1. Ordered first\n2. Ordered second';
    update(source);
    await root.locator('ul ul li').waitFor();
    assert.equal(await root.locator('ul ul li').textContent(), 'Nested item');
    assert.deepEqual(await root.locator('ol > li').allTextContents(), ['Ordered first', 'Ordered second']);
    await assertRetained(root);
    assert.equal(await root.locator('a').count(), 0, 'An unresolved reference is not an active link');
    source += '\n\n[docs]: https://example.com/streaming "Streaming guide"\n\nReference resolved.';
    update(source);
    const link = root.getByRole('link', { name: 'guide', exact: true });
    await link.waitFor();
    assert.equal(await link.getAttribute('href'), 'https://example.com/streaming');
    assert.equal(await link.getAttribute('title'), '在侧栏预览网页');
    await assertRetained(root);
    update(source, true);
    await root.locator('.message-actions').waitFor({ state: 'attached' });
    await assertRetained(root);
    assert.equal(await root.locator('table tbody tr').count(), 1);
    assert.equal(await root.locator('ul ul li').textContent(), 'Nested item');
    await page.close();
  }

  {
    // A fresh page gives this race its own unloaded renderer and async queue.
    const { page, root, update } = await conversation('markdown-replacement', 'Preparing diagram.');
    let releaseRenderer;
    const gate = new Promise((resolve) => (releaseRenderer = resolve));
    let rendererRequested;
    const requested = new Promise((resolve) => (rendererRequested = resolve));
    await page.route('**/mermaid-frame.html', async (route) => {
      rendererRequested();
      await gate;
      await route.continue();
    });
    const oldSource = fence('mermaid', 'flowchart LR\n  A[STALE] --> B[Old]');
    const replacement = `${fence('mermaid', 'flowchart LR\n  A[FRESH] --> B[New]')}\n\nReplacement tail.`;
    try {
      update(`${oldSource}\n\nOld tail.`);
      // The renderer request proves the old source started work, without a timing sleep.
      await Promise.race([
        requested,
        page.waitForRequest((request) => new URL(request.url()).pathname === '/mermaid-frame.html'),
      ]);
      await root.evaluate((host) => {
        window.markdownStaleDiagram = false;
        const check = (node) => {
          if (!(node instanceof Element)) return;
          const images = node.matches('.mermaid-diagram')
            ? [node]
            : node.querySelectorAll('.mermaid-diagram');
          for (const image of images)
            if (decodeURIComponent(image.getAttribute('src') || '').includes('STALE'))
              window.markdownStaleDiagram = true;
        };
        new MutationObserver((records) => {
          for (const record of records) {
            check(record.target);
            for (const node of record.addedNodes) check(node);
          }
        }).observe(host, { childList: true, subtree: true, attributes: true, attributeFilter: ['src'] });
      });
      update(replacement);
      await root.getByText('Replacement tail.', { exact: true }).waitFor();
    } finally {
      releaseRenderer();
    }
    await page.waitForFunction(() => {
      const image = document.querySelector('[data-turn="markdown-replacement"] .mermaid-diagram');
      return image && decodeURIComponent(image.src).includes('FRESH');
    });
    assert.equal(
      await page.evaluate(() => window.markdownStaleDiagram),
      false,
      'Old async output never mounts',
    );
    assert.equal(await root.locator('code').textContent(), 'flowchart LR\n  A[FRESH] --> B[New]');
    assert.equal(await root.locator('.mermaid-error').count(), 0);
    assert.equal(await root.locator('.mermaid-diagram').count(), 1);
    update(fence('javascript', 'const changed = true;'));
    await root.locator('code[data-language="javascript"] span[style]').first().waitFor();
    assert.equal(await root.locator('.mermaid-diagram').count(), 0);
    assert.equal(await root.getByRole('button', { name: '复制代码' }).count(), 1);
    update(`${replacement}\n\nChanged back.`);
    await root.locator('.mermaid-diagram').waitFor();
    assert.equal(await root.locator('code').textContent(), 'flowchart LR\n  A[FRESH] --> B[New]');
    await page.close();
  }

  assert.deepEqual(errors, []);
  console.log(
    'Markdown same-Text streaming, completion, DOM/selection continuity, Mermaid controls, structures, references and stale work pass',
  );
} finally {
  await browser.close();
}
