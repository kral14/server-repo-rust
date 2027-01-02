// Regenerate the compact transparent loop using the same renderer as the dashboard.
const pp=require(process.env.PUPPETEER_PATH || 'puppeteer-core');
const fs=require('node:fs');
const path=require('node:path');
const {execFileSync}=require('node:child_process');
const dir=fs.mkdtempSync(path.join(require('node:os').tmpdir(),'md-frames-'));
const paths=[...fs.readFileSync('preview/brand.svg','utf8').matchAll(/ d="([^"]+)"/g)].map(m=>m[1]);
const code=require('esbuild').buildSync({entryPoints:['engine.js'],bundle:true,write:false,globalName:'crystal',loader:{'.glsl':'text'},define:{LOGO:JSON.stringify(paths)}}).outputFiles[0].text;
(async()=>{
 const b=await pp.launch({headless:true,executablePath:process.env.CHROME_PATH,args:['--enable-unsafe-swiftshader']});
 try {
    const p=await b.newPage();
    await p.addScriptTag({content:code});
    await p.evaluate(()=>{
      const c=document.createElement('canvas');
      const {renderer,uniforms,scene,camera}=crystal.createCrystal(c,512);
      renderer.setSize(384,384,false);
      uniforms.pixel.value=88/384;
      uniforms.idle.value=1;
      uniforms.pulse.value=-1;
      window.capture=(time)=>{
        uniforms.clockTime.value=time;
        renderer.render(scene,camera);
        return c.toDataURL().split(',')[1];
      }
    });
    for(let i=0;i<100;i++){
       const data=await p.evaluate(t=>window.capture(t),i/100*2*Math.PI/1.52);
       fs.writeFileSync(path.join(dir,i+'.png'),Buffer.from(data,'base64'));
    }
    execFileSync('python',['export.py',dir],{stdio:'inherit'});
 }finally{await b.close();fs.rmSync(dir,{recursive:true,force:true})}
})();
