const { execFileSync } = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');
const assert = require('node:assert/strict');
const puppeteer = require(require.resolve('puppeteer-core', { paths: [__dirname, path.resolve(__dirname, '../../codeneuron')] }));
const image = process.env.MD_TEST_IMAGE || 'masterdeploy:startup-4398';
const chrome = process.env.CHROME_PATH || 'C:/Program Files/Google/Chrome/Application/chrome.exe';
const proofs = path.resolve(__dirname, '../proofs/startup-4398');
const docker = (...args) => execFileSync('docker', args, { encoding: 'utf8', windowsHide: true }).trim();
const wait = ms => new Promise(resolve => setTimeout(resolve, ms));
const containers = [];
async function start(guarded) {
  // Docker remaps anonymous host ports on restart. Keep the test URL stable.
  const port = await new Promise((resolve,reject)=>{
    const socket = require('node:net').createServer();
    socket.once('error',reject);
    socket.listen(0,'127.0.0.1',()=>{
      const chosen=socket.address().port;
      socket.close(()=>resolve(chosen));
    });
  });
  const id = docker('run', '--pull=never', '-d', '-p', '127.0.0.1:'+port+':3000',
    '--tmpfs', '/app/data', ...(guarded ? ['-e', 'MD_REQUIRE_CONFIGURED=1'] : []), image);
  containers.push(id);
  return {id, url:'http://' + docker('port',id,'3000/tcp')};
}
async function poll(url) {
  for (let i=0;i<60;i++) {
    try { return await fetch(url + '/api/auth/status', {signal:AbortSignal.timeout(1200)}); } catch {}
    await wait(300);
  }
  throw Error('Panel failed to answer');
}
(async () => {
  let browser;
  try {
    fs.mkdirSync(proofs, {recursive:true});
    const fresh=await start(false), guarded=await start(true);
    assert.equal((await (await poll(fresh.url)).json()).setup_required,true);
    console.log('PASS first installation still available');
    const status=await poll(guarded.url);
    assert.equal(status.status,503);
    assert.equal(status.headers.get('cache-control'),'no-store');
    assert.deepEqual(await status.json(),{error:'starting'});
    for (const endpoint of ['setup','login']) {
      const post=await fetch(guarded.url+'/api/auth/'+endpoint,{method:'POST'});
      assert.equal(post.status,503);
    }
    docker('exec',guarded.id,'test','!','-e','/app/data/masterdeploy.db');
    console.log('PASS empty mount protected, no database or auth');
    // A slow Docker startup must survive a container restart without leaving
    // the waiting page or exposing setup, even when the first retry fails.
    browser=await puppeteer.launch({headless:true,executablePath:chrome});
    const page=await browser.newPage();
    const errors=[];
    page.on('pageerror',e=>errors.push(e.message));
    await page.evaluateOnNewDocument(()=>new MutationObserver(()=>{
      if(document.querySelector('#setup-token, #setup-username, [data-i18n="auth.setup.desc"]'))sessionStorage.setItem('setup-visible','yes');
    }).observe(document,{subtree:true,childList:true}));
    await page.setViewport({width:1440,height:900});
    const res=await page.goto(guarded.url+'/?view=projects');
    assert.equal(res.status(),503);
    await page.waitForSelector('main h1');
    for(const [width,height] of [[1440,900],[390,844],[320,568]]) {
      await page.setViewport({width,height});
      assert.ok(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth && !document.querySelector('form,input')));
      await page.screenshot({path:path.join(proofs,'waiting-'+width+'.png')});
    }
    if(process.env.MD_TEST_RESTART==='1'){
      await page.waitForSelector('main button:not([hidden])',{timeout:55000,visible:true});
      assert.equal(await page.$eval('main h1',el=>el.innerText),'Bağlantı gecikir');
      await page.screenshot({path:path.join(proofs,'slow-320.png')});
      docker('stop','-t','1',guarded.id);
      await page.click('main button');
      await page.waitForSelector('main button:enabled',{timeout:7000});
      assert.equal(await page.$('input'),null);
      docker('start',guarded.id);
      assert.equal((await poll(guarded.url)).status,503);
      console.log('PASS slow startup, manual retry, temporary disconnection, container restart');
    }
    docker('exec',guarded.id,'sqlite3','/app/data/masterdeploy.db',
      'CREATE TABLE users(id TEXT PRIMARY KEY,username TEXT UNIQUE NOT NULL,password_hash TEXT NOT NULL,created_at DATETIME DEFAULT CURRENT_TIMESTAMP);');
    await wait(4700);
    assert.equal((await poll(guarded.url)).status,503);
    assert.equal(docker('exec',guarded.id,'sqlite3','/app/data/masterdeploy.db',"select count(*) from sqlite_master where type='table';"),'1');
    console.log('PASS unconfigured database untouched and setup screen absent');
    docker('exec',guarded.id,'sqlite3','/app/data/masterdeploy.db',
      "insert into users(id, username, password_hash) values('fixture','fixture','invalid');");
    await page.waitForSelector('#login-username',{visible:true,timeout:48000});
    assert.equal(await page.evaluate(()=>sessionStorage.getItem('setup-visible')),null);
    assert.equal(new URL(page.url()).search,'?view=projects');
    assert.equal((await (await poll(guarded.url)).json()).setup_required,false);
    assert.deepEqual(errors,[]);
    console.log('PASS automatic login screen after delayed mount, no setup flash, no URL loss');
  } finally {
    if(browser) await browser.close();
    for(const id of containers) { docker('rm','-f',id); }
  }
})().catch(e=>{ console.error(e); process.exitCode=1; });