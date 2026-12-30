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
        await page.type('#login-password', process.env.TEST_PASSWORD);
        await page.click('#login-btn');
        await page.waitForSelector('#auth-logout-btn');
        page.on('pageerror',e => console.error(e.message));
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
        });
        await page.waitForFunction(() => document.querySelector('#gateway-form').dataset.app === 'other');
        assert.deepEqual(await page.$eval('#gateway-secondary',s=>[s.disabled,s.value,s.options.length,s.getClientRects().length]),[true,'',1,0]);
        assert.ok(await page.$eval('#gateway-port',s=>s.getClientRects().length > 0));
        console.log('PASS Chrome filtered replica selection, optional backup, gateway creation and removal');
    } finally { await browser.close(); }
})().catch(error=>{console.error(error);process.exitCode=1;});