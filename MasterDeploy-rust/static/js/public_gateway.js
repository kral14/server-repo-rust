function sharedGatewayUrl(report,slug) {
    const host=report?.funnel?.shared;
    if(!/^[a-z0-9-]+\.[a-z0-9-]+\.ts\.net:8443$/.test(host)||!/^md-path-[a-z0-9-]{1,24}$/.test(slug))return '';
    return 'https://'+host+'/p/'+slug.slice(8)+'/';
}
function automaticGateway(slug){return /^md-(path|funnel)-/.test(slug);}

function gatewaySlug(label, routes, project) {
    let base=label.split(' · ')[0].toLowerCase().replace(/[^a-z0-9]+/g,'-').replace(/^-+|-+$/g,'');
    if (!/^[a-z]/.test(base) || base.length<3 || ['www','admin','demo','panel'].includes(base)) base='app-'+(base||'web');
    base=base.slice(0,32).replace(/-+$/,'');
    const taken=new Set(routes.filter(r=>r.primary_id!==project).map(r=>r.slug));
    let name=base;
    for(let i=2;taken.has(name);i++) name=base.slice(0,32-String(i).length-1).replace(/-+$/,'')+'-'+i;
    return name;
}

function projectDomain(report) {
    const zone=report?.cloudflare_zone;
    return typeof zone==='string' && zone.length<=190 && /^(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}$/.test(zone) ? zone : '';
}

function gatewayLinkState(report,route) {
    const item=report?.routes?.[route.slug];
    if (!Number.isFinite(report?.time) || Math.abs(Date.now()/1000-report.time)>=90)
        return {url:'', message:'Gateway statusu köhnəlib. Aktivlik təsdiqlənməyib.'};
    if (!item || (item.revision && route.revision && item.revision!==route.revision))
        return {url:'', message:'Gateway yeni ünvanı hazırlayır…'};
    // A configured HTTPS address may still serve 503 while its upstream recovers.
    let url='';
    if (route.slug.includes('.')) {
        const zone=projectDomain(report);
        if (!zone || !route.slug.endsWith('.'+zone) || item.hostname!==route.slug ||
            !/^[a-z][a-z0-9-]{1,30}[a-z0-9]$/.test(route.slug.split('.')[0]) ||
            route.slug.split('.').slice(1).join('.')!==zone)
            return {url:'', message:'Domen bağlantısı təsdiqlənməyib.'};
        url='https://'+route.slug+'/';
    } else if (route.slug.startsWith('md-path-')) {
        url=sharedGatewayUrl(report,route.slug);
    } else {
        const host=item.hostname || (!automaticGateway(route.slug) && report.suffix && route.slug+'.'+report.suffix);
        if (host && /^[a-z0-9.-]+(?::(?:8443|10000))?$/.test(host)) url='https://'+host+'/';
    }
    const active=!!(item.active && url);
    const message=active ? item.message || 'HTTPS aktivdir' :
        (url ? 'Xidmət hazırda əlçatan deyil. ' : '') + (item.message || 'Aktivlik təsdiqlənməyib.');
    return {url,active,message};
}

async function copyGatewayUrl(url,button) {
    try {
        await navigator.clipboard.writeText(url);
        const label=button.textContent;
        button.textContent='Kopyalandı ✓';
        setTimeout(()=>{button.textContent=label;},1700);
    } catch {
        await showAlertModal({title:'Linki əl ilə kopyala', message:url, subtitle:'Ünvanı seçib kopyalayın.'});
    }
}

async function showProjectLinks(id) {
    const previous=document.getElementById('md-project-links');
    previous?.close();previous?.remove();
    const dialog=document.createElement('dialog');
    dialog.id='md-project-links';
    dialog.addEventListener('close',()=>{
        if (currentAppDetailsId===id && document.getElementById('gateway-panel')?.open) refreshGateways();
    },{once:true});
    dialog.setAttribute('aria-labelledby','md-project-title');
    dialog.style.cssText='margin:auto;width:min(490px,94vw);max-height:86vh;overflow:auto;padding:22px;background:var(--card-bg,#171e29);color:var(--text-primary,#eee);border:1px solid var(--card-border,#394456);border-radius:16px;box-shadow:0 18px 90px #0009';
    dialog.innerHTML='<style>#md-project-links::backdrop{background:#050a14b8}#md-project-links a{color:var(--accent-color,#39dbee);overflow-wrap:anywhere}#md-project-links section{padding:14px 0;border-top:1px solid var(--card-border,#394456)}#md-project-links p{font-size:14px;margin:10px 0;line-height:1.5}#md-project-links button{margin:8px 6px 0 0}</style><div style="display:flex;justify-content:space-between;align-items:center"><h3 id="md-project-title">Layihə linki</h3><button class="btn btn-secondary" type="button" aria-label="Bağla">✕</button></div><p role="status">Yoxlanılır…</p><div data-content></div>';
    const message=dialog.querySelector('[role=status]'), body=dialog.querySelector('[data-content]');
    let timer, busy=false, retries=0, draft;
    dialog.querySelector('button').onclick=()=>dialog.close();
    dialog.onclose=()=>{clearTimeout(timer);dialog.remove();};
    document.body.append(dialog);
    dialog.showModal();
    function add(parent,tag,label) {
        const node=document.createElement(tag);node.textContent=label;parent.append(node);return node;
    }
    function action(parent,label,handler,primary=false) {
        const b=add(parent,'button',label);b.type='button';b.className=primary?'btn btn-primary':'btn btn-secondary';
        b.onclick=()=>handler(b);return b;
    }
    let confirming=false;
    async function confirmLink(options,payload) {
        if (busy || confirming || !dialog.open) return;
        confirming=true;
        clearTimeout(timer);
        try {
            const accepted=await showConfirmModal({...options,focusCancel:true});
            if (!dialog.open) return;
            if (accepted) await refresh(payload);
            else if (timer) timer=setTimeout(()=>refresh(null,true),4000);
        } finally { confirming=false; }
    }
    function publishLink(label,slug,description) {
        return confirmLink({
            title:'Layihə internetdə yayımlansın?', subtitle:label, icon:'🌐',
            message:description, confirmText:'Yayımla'
        },{slug,primary_id:id,backup_id:null,health:'/'});
    }
    async function refresh(payload, automatic=false) {
        if(busy||!dialog.open)return;
        if(!automatic)retries=0;
        busy=true;clearTimeout(timer);timer=null;
        dialog.setAttribute('aria-busy','true');
        try {
            if(payload?.action) {
                body.inert=true;
                message.textContent=payload.action==='pause'?'Yayım dayandırılır…':'Link silinir…';
                await gatewayRequest('/public/'+encodeURIComponent(payload.slug)+'/manage',{
                    method:'POST',headers:{'Content-Type':'application/json'},
                    body:JSON.stringify({primary_id:id,action:payload.action})
                });
            } else if(typeof payload==='string') {
                message.textContent='Yoxlama növbəyə salınır…';
                await gatewayRequest('/public'+payload,{method:'POST'});
            } else if(payload) {
                body.inert=true;
                message.textContent='MasterGateway linki hazırlayır…';
                await gatewayRequest('/public',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(payload)});
            }
            const response=await gatewayRequest('/public',{cache:'no-store'});
            const {projects,report,routes:active,paused=[]}=await response.json();
            const routes=active.concat(paused);
            if(!dialog.open)return;
            body.replaceChildren();
            const label=projects.find(p=>p[0]===id)?.[1];
            const own=routes.filter(r=>r.primary_id===id);
            const direct=own.find(r=>!automaticGateway(r.slug));
            const privateRoute=own.find(r=>automaticGateway(r.slug));
            message.textContent=label||'SSH açarını təsdiqləyin və tətbiqin portunu yoxlayın.';
            const live=report && Math.abs(Date.now()/1000-report.time)<90;
            const zone=projectDomain(report);
            if(!live)add(body,'p','Gateway statusu köhnəlib. Son vəziyyət təsdiqlənməyib.');
            let pending=false;
            for(const route of own) {
                const section=add(body,'section','');
                const remove=()=>action(section,'Linki sil',()=>confirmLink({
                    title:'Link silinsin?', subtitle:route.slug, message:'Layihə işləməyə davam edəcək.',
                    type:'danger', confirmText:'Linki sil'
                },{action:'delete',slug:route.slug}));
                if(paused.includes(route)){
                    const awaiting=live && report.routes?.[route.slug]?.active;
                    add(section,'strong',awaiting?'Dayandırılır…':'Yayım dayandırılıb');
                    add(section,'p',route.slug);
                    if(awaiting)pending=true;
                    else if(label && live)action(section,'Yenidən yayımla',()=>refresh(route),true);
                    remove();
                    continue;
                }
                const state=live && report.routes?.[route.slug];
                const link=gatewayLinkState(report,route);
                const url=link.url;
                add(section,'strong',route.slug.includes('.')?'Cloudflare · '+route.slug:
                    automaticGateway(route.slug)?'Tailscale Funnel':'MasterGateway HTTPS');
                if(url){
                    const a=add(add(section,'p',''),'a',url);
                    a.href=url;a.target='_blank';a.rel='noopener noreferrer';
                    action(section,'Linki kopyala',b=>copyGatewayUrl(url,b),true);
                }
                add(section,'p',link.message);
                if(state?.last_ok_at)add(section,'p','Son uğurlu cavab: '+state.last_ok_at);
                if(state?.checked_at)add(section,'p','Son əl ilə yoxlama: '+state.checked_at);
                action(section,'İndi yoxla',()=>refresh('/'+route.slug+'/check'));
                action(section,'Yayımı dayandır',()=>refresh({action:'pause',slug:route.slug}));
                remove();
                if((!state && !route.slug.includes('.')) || state?.pending || state?.check_pending)pending=true;
                if(!state && route.slug.includes('.') && zone && route.slug.endsWith('.'+zone))pending=true;
            }
            function offer(slug,description,button) {
                const section=add(body,'section','');
                add(section,'p',description);
                action(section,button,()=>publishLink(label,slug,description),true);
            }
            if(live && label && zone && !own.some(r=>r.slug.endsWith('.'+zone))) {
                const used=routes.filter(r=>r.slug.endsWith('.'+zone))
                    .map(r=>({...r,slug:r.slug.split('.')[0]}));
                let name=gatewaySlug(label,used,id);
                if(name.startsWith('md-'))name=gatewaySlug('app-'+name,used,id);
                const section=add(body,'section','');
                const row=add(section,'label','');
                row.className='md-subdomain';
                const input=add(row,'input','');
                input.setAttribute('aria-label','Subdomen');
                input.maxLength=32;
                input.value=draft ?? name;
                input.spellcheck=false;
                input.autocomplete='off';
                add(row,'span','.'+zone);
                const preview=add(section,'p','');
                preview.setAttribute('aria-live','polite');
                const publish=action(section,'Domenlə yayımla',()=>{
                    const slug=input.value+'.'+zone;
                    return publishLink(label,slug,'https://'+slug+'/');
                },true);
                function validateName(){
                    const value=input.value.toLowerCase();
                    if(value!==input.value)input.value=value;
                    let reason='';
                    if (!/^[a-z][a-z0-9-]{1,30}[a-z0-9]$/.test(value))
                        reason='3–32 simvol yazın. Hərflə başlayın, yalnız a–z, 0–9 və arada defis işlədin.';
                    else if (value.startsWith('md-') || ['admin','panel','www','demo'].includes(value))
                        reason='Bu ad sistem üçün ayrılıb.';
                    else if (used.some(r=>r.slug===value))reason='Bu ad artıq başqa layihəyə aiddir.';
                    publish.disabled=!!reason;
                    input.setAttribute('aria-invalid',String(!!reason));
                    preview.textContent=reason || 'https://'+value+'.'+zone+'/';
                }
                input.oninput=()=>{ validateName(); draft=input.value; };
                input.onkeydown=e=>{ if(e.key==='Enter' && !publish.disabled){e.preventDefault();publish.click();} };
                validateName();
            }
            if(!zone && live && label && !privateRoute && report.funnel?.shared) {
                const name=gatewaySlug(label,routes,id).slice(0,15).replace(/-+$/,'');
                const slug='md-path-'+name+'-'+crypto.randomUUID().slice(0,8);
                const url=sharedGatewayUrl(report,slug);
                if(url){
                    const section=add(body,'section','');
                    add(section,'strong','İctimai HTTPS linki');
                    add(section,'p','IP ünvanı linkdə görünmür. Yalnız etibar etdiyiniz, alt yolda işləyən və kuki tələb etməyən layihələr üçün. Layihələr eyni brauzer yaddaşını paylaşır.');
                    action(section,'Link ver və yayımla',()=>refresh({slug,primary_id:id,backup_id:null,health:'/'}),true);
                }
            }
            if(!zone && live && label && !own.some(r=>r.slug.startsWith('md-funnel-')) && report.funnel?.available) {
                const slot=report.funnel.available.find(p=>!routes.some(r=>r.slug==='md-funnel-'+p));
                if(slot)offer('md-funnel-'+slot,'Ayrıca HTTPS portu. Kök yoldan fayl yükləyən saytlar üçün uyğundur. Yalnız etibarlı layihələr üçün istifadə edin, eyni domenin portları kukiləri paylaşır. Əvvəlki giriş linki bu ünvana yönlənəcək.','Tam sayt üçün link yarat');
            }
            if(!zone && live && label && !direct && report.suffix && !report.suffix.endsWith('.invalid') && !report.funnel?.shared){
                const slug=gatewaySlug(label,routes,id);
                offer(slug,'https://'+slug+'.'+report.suffix+'/ — bu ünvanda Gateway IP-si görünür.','Birbaşa link yarat');
            }
            if(!own.length && !body.querySelector('section') && label && live)
                add(body,'p','İctimai ünvan hazır deyil. Modullarda Funnel bağlantısını və ya domeni yoxlayın.');
            action(body,'Yenilə',()=>refresh());
            if(live && pending && retries++<8)timer=setTimeout(()=>refresh(null,true),4000);
        } catch(e) {
            message.textContent=e.message;
            if(!body.childElementCount)action(body,'Yenilə',()=>refresh());
        } finally {busy=false;body.inert=false;dialog.removeAttribute('aria-busy');}
    }
    await refresh();
}
