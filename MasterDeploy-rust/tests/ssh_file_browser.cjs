// Disposable panel with a synthetic key and intercepted Save. Never contacts live servers.
const pp=require(process.env.PUPPETEER_PATH),assert=require('node:assert/strict');
const {execFileSync}=require('node:child_process'),{randomUUID}=require('node:crypto');
const docker=(...a)=>execFileSync('docker',a,{encoding:'utf8',timeout:20000}).trim();
const token=randomUUID(), name='md-ui-'+randomUUID().slice(0,8);
const dir=require('node:fs').mkdtempSync(require('node:path').join(require('node:os').tmpdir(),'md-key-'));
(async()=>{
let browser,container;
try{
  container=docker('run','-d','--rm','--name',name,'-p','127.0.0.1::3000','--env','MASTERDEPLOY_BOOTSTRAP_TOKEN='+token,...["static/js/keys_tokens.js","static/tabs/keys_tokens.html","static/js/i18n.js","static/js/servers_module.js"].flatMap(f=>['-v',require('node:path').resolve(f)+':/app/'+f+':ro']),'masterdeploy:mdgate-local');
  const base='http://'+docker('port',container,'3000/tcp')+'/';
  browser=await pp.launch({headless:true,executablePath:process.env.CHROME_PATH});
  const page=await browser.newPage();
  page.setDefaultTimeout(12000);
  await page.setRequestInterception(true);
  let saved=0,correct=false;
  const key='-----BEGIN OPENSSH PRIVATE KEY-----\n'+'A'.repeat(96)+'\n-----END OPENSSH PRIVATE KEY-----\n';
  page.on('request',r=>{
    if(r.url()===base+'api/ssh-keys' && r.method()==='POST'){
      saved++;correct=JSON.parse(r.postData()).private_key.replace(/\s/g,'')===key.replace(/\s/g,'');
      return r.respond({status:200,body:'{}'});
    }
    if(r.url().endsWith('/host-key/probe'))return r.respond({status:502,contentType:'text/html',body:'<!DOCTYPE html>Cloudflare Oops'});
    return r.url().startsWith(base)?r.continue():r.abort();
  });
  page.on('dialog',d=>d.accept());
  page.on('pageerror',e=>console.log('page error',e.message.slice(0,150)));
  const click=async sel=>{await page.waitForSelector(sel,{visible:true});await page.click(sel)};
  await page.goto(base);
  await click('#setup-token');await page.type('#setup-token',token);await page.type('#setup-password','T!2zz'+randomUUID());
  await click('#setup-btn');await page.waitForSelector('.nav-btn[data-tab=applications]');
  await click('.nav-btn[data-tab="keys-tokens"]');
  await page.waitForSelector('#kt-key-private');
  console.log(await page.evaluate(()=>[typeof ktOpenAddSshModal,typeof ktSetupKeyFile,!!document.querySelector('#kt-key-file'),document.getElementById('kt-key-private').parentNode.outerHTML.slice(0,140)]));
  await page.evaluate(()=>ktOpenAddSshModal());
  await page.waitForSelector('#kt-key-pick',{visible:true});
  const path=require('node:path').join(dir,'trial.key');
  require('node:fs').writeFileSync(path,key.replace(/\n/g,'\r\n'));
  const [chooser]=await Promise.all([page.waitForFileChooser(),click('#kt-key-pick')]);
  await chooser.accept([path]);
  await page.waitForFunction(()=>document.querySelector('#kt-key-file-status').textContent==='trial.key');
  assert(await page.$eval('#kt-key-private',el=>el.hidden&&el.value.startsWith('-----BEGIN')));
  assert.equal(await page.$eval('#kt-key-name',el=>el.value),'trial');
  assert.equal(saved,0);
  await click('#kt-key-clear');
  const drop=(filename,content)=>page.evaluate((filename,content)=>{
    const transfer=new DataTransfer();transfer.items.add(new File([content],filename));
    document.querySelector('#kt-key-private').dispatchEvent(new DragEvent('drop',{bubbles:true,cancelable:true,dataTransfer:transfer}));
  },filename,content);
  for(const [file,txt] of [['wrong.pub',key],['wrong.key','ssh-ed25519 test'],['bad.key','bogus'],['large.key','x'.repeat(65537)]]){
    await drop(file,txt);
    await page.waitForFunction(()=>document.querySelector('#kt-key-file-status').hasAttribute('data-error')&&!document.querySelector('#kt-ssh-overlay button[type=submit]').disabled);
    assert.equal(await page.$eval('#kt-key-private',el=>el.value.length),0);
  }
  await page.type('#kt-key-name','Selected');
  await drop('id_ed25519',key);
  await page.waitForFunction(()=>document.querySelector('#kt-key-private').hidden);
  assert.equal(await page.$eval('#kt-key-name',el=>el.value),'Selected');
  for(const width of [1440,390,320]){
    await page.setViewport({width,height:690});
    assert(await page.$eval('#kt-ssh-overlay .kt-overlay-card',el=>el.scrollWidth<=el.clientWidth+1&&el.getBoundingClientRect().right<=innerWidth));
  }
  assert.equal(saved,0);
  await click('#kt-ssh-overlay button[type=submit]');
  await page.waitForSelector('#kt-ssh-overlay',{hidden:true});
  assert.equal(saved,1);assert(correct);
  assert.equal(await page.$eval('#kt-key-private',el=>el.value.length),0);
  await page.evaluate(()=>ktOpenAddSshModal());
  await page.type('#kt-key-private','manual input');
  await click('#kt-ssh-overlay .kt-btn-cancel');
  assert.equal(await page.$eval('#kt-key-private',el=>el.value.length),0);
  const message=await page.evaluate(async()=>{
    document.getElementById('hk-server-id').value='mock';
    await probeServerHostKey();
    return document.getElementById('hk-error-box').textContent;
  });
  assert(message.includes('502')&&!message.includes('DOCTYPE'));
  console.log('PASS picker, drop, public/malformed/oversize, manual, no early post, submit, clear, 3 widths, HTML error');
} finally {
 require('node:fs').rmSync(dir,{recursive:true,force:true});
 if(browser)await browser.close();
 if(container)docker('rm','-f',container);
}
})().catch(e=>{console.error(e);process.exitCode=1});
