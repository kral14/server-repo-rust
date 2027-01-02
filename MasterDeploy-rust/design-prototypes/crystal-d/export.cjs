// Regenerate the compact transparent loop using the same renderer as the dashboard.
// node export.cjs --stage renders the indeterminate deployment animation.
const stage=process.argv.includes('--stage');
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
    await p.evaluate(stage=>{
      const c=document.createElement('canvas');
      const {renderer,uniforms,scene,camera}=crystal.createCrystal(c,512);
      renderer.setSize(384,384,false);
      uniforms.pixel.value=88/384;
      uniforms.idle.value=stage ? 0 : 1;
      uniforms.pulse.value=-1;
      window.capture=(phase)=>{
        const time=phase*2*Math.PI/1.52;
        // Fill slowly, then let the wave recede before the loop repeats.
        if(stage) {
          const t=phase<0.72 ? phase/0.72 : (1-phase)/0.28;
          uniforms.fill.value=0.06+0.90*(0.5-0.5*Math.cos(t*Math.PI));
        }
        uniforms.clockTime.value=time;
        renderer.render(scene,camera);
        return c.toDataURL().split(',')[1];
      }
    },stage);
    // One strip per result so each stage can play independently, then hold the last frame.
    if (stage) {
      for (const mode of ['success','error']) {
        const data=await p.evaluate(mode=>{
          const c=document.createElement('canvas');
          const engine=crystal.createCrystal(c,512);
          const {renderer,uniforms,scene,camera}=engine;
          renderer.setSize(256,256,false);
          uniforms.pixel.value=88/256;
          const sheet=document.createElement('canvas');
          sheet.width=64*60;
          sheet.height=64;
          const ctx=sheet.getContext('2d');
          ctx.imageSmoothingQuality='high';
          const failed=mode==='error';
          uniforms.fill.value=failed ? 0.63 : 1;
          uniforms.fail.value=Number(failed);
          uniforms.stageSuccess={value:!failed};
          for(let i=0;i<60;i++){
            const age=i/25;
            uniforms.clockTime.value=age;
            uniforms.pulse.value=failed ? -1 : age;
            uniforms.kick.value=failed ? Math.exp(-4*age) : 0;
            renderer.render(scene,camera);
            ctx.drawImage(c,64*i,0,64,64);
          }
          engine.dispose();
          return sheet.toDataURL('image/webp',0.92).split(',')[1];
        },mode);
        fs.writeFileSync('../../static/media/md-stage-'+mode+'.webp',Buffer.from(data,'base64'));
      }
      if(process.argv.includes('--results-only')) return;
    }
    for(let i=0;i<100;i++){
       const data=await p.evaluate(t=>window.capture(t),i/100);
       fs.writeFileSync(path.join(dir,i+'.png'),Buffer.from(data,'base64'));
    }
    execFileSync('python',['export.py',dir,...(stage?['--stage']:[])],{stdio:'inherit'});
 }finally{await b.close();fs.rmSync(dir,{recursive:true,force:true})}
})();
