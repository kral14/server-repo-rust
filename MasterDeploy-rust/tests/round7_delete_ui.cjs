// Disposable panel with a synthetic read-only host report. Never contacts live servers.
const pp=require(process.env.PUPPETEER_PATH),assert=require('node:assert/strict');
const {execFileSync}=require('node:child_process'),{randomUUID}=require('node:crypto');
const docker=(...a)=>execFileSync('docker',a,{encoding:'utf8',timeout:20000}).trim();
const token=randomUUID(), name='md-ui-'+randomUUID().slice(0,8);
const domain='edge-acceptance.mdgate.win';
const testImage=process.env.TEST_IMAGE||'masterdeploy:round6-local';
(async()=>{
let browser,container;
try{
  const imageArgs=['run','-d','--rm','--name',name,'-p','127.0.0.1::3000','--env','MASTERDEPLOY_BOOTSTRAP_TOKEN='+token];
  if(process.env.MOUNT_STATIC==='1') imageArgs.push('-v',require('node:path').resolve('static')+':/app/static:ro');
  imageArgs.push('--env','PATH=/tmp/md-probe:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin',testImage);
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
  const click=async sel=>{await page.waitForSelector(sel,{visible:true});await page.click(sel)};
  await page.goto(base);
  await click('#setup-token');await page.type('#setup-token',token);await page.type('#setup-password','T!2zz'+randomUUID());
  await click('#setup-btn');await page.waitForSelector('.nav-btn[data-tab=applications]');
  await page.waitForSelector('#delete-terminal-body',{visible:false});
  const result=await page.evaluate(async()=>{
    const original=window.fetch;
    const sleep=t=>new Promise(resolve=>setTimeout(resolve,t));
    let success=false, calls=0;
    window.fetch=async(url,options={})=>{
      if (url!=='/api/applications/test-ui') return original(url,options);
      if (options.method==='DELETE') return new Response('false',{status:202});
      calls++;
      return success ? new Response('Application not found',{status:404})
        : new Response(JSON.stringify({status:'delete_failed',runtime_error:'SSH_DENIED'}));
    };
    // Only the confirmation click and backend failure are synthetic.
    let task;
    window.showConfirmCard=options=>{task=options.onConfirm()};
    await deleteApp('test-ui','demo');
    await sleep(180);
    const term=document.querySelector('#delete-terminal-body');
    const pending=term.textContent;
    await task;
    const failed=term.textContent;
    success=true;
    [...term.querySelectorAll('button')].find(x=>x.textContent.includes('təkrarla')).click();
    await task;
    await sleep(1500);
    const done=term.textContent;
    const visible=term.getBoundingClientRect().height>0;
    window.fetch=original;
    return {pending,failed,done,visible,calls};
  });
  assert(!result.pending.includes('uğurla') && result.pending.includes('gözlənilir'));
  assert(result.failed.includes('SSH_DENIED') && !result.failed.includes('uğurla'));
  assert(result.done.includes('uğurla') && result.visible && result.calls===2,JSON.stringify(result));
  console.log('PASS accepted, error, manual retry, terminal stays visible');
} finally {
 if(browser) await browser.close();
 if(container)docker('rm','-f',container);
}
})().catch(e=>{console.error(e.message);process.exitCode=1});

