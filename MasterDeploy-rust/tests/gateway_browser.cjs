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
        await page.evaluate(() => openAppDetails('primary'));
        await page.waitForSelector('#gateway-panel summary',{visible:true});
        await page.click('#gateway-panel summary');
        await page.waitForSelector('#gateway-secondary option[value="backup"]');
        assert.equal(await page.$('#gateway-secondary option[value="primary"]'),null);
        await page.select('#gateway-secondary','backup');
        await page.click('#gateway-form button');
        await page.waitForSelector('#gateway-list a[href]',{visible:true});
        assert.equal(await page.$eval('#gateway-list a',link => link.href),'http://127.0.0.2:18080/');
        await page.click('#gateway-list button');
        await page.waitForFunction(() => !document.querySelector('#gateway-list a'));
        console.log('PASS Chrome plugin installation, project selection, gateway creation and removal');
    } finally { await browser.close(); }
})().catch(error=>{console.error(error);process.exitCode=1;});