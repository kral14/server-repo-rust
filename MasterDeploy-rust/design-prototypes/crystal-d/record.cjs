const pp=require(process.env.PUPPETEER_PATH || 'puppeteer-core');
const url=require('node:url').pathToFileURL(require('node:path').resolve('preview/index.html')).href;
const {spawn}=require('node:child_process');
const {once}=require('node:events');
(async()=>{
const b=await pp.launch({headless:true,executablePath:process.env.CHROME_PATH,args:['--enable-unsafe-swiftshader']});
const ff=spawn('ffmpeg',['-y','-loglevel','error','-f','image2pipe','-framerate','24','-vcodec','mjpeg','-i','pipe:0','-c:v','libx264','-crf','15','-pix_fmt','yuv420p','-movflags','+faststart','masterdeploy-crystal.mp4'],{stdio:['pipe','ignore','inherit']});
try{
const page=await b.newPage();
await page.setViewport({width:960,height:700});
await page.evaluateOnNewDocument(()=>{
   window.requestAnimationFrame=f=>{window.nextFrame=f;return 1};
   performance.now=()=>0;
});
await page.goto(url);
await page.evaluate(()=>{
 const c=document.createElement('canvas');c.width=c.height=640;const ctx=c.getContext('2d');
 const g=ctx.createRadialGradient(320,308,0,320,308,392);
 g.addColorStop(0,'#0b2858');g.addColorStop(1,'#050b17');
 window.capture=(i)=>{
   window.nextFrame(i*1000/24);
   ctx.fillStyle=g;ctx.fillRect(0,0,640,640);
   ctx.drawImage(document.querySelector('#stars'),0,0,640,640);
   ctx.drawImage(document.querySelector('#crystal'),0,0,640,640);
   return c.toDataURL('image/jpeg',.98).split(',')[1];
 };
});
for(let i=0;i<430;i++){
 const frame=await page.evaluate(i=>window.capture(i),i);
 if(!ff.stdin.write(Buffer.from(frame,'base64')))await once(ff.stdin,'drain');
 if(i%100===0)console.log(i);
}
}finally{ff.stdin.end();await b.close();await once(ff,'close')}
})()
