// Historical form used by the API compatibility tests only.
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

function gatewayAddress(report,route) {
    const state=gatewayLinkState(report,route);
    return state.active ? state.url : '';
}

async function showGatewayDemo(card) {
    const panel = document.createElement('div');
    panel.id = 'gateway-demo';
    panel.style.cssText = 'padding:14px;border-top:1px solid var(--card-border);overflow-wrap:anywhere';
    card.style.display = 'block';
    card.append(panel);
    const button = (text, action) => {
        const b=document.createElement('button');
        b.className='btn btn-secondary';
        b.textContent=text;
        b.onclick=action;
        return b;
    };
    async function refresh(active) {
        panel.textContent='Xidmətlər yoxlanılır…';
        try {
            if (typeof active==='boolean') {
                await gatewayRequest('/demo',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(active)});
            }
            const status = await (await gatewayRequest('/demo',{cache:'no-store'})).json();
            if(!status){panel.remove();return;}
            panel.innerHTML='<strong>HTTPS · Sınaq layihəsi</strong><p style="margin:8px 0"></p><div style="display:flex;flex-wrap:wrap;gap:10px;margin:8px 0"></div><small></small>';
            panel.querySelector('p').textContent = 'Əsas xidmət · '+(status.primary?'işləyir':'əlçatmazdır')+'   /   Ehtiyat · '+(status.backup?'işləyir':'əlçatmazdır');
            const row=panel.querySelector('div');
            if(status.published){
                const a=document.createElement('a');
                a.href=status.url;
                a.textContent='Sınaq səhifəsini aç ↗';
                a.target='_blank';
                a.rel='noopener noreferrer';
                a.className='btn btn-primary';
                row.append(a);
            }
            row.append(button(status.published?'Yayımı dayandır':'HTTPS ilə yayımla',()=>refresh(!status.published)),button('Yenilə',()=>refresh()));
            panel.querySelector('small').textContent=(status.published?'Yayımdadır':'Dayandırılıb')+' · Son başlanğıcdan qəbul edilən sorğular: '+status.accepted;
        } catch(e) {
            panel.textContent=e.message+' ';
            panel.append(button('Yenidən yoxla',()=>refresh()));
        }
    }
    await refresh();
}
