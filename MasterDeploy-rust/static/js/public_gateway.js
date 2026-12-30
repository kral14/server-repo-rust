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

function gatewayLinkState(report,route) {
    const item=report?.routes?.[route.slug];
    if (!Number.isFinite(report?.time) || Math.abs(Date.now()/1000-report.time)>=90)
        return {url:'', message:'Gateway statusu köhnəlib. Aktivlik təsdiqlənməyib.'};
    if (!item || (item.revision && route.revision && item.revision!==route.revision))
        return {url:'', message:'Gateway yeni ünvanı hazırlayır…'};
    // A configured HTTPS address may still serve 503 while its upstream recovers.
    let url='';
    if (route.slug.startsWith('md-path-')) {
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

function gatewayAddress(report,route) {
    const state=gatewayLinkState(report,route);
    return state.active ? state.url : '';
}

async function copyGatewayUrl(url,button) {
    try {
        await navigator.clipboard.writeText(url);
        const label=button.textContent;
        button.textContent='Kopyalandı ✓';
        setTimeout(()=>{button.textContent=label;},1700);
    } catch { window.prompt('Linki kopyala',url); }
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
    let timer, busy=false;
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
    async function refresh(payload) {
        if(busy||!dialog.open)return;
        busy=true;clearTimeout(timer);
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
            if(!live)add(body,'p','Gateway statusu köhnəlib. Son vəziyyət təsdiqlənməyib.');
            let pending=false;
            for(const route of own) {
                const section=add(body,'section','');
                const remove=()=>action(section,'Linki sil',()=>{
                    if(confirm('Bu link silinsin? Layihə işləməyə davam edəcək.'))refresh({action:'delete',slug:route.slug});
                });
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
                add(section,'strong',automaticGateway(route.slug)?'Tailscale Funnel':'MasterGateway HTTPS');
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
                if(!state||state.pending||state.check_pending)pending=true;
            }
            function offer(slug,description,button) {
                const section=add(body,'section','');
                add(section,'p',description);
                action(section,button,()=> {
                    if(confirm(label+' internetdə yayımlansın?\n'+description))
                        refresh({slug,primary_id:id,backup_id:null,health:'/'});
                },true);
            }
            if(live && label && !privateRoute && report.funnel?.shared) {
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
            if(live && label && !own.some(r=>r.slug.startsWith('md-funnel-')) && report.funnel?.available) {
                const slot=report.funnel.available.find(p=>!routes.some(r=>r.slug==='md-funnel-'+p));
                if(slot)offer('md-funnel-'+slot,'Ayrıca HTTPS portu. Kök yoldan fayl yükləyən saytlar üçün uyğundur. Yalnız etibarlı layihələr üçün istifadə edin, eyni domenin portları kukiləri paylaşır. Əvvəlki giriş linki bu ünvana yönlənəcək.','Tam sayt üçün link yarat');
            }
            if(live && label && !direct && report.suffix && !report.suffix.endsWith('.invalid') && !report.funnel?.shared){
                const slug=gatewaySlug(label,routes,id);
                offer(slug,'https://'+slug+'.'+report.suffix+'/ — bu ünvanda Gateway IP-si görünür.','Birbaşa link yarat');
            }
            if(!own.length && !body.querySelector('section') && label && live)
                add(body,'p','İctimai ünvan hazır deyil. Modullarda Funnel bağlantısını və ya domeni yoxlayın.');
            action(body,'Yenilə',()=>refresh());
            if(live && pending)timer=setTimeout(()=>refresh(),4000);
        } catch(e) {
            message.textContent=e.message;
            if(!body.childElementCount)action(body,'Yenilə',()=>refresh());
        } finally {busy=false;body.inert=false;}
    }
    await refresh();
}

async function mountPublicGateway(box, appId) {
    const root=document.createElement('section');
    box.replaceChildren(root);
    root.className='md-public';
    root.innerHTML=`<div class="gw-heading">
    <strong>İctimai HTTPS</strong>
    <button type="button" class="btn btn-secondary" data-refresh>Yenilə</button></div>
    <p class="gw-hint">Ünvan internetə açıq olacaq. SSH bağlantısı avtomatik qurulur. Ehtiyat layihəyə yalnız GET və HEAD sorğuları yönləndirilir.</p>
    <form>
    <label>Əsas layihə<select required name="main"></select></label>
    <label>Ehtiyat nüsxə<select name="backup" disabled></select></label>
    <label>Ünvanın əvvəli<input name="slug" placeholder="my-app" required pattern="[a-z][a-z0-9\\-]{1,30}[a-z0-9]" maxlength="32"></label>
    <label>Yoxlama yolu<input name="health" required value="/" maxlength="96"></label>
    <button class="btn btn-primary" type="submit">Yayımla</button>
    </form>
    <div class="gw-preview">Ünvan önizləməsi <small></small></div>
    <p role="status"></p><div data-routes></div>`;
    const find=s=>root.querySelector(s);
    const form=find('form'), {main,backup,slug,health}=form.elements;
    const msg=find('[role=status]'),list=find('[data-routes]');
    let overrides=new Map();
    let known='', busy=false, timer;
    const button=(label,fn)=>{
        const b=document.createElement('button');
        b.className='btn btn-secondary';
        b.textContent=label;
        b.onclick=fn;
        return b;
    };
    function preview(){
        const label = slug.value || 'my-app';
        const override = overrides.get(slug.value);
        const target = find('small');
        if (override) {
            target.textContent = 'https://' + override + '/';
        } else if (known) {
            target.textContent = 'https://' + label + '.' + known + '/';
        } else {
            target.textContent = 'suffix təyin edilməyib (gateway hazır deyil)';
        }
    }
    slug.oninput=preview;
    let optionsVersion = 0;
    async function options(projects, previous = backup.value){
        const version = ++optionsVersion;
        const selected = appId || main.value;
        main.replaceChildren(new Option('Layihə seç',''));
        for(const [id,name] of projects) main.add(new Option(name,id));
        main.value=selected; main.disabled=!!appId;
        main.onchange=()=>options(projects, '');
        setGatewayReplicas(backup, new Map(), selected);
        if (!main.value) return;
        form.querySelector('button').disabled = true;
        try {
            const sample = ['@sample1','@sample2'];
            const eligible = sample.includes(selected) ? new Set(sample) : await gatewayReplicaNames(selected);
            if (version !== optionsVersion) return;
            const names = new Map(projects.filter(([id]) => eligible.has(id)));
            setGatewayReplicas(backup, names, selected, previous);
            form.querySelector('button').disabled = form.dataset.ready !== 'yes';
        } catch(e) {
            if (version === optionsVersion) msg.textContent = e.message;
        }
    }
    function render(data) {
        const report=data.report;
        const live=report && Math.abs(Date.now()/1000-report.time)<90;
        let previous = backup.value;
        if (appId && !form.dataset.initialized) {
            const existing=data.routes.find(r=>r.primary_id===appId&&!automaticGateway(r.slug));
            const label=data.projects.find(([id])=>id===appId)?.[1] || '';
            slug.value=existing?.slug || gatewaySlug(label,data.routes,appId);
            if(existing){ health.value=existing.health; previous=existing.backup_id||''; }
            form.dataset.initialized='yes';
        }
        known=report?.suffix||'';
        overrides=new Map(Object.entries(report?.routes||{}).filter(([,v])=>v.hostname).map(([s,v])=>[s,v.hostname]));
        preview();
        const names=new Map(data.projects);
        const missing=appId&&!names.has(appId);
        form.dataset.ready = live && !missing ? 'yes' : 'no';
        form.querySelector('button').disabled = true;
        options(data.projects, previous);
        msg.textContent=!live?'HTTPS xidməti cavab vermir.':missing?'Serverin SSH açarını təsdiqləyin və layihənin portunu yoxlayın.':'';
        const expanded=new Set([...list.querySelectorAll('details[open]')].map(d=>d.closest('article').dataset.slug));
        list.replaceChildren();
        let pending=false;
        for(const route of data.routes){
            if(appId&&appId!==route.primary_id)continue;
            const row=document.createElement('article');
            row.dataset.slug=route.slug;
            const info=document.createElement('div');
            info.className='gw-info';
            const heading=document.createElement('div');
            heading.className='gw-address';
            info.append(heading);
            const actions=document.createElement('div');
            actions.className='gw-actions';
            row.append(info,actions);
            const r=report?.routes?.[route.slug];
            const link=gatewayLinkState(report,route);
            const ready=link.active;
            const title=document.createElement(link.url?'a':'strong');
            title.textContent=sharedGatewayUrl(report,route.slug)||r?.hostname||(automaticGateway(route.slug)?'Tailscale Funnel':(known?route.slug+'.'+known:route.slug+' (suffix təyin edilməyib)'));
            if(link.url){title.href=link.url;title.target='_blank';title.rel='noopener noreferrer';}
            heading.append(title);
            const state=document.createElement('span');
            state.className='gw-state';
            const effectiveStatus=r?.route_status||r?.main;
            const isOk=effectiveStatus && (String(effectiveStatus).startsWith('2')||String(effectiveStatus).startsWith('3'));
            const isIdle=!r || r.status_source==='idle' || (!effectiveStatus || effectiveStatus==='—');
            const isDegradedBackup=r?.served_by==='backup';
            state.dataset.kind=ready&&!r.pending?((isIdle||isDegradedBackup)?'pending':(isOk?'active':'error')):(!live||!r||r.pending?'pending':'error');
            state.textContent=link.message;
            heading.append(state);
            if(!r||r.pending||r.check_pending)pending=true;
            if(link.url)actions.append(button('Linki kopyala',e=>copyGatewayUrl(link.url,e.currentTarget)));
            actions.append(button('İndi yoxla',()=>refresh('/'+route.slug+'/check',{method:'POST'})));
            const meta=document.createElement('div');
            meta.className='gw-meta';
            const item=text=>{
                const span=document.createElement('span');
                span.textContent=text;
                meta.append(span);
            };
            item((names.get(route.primary_id)||'Tapılmadı')+(route.backup_id?' → '+(names.get(route.backup_id)||'Tapılmadı'):''));
            if(r){
                if(r.route_status)item('Marşrut · '+r.route_status);
                item('Əsas · '+(r.main||'—'));
                if(route.backup_id)item('Ehtiyat · '+(r.backup||'—'));
                if(r.served_by==='backup')item('Xidmət verən · Ehtiyat');
                if(r.last_ok_at)item('Son uğurlu · '+r.last_ok_at);
                if(r.checked_at)item('Son yoxlama · '+r.checked_at);
                if(r.check_pending)item('Yoxlama növbədədir…');
                item('Son nümunə · '+(r.count??0)+' sorğu · '+(r.bytes??0)+' bayt');
                const details=document.createElement('details');
                details.open=expanded.has(route.slug);
                details.dataset.errors=r.errors>0?'yes':'no';
                const summary=document.createElement('summary');
                summary.textContent=(r.errors??0)+' xəta';
                summary.title='Son xətalar';
                const pre=document.createElement('pre');
                pre.textContent=r.log?.join('\n')||'Xəta yoxdur';
                details.append(summary,pre);
                meta.append(details);
            }
            info.append(meta);
            if(!automaticGateway(route.slug))actions.append(button('Düzəlt',()=>{
                main.value=route.primary_id;
                options(data.projects, route.backup_id || '');
                slug.value=route.slug;
                health.value=route.health;
                preview();
                slug.focus();
            }));
            const stop=button('Dayandır',()=>{
                if(confirm(title.textContent+' yayımı dayansın?')) refresh('/'+route.slug,{method:'DELETE'});
            });
            stop.classList.add('gw-stop');
            actions.append(stop);
            list.append(row);
        }
        if(pending&&live)timer=setTimeout(()=>{if(root.isConnected&&root.getClientRects().length)refresh()},3500);
    }
    async function refresh(path='',opts) {
        if(busy)return;
        busy=true;clearTimeout(timer);msg.textContent='Yoxlanılır…';
        try{
            if(opts) await gatewayRequest('/public'+path,opts);
            const data=await (await gatewayRequest('/public',{cache:'no-store'})).json();
            if(root.isConnected)render(data);
        }catch(e){msg.textContent=e.message;}
        finally{busy=false;}
    }
    find('[data-refresh]').onclick=()=>refresh();
    form.onsubmit=e=>{
        e.preventDefault();
        if(automaticGateway(slug.value)){msg.textContent='Bu ad avtomatik linklər üçün ayrılıb.';return;}
        if(!main.value || form.querySelector('button').disabled)return;
        const previewText=find('small').textContent;
        if(!previewText.startsWith('https://')){msg.textContent='Gateway suffix təyin edilmədiyi üçün yayım başladıla bilməz.';return;}
        if(!confirm(previewText+' internetdə yayımlansın?'))return;
        refresh('',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({slug:slug.value,primary_id:main.value,backup_id:backup.value||null,health:health.value})});
    };
    await refresh();
}
