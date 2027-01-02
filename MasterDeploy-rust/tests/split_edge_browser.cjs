// Disposable panel with a synthetic read-only host report. Never contacts live servers.
const pp=require(process.env.PUPPETEER_PATH),assert=require('node:assert/strict');
const {execFileSync}=require('node:child_process'),{randomUUID}=require('node:crypto');
const docker=(...a)=>execFileSync('docker',a,{encoding:'utf8',timeout:20000}).trim();
const token=randomUUID(), name='md-ui-'+randomUUID().slice(0,8);
const domain='edge-acceptance.mdgate.win';
const testImage=process.env.TEST_IMAGE||'masterdeploy:round2-local';
(async()=>{
let browser,container;
try{
  const imageArgs=['run','-d','--rm','--name',name,'-p','127.0.0.1::3000','--env','MASTERDEPLOY_BOOTSTRAP_TOKEN='+token];
  if(process.env.MOUNT_STATIC==='1') imageArgs.push('-v',require('node:path').resolve('static')+':/app/static:ro');
  imageArgs.push(testImage);
  container=docker(...imageArgs);
  const base='http://'+docker('port',container,'3000/tcp')+'/';
  browser=await pp.launch({headless:true,executablePath:process.env.CHROME_PATH});
  const page=await browser.newPage();
  page.setDefaultTimeout(12000);
  await page.setRequestInterception(true);
  const posts=[], errors=[];
  page.on('request',r=>{
    if(!r.url().startsWith(base)) return r.abort();
    if(r.method()==='POST' && r.url()===base+'api/applications'){
      errors.push('unexpected deploy request');
      return r.abort();
    }
    if(r.method()==='POST' && r.url().startsWith(base+'api/gateway/public')) posts.push(r.url());
    return r.continue();
  });
  page.on('dialog',d=>{errors.push('Native dialog: '+d.type());d.dismiss()});
  page.on('pageerror',e=>errors.push(e.message.slice(0,150)));
  const report=active=>{
    const routes=active?{[domain]:{active:true,hostname:domain}}:{};
    const data=JSON.stringify({cloudflare_zone:'mdgate.win',routes,time:Date.now()/1000});
    docker('exec',container,'sh','-ec',"mkdir -p /run/mdpublic; echo '"+data+"' >/run/mdpublic/status.json");
  };
  const click=async sel=>{await page.waitForSelector(sel,{visible:true});await page.click(sel)};
  const wait=async label=>page.waitForFunction(l=>[...document.querySelectorAll('#md-project-links button')].some(x=>x.innerText===l&&!x.disabled),{},label);
  const press=async label=>{await wait(label);await page.evaluate(l=>[...document.querySelectorAll('#md-project-links button')].find(x=>x.innerText===l).click(),label)};
  await page.goto(base);
  await click('#setup-token');await page.type('#setup-token',token);await page.type('#setup-password','T!2zz'+randomUUID());
  await click('#setup-btn');await page.waitForSelector('.nav-btn[data-tab=applications]');
  docker('exec',container,'sqlite3','/app/data/masterdeploy.db',"UPDATE plugins SET installed=1 WHERE id='mastergateway'; \
    INSERT INTO applications(id,name,repo_url,branch,port,server_id,status,app_ready,service_kind,build_mode,build_context,container_port,health_path,health_expected_status) VALUES \
    ('edge-acceptance','edge-acceptance','https://example.invalid/project','main',19091,'local-server-id','running',1,'web','auto','.',19091,'/api/health','200'), \
    ('app-null-ready','app-null-ready','https://example.invalid/null','main',19092,'local-server-id','running',NULL,'web','auto','.',19092,'/','2xx'), \
    ('app-not-ready','app-not-ready','https://example.invalid/notready','main',19093,'local-server-id','running',0,'web','auto','.',19093,'/','2xx'), \
    ('app-stopped','app-stopped','https://example.invalid/stopped','main',19094,'local-server-id','stopped',1,'web','auto','.',19094,'/','2xx'), \
    ('app-worker','app-worker','https://example.invalid/worker','main',19095,'local-server-id','running',1,'worker','auto','.',19095,'/','2xx'), \
    ('app-job','app-job','https://example.invalid/job','main',19096,'local-server-id','running',1,'job','auto','.',19096,'/','2xx');");
  // Verify publish API STRICTLY REJECTS unknown/unready/stopped/worker/job apps (P0-3)!
  for(const badId of ['app-null-ready','app-not-ready','app-stopped','app-worker','app-job']){
    const st=await page.evaluate(async id=>{
      const r=await fetch('/api/gateway/public',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({slug:id,primary_id:id,backup_id:null,health:'/'})});
      return r.status;
    },badId);
    assert.equal(st,409,'Expected 409 CONFLICT for unready/non-web app '+badId+', got '+st);
  }
  console.log('PASS publish gate rejects NULL/0/stopped/worker/job (all 409)');
  // Round 3 exact Codex regression test: 3-step PUT -> GET (set -> partial omit -> explicit null clear!)
  const patchRes = await page.evaluate(async () => {
    const put = async body => (await fetch('/api/applications/edge-acceptance', {
      method: 'PUT', headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(body)
    })).status;
    const get = async () => (await fetch('/api/applications/edge-acceptance')).json();
    const s1 = await put({ container_port: 8080, health_path: '/api/health', command: 'demo', build_command: 'npm run build', memory_limit: '256m' });
    const g1 = await get();
    const s2 = await put({ branch: 'release' });
    const g2 = await get();
    const s3 = await put({ container_port: null, health_path: null, command: null, build_command: null, memory_limit: null });
    const g3 = await get();
    // Restore original edge-acceptance port & ready state for the rest of the UI publish checks
    const s4 = await put({ branch: 'main', container_port: 19091, health_path: '/api/health' });
    return { s1, g1, s2, g2, s3, g3, s4 };
  });
  assert.equal(patchRes.s1, 200);
  assert.equal(patchRes.s2, 200);
  assert.equal(patchRes.g2.branch, 'release');
  assert.equal(patchRes.g2.container_port, 8080);
  assert.equal(patchRes.g2.health_path, '/api/health');
  assert.equal(patchRes.g2.command, 'demo');
  assert.equal(patchRes.g2.build_command, 'npm run build');
  assert.equal(patchRes.g2.memory_limit, '256m');
  assert.equal(patchRes.s3, 200);
  assert.equal(patchRes.g3.container_port, null);
  assert.equal(patchRes.g3.health_path, null);
  assert.equal(patchRes.g3.command, null);
  assert.equal(patchRes.g3.build_command, null);
  assert.equal(patchRes.g3.memory_limit, null);
  assert.equal(patchRes.s4, 200);
  docker('exec',container,'sqlite3','/app/data/masterdeploy.db',"UPDATE applications SET status='running', app_ready=1 WHERE id='edge-acceptance';");
  console.log('PASS Round 3 PUT partial-preserve & explicit-null-clear regression');
  posts.length=0;
  report(false);
  await page.reload();
  await click('.nav-btn[data-tab=applications]');
  await click('#apps-list .md-project-link');
  await wait('Domenlə yayımla');
  assert.equal(await page.$eval('.md-subdomain input',x=>x.value),'edge-acceptance');
  const confirm='#confirm-card-modal:modal';
  for (const width of [390,1440]) {
    await page.setViewport({width,height:844});
    await press('Domenlə yayımla');
    await page.waitForSelector(confirm,{visible:true});
    assert.equal(await page.$eval('#confirm-card-body',e=>e.textContent),'https://'+domain+'/');
    assert(await page.$eval(confirm,d=>{
      const card=d.firstElementChild, r=card.getBoundingClientRect();
      return card.scrollWidth<=card.clientWidth+1 && r.left>=0 && r.right<=innerWidth+1 &&
          d.contains(document.elementFromPoint(innerWidth/2,innerHeight/2));
    }));
    assert.equal(await page.evaluate(()=>document.activeElement.id),'confirm-card-no');
    if (process.env.MD_UI_PREVIEW) await page.screenshot({path:process.env.MD_UI_PREVIEW+'/card-'+width+'.png'});
    if(width===390) await page.keyboard.press('Escape');
    else await click('#confirm-card-no');
    await page.waitForSelector(confirm,{hidden:true});
    assert(await page.$('#md-project-links:modal'));
    assert.equal(posts.length,0);
  }
  await press('Domenlə yayımla');
  await click('#confirm-card-yes');
  await wait('Yayımı dayandır');
  assert.equal(posts.length,1);
  report(true);
  await press('Yenilə');
  await wait('Linki kopyala');
  assert.equal(await page.$eval('#md-project-links a',a=>a.href),'https://'+domain+'/');
  for(const width of [1440,390]){
    await page.setViewport({width,height:844});
    assert(await page.$eval('#md-project-links',d=>d.scrollWidth<=d.clientWidth+1 && d.getBoundingClientRect().right<=innerWidth+1));
  }
  report(false);
  await press('Yayımı dayandır');await press('Yenidən yayımla');await wait('Yayımı dayandır');
  await press('Linki sil');await click('#confirm-card-no');
  await wait('Yayımı dayandır');
  await press('Linki sil');await click('#confirm-card-yes');await wait('Domenlə yayımla');
  await click('#md-project-links [aria-label="Bağla"]');
  console.log('PASS project links, cancel, Escape, confirm, pause/resume/delete');
  for(const width of [1440,390]) {
    await page.setViewport({width,height:844});
    await page.evaluate(()=>showCreateServiceTab());
    const source=type=>'#wizard-config-form [data-uw-source="'+type+'"]';
    const pane=type=>'#wizard-config-form [data-uw-tab="'+type+'"]';
    const visible=sel=>page.$eval(sel,e=>e.getClientRects().length>0);
    await click(pane('general'));
    await page.$eval('#wiz-app-name',e=>e.value='demo');
    await click(pane('source'));
    for(const sel of ['#wiz-build-mode','#wiz-build-context','#wiz-service-kind','#wiz-container-port','#wiz-health-path','#wiz-health-expected','#btn-wiz-analyze-plan']){
      assert(await page.$(sel)!==null,'Missing Round 2 DOM element in wizard at '+width+': '+sel);
    }
    await page.select('#wiz-build-mode','dockerfile');
    await page.$eval('#wiz-build-context',e=>e.value='server');
    await page.$eval('#wiz-container-port',e=>e.value='8080');
    await page.$eval('#wiz-health-path',e=>e.value='/api/health');
    await page.$eval('#wiz-health-expected',e=>e.value='200');
    await page.select('#wiz-service-kind','web');
    if (process.env.MD_UI_PREVIEW) {
      await page.screenshot({path:process.env.MD_UI_PREVIEW+'/wizard-git-plan-'+width+'.png'});
    }
    assert.equal(await page.$eval('#wiz-build-context',e=>e.value),'server');
    assert.equal(await page.$eval('#wiz-container-port',e=>e.value),'8080');
    await click(source('image'));
    assert(await visible('#wiz-registry-image'));
    assert(!await visible('#wiz-app-repo'));
    if (process.env.MD_UI_PREVIEW) {
      await new Promise(resolve=>setTimeout(resolve,600));
      await page.screenshot({path:process.env.MD_UI_PREVIEW+'/docker-'+width+'.png'});
    }
    assert.equal(await page.$eval(pane('source'),e=>e.ariaPressed),'true');
    await page.waitForFunction(()=>document.querySelector('#wiz-app-server').value);
    await page.$eval('#wiz-registry-image',e=>e.value='');
    await click(pane('general'));
    await click('#btn-wiz-submit-deploy');
    await page.waitForSelector(confirm);
    assert.match(await page.$eval('#confirm-card-body',el=>el.textContent),/Docker Registry/);
    await click('#confirm-card-yes');
    assert(await visible('#wiz-registry-image'));
    await page.$eval('#wiz-registry-image',e=>e.value='nginx:alpine');
    await click(pane('env'));
    await click(source('git'));
    assert(await visible('#wiz-app-repo'));
    assert(!await visible('#wiz-registry-image'));
    await page.select('#wiz-deploy-type','image');
    assert.equal(await page.$eval(source('image'),e=>e.ariaSelected),'true');
    assert.equal(await page.$eval('#wiz-app-name',e=>e.value),'demo');
    assert.equal(await page.$eval('#wiz-registry-image',e=>e.value),'nginx:alpine');
    await click('.uc-draft-bar button');
    await click('#confirm-card-no');
    await page.evaluate(()=>closeModal('create-service-modal'));
    await page.evaluate(()=>showCreateServiceTab());
    assert(await visible('#wiz-registry-image'));
    assert.equal(await page.$eval('#wiz-registry-image',e=>e.value),'nginx:alpine');
    await page.evaluate(()=>closeModal('create-service-modal'));
    console.log('PASS Docker / GitHub, source pane, draft at '+width);
  }
  await page.evaluate(()=>{window.alert('<b>Sample</b>');});
  await page.waitForSelector(confirm);
  assert.equal(await page.$eval('#confirm-card-body',el=>el.textContent),'<b>Sample</b>');
  assert.equal(await page.$('#confirm-card-body b'),null);
  await click('#confirm-card-yes');
  // A real settings PUT must preserve unrelated fields and surface the validator's reply.
  docker('exec',container,'sqlite3','/app/data/masterdeploy.db',
    "UPDATE applications SET container_port=NULL,health_path='/',port=8082,env_vars='KEPT=demo' WHERE id='edge-acceptance';");
  await page.setViewport({width:1440,height:850});
  await page.evaluate(async()=>{await openAppDetails('edge-acceptance');switchAppTab('settings');});
  const settingsResult=await page.evaluate(async()=>{
    const el=id=>document.getElementById('settings-'+id);
    const output=()=>document.querySelector('#subtab-settings .sv-footer output').textContent;
    const card=el('plan-card');
    const plan={resolved_mode:'dockerfile',service_kind:'web',host_port:8082,expose_hint:8080,health_path:'/api/health'};
    const realFetch=window.fetch;
    const payloads=[];
    window.fetch=async(url,opts)=>{
      if(String(url).endsWith('/applications/analyze'))return Response.json(plan);
      if(opts?.method==='PUT')payloads.push(Object.keys(JSON.parse(opts.body)).sort());
      return realFetch(url,opts);
    };
    try {
      await runSettingsBuildPlanAnalysis();
      const filled=el('container-port').value;
      card.querySelector('button')?.click();
      const path=el('health-path').value;
      el('container-port').value='8081';
      await runSettingsBuildPlanAnalysis();
      const manual=el('container-port').value;
      el('container-port').value='8080';
      el('health-path').value='no-slash';
      await saveAppSettings();
      const error=output();
      el('health-path').value='/api/health';
      await saveAppSettings();
      const r=await fetch('/api/applications/edge-acceptance');
      const saved=await r.json();
      return {filled,manual,path,error,payloads,port:saved.container_port,health:saved.health_path,kept:saved.env_vars==='KEPT=demo'};
    } finally {window.fetch=realFetch;}
  });
  assert.equal(settingsResult.filled,'8080');
  assert.equal(settingsResult.path,'/api/health');
  assert.equal(settingsResult.manual,'8081');
  assert.match(settingsResult.error,/HTTP 400.*Sağlamlıq/);
  assert.deepEqual(settingsResult.payloads,[['container_port','health_path'],['container_port','health_path']]);
  assert.equal(settingsResult.port,8080);
  assert.equal(settingsResult.health,'/api/health');
  assert.equal(settingsResult.kept,true);
  console.log('PASS settings: port hints, explicit override, real 400 detail, corrected PUT, ENV preserved');
  // Use real project markup and styles, but keep deployment logs deterministic.
  await page.evaluate(() => {
    switchAppTab('logs');
    stopLogPolling();
    clearInterval(updateBadgeTimer);
    setPipelineText(document.getElementById('stream-status-dot'),'ui.31','Deploy olunur');
    document.getElementById('last-update-badge').textContent = 'Son yeniləmə 10:32:04 · Müddət 02:27';
    updateDeploymentStages('[1/5] Yığım qovluğu\n[2/5] Git repository\n[3/5] Docker image build\n[4/5] Keçid\n[5/5] Yeni konteyner','deploying');
  });
  for (const width of [1806, 1366, 1024, 768, 390, 360]) {
    await page.setViewport({width,height:844});
    await page.evaluate(()=>new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve))));
    if(process.env.MD_LOG_PREVIEW) await new Promise(resolve=>setTimeout(resolve,400));
    const layout=await page.evaluate(async()=>{
      await document.fonts.ready;
      const root=document.querySelector('#subtab-logs');
      const visible=el=>{
        const r=el.getBoundingClientRect();
        return r.width>0 && r.height>0 && r.left>=-1 && r.right<=window.innerWidth+1;
      };
      const items=[...root.querySelectorAll('.stage-item')];
      const boxes='.build-toolbar,.stage-item,.build-actions,.logs-tabs-container,.logs-tabs-container > div,#stages-container';
      const overflow=[...root.querySelectorAll(boxes)]
        .filter(el=>!visible(el)||el.scrollWidth>el.clientWidth+1)
        .map(el=>el.className||el.id);
      const collisions=items.filter(el=>{
        const a=el.querySelector('.stage-icon > *').getBoundingClientRect();
        const b=el.querySelector('.stage-title').getBoundingClientRect();
        return a.bottom>b.top+1 && a.right>b.left+1;
      }).map(el=>el.id);
      return {overflow,collisions,active:root.querySelectorAll('.stage-icon .md-loader').length,step:root.querySelector('[data-state=running]')?.id,
        buttons:['copy-logs-btn','download-build-logs-btn'].every(id=>visible(document.getElementById(id)))};
    });
    if(process.env.MD_LOG_PREVIEW) {
      await page.screenshot({path:process.env.MD_LOG_PREVIEW+'/logs-'+width+'.png'});
    }
    assert.deepEqual(layout,{overflow:[],collisions:[],active:1,step:"stage-5",buttons:true},'log toolbar at '+width+'px '+JSON.stringify(layout));
  }
  const transition=await page.evaluate(async()=>{
    const loading=document.querySelector('#stage-5 .md-loader');
    const background=getComputedStyle(loading).backgroundImage;
    const image=new Image();
    image.src='/media/md-stage.webp';
    await image.decode();
    const history=document.querySelectorAll('.md-stage-result:not(.is-playing)').length;
    for (const outcome of ['success','error']) {
      const img=new Image();
      img.src='/media/md-stage-'+outcome+'.webp'+(outcome==='success'?'?v=2':'');
      await img.decode();
      if (img.naturalWidth!==60*img.naturalHeight) throw Error('Invalid result strip');
      const canvas=document.createElement('canvas'), size=img.naturalHeight;
      canvas.width=canvas.height=size;
      const ctx=canvas.getContext('2d');
      ctx.drawImage(img, size-img.naturalWidth, 0);
      const pixels=ctx.getImageData(0,0,size,size).data;
      const rgb=[0,0,0];
      for(let i=0;i<pixels.length;i+=4) {
        if(pixels[i+3]>128) for(let c=0;c<3;c++) rgb[c]+=pixels[i+c];
      }
      const channel=outcome==='success'?1:0;
      if(rgb[channel]<=0 || rgb[channel]!==Math.max(...rgb)) throw Error('Unexpected MD color: '+outcome);
    }
    const plays=(id,outcome)=>{
      const el=document.querySelector(id+' .md-stage-result');
      const css=getComputedStyle(el);
      return css.backgroundImage.includes('md-stage-'+outcome+'.webp') &&
        css.animationName==='md-stage-outcome' && css.backgroundSize==='6000% 100%';
    };
    updateDeploymentStages('[5/5] Yeni konteyner','success');
    const success=plays('#stage-5','success');
    const result=document.querySelector('#stage-5 .md-stage-result');
    updateDeploymentStages('[5/5] Yeni konteyner','success');
    const same=result.isConnected;
    updateDeploymentStages('[3/5] Docker image build','building');
    updateDeploymentStages('[3/5] Docker image build','failed');
    return {brand:background.includes('md-stage.webp'),history,success,same,
      failed:plays('#stage-3','error'),active:document.querySelectorAll('.md-stage-result.is-playing').length};
  });
  assert.deepEqual(transition,{brand:true,history:4,success:true,same:true,failed:true,active:1});
  if(process.env.MD_LOG_PREVIEW) {
    await page.setViewport({width:1440,height:844});
    await new Promise(resolve=>setTimeout(resolve,500));
    await page.screenshot({path:process.env.MD_LOG_PREVIEW+'/outcome.png'});
  }
  await page.emulateMediaFeatures([{name:'prefers-reduced-motion',value:'reduce'}]);
  assert(await page.evaluate(()=>{
    updateDeploymentStages('[5/5] Yeni konteyner','deploying');
    const still=getComputedStyle(document.querySelector('#stage-5 .md-loader')).backgroundImage;
    updateDeploymentStages('[5/5] Yeni konteyner','success');
    return still.includes('md-flight-still.png') && !document.querySelector('#stage-5').getAnimations({subtree:true})
      .some(a=>a.animationName?.startsWith('md-stage-'));
  }));
  console.log('PASS deployment log toolbar: one active step, visible controls and no collisions at 360–1806px');
  assert.deepEqual(errors,[]);
} finally {
 if(browser)await browser.close();
 if(container)docker('rm','-f',container);
}
})().catch(e=>{console.error(e);process.exitCode=1});
