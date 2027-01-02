const {readFileSync:read,writeFileSync:write}=require('node:fs');
const raw=file=>read(file,'utf8');
const svg=raw('preview/brand.svg');
const paths=[...svg.matchAll(/ d="([^"]+)"/g)].map(m=>m[1]);
if(paths.length!==3) throw Error('Expected three MasterDeploy contours');
const code=require('esbuild').buildSync({entryPoints:['main.js'],bundle:true,minify:true,write:false,
    loader:{'.glsl':'text'},define:{LOGO:JSON.stringify(paths)},legalComments:'inline'}).outputFiles[0].text;
const html=raw('studio.html').replace('<!--brand-->',()=>svg).replace('/*style*/',()=>raw('style.css')).replace('/*code*/',()=>code)
  .replace('<!--license-->',()=> '<!-- Three.js\n'+raw('node_modules/three/LICENSE')+'-->');
write('preview/index.html',html);

const panel=require('esbuild').buildSync({entryPoints:['panel.js'],bundle:true,format:'esm',minify:true,
   write:false,loader:{'.glsl':'text'},define:{LOGO:JSON.stringify(paths)}}).outputFiles[0].text;
write('../../static/js/crystal-progress.js','/* Built from design-prototypes/crystal-d/panel.js with Three.js.\n'+raw('node_modules/three/LICENSE')+'*/\n'+panel);
