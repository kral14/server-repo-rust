import {createCrystal} from './engine.js';
const $=s=>document.querySelector(s);
const root=document.documentElement, canvas=$('#crystal'), slider=$('#progress');
const light=()=>root.classList.contains('light');
const label=(el,val)=>{el.title=val;el.setAttribute('aria-label',val)};

let engine;
try { engine=createCrystal(canvas) }
catch(e){ $('#fallback').hidden=false; throw e }
const {renderer,scene,camera,uniforms}=engine;
function resize(){
 const n=Math.max(1,Math.round(Math.min(1200,canvas.getBoundingClientRect().width*Math.min(2,Math.max(1.38,devicePixelRatio)))));
 renderer.setSize(n,n,false);uniforms.pixel.value=88/n;
 const c=$('#stars'),d=Math.min(2,devicePixelRatio);
 c.width=innerWidth*d;c.height=innerHeight*d;
 c.style.width=innerWidth+'px';c.style.height=innerHeight+'px';
 const ctx=c.getContext('2d');ctx.scale(d,d);
 let seed=97;const rand=()=>((seed=seed*16807%2147483647)/2147483647);
 for(let i=0;i<innerWidth*innerHeight/2200;i++){
   const x=rand()*innerWidth,y=rand()*innerHeight,r=.18+rand()**5*.94;
   ctx.fillStyle=light()?'#3e81be':'#9ccfff';ctx.globalAlpha=(.06+rand()*.45)*(light()?.52:1);
   ctx.beginPath();ctx.arc(x,y,r,0,Math.PI*2);ctx.fill();
   if(r>1){ctx.globalAlpha*=.55;ctx.fillRect(x-.32,y-3,.64,6);ctx.fillRect(x-3,y-.32,6,.64)}
 }
 render();
}
let mode='loading', value=0,t=0,age=0,cycle=true,paused=false,manual=false;
const set=(k,v)=>uniforms[k].value=v;
function render(){
 set('day',Number(light()));set('clockTime',t);set('fill',value/100);
 set('idle',mode==='idle'?Math.min(1,age*2,cycle?(4.6-age)*2:1):0);set('fail',Number(mode==='error'));
 set('kick',mode==='error'?Math.exp(-4*age):0);
 set('pulse',mode==='success'?age:-1);
 set('fade',mode==='success'&&cycle?Math.min(1,Math.max(0,(age-1.8)/.55)):0);
 const pct=mode==='idle'?'—':Math.round(value)+'%';
 if($('#pct').textContent!==pct) $('#pct').textContent=pct;
 slider.value=Math.round(value); slider.style.setProperty('--pct',Math.round(value)+'%');
 renderer.render(scene,camera);
}
function choose(m){
 const prev=mode;mode=m;age=0;manual=false;root.dataset.mode=m;
 if(m==='loading'||m==='idle')value=0;
 if(m==='success')value=100;
 if(m==='error'&&prev!=='loading'&&prev!=='error')value=63;
 for(const b of document.querySelectorAll('[data-mode]:is(button)'))b.setAttribute('aria-pressed',String(b.dataset.mode===m));
}
function play(p){
 paused=!p;const b=$('#play');b.classList.toggle('paused',paused);
 label(b,paused?'Davam et':'Fasilə');render();
}
function restart(){cycle=true;choose('loading');play(true)}
$('#reset').onclick=restart;
$('#play').onclick=()=>{
 if(manual){manual=false;age=1;cycle=true;play(true)}
 else play(paused)
};
for(const b of document.querySelectorAll('button[data-mode]')) b.onclick=()=>{
 cycle=b.dataset.mode==='loading';choose(b.dataset.mode);play(true);
};
slider.oninput=()=>{
 const v=+slider.value;
 if(mode!=='loading')choose('loading');
 manual=true;cycle=false;value=v;play(true);
 $('#play').classList.add('paused');label($('#play'),'Dolmanı davam etdir');
};
$('#theme').onclick=()=>{
 root.classList.toggle('light');label($('#theme'),light()?'Tünd fon':'Açıq fon');
 $('#theme svg').innerHTML=light()?'<path d="M21 13a9 9 0 0 1-10-10 9 9 0 1 0 10 10Z"/>':sun;
 resize();
};
const sun=$('#theme svg').innerHTML;
$('#full').onclick=()=>document.fullscreenElement?document.exitFullscreen():root.requestFullscreen();
document.onfullscreenchange=()=>label($('#full'),document.fullscreenElement?'Tam ekrandan çıx':'Tam ekran');
document.addEventListener('keydown',e=>{if(e.code==='Space'&&e.target===document.body){e.preventDefault();$('#play').click()}});
new ResizeObserver(resize).observe(canvas);window.addEventListener('resize',resize);
let last=performance.now();
function frame(now){
 const dt=Math.min(.12,(now-last)/1000);last=now;
 if(!paused&&!document.hidden){
   t+=dt;age+=dt;
   if(cycle){
     if(mode==='loading'&&age>.8){
       value=Math.min(100,value+dt*10);
       if(value===100)choose('success')
     }else if(mode==='success'&&age>2.35)choose('idle');
     else if(mode==='idle'&&age>4.6)choose('loading');
   }
   render();
 }
 requestAnimationFrame(frame);
}
choose('loading');resize();
if(matchMedia('(prefers-reduced-motion: reduce)').matches){value=55;play(false)}
requestAnimationFrame(frame);
