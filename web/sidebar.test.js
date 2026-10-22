import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { mkdir } from 'node:fs/promises';
import { makeSession, mockRpc, waitForApp } from './test-helpers.js';

const browser = await chromium.launch({executablePath:process.env.ASH_WEB_BROWSER_PATH,args:['--no-sandbox']});
const page = await browser.newPage({viewport:{width:1440,height:960}}), errors=[];
page.on('pageerror',error=>errors.push(error.message));
const project={id:'agent-project',directory:'/fixture/agents',name:'Ash',archived:false};
const sessions=[
  makeSession('root',project.id,{title:'实现侧栏'}),
  makeSession('child',project.id,{parent_id:'root',root_id:'root',name:'atlas',title:'检查布局'}),
  makeSession('sibling',project.id,{parent_id:'root',root_id:'root',name:'sage',title:'检查交互'}),
  makeSession('grandchild',project.id,{parent_id:'child',root_id:'root',name:'nova',title:'验证键盘操作'}),
  makeSession('other',project.id,{title:'独立会话'}),
];
let registration=0, navigations=0, projectSubscription;
const sockets=await mockRpc(page,call=>{
  if(call.method==='initialize')return {protocol_version:1};
  if(call.method==='model/list')return {current:'fixture/coding',choices:[{id:'fixture/coding',name:'Fixture',provider:'fixture',current:true,recent:true}]};
  if(call.method==='subscription/unsubscribe')return null;
  if(call.method==='subscription/subscribe'){
    const scope=call.params.scope,id=String(++registration);
    if(scope.kind==='project')projectSubscription=id;
    if(scope.kind==='session')navigations++;
    return {subscription_id:id,snapshot:{scope,projects:scope.kind==='projects'?[project]:[],sessions:scope.kind==='projects'?[]:scope.kind==='session'?sessions.filter(s=>s.id===scope.session_id):sessions,messages:[],branches:[]}};
  }
  throw new Error(`Unexpected sidebar RPC: ${call.method}`);
});
await page.addInitScript(project=>{
  if(window.top!==window)return;
  if(!localStorage.getItem('ash.last-session'))localStorage.setItem('ash.last-session',JSON.stringify({project:project.id,id:'root'}));
},project);
const row=id=>page.locator(`.session-row[data-session="${id}"]`);
const toggle=id=>row(id).locator('..').locator('.agent-expand');
const children=id=>page.locator(`#session-agents-${id}`);
const selected=id=>page.waitForFunction(id=>document.querySelector(`.session-row[data-session="${id}"]`)?.getAttribute('aria-current')==='true',id);
async function checkPlusButtons(){
  const geometry=await page.locator('.sidebar-add').evaluateAll(nodes=>nodes.map(node=>{const box=node.getBoundingClientRect(),icon=node.querySelector('svg'),style=getComputedStyle(icon);return {width:box.width,height:box.height,right:box.right,iconWidth:icon.getBoundingClientRect().width,stroke:style.strokeWidth};}));
  assert.equal(geometry.length,2);
  assert.deepEqual(geometry[0],geometry[1],'Project and new-session plus buttons share size, icon stroke and alignment');
  const visibility=()=>page.locator('.sidebar-add').evaluateAll(nodes=>nodes.map(node=>{const style=getComputedStyle(node);return {opacity:style.opacity,events:style.pointerEvents};}));
  if(page.viewportSize().width>1050){
    assert.deepEqual(await visibility(),[{opacity:'0',events:'none'},{opacity:'0',events:'none'}],'Plus buttons stay hidden until their heading is hovered');
    await page.locator('.rail-heading').hover();
    assert.deepEqual(await visibility(),[{opacity:'1',events:'auto'},{opacity:'0',events:'none'}]);
    await page.locator('.project-heading').first().hover();
    assert.deepEqual(await visibility(),[{opacity:'0',events:'none'},{opacity:'1',events:'auto'}]);
    await page.mouse.move(0,0);
    await page.locator('.new-session').first().focus();
    assert.equal((await visibility())[1].opacity,'1','Keyboard focus keeps the new-session action visible');
    await page.evaluate(()=>document.activeElement?.blur());
  }else{
    assert.deepEqual(await visibility(),[{opacity:'1',events:'auto'},{opacity:'1',events:'auto'}],'Narrow and touch layouts keep plus buttons available');
  }
}
try{
  await page.goto(process.env.ASH_WEB_TEST_URL||'http://127.0.0.1:5178');await waitForApp(page);await selected('root');
  assert.equal(await children('root').isVisible(),false,'Child Agents start collapsed');
  assert.equal(await toggle('other').count(),0,'Leaf sessions have no expansion control');
  assert.deepEqual(await page.locator('.session-list').evaluate(node=>{const s=getComputedStyle(node);return {indent:s.paddingLeft,border:s.borderLeftWidth,margin:s.marginLeft};}),{indent:'6px',border:'0px',margin:'0px'});
  await checkPlusButtons();
  await row('root').click();await selected('root');
  assert.equal(await children('root').isVisible(),false,'Clicking the session title does not expand Agents');
  const before=navigations;
  await toggle('root').click();await row('child').waitFor();
  assert.equal(navigations,before,'Expansion never switches the active session');
  assert.equal(await row('grandchild').isVisible(),false,'Nested Agents remain collapsed');
  await row('child').click();await selected('child');
  assert.equal(await toggle('root').getAttribute('aria-expanded'),'true');
  assert.equal(await toggle('child').getAttribute('aria-expanded'),'false','Selecting an Agent does not expand its children');
  await toggle('child').focus();await page.keyboard.press('Space');await row('grandchild').waitFor();
  await toggle('child').hover();
  const controls=await page.evaluate(()=>['.new-session','.agent-expand'].flatMap(selector=>[...document.querySelectorAll(selector)].map(node=>{
    const box=node.getBoundingClientRect(),icon=node.querySelector('svg'),style=getComputedStyle(node);
    return {selector,width:box.width,height:box.height,padding:style.padding,icon:icon.getBoundingClientRect().width,stroke:getComputedStyle(icon).strokeWidth};
  })));
  assert.equal(controls.length,3);
  assert.deepEqual(controls[1],{...controls[0],selector:'.agent-expand'},'Root Agent expand matches the project plus button');
  assert.deepEqual(controls[2],{...controls[0],selector:'.agent-expand'},'Nested Agent expand matches the project plus button');
  assert.equal(await toggle('child').evaluate(node=>getComputedStyle(node).backgroundColor),'rgba(0, 0, 0, 0)','Agent expand hover does not paint a button box');
  await row('grandchild').click();await selected('grandchild');
  await page.reload();await waitForApp(page);await selected('grandchild');
  assert.equal(await toggle('root').getAttribute('aria-expanded'),'true','Reload reveals the selected Agent ancestry');
  assert.equal(await toggle('child').getAttribute('aria-expanded'),'true');
  await toggle('root').click();
  const late=makeSession('late',project.id,{parent_id:'root',root_id:'root',name:'echo',title:'新增子任务'});
  sessions.push(late);
  for(const socket of sockets)socket.send(JSON.stringify({jsonrpc:'2.0',method:'event',params:{subscription_id:projectSubscription,event:{kind:'session',view:late}}}));
  await page.waitForFunction(()=>document.querySelector('.session-row[data-session="root"]').parentElement.querySelector('.agent-expand').title.includes('3'));
  assert.equal(await toggle('root').getAttribute('aria-expanded'),'false','Live status changes preserve deliberate collapse');
  await toggle('root').click();await row('late').waitFor();
  await mkdir(new URL('../tmp/ui-review/',import.meta.url),{recursive:true});
  await page.screenshot({path:new URL('../tmp/ui-review/sidebar-agents-desktop.png',import.meta.url).pathname});
  await toggle('root').click();
  await page.setViewportSize({width:375,height:812});await page.locator('#toggle-projects').click();
  await page.locator('.drawer-projects').waitFor();await checkPlusButtons();
  const mobile=await toggle('root').boundingBox();assert.ok(mobile.width>=44&&mobile.height>=44);
  const mobileBefore=navigations;
  await toggle('root').click();await row('child').waitFor();
  assert.equal(navigations,mobileBefore);
  assert.equal(await page.locator('.drawer-projects').isVisible(),true,'Expanding Agents keeps the mobile drawer open');
  assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth>innerWidth),false);
  await page.screenshot({path:new URL('../tmp/ui-review/sidebar-agents-mobile.png',import.meta.url).pathname});
  assert.deepEqual(errors,[]);
  console.log('Compact borderless sidebar, consistent plus buttons, explicit nested Agent expansion, selection/reload/live updates, keyboard and mobile targets pass');
}finally{await browser.close();}
