import assert from 'node:assert/strict';
import { test } from 'node:test';
import { launchBrowser } from './test-fixtures/browser.js';

await test('another page cannot overwrite a newer draft or restore a deleted session', async () => {
  const { browser, page, serve } = await launchBrowser('test-fixtures/recovery-browser.ts');
  try {
    await serve();
    await page.goto('https://flat.test/');
    await page.evaluate(() => {
      const frame = document.createElement('iframe');
      frame.src = '/?peer';
      document.body.append(frame);
    });
    const peer = page.frames()[1];
    await peer.waitForFunction(() => typeof window.readRecovery === 'function');
    const read = () => window.readRecovery('flatDraft', 'branch:session:main');
    const write = ({ record, text }) =>
      window.writeRecovery(record, { text, attachments: [], mode: 'followup' });
    const stale = await peer.evaluate(read);
    const record = await page.evaluate(read);
    await page.evaluate(write, { record, text: 'new' });
    await assert.rejects(peer.evaluate(write, { record: stale, text: 'old' }), /其他页面已更新/);
    const saved = await peer.evaluate(read);
    assert.equal(saved.value.text, 'new');
    await page.evaluate(() => window.forgetDeletedSessionRecovery(['session']));
    await assert.rejects(peer.evaluate(write, { record: saved, text: 'restored' }), /其他页面已更新/);
    assert.equal((await page.evaluate(read)).value, null);
  } finally {
    await browser.close();
  }
});
