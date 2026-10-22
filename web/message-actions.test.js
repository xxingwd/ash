import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { makeMessage, textPart, toolPart, zeroUsage, mockConversation, waitForApp } from './test-helpers.js';

const browser = await chromium.launch({
  executablePath: process.env.ASH_WEB_BROWSER_PATH,
  args: ['--no-sandbox'],
});
const page = await browser.newPage({ viewport: { width: 1440, height: 960 } });
const errors = [];
page.on('pageerror', (error) => errors.push(error.message));
const frames = () =>
  page.evaluate(() => new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve))));
const copyButtons = () => page.locator('#conversation .assistant-message > .message-actions > button[aria-label="复制"]');
const text=(value,id='text')=>textPart(id,value);
const tool=toolPart({id:'review-tool',name:'bash',arguments:{command:'pwd'},result:{kind:'ok',text:'tool result',attachments:[],messages:[]}});
try {
 const fixture=await mockConversation(page,'Earlier reply',{thought:'Earlier thought'});
 await page.goto(process.env.ASH_WEB_TEST_URL||'http://127.0.0.1:5207');await waitForApp(page);
 await page.evaluate(()=>Object.defineProperty(navigator,'clipboard',{configurable:true,value:{writeText:async value=>{window.copiedMessage=value;}}}));
 let parent='output-entry';
 const output=(id,parts,running=false)=>{const message=makeMessage(id,'render-session',parts,{parent_id:parent,...(running?{execution:{kind:'running',started_at:'',usage:zeroUsage}}:{})});parent=id;return message;};
 const emit=async message=>{fixture.emit(message);await frames();assert.equal(await page.locator('#conversation .step-actions:empty,#conversation .message-actions:empty').count(),0);assert.ok(await page.locator('#conversation .assistant-message>.message-actions').count()<=1);};
 const latestMessage=output('latest',[text('Intermediate text','middle'),text('Final answer'),tool]);await emit(latestMessage);
 const latest=page.locator('#message-latest .assistant-message');await latest.waitFor();
 assert.equal(await copyButtons().count(),1);assert.equal(await page.locator('#message-output-entry .message-actions').count(),0);
 const initialBox=await latest.boundingBox();await latest.hover();await copyButtons().click();assert.equal(await page.evaluate(()=>window.copiedMessage),'Final answer','Copy uses the last Text');
 await copyButtons().focus();await page.keyboard.press('Enter');assert.equal(await page.evaluate(()=>window.copiedMessage),'Final answer');
 await page.locator('#message-input').focus();
 const originalText=await latest.locator('[data-step="text"] .markdown p').first().elementHandle();
 const live=output('live',[text('Streaming prefix','live-text')],true);await emit(live);await page.getByText('Streaming prefix',{exact:true}).waitFor();
 const liveMessage=page.locator('#message-live .assistant-message');
 assert.equal(await copyButtons().count(),0,'A running reply has no action bar');
 assert.equal(await liveMessage.locator('.message-actions').count(),0);
 assert.equal(await liveMessage.evaluate(node=>getComputedStyle(node).paddingBottom),'0px','A running reply does not reserve action-bar space');
 assert.deepEqual(await latest.boundingBox(),initialBox);assert.ok(await originalText.evaluate(n=>n.isConnected));
 const stable=await page.locator('#message-live .markdown p').elementHandle();
 await stable.evaluate(node=>{const range=document.createRange();range.setStart(node.firstChild,0);range.setEnd(node.firstChild,9);getSelection().removeAllRanges();getSelection().addRange(range);});
 live.parts=[text('Streaming prefix extended','live-text'),text('Newest streaming text','next-text')];await emit(live);await page.getByText('Newest streaming text',{exact:true}).waitFor();assert.ok(await stable.evaluate(n=>n.isConnected));
 assert.equal(await page.evaluate(()=>getSelection().toString()),'Streaming','Appending a new Text preserves the selected prefix');
 await page.evaluate(()=>getSelection().removeAllRanges());
 assert.equal(await copyButtons().count(),0,'Streaming updates do not mount the action bar');
 live.parts=[text('Streaming prefix extended','live-text')];await emit(live);await page.getByText('Newest streaming text',{exact:true}).waitFor({state:'detached'});assert.ok(await stable.evaluate(n=>n.isConnected),'Full replacement removes only the temporary tail');
 live.execution={...live.execution,kind:'finished',finished_at:'',result:{kind:'stopped',reason:'end_turn'}};await emit(live);await page.locator('#message-live').getByText('Worked',{exact:true}).waitFor();
 assert.equal(await copyButtons().count(),1,'Completion mounts the action bar once');
 assert.ok(await stable.evaluate(n=>n.isConnected),'Completion keeps the streamed text node');
 await liveMessage.hover();await copyButtons().click();assert.equal(await page.evaluate(()=>window.copiedMessage),'Streaming prefix extended');
 live.execution={...live.execution,kind:'finished',finished_at:'',result:{kind:'cancelled'}};live.parts=[];await emit(live);await page.getByText('Cancel',{exact:true}).waitFor();assert.equal(await copyButtons().count(),0,'An empty cancellation has no action bar');
 await emit(output('empty-last-text',[text('Do not fall back','first'),text('')]));assert.equal(await copyButtons().count(),0);
 await emit(output('whitespace-last-text',[text('Do not fall back','first-space'),text(' \n ')]));assert.equal(await copyButtons().count(),0);
 await emit(output('tool-only',[tool]));assert.equal(await copyButtons().count(),0);
 await emit(output('visual-check',[text('Review reply'),{...tool,id:'visual-tool'}]));
 await page.locator('#message-visual-check .assistant-message').scrollIntoViewIfNeeded();
  const artifacts = new URL('../tmp/ui-review/', import.meta.url);
  await mkdir(artifacts, { recursive: true });
  for (const width of [1440, 375, 320]) {
    await page.setViewportSize({ width, height: 812 });
    for (const scheme of ['light', 'dark']) {
      await page.emulateMedia({ colorScheme: scheme, reducedMotion: 'reduce' });
      await page.mouse.move(0, 0);
      await page.locator('#message-input').focus();
      await frames();
      const message = page.locator('#message-visual-check .assistant-message');
      await message.scrollIntoViewIfNeeded();
      await frames();
      const bounds = await message.boundingBox();
      await message.hover();
      const hovered = await message.boundingBox();
      assert.equal(hovered.height, bounds.height, 'Footer keeps its height across themes and viewports');
      assert.equal(hovered.width, bounds.width);
      assert.equal(await page.evaluate(() => document.documentElement.scrollWidth > innerWidth), false);
      assert.equal(await copyButtons().count(), 1);
      if (width < 1050) {
        const button = await copyButtons().boundingBox();
        assert.ok(button.width >= 44 && button.height >= 44);
      }
      await page.screenshot({ path: new URL(`message-actions-${width}-${scheme}.png`, artifacts).pathname });
    }
  }
  const touchPage = await browser.newPage({
    viewport: { width: 375, height: 812 },
    hasTouch: true,
    isMobile: true,
  });
  touchPage.on('pageerror', (error) => errors.push(error.message));
  await mockConversation(touchPage, 'Touch reply');
  await touchPage.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:5207');
  await waitForApp(touchPage);
  await touchPage.locator('#message-output-entry .message-actions button[aria-label="复制"]').waitFor();
  await touchPage.evaluate(() =>
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: {
        writeText: async (value) => {
          window.copiedMessage = value;
        },
      },
    }),
  );
  const touchCopy = touchPage.locator('#message-output-entry .message-actions button[aria-label="复制"]');
  assert.equal(
    await touchCopy.evaluate((node) => getComputedStyle(node).opacity),
    '1',
    'Devices without hover expose the copy action directly',
  );
  await touchCopy.tap();
  assert.equal(await touchPage.evaluate(() => window.copiedMessage), 'Touch reply');
  await touchPage.close();
  assert.deepEqual(errors, []);
  console.log(
    'Message copy ownership, no empty bars, running replies hide actions until completion, last Text, hover, stable height, preview content, keyboard and responsive geometry pass',
  );
} finally {
  await browser.close();
}
