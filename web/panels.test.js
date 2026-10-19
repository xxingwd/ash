import { chromium } from 'playwright';
import assert from 'node:assert/strict';
import { mkdir,writeFile } from 'node:fs/promises';
import { mockConversation,waitForApp,rpcCall } from './test-helpers.js';
const directory=process.env.ASH_WEB_TEST_PROJECT, base=process.env.ASH_WEB_TEST_URL || 'http://127.0.0.1:8092';
assert.ok(directory?.startsWith('/tmp/'));
await mkdir(`${directory}/panel-fixture`,{recursive:true});await writeFile(`${directory}/panel-fixture/note.txt`,'Independent file\n');
await rpcCall(base,'project/create',{directory});
const browser=await chromium.launch({executablePath:process.env.ASH_WEB_BROWSER_PATH,args:['--no-sandbox']});
const page=await browser.newPage({viewport:{width:1440,height:960}}),errors=[];
page.on('pageerror',e=>errors.push(e.message));
try {
 await mockConversation(page,'File: `panel-fixture/note.txt`\n\nWebsite: https://example.invalid/document',{directory});
 await page.route('https://example.invalid/document',r=>r.fulfill({contentType:'text/html',body:'<h1>Bound browser</h1>'}));
 await page.goto(base);await waitForApp(page);
 const tab=name=>page.getByRole('tab',{name,exact:true});
 await tab('文件').click();await page.getByRole('treeitem',{name:'panel-fixture',exact:true}).click();await page.getByRole('treeitem',{name:'note.txt',exact:true}).waitFor();
 await page.locator('.resource-navigation:visible').evaluate(n=>window.originalTree=n);
 await page.getByRole('link',{name:'panel-fixture/note.txt',exact:true}).click();await page.locator('.standalone-preview:visible .source-view [data-content]').first().waitFor();
 assert.equal((await page.locator('.source-view:visible [data-content]').first().innerText()).trim(),'Independent file');
 const count=await page.locator('.workspace-tab-list [role=tab]').count();
 await page.getByRole('link',{name:'panel-fixture/note.txt',exact:true}).click();assert.equal(await page.locator('.workspace-tab-list [role=tab]').count(),count,'Repeated target reuses one panel');
 await tab('文件').click();assert.ok(await page.locator('.resource-navigation:visible').evaluate(n=>n===window.originalTree));
 await page.getByRole('link',{name:'https://example.invalid/document',exact:true}).click();await page.frameLocator('.web-preview:visible').getByRole('heading',{name:'Bound browser'}).waitFor();
 await page.setViewportSize({width:375,height:812});assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth>innerWidth),false);
 assert.deepEqual(errors,[]);console.log('Bound file/web tabs, target deduplication, retained explorer ownership, real file reads and mobile layout pass');
}finally{await browser.close();}
