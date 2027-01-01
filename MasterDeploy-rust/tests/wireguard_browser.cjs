// Run only against an isolated, fresh test instance with a disposable VPN service.
const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const pp = require(process.env.PUPPETEER_PATH);
(async()=>{
 const base = 'http://127.0.0.1:15302/';
 const browser = await pp.launch({headless:true,executablePath:process.env.CHROME_PATH});
 try {
    const page = await browser.newPage();
    page.setDefaultTimeout(9000);
    await page.setRequestInterception(true);
    page.on('request',r=>r.url().startsWith(base)||r.url().startsWith('data:')?r.continue():r.abort());
    await page.goto(base);
    await page.waitForSelector('#setup-token',{visible:true});
    await page.type('#setup-token',process.env.TEST_BOOTSTRAP);
    await page.type('#setup-password','Test!7'+crypto.randomUUID());
    await page.click('#setup-btn');
    await page.waitForSelector('.nav-btn[onclick*="plugins-modal"]',{visible:true});
    await page.click('.nav-btn[onclick*="plugins-modal"]');
    await page.waitForFunction(()=>document.querySelector('#wg-state')?.textContent.includes('Aktiv'));
    await page.type('#wg-body input','Browser-'+crypto.randomUUID().slice(0,8));
    await page.click('#wg-add');
    await page.waitForFunction(()=>document.querySelector('dialog[open] img')?.naturalWidth>100);
    assert.match(await page.$eval('dialog[open] a',a=>a.download),/^md-\d+\.conf$/);
    await page.click('dialog[open] button');
    page.on('dialog',d=>d.dismiss());
    await page.waitForSelector('#wg-peers button',{visible:true});
    await page.click('#wg-peers button');
    await page.waitForSelector('#confirm-card-modal:modal');
    await page.click('#confirm-card-yes');
    await page.waitForFunction(()=>!document.querySelector('#wg-peers button'));
    console.log('PASS plugin, device, QR, config link, revocation');
 } finally {await browser.close();}
})().catch(e=>{console.error(e);process.exitCode=1;});
