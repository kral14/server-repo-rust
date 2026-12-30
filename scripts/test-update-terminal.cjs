const {execFileSync}=require('node:child_process');
const {randomUUID}=require('node:crypto');
const path=require('node:path'),fs=require('node:fs'),assert=require('node:assert/strict');
const root=path.resolve(__dirname,'..');
const puppeteer=require(require.resolve('puppeteer-core',{paths:[root,path.resolve(root,'../codeneuron')]}));
const docker=(...args)=>execFileSync('docker',args,{encoding:'utf8',windowsHide:true}).trim();
const dir=path.join(root,'proofs/update-terminal');
const v='v1.0.199';
(async()=>{
 let id,browser;
 try{
  fs.mkdirSync(dir,{recursive:true});
  const token=randomUUID();
  id=docker('run','--pull=never','-d','--tmpfs','/app/data','-p','127.0.0.1::3000','-e','MASTERDEPLOY_BOOTSTRAP_TOKEN='+token,process.env.MD_TEST_IMAGE||'ghcr.io/kral14/server-repo-rust:v1.0.198');
  if (!process.env.MD_TEST_IMAGE) for(const f of ['js/system_updates.js','update-terminal.css']){
   docker('cp',path.join(root,'MasterDeploy-rust/static',f),id+':/app/static/'+f);
  }
  const origin='http://'+docker('port',id,'3000/tcp');
  browser=await puppeteer.launch({headless:true,executablePath:process.env.CHROME_PATH||'C:/Program Files/Google/Chrome/Application/chrome.exe'});
  const page=await browser.newPage();
  page.setDefaultTimeout(12000);
  let posts=0,stage='idle',version='1.0.198',reject=false;
  const errors=[];
  page.on('pageerror',e=>errors.push(e.message));
  await page.setRequestInterception(true);
  const event=(step,progress,message)=>({step,state:'running',progress,message,at:new Date().toISOString()});
  const events=[event('resolving',3,'Reyestrdə versiya yoxlanılır.'),event('inspecting',8,'Mövcud konteynerin sazlamaları oxunur.'),event('pulling',15,'Yeni imic yüklənir.')];
  page.on('request',r=>{
   const url=new URL(r.url());
   if(url.origin!==origin)return r.abort();
   const respond=(data,status=200)=>r.respond({status,contentType:'application/json',body:JSON.stringify(data)});
   if(url.pathname==='/api/system/update'){
    posts++;
    if(reject)return respond({error:'Docker pull xətası <img src=x> Bearer fake-test'},503);
    return respond({},202);
   }
   if(url.pathname==='/api/system/update/status'){
    if(stage==='offline')return r.abort();
    if(stage==='idle')return respond({operation_id:'old',target_version:v,state:'succeeded',step:'done'});
    if(stage==='legacy')return respond({mode:'host_updater',target_version:v,started_at:'2026-12-30T10:10:10Z',state:'running',step:'backing_up',message:'SQLite backup'});
    if(stage==='rollback')return respond({target_version:v,started_at:'2026-12-30T10:10:10Z',state:'rolled_back',step:'rolled_back',message:'Bərpa edildi. Səbəb — sağlamlıq yoxlaması uğursuz oldu.'});
    return respond({target_version:v,operation_id:'new',state:stage==='done'?'succeeded':'running',step:stage,events,progress:stage==='done'?100:events.at(-1).progress});
   }
   if(url.pathname==='/api/version')return respond({version});
   if(url.pathname==='/api/system/changelog')return respond([{version:v,changes:['Sınaq']}]);
   return r.continue();
  });
  await page.setViewport({width:1366,height:790});
  await page.goto(origin,{waitUntil:'domcontentloaded'});
  const setup=await page.evaluate(async(token)=>{
   const r=await fetch('/api/auth/setup',{method:'POST',headers:{'Content-Type':'application/json','X-MD-CSRF':'1'},body:JSON.stringify({username:'admin',password:'Temporary!'+token,bootstrap_token:token})});
   return r.status;
  },token);
  assert.equal(setup,200);
  await page.reload({waitUntil:'domcontentloaded'});
  await page.waitForFunction(()=>typeof confirmVersionSwitch==='function');
  const open=async()=>{
   await page.evaluate(v=>confirmVersionSwitch(v,false),v);
   await page.waitForSelector('#confirm-card-yes',{visible:true});
   await page.click('#confirm-card-yes');
   await page.waitForSelector('#update-overlay[open]',{visible:true});
  };
  const pct=n=>page.waitForFunction(n=>document.querySelector('#update-overlay progress')?.value===n,{},n);
  const shot=async name=>{
    await new Promise(r=>setTimeout(r,400));
    await page.screenshot({path:path.join(dir,name+'.png')});
    const times = await page.$$eval('.mu-log div',els=>els.map(e=>Number(e.dataset.time)));
    assert.deepEqual(times,[...times].sort((a,b)=>a-b));
    assert.ok(await page.$eval('#update-overlay',el=>el.scrollWidth<=el.clientWidth+1 && el.getBoundingClientRect().bottom<=innerHeight));
  };
  await open();
  await pct(1);
  stage='pulling'; await pct(15);
  await page.click('.mu-action'); await page.click('.mu-reopen');
  stage='offline';await page.waitForSelector('[data-mode=waiting]');
  await shot('disconnect');
  events.push(event('backing_up',53,'SQLite bazasının ehtiyat nüsxəsi yaradılır.'),event('replacing',65,'Əvvəlki panel dayandırılır.'),event('creating',75,'Yeni konteyner yaradılır.'),event('validating',87,'Yeni panel və baza yoxlanılır.'));
  stage='validating';await pct(87);
  await shot('desktop');
  await page.reload({waitUntil:'domcontentloaded'});await pct(87);
  assert.equal(posts,1);
  await page.setViewport({width:390,height:844});
  await shot('mobile');
  stage='done';version='1.0.1990';await pct(99);
  version='1.0.199';await pct(100);
  await new Promise(r=>setTimeout(r,1100));
  assert.ok(await page.$('#update-overlay[open]'));
  assert.equal(await page.$$eval('.mu-log div',rows=>rows.filter(row=>row.innerText.includes('SQLite')).length),1);
  await page.click('.mu-close');
  stage='idle';reject=true;await open();await page.waitForSelector('[data-mode=error]');
  const text=await page.$eval('.mu-log',e=>e.innerText);
  assert.ok(text.includes('HTTP 503')&&!text.includes('fake-test')&&!await page.$('.mu-log img'));
  await page.click('.mu-close');
  reject=false;await open();await pct(1);stage='legacy';await pct(53);
  stage='rollback';await page.waitForSelector('[data-mode=error]');
  await shot('rollback');
  assert.equal(await page.$eval('dialog#update-overlay progress',e=>e.value),53);
  assert.equal(posts,3);
  assert.deepEqual(errors,[]);
  console.log('PASS confirmation, stale state, hide/reopen, outage, replay, reload, exact version, manual close, HTTP 503, masking, rollback, mobile');
 }finally{
  if(browser)await browser.close();
  if(id)docker('rm','-f',id);
 }
})().catch(e=>{console.error(e);process.exitCode=1});
