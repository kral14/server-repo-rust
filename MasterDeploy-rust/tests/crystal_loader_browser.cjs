// Disposable local panel. All update status responses are synthetic.
const pp = require(process.env.PUPPETEER_PATH || 'puppeteer-core');
const assert = require('node:assert/strict');
const {execFileSync} = require('node:child_process');
const {randomUUID} = require('node:crypto');
const docker = (...args) => execFileSync('docker', args, {encoding:'utf8',timeout:20000}).trim();
const token=randomUUID();
(async()=>{
  let panel, browser;
  try {
        panel=docker('run','-d','--rm','-p','127.0.0.1::3000','-e','MASTERDEPLOY_BOOTSTRAP_TOKEN='+token,
            ...(process.env.MOUNT_STATIC!=='0'?['-v',require('node:path').resolve('static')+':/app/static:ro']:[]),
            process.env.TEST_IMAGE || 'masterdeploy:terminal-lab');
        const base='http://'+docker('port',panel,'3000/tcp')+'/';
        browser=await pp.launch({headless:true,args:['--enable-unsafe-swiftshader'],executablePath:process.env.CHROME_PATH});
        const page=await browser.newPage();
        await page.setViewport({width:1440,height:900});
        page.setDefaultTimeout(15000);
        await page.setRequestInterception(true);

        const state={state:'running',step:'pull',target_version:'v0.0.0',operation_id:'preview',progress:53,
            message:'Sınaq görüntüsü · Docker imici yüklənir.'};
        const errors=[];
        page.on('pageerror',e=>errors.push(e.message));
        page.on('request',r=>{
            if(r.url().startsWith(base+'api/system/update/status'))return r.respond({status:200,contentType:'application/json',body:JSON.stringify(state)});
            if(r.url().startsWith(base+'api/system/update')){errors.push('Unexpected update request');return r.abort()}
            return r.url().startsWith(base)?r.continue():r.abort();
        });
        const click=async sel=>{await page.waitForSelector(sel,{visible:true});await page.click(sel)};

        await page.goto(base);
        await click('#setup-token');
        await page.type('#setup-token',token);
        await page.type('#setup-password','T!2zz'+randomUUID());
        await click('#setup-btn');
        await page.waitForSelector('.nav-btn[data-tab=applications]');

        const logo=await page.$eval('.topbar-brand img',e=>getComputedStyle(e).content);
        assert(logo.includes('md-flight.webp'),logo);
        await page.evaluate(()=>showVersionSwitchProgress('v0.0.0',{target:'v0.0.0',id:'preview',start:Date.now(),previous:''}));
        await page.waitForSelector('#update-overlay .md-rendered[data-percent="53"]',{timeout:6000});
        await new Promise(resolve=>setTimeout(resolve,550));
        if(process.env.MD_LOADER_SHOT)await page.screenshot({path:process.env.MD_LOADER_SHOT});
        await page.setViewport({width:390,height:844});
        assert(await page.$eval('#update-overlay',e=>e.scrollWidth<=e.clientWidth+1));
        await click('#update-overlay .mu-close');
        await click('.mu-reopen');
        state.progress=82;
        await page.waitForSelector('.md-meter[data-percent="82"]');
        state.state='failed';
        await page.waitForSelector('.md-meter[data-state="error"][data-percent="82"]');
        await click('#update-overlay .mu-close');
        await page.emulateMediaFeatures([{name:'prefers-reduced-motion',value:'reduce'}]);
        assert((await page.$eval('.topbar-brand img',e=>getComputedStyle(e).content)).includes('md-flight-still.png'));
        assert.deepEqual(errors,[]);
        console.log('Header, 53→82%, mobile dialog, hide, restore, error and reduced motion passed');
  } finally {
    await browser?.close();
    if(panel) docker('rm','-f',panel);
  }
})().catch(e=>{console.error(e);process.exitCode=1;});
