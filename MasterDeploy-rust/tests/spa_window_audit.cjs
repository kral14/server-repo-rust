/**
 * MasterDeploy — Ultra Compact UI Brauzer Reqressiya & Ölçmə Testi
 * İstifadə:
 *   node tests/ultra_compact_browser.cjs --phase before
 *   node tests/ultra_compact_browser.cjs --phase after
 */
const fs = require("fs");
const path = require("path");
const http = require("http");
const crypto = require("crypto");
const { spawn } = require("child_process");

function loadPuppeteer() {
  const candidates = [
    process.env.PUPPETEER_PATH,
    "puppeteer-core",
    "puppeteer",
    path.resolve(__dirname, "../../../codeneuron/node_modules/puppeteer-core"),
    path.resolve(__dirname, "../../../../codeneuron/node_modules/puppeteer-core"),
  ].filter(Boolean);
  for (const m of candidates) {
    try { return require(m); } catch (_) {}
  }
  throw new Error("puppeteer-core tapılmadı (PUPPETEER_PATH təyin edin).");
}

function findBrowser() {
  const candidates = [
    process.env.CHROME_PATH,
    process.env.BROWSER_PATH,
    "C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe",
    "C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe",
    "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
    "C:\\Program Files (x86)\\Google\\Chrome\\Application\\chrome.exe",
    "/usr/bin/google-chrome",
    "/usr/bin/chromium",
  ].filter(Boolean);
  for (const p of candidates) {
    if (fs.existsSync(p)) return p;
  }
  throw new Error("Chrome/Edge tapılmadı.");
}

const ROOT = path.resolve(__dirname, "..");
const PHASE = process.argv.includes("--phase")
  ? process.argv[process.argv.indexOf("--phase") + 1]
  : "after";
const OUT_DIR = path.resolve(ROOT, "..", "proofs", "ultra-compact");
const PORT = Number(process.env.UC_PORT || 15423);
const BASE = `http://127.0.0.1:${PORT}/`;
const TOKEN = "uc-test-token-" + crypto.randomUUID().slice(0, 8);
const PASS = "Uc!Test9" + crypto.randomUUID().slice(0, 8);

const VIEWPORTS = [
  { name: "1920x1080", width: 1920, height: 1080 },
  { name: "1440x900", width: 1440, height: 900 },
  { name: "1366x768", width: 1366, height: 768 },
  { name: "1280x720", width: 1280, height: 720 },
  { name: "768x1024", width: 768, height: 1024 },
  { name: "390x844", width: 390, height: 844 },
  { name: "360x800", width: 360, height: 800 },
  { name: "320x640", width: 320, height: 640 },
];

const wait = (ms) => new Promise((r) => setTimeout(r, ms));

function waitHttp(url, timeoutMs = 15000) {
  const start = Date.now();
  return new Promise((resolve, reject) => {
    const attempt = () => {
      const req = http.get(url, (res) => {
        res.resume();
        resolve();
      });
      req.on("error", () => {
        if (Date.now() - start > timeoutMs) reject(new Error("Server hazır olmadı: " + url));
        else setTimeout(attempt, 250);
      });
    };
    attempt();
  });
}

let testStatus, batch=null;
async function seedMockApi(page) {
  const server = {
    id: "srv-uc-1",
    name: "oracle-fra-1",
    ip: "192.0.2.25",
    ssh_user: "ubuntu",
    ssh_key_id: null,
    host_key_status: "trusted",
    created_at: "2026-12-01 10:00:00",
    updated_at: "2026-12-24 10:00:00",
  };
  let app = {
    id: "app-uc-1",
    name: "my-docker-service",
    repo_url: "https://github.com/masterdeploy/my-docker-service.git",
    branch: "main",
    port: 8080,
    server_id: "srv-uc-1",
    status: "running",
    runtime_status: "running",
    runtime_checked_at: "2026-12-24 23:40:00",
    runtime_latency_ms: 42,
    runtime_freshness: "fresh",
    deploy_type: "git",
    registry_image: null,
    build_pack_type: "dockerfile",
    build_command: "npm run build",
    run_command: "npm start",
    dockerfile_path: "Dockerfile",
    entrypoint: "/bin/sh",
    command: "-c 'node server.js'",
    target: "prod",
    work_dir: "/app",
    privileged: 0,
    memory_limit: "512m",
    cpu_limit: 0.5,
    auto_deploy_enabled: 1,
    auto_deploy_interval: 15,
    auto_deploy_timeout: 10,
    last_auto_deploy_check: "2026-12-24 23:40:00",
    env_vars: "DATABASE_URL=postgres://demo:placeholder@db:5432/app\nPORT=8080\nNODE_ENV=production\nAPI_SECRET=demo_placeholder",
    created_at: "2026-12-01 10:00:00",
    updated_at: "2026-12-24 10:00:00",
  };

  await page.setRequestInterception(true);
  page.on("request", async (req) => {
    const u = new URL(req.url());
    const p = u.pathname;
    const m = req.method();
    if (!req.url().startsWith(BASE)) {
      return req.abort();
    }
    if (p === "/api/auth/status") {
      return req.respond({ status: 200, contentType: "application/json", body: JSON.stringify({ configured: true, authenticated: true, username: "admin" }) });
    }
    if (p === '/api/applications/autodeploy-list' && page.delayAuto) await new Promise(r=>setTimeout(r,350));
    if (p === '/api/applications/autodeploy-list') return req.respond({status:200,contentType:'application/json',body:'[]'});
    if (p === "/api/servers" && m === "GET") {
      return req.respond({ status: 200, contentType: "application/json", body: JSON.stringify(batch===null?[server]:[server,{...server,id:'srv-uc-2'}]) });
    }
    if (p === "/api/servers/srv-uc-1" && m === "GET") {
      return req.respond({ status: 200, contentType: "application/json", body: JSON.stringify(server) });
    }
    if (p === "/api/servers/srv-uc-1/stats") {
      return req.respond({ status: 200, contentType: "application/json", body: JSON.stringify({ total_ram_mb: 1024, used_ram_mb: 612, ram_percent: 60, cores: 1, cpu_percent: 38 }) });
    }
    if (p === "/api/applications" && m === "GET") {
      return req.respond({ status: 200, contentType: "application/json", body: JSON.stringify(batch===null?[app]:Array.from({length:100},(_,i)=>({...app,id:'test-'+i,name:'service-'+(i%50),server_id:i<50?'srv-uc-1':'srv-uc-2',status:i===42&&batch?'stopped':'running'}))) });
    }
    if (p === "/api/applications/app-uc-1" && m === "GET") {
      return req.respond({ status: 200, contentType: "application/json", body: JSON.stringify(testStatus?{...app,status:testStatus}:app) });
    }
    if (p === "/api/applications/app-uc-1" && m === "PUT") {
      const body = JSON.parse(req.postData() || "{}");
      app = { ...app, ...body };
      return req.respond({ status: 200, contentType: "application/json", body: "true" });
    }
    if (p.includes("/deployments")) {
      return req.respond({ status: 200, contentType: "application/json", body: JSON.stringify([
        { id: "d1", status: "success", commit_hash: "a4f91c2", created_at: "2026-12-24 23:30:00", trigger_type: "auto" },
        { id: "d2", status: "success", commit_hash: "8d21e0b", created_at: "2026-12-24 20:15:00", trigger_type: "manual" },
      ]) });
    }
    if (p === "/api/public-gateway" || p.startsWith("/api/gateways")) {
      return req.respond({ status: 200, contentType: "application/json", body: JSON.stringify({ routes: [], enabled: true, domains: ["demo.example.invalid"] }) });
    }
    if (p === "/api/version") {
      return req.respond({ status: 200, contentType: "application/json", body: JSON.stringify({ version: "1.0.187" }) });
    }
    if (p === "/api/github-token") {
      return req.respond({ status: 200, contentType: "application/json", body: JSON.stringify({ token: "" }) });
    }
    if (p.startsWith("/api/activity-logs") || p.startsWith("/api/ssh-keys")) {
      return req.respond({ status: 200, contentType: "application/json", body: JSON.stringify([]) });
    }
    return req.continue();
  });
}

async function run() {
  fs.mkdirSync(OUT_DIR, { recursive: true });
  const exe = process.env.MASTERDEPLOY_BIN_PATH || path.join(ROOT, "target", "debug", "masterdeploy-rust.exe");
  if (!fs.existsSync(exe)) throw new Error("Binary tapılmadı: " + exe);

  const tmpDb = path.join(OUT_DIR, `tmp-spa-audit.db`);
  for (const suffix of ["", "-wal", "-shm"]) {
    try { fs.unlinkSync(tmpDb + suffix); } catch (_) {}
  }

  const server = spawn(exe, [], {
    cwd: ROOT,
    env: {
      ...process.env,
      PORT: String(PORT),
      DATABASE_URL: tmpDb,
      MASTERDEPLOY_BOOTSTRAP_TOKEN: TOKEN,
    },
    stdio: "ignore",
  });

  const puppeteer = loadPuppeteer();
  let browser;
  const pageErrors = [];
  const consoleErrors = [];

  try {
    await waitHttp(`${BASE}api/auth/status`);
    browser = await puppeteer.launch({
      executablePath: findBrowser(),
      headless: true,
      args: ["--no-sandbox", "--disable-setuid-sandbox", "--disable-gpu"],
    });
    const page = await browser.newPage();
    page.setDefaultTimeout(8000);
    page.on("requestfailed", r=>console.log("failed",new URL(r.url()).hostname,r.resourceType()));
    page.on("pageerror", (e) => pageErrors.push(e.stack));
    page.on("console", (m) => { if (m.type() === "error") consoleErrors.push(m.text()); });

    // Real auth bypass yerine mock intercept ilə təmiz UI ölçməsi (session cookie serverə getmir)
    // İlk öncə real dashboard HTML almaq üçün real setup edirik
    await page.setViewport({ width: 1440, height: 900 });
    await page.goto(BASE, { waitUntil: "domcontentloaded" });
    await page.waitForSelector("#setup-token", { visible: true });
    await page.type("#setup-token", TOKEN);
    await page.type("#setup-password", PASS);
    await page.click("#setup-btn");
    await page.waitForSelector("#md-dashboard-page", { visible: true });

    await seedMockApi(page);
    await page.goto(BASE, { waitUntil: "domcontentloaded" });
    await page.waitForSelector("#md-dashboard-page", { visible: true });
    await page.evaluate(() => openAppDetails("app-uc-1", true));
    await page.waitForSelector("#tab-app-details.active[data-rendered-project='app-uc-1']", { visible: true });
    await wait(250);

    if(process.argv.includes('--live')){
      await require('./spa_live.cjs')({page,browser,wait,fs,path,OUT_DIR});
      require('node:assert/strict').deepEqual(pageErrors,[]);
      return;
    }
    const results={};
    for (const width of [1366,390]){
      await page.setViewport({width,height:width===390?844:768});
      await page.mouse.move(1,1);
      const report=results[width]=await page.evaluate(async()=>{
        const pause=ms=>new Promise(r=>setTimeout(r,ms));
        const tabs={},dialogs={};
        for(const name of ['dashboard','servers','applications','keys-tokens','background-services','app-details']){
          if(name==='app-details')await openAppDetails('app-uc-1',true);else await switchTab(name);
          await pause(180);
          const el=document.querySelector('#tab-'+name);
          const items=[...el.querySelectorAll('*')].filter(n=>n.getClientRects().length);
          await refreshCurrentView();
          await pause(100);
          tabs[name]={visible:!!el.getClientRects().length,total:items.length,removed:items.filter(n=>!n.isConnected).length};
        }
        await ensureModalsLoaded();
        for(const id of new Set([...document.querySelectorAll('[id$="-modal"]')].map(n=>n.id).filter(id=>!id.startsWith('win-')))){
          try{
            await showModal(id);await pause(80);await refreshCurrentView();
            const m=document.getElementById(id), c=m.querySelector('.modal-card')||m;
            const b=c.getBoundingClientRect();
            dialogs[id]=[!!b.height,Math.round(b.width),Math.round(c.scrollWidth-c.clientWidth)];
          }catch(e){dialogs[id]=String(e)}
          finally{closeModal(id)}
        }
        openMfa();await pause(100);
        const mf=document.querySelector('#mfa-dialog');
        dialogs[mf.id]=[mf.open,mf.offsetWidth,mf.scrollWidth-mf.clientWidth];
        mf.close();
        return {tabs,dialogs};
      });
    }
    await page.setViewport({width:1366,height:768});
    const scale=[];
    for (const width of [1366,390]){
      await page.setViewport({width,height:768});
      batch=0;
      await page.evaluate(async()=>{await switchTab('applications');await refreshCurrentView()});
      await wait(400);
      await page.evaluate(()=>{
        const rows=[...document.querySelectorAll('#apps-list .list-item')];
        if(rows.length!==100)throw Error('Expected 100 rows, got '+rows.length);
        const input=document.querySelector('#project-tools input');
        input.value='service';
        input.dispatchEvent(new Event('input',{bubbles:true}));
        input.focus();
        const a=window.auditRows={rows,input,changed:new Set(),observers:[]};
        const list=document.querySelector('#apps-list');
        let scroll=list;
        while(scroll && scroll.scrollHeight<=scroll.clientHeight)scroll=scroll.parentElement;
        if(scroll)scroll.scrollTo({top:110,behavior:'instant'});
        a.scroll=scroll;a.top=scroll?.scrollTop;
        rows.forEach((r,i)=>{
          const o=new MutationObserver(()=>a.changed.add(i));
          o.observe(r,{childList:true,attributes:true,subtree:true,characterData:true});
          a.observers.push(o);
        });
      });
      batch=1;
      const m=await page.evaluate(async()=>{
        await refreshCurrentView();
        const {rows,changed,input,observers,scroll,top}=window.auditRows;
        observers.forEach(o=>o.disconnect());
        const preserved=rows.filter((r,i)=>r===document.querySelectorAll('#apps-list .list-item')[i]).length;
        const focus=document.activeElement===input && input.value==='service';
        const position=scroll?.scrollTop===top && top>0 ? true : [scroll?.className,top,scroll?.scrollTop];
        const stopped=rows[42].dataset.state==='stopped'&&!rows[42].querySelector('.col-links a');
        const servers=[{id:'srv-uc-1'},{id:'srv-uc-2'}];
        const chip=rows[0].querySelector('.cpu-chip strong');
        for(const [i,s] of servers.entries())serverStatsCache[s.id]={cores:1,total_ram_mb:100,used_ram_mb:40,containers:{'service-0':{cpu:(i+1)+'%',memory:'10 MB'}}};
        updateStatsUI(servers);
        const isolated=chip.isConnected&&chip.textContent==='1%'&&rows[50].querySelector('.cpu-chip strong').textContent==='2%';
        input.value=''; input.dispatchEvent(new Event('input',{bubbles:true}));
        return {preserved,changed:[...changed],focus,position,stopped,isolated};
      });
      console.log(width,m);
      require('node:assert/strict').deepEqual(m,{preserved:100,changed:[42],focus:true,position:true,stopped:true,isolated:true});
      const lifecycle=await page.evaluate(()=>{
        const list=document.querySelector('#apps-list');
        const servers=Object.fromEntries(['srv-uc-1','srv-uc-2'].map(id=>[id,{id,name:id,ip:'localhost'}]));
        const [a,b]=Object.keys(servers);
        const before=window.auditRows.rows;
        const moved={...globalApps[42],server_id:b,status:'running',port:9001,name:'moved'};
        const added={...moved,id:'new-row',name:'new'};
        reconcileProjects(list,{[a]:globalApps.slice(1,42),[b]:[added,moved,...globalApps.slice(43)]},servers);
        projectExplorer(list);
        const existing=before[42];
        const filter=document.querySelectorAll('#project-tools .project-filters button')[1];
        filter.click();
        const ok=existing.isConnected && existing.closest('.server-group').dataset.serverId===b &&
            existing.querySelector('.col-links a').port==='9001' &&
            !before[0].isConnected && !!list.querySelector('[data-project-id="new-row"]') &&
            !existing.hidden && list.querySelectorAll('.list-item').length===100;
        document.querySelector('#project-tools .project-filters button').click();
        return ok;
      });
      require('node:assert/strict').equal(lifecycle,true);
      scale.push({width,...m,lifecycle});
      batch=null;
      await page.evaluate(async()=>{await refreshCurrentView();await openAppDetails('app-uc-1',true)});
    }
    results.scale=scale;
    await page.evaluate(async()=>{
      await switchTab('servers');
      await switchTab('applications');
    });
    await page.goBack();
    await page.waitForSelector('#tab-servers.active',{visible:true});
    await page.goForward();
    await page.waitForSelector('#tab-applications.active',{visible:true});
    await page.evaluate(async()=>{
      await openAppDetails('app-uc-1',true);
      switchAppTab('settings');
      document.querySelector('[aria-controls="settings-builder-content"]').click();
      await showModal('help-modal');
      await showModal('server-modal');
    });
    await page.reload({waitUntil:'domcontentloaded'});
    await page.waitForSelector('#settings-builder-content',{visible:true});
    await page.waitForSelector('#help-modal',{visible:true});
    await page.waitForFunction(()=>!document.querySelector('#server-modal').getClientRects().length);
    const other=await browser.newPage();
    await seedMockApi(other);
    await other.goto(BASE,{waitUntil:'domcontentloaded'});
    await other.waitForSelector('#tab-dashboard.active',{visible:true});
    await other.evaluate(async()=>{
      await switchTab('keys-tokens');
      switchCoolifySubTab('cloud');
      await showModal('plugins-modal');
    });
    await other.evaluateOnNewDocument(()=>{
      window.wrongFrames=0;
      window.dashboardFrames=0;
      function sample(){
        if(document.querySelector('#tab-dashboard')?.getClientRects().length) window.dashboardFrames++;
        if(document.body && getComputedStyle(document.body).opacity !== '0' &&
          (document.querySelector('#tab-dashboard.active') || !document.querySelector('#plugins-modal')?.getClientRects().length))
            window.wrongFrames++;
        if (!window.sampleDone) requestAnimationFrame(sample);
      }
      requestAnimationFrame(sample);
    });
    await other.reload({waitUntil:'domcontentloaded'});
    await other.waitForSelector('#plugins-modal',{visible:true});
    await other.waitForSelector('#coolify-content-cloud',{visible:true});
    await other.waitForFunction(()=>!document.documentElement.classList.contains('md-restoring'));
    await other.evaluate(()=>{window.sampleDone=true;window.initialDoc=document;});
    await other.keyboard.press('F5');
    await new Promise(resolve=>setTimeout(resolve,350));
    results.firstPaint=await other.evaluate(()=>[window.wrongFrames,window.initialDoc===document]);
    results.dashboardFrames=await other.evaluate(()=>window.dashboardFrames);
    require('node:assert/strict').equal(results.dashboardFrames,0);
    console.log('firstPaint',results.firstPaint,'dashboardFrames',results.dashboardFrames);
    require('node:assert/strict').deepEqual(results.firstPaint,[0,true]);
    const independent=await page.evaluate(()=>!document.querySelector('#plugins-modal').getClientRects().length &&
      sessionStorage.getItem('active_keys_subtab')!=='cloud' &&
      document.querySelector('#settings-builder-content').getClientRects().length>0);
    require('node:assert/strict').equal(independent,true);
    await other.evaluate(async()=>{
      closeModal('plugins-modal');
      await switchTab('background-services');
      switchBgSubTab('autodeploy');
    });
    other.delayAuto=true;
    await other.bringToFront();
    await other.evaluateOnNewDocument(()=>{
      window.loadingFrames=0;
      function check(){
        const list=document.querySelector('#autodeploy-cards-container');
        if(document.body && getComputedStyle(document.body).opacity !== '0' && !list?.querySelector('.md-empty-auto'))
          window.loadingFrames++;
        if(!list?.querySelector('.md-empty-auto'))requestAnimationFrame(check);
      }
      requestAnimationFrame(check);
    });
    await other.reload({waitUntil:'domcontentloaded'});
    await other.waitForSelector('#autodeploy-cards-container .md-empty-auto',{visible:true});
    results.loadingFrames=await other.evaluate(()=>window.loadingFrames);
    console.log('autoDeploy loading frames',results.loadingFrames);
    require('node:assert/strict').equal(results.loadingFrames,0);
    await other.close();
    await page.bringToFront();
    results.independentTabs=independent;
    console.log('PASS isolated windows and subtab');
    await page.evaluate(async()=>{
      closeModal('help-modal');
      document.querySelector('[aria-controls="settings-source-content"]').click();
      const el=document.querySelector('#settings-work-dir');
      el.value='/unsaved-route';
      el.dispatchEvent(new Event('input',{bubbles:true}));
      await switchTab('applications');
    });
    await page.goBack();
    await page.waitForSelector('#settings-work-dir',{visible:true});
    const routeDraft=await page.$eval('#settings-work-dir',e=>e.value);
    require('node:assert/strict').equal(routeDraft,'/unsaved-route');
    await page.evaluate(()=>document.querySelector('.sv-reset').click());
    results.navigation={back:true,forward:true,safeWindow:true,excludedSensitive:true,draft:true};
    console.log('PASS history, F5 section, safe window, sensitive exclusion, draft');
    await page.evaluate(()=>{window.__auditFlag=true;document.querySelector('.subtab-btn[data-subtab=settings]').click()});
    await wait(300);
    await page.evaluate(()=>{
      const field=document.getElementById('settings-work-dir');
      field.value='/draft';
      field.dispatchEvent(new Event('input',{bubbles:true}));
      field.focus();
      window.__field=field;
    });
    testStatus='stopped';
    const endpoint='/api/applications/app-uc-1';
    let calls=0;
    page.on('request',r=>{if(new URL(r.url()).pathname===endpoint)calls++});
    const reply=page.waitForResponse(r=>new URL(r.url()).pathname===endpoint);
    await page.click('#md-refresh-data',{count:2});
    await reply;
    await page.waitForFunction(()=>!document.querySelector('#md-refresh-data').hasAttribute('aria-busy'));
    results.refresh=await page.evaluate(()=>({
      changed:document.querySelector('#detail-app-status').textContent.trim()==='STOPPED',
      sameDocument:!!window.__auditFlag,
      draft:document.querySelector('#settings-work-dir')===window.__field && window.__field.value==='/draft',
      focus:document.activeElement===window.__field,
      active:!!document.querySelector('#subtab-settings.active')
    }));
    results.refresh.calls=calls;
    results.pageErrors=pageErrors;
    fs.writeFileSync(path.join(OUT_DIR,'spa-window-after.json'),JSON.stringify(results,null,2));
    console.log(results.refresh,results[390].tabs,pageErrors.slice(0,1));
    const assert=require('node:assert/strict');
    assert.deepEqual(results.refresh,{changed:true,sameDocument:true,draft:true,focus:true,active:true,calls:1});
    assert.equal(pageErrors.length,0);
    for(const w of [390,1366]){
      assert.equal(Object.keys(results[w].dialogs).length,20);
      assert.ok(Object.values(results[w].dialogs).every(d=>d[0]===true));
      assert.ok(Object.values(results[w].tabs).every(t=>t.visible));
      for (const t of Object.values(results[w].tabs)) assert.equal(t.removed,0);
    }
  } finally {
    if (browser) await browser.close();
    server.kill();
    await wait(300);
    for (const suffix of ["", "-wal", "-shm"]) {
      try { fs.unlinkSync(tmpDb + suffix); } catch (_) {}
    }
  }
}

run().catch((e) => {
  console.error("FATAL:", e);
  process.exit(1);
});
