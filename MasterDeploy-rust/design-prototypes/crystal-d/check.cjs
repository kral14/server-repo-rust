const pp=require(process.env.PUPPETEER_PATH);
const url=require('node:url').pathToFileURL(require('node:path').resolve('preview/index.html')).href;
(async()=>{const b=await pp.launch({headless:true,executablePath:process.env.CHROME_PATH,args:['--enable-unsafe-swiftshader']});
try{
const p=await b.newPage();p.on('pageerror',e=>console.log(e.message));p.on('console',m=>{if(m.type()==='error') console.log(m.text().slice(0,1300))});
await p.setViewport({width:1300,height:820});
await p.goto(url);
const delay=n=>new Promise(r=>setTimeout(r,n));
const snap=async(name,all=false)=>{await delay(240);console.log(name,await p.$eval('output',e=>e.innerText));if(all)await p.screenshot({path:name+'.png'});else await (await p.$('#crystal')).screenshot({path:name+'.png'})};
const set=v=>p.$eval('input',(el,v)=>{el.value=v;el.dispatchEvent(new Event('input'));},v);
await set(53);await snap('studio',true);
await set(0);await snap('empty');
await p.click('button[data-mode=idle]');await snap('idle');
await p.click('button[data-mode=success]');await snap('done');
await p.click('button[data-mode=error]');await snap('error');
await p.click('#reset');await delay(1550);await p.click('#play');await snap('paused');
await p.click('#theme');await set(46);await p.setViewport({width:390,height:844});await snap('phone',true);
}finally{await b.close()}})()
