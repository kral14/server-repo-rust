import {createCrystal} from './engine.js';

// Only progress meters that have a numeric source need a WebGL context.
export function mount(canvas) {
    if (!canvas.isConnected || matchMedia('(prefers-reduced-motion: reduce)').matches) return;
    const engine=createCrystal(canvas,256);
    const {renderer,uniforms,scene,camera}=engine;
    const size=192;
    renderer.setSize(size,size,false);
    uniforms.pixel.value=88/size;
    const start=performance.now();
    let last=0,changed=start,mode='',value=0;
    function tick(now){
        if(!canvas.isConnected) {engine.dispose();return}
        requestAnimationFrame(tick);
        if(document.hidden || now-last<38 || !canvas.getClientRects().length)return;
        const next=canvas.dataset.state;
        if(next!==mode){changed=now;mode=next;}
        const age=(now-changed)/1000;
        if((mode==='success'||mode==='error')&&age>2.4&&last>changed+2300)return;
        const target=Math.min(1,Math.max(0,Number(canvas.dataset.percent)/100 || 0));
        value=last?target+(value-target)*Math.exp((last-now)/140):target;
        last=now;
        uniforms.clockTime.value=(now-start)/1000;
        uniforms.fill.value=value;
        uniforms.fail.value=Number(mode==='error');
        uniforms.kick.value=mode==='error'?Math.exp(-4*age):0;
        uniforms.pulse.value=mode==='success'?age:-1;
        renderer.render(scene,camera);
        canvas.classList.add('md-rendered');
    }
    requestAnimationFrame(tick);
}
