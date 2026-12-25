const assert=require('node:assert/strict');
const crypto=require('node:crypto');
const pp=require(process.env.PUPPETEER_PATH);
(async()=>{
 const base='http://127.0.0.1:15304/';
 const browser=await pp.launch({headless:true,executablePath:process.env.CHROME_PATH});
 try {
   const page=await browser.newPage();
   await page.setViewport({width:1600,height:900});
   page.setDefaultTimeout(6500);
   await page.setRequestInterception(true);
   let fail=0;
   page.on('request',r=>{
     if(fail && new URL(r.url()).pathname==='/api/applications/demo-remote'){
       const status=fail;fail=0;return r.respond({status,body:'test'});
     }
     return r.url().startsWith(base)?r.continue():r.abort();
   });
   page.on('pageerror',e=>console.log('page error',e.message));
   page.on('response',r=>{if(r.status()>=400) console.log(r.status(),new URL(r.url()).pathname)});
   await page.goto(base);
   const click=async s=>{await page.waitForSelector(s,{visible:true});await page.click(s);};
   await click('#setup-token');
   await page.type('#setup-token',process.env.TEST_BOOTSTRAP);
   await page.type('#setup-password','Test!8'+crypto.randomUUID());
   await click('#setup-btn');
   await click('.nav-btn[data-tab=applications]');
   await click('#apps-list [data-server-id=remote] .list-item');
   const waitProject=async(tab)=>page.waitForFunction(t=>{
      const panel=document.querySelector('#tab-app-details.active');
      return panel?.dataset.renderedProject==='demo-remote'&&!panel.inert&&
       !!document.querySelector('#subtab-'+t+'.active')?.getClientRects().length;
   },{},tab);
   await waitProject('overview');
   const summary='#gateway-panel > summary';
   await click(summary);
   await page.waitForSelector('#gateway-panel[open]');
   for(const tab of ['overview','settings','logs']){
     await click('.subtab-btn[data-subtab="'+tab+'"]');
     if(tab==='settings')await click('.sv-nav [aria-controls="settings-builder-content"]');
     if(tab==='settings' && process.env.MD_SETTINGS_TEST){
        await page.evaluate(()=>{
           const input=document.querySelector('#settings-work-dir');
           input.value='/src';
           input.dispatchEvent(new Event('input',{bubbles:true}));
        });
        const saved=page.waitForResponse(r=>r.request().method()==='PUT'&&r.url().endsWith('/demo-remote'));
        await click('.sv-footer .btn-primary');
        assert.ok((await saved).ok());
        await page.waitForFunction(()=>!settingsDirty()&&!settingsEditor.busy);
        const app=await page.evaluate(()=>fetch('/api/applications/demo-remote',{cache:'no-store'}).then(r=>r.json()));
        assert.equal(app.work_dir,'/src');
        assert.equal(app.target,'prod');
        assert.equal(app.privileged,1);
        assert.equal(app.env_vars,'NODE_ENV=production');
        console.log('PASS settings PUT and GET');
     }
     if(tab==='logs')await click('#btn-show-live');
     await page.reload({waitUntil:'domcontentloaded'});
     await waitProject(tab);
     if(tab==='overview')assert.ok(await page.$eval('#gateway-panel',p=>p.open));
     if(tab==='settings')assert.ok(await page.$eval('#settings-builder-content',p=>p.getClientRects().length));
     if(tab==='logs')assert.ok(await page.$eval('#btn-show-live',p=>p.classList.contains('active')));
     console.log('restored',tab);
   }
   const other=await browser.newPage();
   await other.setRequestInterception(true);
   other.on('request',r=>r.url().startsWith(base)?r.continue():r.abort());
   await other.goto(base);
   await other.waitForSelector('#auth-logout-btn');
   await other.evaluate(()=>openAppDetails('untrusted'));
   assert.equal(await other.evaluate(()=>sessionStorage.getItem('active_app_id')),'untrusted');
   await page.bringToFront();
   assert.equal(await page.evaluate(()=>sessionStorage.getItem('active_app_id')),'demo-remote');
   await page.reload({waitUntil:'domcontentloaded'});
   await waitProject('logs');
   console.log('PASS isolated tabs');
   fail=503;
   await page.reload({waitUntil:'domcontentloaded'});
   await click('.md-project-status button');
   await waitProject('logs');
   console.log('PASS retry');
   fail=404;
   await page.reload({waitUntil:'domcontentloaded'});
   await page.waitForSelector('#tab-applications.active',{visible:true});
   assert.equal(await page.evaluate(()=>sessionStorage.getItem('active_app_id')),null);
   console.log('PASS deleted project');
   await click('#apps-list [data-server-id=remote] .list-item');
   await waitProject('overview');
   await page.evaluate(()=>fetch('/api/auth/logout',{method:'POST'}));
   await page.reload({waitUntil:'domcontentloaded'});
   await page.waitForSelector('#login-password',{visible:true});
   assert.equal(await page.$('#tab-app-details'),null);
   console.log('PASS invalid session returns to login');
 }finally{await browser.close();}
})().catch(e=>{console.error(e);process.exitCode=1});
