function mountWireGuard(container) {
    const card = document.createElement('section');
    card.id = 'wg-card';
    card.style.cssText = 'border:1px solid var(--card-border);border-radius:12px;padding:16px;flex:none';
    card.innerHTML = `
        <div style="display:flex;align-items:center;gap:10px;flex-wrap:wrap">
            <strong>WireGuard</strong><span id="wg-state" role="status">Yoxlanılır…</span>
            <button id="wg-toggle" class="btn btn-primary" style="margin-left:auto" hidden></button>
        </div>
        <p style="color:var(--text-secondary);margin:8px 0">Şəxsi VPN · Yalnız MasterDeploy panelinə giriş</p>
        <label id="wg-setup" hidden>Server IPv4 <input id="wg-ip" placeholder="Server IPv4" maxlength="15"> · UDP 51820</label>
        <div id="wg-body" hidden>
            <p id="wg-address"></p>
            <form style="display:flex;gap:8px;flex-wrap:wrap;margin:12px 0">
                <input aria-label="Cihazın adı" placeholder="Cihazın adı" required maxlength="40" style="flex:1;min-width:120px">
                <button class="btn btn-primary" id="wg-add">Cihaz əlavə et</button>
                <button type="button" class="btn btn-secondary" id="wg-refresh">Yenilə</button>
            </form>
            <div id="wg-peers"></div>
        </div>
        <p id="wg-error" role="alert" style="color:var(--danger-color)"></p>
        <details><summary style="cursor:pointer">Əməliyyat jurnalı</summary>
        <pre aria-live="polite" style="white-space:pre-wrap;padding:10px;background:#111827;color:#adf4cd"></pre></details>`;
    container.prepend(card);
    const el = s => card.querySelector(s);
    const toggle = el('#wg-toggle');
    const journal = el('pre');
    const setup=el('#wg-setup'),ip=el('#wg-ip');
    if (/^[0-9.]+$/.test(location.hostname)) ip.value=location.hostname;
    const visibility=document.createElement('style');
    visibility.textContent='#wg-card [hidden]{display:none!important}';
    card.append(visibility);
    el('#wg-state').after(el('#wg-refresh'));
    let busy = false;
    async function api(data) {
        const res = await fetch('/api/plugins/wireguard/' + (data ? 'control' : 'status'),
            data ? {method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(data),cache:'no-store'} : {cache:'no-store'});
        if (!res.ok) throw new Error((await res.text()).slice(0,150) || 'VPN sorğusu alınmadı');
        return res.json();
    }
    function present(result) {
        const d = document.createElement('dialog');
        d.style.cssText='max-width:min(92vw,390px);border:1px solid #475569;border-radius:16px;background:#111827;color:white;padding:20px';
        d.innerHTML='<strong>WireGuard cihazı</strong><p>QR kodu telefonda oxut və ya .conf faylını saxla. Bağladıqdan sonra bu açarı təkrar göstərmək mümkün deyil. Başqaları ilə paylaşma.</p><img alt="WireGuard QR" style="width:100%"><div style="display:flex;gap:10px"><a class="btn btn-primary">.conf yüklə</a><button class="btn btn-secondary">Bağla</button></div>';
        const url = URL.createObjectURL(new Blob([result.conf],{type:'application/octet-stream'}));
        const link=d.querySelector('a');
        link.href=url;
        link.download='md-'+result.id+'.conf';
        d.querySelector('img').src='data:image/png;base64,'+result.png;
        d.querySelector('button').onclick=()=>d.close();
        d.onclose=()=>{URL.revokeObjectURL(url);d.remove();};
        d.onkeydown=e=>e.stopPropagation();
        document.body.append(d);
        d.showModal();
    }
    async function update(data) {
        if (busy) return;
        busy=true;
        let installing=false;
        el('#wg-state').classList.add('md-loading');
        el('#wg-error').textContent='';
        card.querySelectorAll('button').forEach(b=>b.disabled=true);
        try {
            if(data) {
                el('details').open=true;
                journal.textContent+='\nSorğu icra olunur…';
                const result=await api(data);
                if(result.state==='installing'){
                    installing=true;
                    el('#wg-state').textContent='Quraşdırılır…';
                    toggle.hidden=setup.hidden=true;
                    setTimeout(()=>{if(card.isConnected)update();},2000);
                    return;
                }
                if(data.op==='add') {present(result);el('form').reset();}
            }
            const status=await api();
            if (!card.isConnected) return;
            setup.hidden=true;
            if(status.state){
                el('#wg-body').hidden=true;
                const running=status.state==='installing';
                installing=running;
                const missing=status.state==='missing_helper';
                el('#wg-state').textContent=running?'Quraşdırılır…':missing?'Host bağlantısı yoxdur':status.state==='failed'?'Quraşdırma alınmadı':'Quraşdırılmayıb';
                journal.textContent=status.message||'';
                el('#wg-error').textContent=running?'':missing?'WireGuard üçün panel hostunda köməkçi xidmət lazımdır. Setup Assistant → VM-də tam quraşdırma.':status.message||'';
                toggle.hidden=running||missing;
                setup.hidden=toggle.hidden;
                toggle.textContent=status.state==='failed'?'Yenidən cəhd et':'Quraşdır';
                toggle.onclick=()=>{
                    if(toggle.hidden || busy)return;
                    if(!ip.value.trim()){ip.focus();return;}
                    update({op:'install',endpoint:ip.value.trim()});
                };
                if(running)setTimeout(()=>{if(card.isConnected)update();},2000);
                return;
            }
            const on=status.enabled;
            el('#wg-state').textContent=on?'● Aktiv':'Dayandırılıb';
            el('#wg-state').style.color=on?'#34d399':'var(--text-secondary)';
            toggle.hidden=false;
            toggle.textContent=on?'Dayandır':(status.peers.length || status.events.length?'Aktivləşdir':'Quraşdır');
            toggle.className='btn '+(on?'btn-secondary':'btn-primary');
            toggle.onclick=async ()=>{
                if(!on || await showConfirmModal({title:'VPN dayandırılsın?', type:'danger', confirmText:'Dayandır',
                    message:'VPN bağlantıları kəsiləcək. SSH tunelinin işlədiyinə əminsiniz?'})) update({op:on?'stop':'install'});
            };
            el('#wg-body').hidden=!on;
            el('#wg-address').textContent=status.endpoint+':51820 UDP · '+(status.panel_url?'VPN paneli '+status.panel_url:(status.vpn_ip?'VPN paneli http://'+status.vpn_ip+':3000':'VPN paneli aktivdir'));
            journal.textContent=status.events.join('\n') || 'Hələ əməliyyat yoxdur.';
            const peers=el('#wg-peers');
            peers.textContent=status.peers.length?'':'Hələ cihaz əlavə edilməyib.';
            for(const p of status.peers) {
                const row=document.createElement('div');
                row.style.cssText='display:flex;align-items:center;gap:8px;flex-wrap:wrap;padding:10px 0;border-top:1px solid var(--card-border)';
                const del=document.createElement('button');
                del.className='btn btn-secondary';
                del.textContent='Girişi ləğv et';
                del.onclick=async ()=>{
                    if(await showConfirmModal({title:'Girişi ləğv et', type:'danger', confirmText:'Girişi ləğv et',
                        message:p.name+' üçün giriş ləğv edilsin?'})) update({op:'revoke',id:p.id});
                };
                row.append(p.name+' · '+p.ip+' · '+(p.last?'Son əlaqə '+new Date(p.last*1000).toLocaleString():'Bağlantı gözlənilir'),del);
                peers.append(row);
            }
        } catch(e) {
            el('#wg-error').textContent=e.message;
            el('#wg-state').textContent='Yoxlama tələb olunur';
            journal.textContent+='\n'+e.message;
        } finally {
            el('#wg-state').classList.toggle('md-loading',installing);
            busy=false;
            card.querySelectorAll('button').forEach(b=>b.disabled=false);
        }
    }
    el('form').onsubmit=e=>{e.preventDefault();update({op:'add',name:el('input').value});};
    el('#wg-refresh').onclick=()=>update();
    update();
}
