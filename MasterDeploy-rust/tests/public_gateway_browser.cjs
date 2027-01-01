// Use a disposable instance with MD_DEMO_HOST=demo.invalid, never an existing account.
const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const pp = require(process.env.PUPPETEER_PATH);
(async()=>{
 const base='http://127.0.0.1:15304/';
 const browser=await pp.launch({headless:true,executablePath:process.env.CHROME_PATH});
 try {
  const page=await browser.newPage();
  page.setDefaultTimeout(8000);
  await page.setRequestInterception(true);
  page.on('request',r=>r.url().startsWith(base)?r.continue():r.abort());
  const click=async s=>{await page.waitForSelector(s,{visible:true});await page.click(s);};
  await page.goto(base);
  await click('#setup-token');
  await page.type('#setup-token',process.env.TEST_BOOTSTRAP);
  await page.type('#setup-password','Test!8'+crypto.randomUUID());
  await click('#setup-btn');
  await click('.nav-btn[onclick*="plugins-modal"]');
  await click('#gateway-install');
  const gate=()=>page.evaluate(async()=> (await fetch('/_gateway_check')).status);
  await page.addScriptTag({path:require('node:path').join(__dirname,'legacy_gateway_form.js')});
  await page.evaluate(() => showGatewayDemo(document.querySelector('.gw-prov-card')));
  await page.waitForSelector('#gateway-demo button');
  assert.equal(await gate(),403);
  await click('#gateway-demo button');
  await page.waitForSelector('#gateway-demo a');
  assert.equal(await page.$eval('#gateway-demo a',a=>a.href),'https://demo.invalid/');
  assert.equal(await gate(),204);
  await click('#gateway-demo button');
  await page.waitForFunction(()=>document.querySelector('#gateway-demo small')?.textContent.includes('Dayandırılıb'));
  assert.equal(await gate(),403);
  page.on('dialog',d=>d.accept());
  await page.evaluate(async () => {
    const box=document.createElement('div');
    document.body.append(box);
    await mountPublicGateway(box);
  });
  const form='section form:has([name=slug])';
  await page.waitForSelector(form);
  await page.select(form+' [name=main]','@sample1');
  await page.select(form+' [name=backup]','@sample2');
  await page.type(form+' [name=slug]','sample-test');
  await click(form+' button');
  await page.waitForSelector('[data-routes] article');
  const req=body=>page.evaluate(async b=>(await fetch('/api/gateway/public',{method:'POST',headers:{'Content-Type':'application/json','X-MD-CSRF':'1'},body:JSON.stringify(b)})).status,body);
  assert.equal(await req({slug:'sample-test',primary_id:'@sample2',health:'/health'}),409);
  assert.equal(await req({slug:'bad/path',primary_id:'@sample1',health:'/health'}),400);
  assert.equal(await req({slug:'bad-host',primary_id:'unknown',health:'/health'}),400);
  await click('[data-routes] article button:last-child');
  await page.waitForFunction(()=>!document.querySelector('[data-routes] article'));
  if(process.env.MD_REMOTE_FIXTURE){
   assert.equal(await req({slug:'not-trusted',primary_id:'untrusted',health:'/'}),400);
   await page.evaluate(async()=>{
    const box=document.createElement('div');
    box.id='remote-box';document.body.prepend(box);
    await mountPublicGateway(box,'demo-remote');
   });
   const q='#remote-box ';
   assert.equal(await page.$eval(q+'[name=slug]',e=>e.value),'test-api');
   assert.equal(await page.$eval(q+'[name=main]',e=>e.value),'demo-remote');
   await page.$eval(q+'form',e=>e.requestSubmit());
   await page.waitForSelector(q+'article');
   assert.equal(await page.$eval(q+'article strong',e=>e.textContent),'test-api.example.invalid');
   await page.$eval(q+'article button:last-child',e=>e.click());
   await page.waitForFunction(()=>!document.querySelector('#remote-box article'));
   await page.evaluate(async()=>{
      document.getElementById('remote-box')?.remove();
      closeModal('plugins-modal');
      await switchTab('applications');
      await loadApplications();
   });
   const row='#app-links-demo-remote .md-project-link';
   await page.waitForSelector(row);
   await page.waitForSelector('#project-tools input');
   await page.type('#project-tools input','8080');
   await page.click('#project-tools button:nth-child(4)');
   assert.equal(await page.$$eval('#apps-list .list-item:not([hidden])',rows=>rows.length),0);
   await page.click('#project-empty button');
   for(const width of [1440,768,390]){
     await page.setViewport({width,height:890});
     const dims=await page.evaluate(()=>{
       const tab=document.querySelector('#tab-applications');
       const row=tab.querySelector('.app-grid-row');
       return [tab.clientWidth,tab.scrollWidth,row.clientWidth,row.scrollWidth];
     });
     console.log(width,dims);
     if(process.env.MD_CAPTURE)await page.screenshot({path:'test-project-'+width+'.png'});
     assert.ok(dims[0]>0 && dims[1]<=dims[0]+2 && dims[3]<=dims[2]+2);
   }
   await page.setViewport({width:1440,height:890});
   await page.evaluate(()=>{document.documentElement.dataset.theme='light';showCreateServiceTab();});
   await page.waitForSelector('#create-service-modal .source-card',{visible:true});
   await page.evaluate(()=>{closeModal('create-service-modal');document.documentElement.dataset.theme='dark';});
   await page.$eval(row,e=>e.click());
   const dialog='#md-project-links';
   await page.waitForSelector(dialog+' section button');
   await page.click(dialog+' section button');
   await page.waitForFunction(()=>document.querySelector('#md-project-links')?.innerText.includes('Link hazırlanır'));
   const saved=await page.evaluate(async()=> (await (await gatewayRequest('/public')).json()).routes);
   assert.equal(saved.filter(r=>r.primary_id==='demo-remote').length,1);
   assert.equal(saved.find(r=>r.primary_id==='demo-remote').slug,'test-api');
   const result=await page.evaluate(async()=>{
      const original=gatewayRequest;
      gatewayRequest=async()=>new Response(JSON.stringify({projects:[['demo-remote','test-api']],routes:[{slug:'test-api',primary_id:'demo-remote'}],report:{time:Date.now()/1000,suffix:'example.invalid',routes:{'test-api':{active:true,main:'200'}}}}));
      await showProjectLinks('demo-remote');
      gatewayRequest=original;
      const url=document.querySelector('#md-project-links a').href;
      const fallback=gatewaySlug('test-api',[{slug:'test-api',primary_id:'other'}],'demo-remote');
      const stale=gatewayAddress({time:1,suffix:'example.invalid',routes:{foo:{active:true}}},{slug:'foo'});
      return {url,fallback,stale};
   });
   assert.deepEqual(result,{url:'https://test-api.example.invalid/',fallback:'test-api-2',stale:''});
   const pathResult=await page.evaluate(async()=>{
      const original=gatewayRequest;
      const data={projects:[['demo-remote','test-api']],routes:[],report:{time:Date.now()/1000,funnel:{shared:'demo.example.ts.net:8443'},routes:{}}};
      gatewayRequest=async(_,opts)=>{
        if(opts?.body){
          const r=JSON.parse(opts.body);
          data.routes.push(r);
          data.report.routes[r.slug]={active:true};
        }
        return new Response(JSON.stringify(data));
      };
      try{
        await showProjectLinks('demo-remote');
        document.querySelector('#md-project-links section button').click();
        await new Promise(resolve=>setTimeout(resolve,50));
        const link=document.querySelector('#md-project-links a').href;
        await showProjectLinks('demo-remote');
        return [link,document.querySelector('#md-project-links a').href,data.routes.length];
      }finally{gatewayRequest=original;}
   });
   assert.match(pathResult[0],/^https:\/\/demo\.example\.ts\.net:8443\/p\/test-api-[0-9a-f]{8}\/$/);
   assert.equal(pathResult[0],pathResult[1]);
   assert.equal(pathResult[2],1);
   await page.evaluate(()=>{document.querySelector('#md-project-links')?.close();return openAppDetails('demo-remote')});
   await page.waitForSelector('#tab-app-details .header-actions',{visible:true});
   for(const width of [1440,1280,390]){
     await page.setViewport({width,height:width===390?890:640});
     if(width>390){
       const fit=await page.evaluate(()=>{
         const overview=document.querySelector('#subtab-overview');
         const history=document.querySelector('#overview-deployments-list');
         history.replaceChildren(...Array.from({length:30},(_,i)=>{
           const item=document.createElement('div');
           item.textContent='Deployment '+i;
           return item;
         }));
         return [overview.scrollHeight-overview.clientHeight,history.clientHeight,history.scrollHeight];
       });
       console.log('Overview overflow, history viewport and content',width,fit);
       assert.ok(fit[0]<=2 && fit[1]>0 && fit[2]>fit[1]);
     }
     if(process.env.MD_CAPTURE)await page.screenshot({path:'test-details-'+width+'.png'});
     assert.ok(await page.$eval('#tab-app-details',e=>e.clientWidth>0 && e.scrollWidth<=e.clientWidth+2));
     for(const tab of ['settings','logs','overview','logs','settings','overview']){
       await page.click('#tab-app-details .subtab-btn[data-subtab="'+tab+'"]');
       const panels=await page.$$eval('#tab-app-details .subtab-content',nodes=>
         nodes.filter(n=>n.getClientRects().length>0).map(n=>n.id));
       assert.deepEqual(panels,['subtab-'+tab],width+'px '+tab+' visible: '+panels.join(', '));
       assert.equal(await page.$eval('#tab-app-details .subtab-btn.active',b=>b.dataset.subtab),tab);
     }
     console.log('PASS single visible project tab',width);
   }
   await page.click('#gateway-panel > summary');
   await page.waitForSelector('#app-public-gateway [name=main] option[value="demo-remote"]');
   await page.waitForSelector('#gateway-form:not([hidden])');
   await page.evaluate(async()=>{
      const original=gatewayRequest;
      const box=document.querySelector('#app-public-gateway');
      const data={projects:[['demo-remote','my-docker-service · production-server (SSH)'],['second','backup · Europe (SSH)']],
        report:{time:Date.now()/1000,suffix:'example.invalid',routes:{}},routes:[]};
      for(const slug of ['md-funnel-443','stafftime']){
         data.routes.push({slug,primary_id:'demo-remote',health:'/health',backup_id:slug==='stafftime'?'second':null});
         data.report.routes[slug]={active:true,hostname:slug==='stafftime'?'stafftime.example.invalid':'mastergateway.example.ts.net',main:'200',backup:'200',message:'HTTPS aktivdir',count:140,bytes:69420,errors:98,log:['HTTP 403']};
      }
      try{
        gatewayRequest=async()=>new Response(JSON.stringify(data));
        await mountPublicGateway(box,'demo-remote');
      }finally{gatewayRequest=original;}
   });
   for(const width of [1440,768,390]){
      await page.setViewport({width,height:900});
      const check=await page.$eval('#gateway-panel',panel=>{
        const fields=[...panel.querySelectorAll('form label')];
        return [panel.scrollWidth-panel.clientWidth,fields.every(label=>{
          const input=label.querySelector('input,select').getBoundingClientRect();
          return input.top-label.getBoundingClientRect().top>=14&&input.height>=30;
        }),panel.querySelectorAll('article').length];
      });
      assert.deepEqual(check,[0,true,2],'Gateway layout '+width+' '+check);
      if(process.env.MD_CAPTURE)await page.screenshot({path:'test-gateway-'+width+'.png'});
   }
   await page.click('#app-public-gateway article summary');
   assert.equal(await page.$eval('#app-public-gateway details[open] pre',e=>e.textContent),'HTTP 403');
   await page.$eval('#app-public-gateway [name=slug]',e=>e.value='changed');
   await page.click('#app-public-gateway article:last-child .gw-actions button:nth-child(2)');
   assert.equal(await page.$eval('#app-public-gateway [name=slug]',e=>e.value),'stafftime');
   console.log('PASS Gateway controls, edit, error details and responsive layout');
   console.log('PASS Link yarat, saved route, active URL, duplicate and stale status');
   console.log('PASS remote project selection, HTTP publish, stop and untrusted rejection');
  }
  console.log('PASS publish, duplicate rejection, invalid host/project, stop');
  console.log('PASS: plugin install, disabled gate, publish, URL, stop');
 } finally {await browser.close();}
})().catch(e=>{console.error(e.message);process.exitCode=1});
