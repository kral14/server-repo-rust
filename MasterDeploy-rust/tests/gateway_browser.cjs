const puppeteer = require(process.env.PUPPETEER_PATH);
const assert = require('node:assert/strict');
(async () => {
    const browser = await puppeteer.launch({executablePath: process.env.CHROME_PATH, headless:true});
    try {
        const page = await browser.newPage();
        const base = process.env.TEST_URL;
        await page.setRequestInterception(true);
        page.on('request', r => r.url().startsWith(base + '/') ? r.continue() : r.abort());
        await page.goto(base);
        await page.waitForSelector('#login-password');
        await page.waitForFunction(()=>document.querySelector('#md-auth-page img')?.naturalWidth>0);
        if (process.env.MD_LOGO_PREVIEW) {
            await page.setViewport({width:560,height:640});
            await page.screenshot({path:process.env.MD_LOGO_PREVIEW});
            await page.setViewport({width:1280,height:800});
        }
        await page.type('#login-password', process.env.TEST_PASSWORD);
        await page.click('#login-btn');
        await page.waitForSelector('#auth-logout-btn');
        page.on('pageerror',e => console.error(e.message));
        if (!process.env.INSTALL_ONLY) {
            await page.evaluate(async () => {
                const check = (ok, label) => { if (!ok) throw new Error(label); };
                check(await ensureModalsLoaded(), 'modal bundle');
                for (const id of ['activity-project-filter','plugins-modal','server-modal','app-modal','github-modal']) {
                    check(document.querySelectorAll('#'+id).length === 1, id);
                }
                check(typeof showGatewayDemo === 'undefined', 'demo must stay in fixtures');
                const originalFetch = window.fetch;
                let reads = 0;
                let plugin = {id:'mastergateway',runtime_state:'not_installed',checks:{host_helper:true}};
                window.fetch = (url, ...args) => {
                    if (url === '/api/ssh-keys') return Promise.resolve(Response.json([{name:'key <test>', id:'fake-key'}]));
                    if (url !== '/api/plugins') return originalFetch(url,...args);
                    reads++;
                    return Promise.resolve(Response.json([plugin]));
                };
                try {
                    const dropdown = document.createElement('select');
                    dropdown.id = 'test-ssh-dropdown';
                    document.body.append(dropdown);
                    await loadSshKeysDropdown(dropdown.id,'fake-key');
                    check(dropdown.value === 'fake-key' && dropdown.selectedOptions[0].text.includes('<test>'), 'SSH key selection');
                    dropdown.remove();
                    const apps = window._cachedAppList;
                    window._cachedAppList = [{name:'test-app-a'}];
                    populateActivityProjectFilter([]);
                    const filter = document.querySelector('#activity-project-filter');
                    check([...filter.options].some(o=>o.value === 'test-app-a'), 'activity projects');
                    window._cachedAppList = [{name:'test-app-b'}];
                    populateActivityProjectFilter([]);
                    check([...filter.options].some(o=>o.value === 'test-app-b'), 'activity refresh');
                    window._cachedAppList = apps;
                    await showModal('plugins-modal');
                    check(reads === 1, 'one plugin read per open');
                    const form = document.querySelector('#gateway-provision-form');
                    const {mode, suffix} = form.elements;
                    check(suffix.disabled && !suffix.getClientRects().length, 'hidden domain in Funnel');
                    mode.value = 'direct';
                    mode.dispatchEvent(new Event('change'));
                    check(!suffix.disabled && suffix.getClientRects().length, 'direct domain');
                    mode.value = 'funnel';
                    mode.dispatchEvent(new Event('change'));
                    check(suffix.disabled, 'switch back to Funnel');
                    const details = document.querySelector('.gw-diagnostics');
                    check(!details.open, 'compact status');
                    details.open = true;
                    plugin = {...plugin,installed:true,runtime_state:'ready',checks:{cloudflare_origin:true,funnel_active:false}};
                    await loadPlugins();
                    check(document.querySelector('.gw-diagnostics').open, 'retain diagnostics on refresh');
                    check(!document.querySelector('.gw-prov-card form, #plugins-list [name=slug]'), 'no publishing form on ready gateway');
                    check(!document.querySelector('.gw-prov-card').textContent.includes('Funnel'), 'hide inactive provider');
                } finally {
                    window.fetch = originalFetch;
                    closeModal('plugins-modal');
                }
            });
            console.log('PASS modal bundle, SSH selection, activity filter, plugin loading, gateway modes and diagnostics');
        }
        await page.addScriptTag({path:require('node:path').join(__dirname,'legacy_gateway_form.js')});
        assert.equal(await page.$eval('.topbar-brand img',img=>img.complete && img.naturalWidth>0),true);
        assert.equal(await page.$eval('link[rel="icon"]',el=>el.getAttribute('href')),'/masterdeploy.svg');
        if(process.env.INSTALL_ONLY) {
        await page.click('.nav-btn[onclick*="plugins-modal"]');
        await page.waitForSelector('#gateway-install',{visible:true});
        assert.equal(await page.$('#gateway-panel'),null);
        await page.click('#gateway-install');
        await page.waitForSelector('#gateway-installed',{visible:true});
        assert.equal(await page.$('#plugins-list form'),null);
        console.log('PASS install without projects');
        return;
        }
        await page.evaluate(async () => {
            const box = document.createElement('div');
            box.id = 'public-replica-test';
            document.body.append(box);
            await mountPublicGateway(box, 'primary');
        });
        await page.waitForSelector('#public-replica-test [name=backup] option[value="backup"]', {timeout:5000});
        assert.deepEqual(await page.$$eval('#public-replica-test [name=backup] option',els=>els.map(e=>e.value)), ['', 'backup']);
        await page.$eval('#public-replica-test',box=>box.remove());
        await page.evaluate(() => openAppDetails('primary'));
        await page.waitForSelector('#gateway-panel summary',{visible:true});
        await page.click('#gateway-panel summary');
        await page.waitForSelector('#app-public-gateway button',{visible:true});
        assert.equal(await page.$eval('#gateway-local',el=>el.open),false);
        await page.click('#gateway-local summary');
        await page.waitForSelector('#gateway-secondary option[value="backup"]');
        assert.equal(await page.$('#gateway-secondary option[value="primary"]'),null);
        assert.deepEqual(await page.$$eval('#gateway-secondary option',els=>els.map(e=>e.value)), ['', 'backup']);
        const result = await page.evaluate(async () => {
            const request = gatewayRequest;
            const route = {slug:'md-funnel-10000',primary_id:'primary',revision:'live'};
            const item = {active:false,hostname:'test.demo.ts.net:10000',revision:'live',pending:true,message:'SSH bağlantısı yenidən yoxlanılacaq'};
            const report = {time:Date.now()/1000,routes:{[route.slug]:item}};
            const box = document.getElementById('app-public-gateway');
            const href = () => box.querySelector('a')?.href || '';
            const response = () => new Response(JSON.stringify({routes:[route],report}));
            try {
                gatewayRequest = async (path,opts) => path==='/public' ? response() : request(path,opts);
                await refreshGateways();
                const shown = href(), msg = box.innerText, active = gatewayAddress(report,route);
                let release;
                const slow = new Promise(resolve=>{release=resolve;});
                gatewayRequest = async (path,opts) => path==='/public' ? slow : request(path,opts);
                const delayed = refreshGateways();
                const during = href();
                const old = response();
                gatewayRequest = async (path,opts) => path==='/public' ? response() : request(path,opts);
                item.revision='new';
                await refreshGateways();
                release(old);
                await delayed;
                await new Promise(resolve=>requestAnimationFrame(resolve));
                const after = href();
                item.revision='live';
                item.active=true;
                report.time-=100;
                const stale = gatewayLinkState(report,route).url;
                return {shown,msg,active,during,after,stale};
            } finally { gatewayRequest=request; await refreshGateways(); }
        });
        assert.equal(result.shown,'https://test.demo.ts.net:10000/');
        assert.match(result.msg,/əlçatan deyil/);
        assert.match(result.msg,/SSH/);
        assert.equal(result.active,'');
        assert.equal(result.during,result.shown);
        assert.equal(result.after,'');
        assert.equal(result.stale,'');
        console.log('PASS inactive link visible, delayed refresh, changed revision and stale report');
        const cf=await page.evaluate(async()=>{
            const original=gatewayRequest;
            const requests=[];
            const data={report:{time:Date.now()/1000,cloudflare_zone:'mdgate.win',
                funnel:{available:[443],shared:'test.demo.ts.net:8443'},routes:{}},
                projects:[['primary','Lechek · ubuntu']],routes:[],paused:[]};
            const host='lechek.mdgate.win';
            gatewayRequest=async(path,opts)=>{
                if(opts?.method==='POST'){
                    const p=JSON.parse(opts.body);
                    requests.push([path,p.primary_id,p.action||p.slug]);
                    if(p.action==='pause'){data.paused=data.routes;data.routes=[];delete data.report.routes[host];}
                    else if(p.action==='delete'){data.paused=[];data.routes=[];}
                    else {data.routes=[p];data.paused=[];data.report.routes[host]={hostname:host,active:true};}
                }
                return new Response(JSON.stringify(data));
            };
            try {
                await showProjectLinks('primary');
                const dlg=document.querySelector('#md-project-links');
                const click=async text=>{
                    [...dlg.querySelectorAll('button')].find(b=>b.textContent===text).click();
                    if (['Domenlə yayımla','Linki sil'].includes(text)) {
                        if (!document.querySelector('#confirm-card-modal:modal')) throw new Error('missing card');
                        document.getElementById('confirm-card-yes').click();
                    }
                    await new Promise(resolve=>setTimeout(resolve,20));
                };
                const options=dlg.querySelectorAll('section').length;
                const field=dlg.querySelector('.md-subdomain input');
                const submit=[...dlg.querySelectorAll('button')].find(b=>b.textContent==='Domenlə yayımla');
                if(field.value!=='lechek')throw new Error('missing default label');
                for(const value of ['admin','md-test','a.b','a-','lechek-','../test','aa','1c']){
                    field.value=value;field.dispatchEvent(new Event('input'));
                    if(!submit.disabled)throw new Error('invalid subdomain: '+value);
                }
                field.value='Lechek-Test';field.dispatchEvent(new Event('input'));
                if(submit.disabled || !dlg.textContent.includes('https://lechek-test.mdgate.win/'))throw new Error('custom domain');
                field.value='lechek';field.dispatchEvent(new Event('input'));
                await click('Domenlə yayımla');
                const url=dlg.querySelector('a').href;
                await click('Yayımı dayandır');
                await click('Yenidən yayımla');
                await click('Linki sil');
                dlg.close();
                return {url,options,requests};
            } finally {gatewayRequest=original;}
        });
        assert.equal(cf.url,'https://lechek.mdgate.win/');
        assert.equal(cf.options,1);
        const manage='/public/lechek.mdgate.win/manage';
        assert.deepEqual(cf.requests,[['/public','primary','lechek.mdgate.win'],[manage,'primary','pause'],
            ['/public','primary','lechek.mdgate.win'],[manage,'primary','delete']]);
        console.log('PASS logo and mocked project domain lifecycle');
        await page.select('#gateway-secondary','backup');
        await page.click('#gateway-form button');
        await page.waitForSelector('#gateway-list a[href]',{visible:true});
        assert.equal(await page.$eval('#gateway-list a',link => link.href),'http://127.0.0.2:18080/');
        await page.click('#gateway-list button');
        await page.waitForFunction(() => !document.querySelector('#gateway-list a'));
        await page.evaluate(() => openAppDetails('other'));
        await page.waitForFunction(() => currentAppDetailsId === 'other' && document.getElementById('gateway-panel'));
        await page.evaluate(async () => {
            document.getElementById('gateway-panel').open = true;
            await refreshGateways();
            if(document.getElementById('gateway-local').open) throw new Error('Other app inherited local panel');
            document.getElementById('gateway-local').open = true;
        });
        await page.waitForFunction(() => document.querySelector('#gateway-form').dataset.app === 'other');
        assert.deepEqual(await page.$eval('#gateway-secondary',s=>[s.disabled,s.value,s.options.length,s.getClientRects().length]),[true,'',1,0]);
        assert.ok(await page.$eval('#gateway-port',s=>s.getClientRects().length > 0));
        console.log('PASS Chrome filtered replica selection, optional backup, gateway creation and removal');
    } finally { await browser.close(); }
})().catch(error=>{console.error(error);process.exitCode=1;});