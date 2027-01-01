// Use a disposable instance with MD_DEMO_HOST=demo.invalid, never an existing account.
const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const pp = require(process.env.PUPPETEER_PATH);
(async()=>{
 const base='http://127.0.0.1:15304/';
 const browser=await pp.launch({headless:true,executablePath:process.env.CHROME_PATH});
 try {
  const page=await browser.newPage();
  page.setDefaultTimeout(8000);
  await page.setRequestInterception(true);
  page.on('request',r=>r.url().startsWith(base)?r.continue():r.abort());
  const click=async s=>{await page.waitForSelector(s,{visible:true});await page.click(s);};
  await page.goto(base);
  await click('#setup-token');
  await page.type('#setup-token',process.env.TEST_BOOTSTRAP);
  await page.type('#setup-password','Test!8'+crypto.randomUUID());
  await click('#setup-btn');
  await click('.nav-btn[onclick*="plugins-modal"]');
  await click('#gateway-install');
  const gate=()=>page.evaluate(async()=> (await fetch('/_gateway_check')).status);
  await page.addScriptTag({path:require('node:path').join(__dirname,'legacy_gateway_form.js')});
  await page.evaluate(() => showGatewayDemo(document.querySelector('.gw-prov-card')));
  await page.waitForSelector('#gateway-demo button');
  assert.equal(await gate(),403);
  await click('#gateway-demo button');
  await page.waitForSelector('#gateway-demo a');
  assert.equal(await page.$eval('#gateway-demo a',a=>a.href),'https://demo.invalid/');
  assert.equal(await gate(),204);
  await click('#gateway-demo button');
  await page.waitForFunction(()=>document.querySelector('#gateway-demo small')?.textContent.includes('Dayandırılıb'));
  assert.equal(await gate(),403);
  console.log('PASS: plugin install, disabled gate, publish, URL, stop');
 } finally {await browser.close();}
})().catch(e=>{console.error(e.message);process.exitCode=1});
