import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { mockConversation, waitForApp, setTheme } from './test-helpers.js';
const browser=await chromium.launch({executablePath:process.env.ASH_WEB_BROWSER_PATH,args:['--no-sandbox']});
const page=await browser.newPage({viewport:{width:1440,height:960}}), errors=[];
page.on('pageerror',e=>errors.push(e.message));
async function checkSteps() {
 const layout=await page.locator('.conversation-step').evaluateAll(nodes=>nodes.map(node=>{const box=node.getBoundingClientRect(),style=getComputedStyle(node);return {kind:node.dataset.step,left:box.left,top:box.top,bottom:box.bottom,background:style.backgroundColor,border:style.borderWidth,padding:style.padding};}));
 assert.ok(layout.length>=5);
 for(let index=0;index<layout.length;index++){
  const step=layout[index];
  assert.equal(step.left,layout[0].left,'Step containers keep the same reading column');
  assert.equal(step.background,'rgba(0, 0, 0, 0)','Step containers add no card surface');
  assert.equal(step.border,'0px');assert.equal(step.padding,'0px');
  if(index)assert.ok(step.top>=layout[index-1].bottom+7,'Steps retain compact spacing without overlap');
 }
 assert.equal(await page.locator('#conversation :is(.message-label,.message-body,.ash-logo,article)').count(),0,'The transcript has no message headers, avatars or cards');
 assert.ok(await page.locator('.user-step > .step-content > .prose').count(), 'User input keeps its original plain text presentation');
 const user=await page.locator('.user-step').evaluate(node=>{const box=node.getBoundingClientRect(),content=node.querySelector('.step-content'),bubble=content.getBoundingClientRect(),actions=node.querySelector('.step-actions').getBoundingClientRect(),style=getComputedStyle(content);return {right:Math.abs(box.right-bubble.right),width:bubble.width/box.width,background:style.backgroundColor,radius:style.borderRadius,actionsBelow:actions.top>=bubble.bottom};});
 assert.ok(user.right<1&&user.width<=0.901,'User bubbles align right and stay within 90% of the reading column');
 assert.notEqual(user.background,'rgba(0, 0, 0, 0)');assert.equal(user.radius,'8px');
 assert.equal(user.actionsBelow,true,'User copy and recall actions sit below the bubble');
 assert.ok(await page.locator('.conversation-step:not(.user-step) > .step-content').evaluateAll(nodes=>nodes.every(node=>{const style=getComputedStyle(node);return style.backgroundColor==='rgba(0, 0, 0, 0)'&&style.padding==='0px';})),'Assistant Steps remain flat');
}
try {
 const fixture=await mockConversation(page,'# Heading\n\n正文 **bold** `inline`\n\n| Column | Value |\n|---|---|\n| one | two |\n\n```rust\nfn main() { println!("Ash"); }\n```\n\n<script>window.ashXss=true</script>',{thought:'Thinking **carefully**',summary:'Previous context',tools:[{id:'tool',name:'bash',arguments:{command:'pwd'},result:{kind:'ok',text:'done',attachments:[],messages:[]}}]});
 await page.goto(process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092');await waitForApp(page);
 await page.waitForFunction(()=>document.querySelector('.code-block span[style]'));
 assert.deepEqual(await page.locator('.conversation-step').evaluateAll(nodes=>nodes.map(node=>node.dataset.step)),['input','thought','text','tool','summary']);
 await checkSteps();
 assert.equal(await page.evaluate(()=>window.ashXss),undefined);
 await page.evaluate(()=>Object.defineProperty(navigator,'clipboard',{configurable:true,value:{writeText:async text=>{window.copiedStep=text;}}}));
 await page.locator('#entry-output-entry .assistant-message').hover();
 await page.locator('#entry-output-entry .message-actions').getByRole('button',{name:'复制',exact:true}).click();
 assert.ok((await page.evaluate(()=>window.copiedStep)).startsWith('# Heading'),'The AI footer copies the final Text');
 await page.locator('.user-step').hover();
 await page.locator('.conversation-step[data-step="input"] > .step-actions').getByRole('button',{name:'复制',exact:true}).click();
 assert.equal(await page.evaluate(()=>window.copiedStep),'检查渲染效果','Input actions stay attached to their Step');
 const code=await page.locator('.code-block code').elementHandle();await setTheme(page,'dark');assert.ok(await code.evaluate(n=>n.isConnected));
 await page.locator('.tool-card-header button.tool-name').click();assert.equal(await page.locator('.tool-output pre').innerText(),'done');
 assert.match(await page.locator('.tool-input pre').innerText(),/pwd/);
 for(const width of [1440,375,320]){await page.setViewportSize({width,height:812});assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth>innerWidth),false);await checkSteps();}
 const preview={session_id:'render-session',turn_id:'live-turn',entry_id:'live-entry',text:'Stable prefix',thought:'',tool:null,truncated:false};
 const emit=event=>{for(const socket of fixture.sockets)socket.send(JSON.stringify({jsonrpc:'2.0',method:'event',params:{subscription_id:'3',event}}));};
 emit({kind:'preview',preview:{...preview,text:''}});
 await page.waitForFunction(()=>document.querySelector('#entry-live-entry'));
 assert.equal(await page.locator('#entry-live-entry .conversation-step').count(),0,'An empty preview adds no blank Step or spacing');
 emit({kind:'preview',preview});await page.locator('#entry-live-entry [data-step="text"] .markdown p').waitFor();
 await checkSteps();
 await page.locator('#entry-live-entry [data-step="text"] .markdown p').evaluate(n=>window.prefixNode=n);
 emit({kind:'preview',preview:{...preview,text:'Stable prefix with suffix'}});
 await page.getByText('Stable prefix with suffix',{exact:true}).waitFor();
 assert.ok(await page.evaluate(()=>window.prefixNode===document.querySelector('#entry-live-entry [data-step="text"] .markdown p')),'Streaming keeps prefix DOM');
 emit({kind:'preview',preview:{...preview,text:'Stable prefix with suffix',thought:'Read project first',tool:{name:'bash',arguments:{command:'pwd'}}}});
 await page.locator('#entry-live-entry .tool-card-header').waitFor();
 assert.deepEqual(await page.locator('#entry-live-entry .conversation-step').evaluateAll(nodes=>nodes.map(node=>node.dataset.step)),['thought','text','tool']);
 assert.equal(await page.locator('#entry-live-entry .tool-card-body').isVisible(),false,'Streaming tool payloads stay behind the tool disclosure');
 assert.ok(await page.evaluate(()=>window.prefixNode===document.querySelector('#entry-live-entry [data-step="text"] .markdown p')),'Adding neighboring Steps preserves the streaming text node');
 await checkSteps();
 emit({kind:'entry',entry:{id:'live-entry',session_id:'render-session',created_at:'',discarded_at:null,body:{kind:'output',turn_id:'live-turn',history_seq:'4',items:[{kind:'text',text:'Confirmed once'}]}}});
 await page.getByText('Confirmed once',{exact:true}).waitFor();assert.equal(await page.locator('#entry-live-entry').count(),1);
 assert.equal(await page.locator('#entry-live-entry').getAttribute('aria-busy'),'false');
 await checkSteps();
 assert.deepEqual(errors,[]);console.log('Typed entries, safe Markdown, code highlighting, tool details, responsive layout, stable streaming DOM and identity-based commit replacement pass');
} finally {await browser.close();}
