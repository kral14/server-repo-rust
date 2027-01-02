const gatewayEndpoint = '/api/gateway';

async function gatewayRequest(path, options) {
    const response = await fetch(gatewayEndpoint + path, options);
    if (!response.ok) {
        const error = new Error(await response.text() || 'Gateway sorğusu uğursuz oldu');
        error.status = response.status;
        throw error;
    }
    return response;
}

async function renderProjectUrls(box, appId, current) {
    if (box.dataset.app !== appId) {
        box.replaceChildren();
        box.dataset.app = appId;
    }
    box.setAttribute('aria-busy','true');
    if (!box.childElementCount) box.textContent='HTTPS linkləri yüklənir…';
    try {
        const {routes,paused=[],report} = await (await gatewayRequest('/public',{cache:'no-store'})).json();
        if (!current()) return;
        const output = document.createElement('div');
        output.setAttribute('role','status');
        for (const route of [...routes,...paused]) {
            if (route.primary_id !== appId) continue;
            const row = document.createElement('div');
            row.style.cssText='display:flex;align-items:center;gap:8px;flex-wrap:wrap;margin-bottom:6px;min-width:0';
            output.append(row);
            if (paused.includes(route)) {
                row.textContent=route.slug+' · Yayım dayandırılıb';
                continue;
            }
            const {url,message,active}=gatewayLinkState(report,route);
            if (url) {
                const a=document.createElement('a');
                a.href=url;
                a.textContent=url;
                a.style.cssText='color:var(--accent-color);overflow-wrap:anywhere;min-width:0';
                a.target='_blank';
                a.rel='noopener noreferrer';
                const copy=document.createElement('button');
                copy.type='button';
                copy.className='btn btn-secondary btn-sm';
                copy.textContent='Kopyala';
                copy.onclick=()=>copyGatewayUrl(url,copy);
                row.append(a,copy);
            }
            const status=document.createElement('small');
            status.textContent=message;
            if (!active) status.style.color='var(--gw-alert, #fbbf24)';
            status.style.overflowWrap='anywhere';
            row.append(status);
        }
        if (!output.childElementCount) output.textContent='İctimai HTTPS linki yaradılmayıb.';
        const links=document.createElement('button');
        links.className='btn btn-secondary btn-sm';
        links.type='button';
        links.textContent='Layihə linkləri';
        links.onclick=()=>showProjectLinks(appId);
        box.replaceChildren(output,links);
    } catch (error) {
        if (!current()) return;
        if (error.status === 403) box.textContent=error.message || 'MasterGateway modulunu yoxlayın.';
        else if (error.status === 401) box.replaceChildren();
        else box.textContent='HTTPS linkləri yüklənmədi. Yenidən cəhd edin.';
    } finally {
        if (current()) box.removeAttribute('aria-busy');
    }
}

async function gatewayReplicaNames(appId) {
    const res = await gatewayRequest('/replicas/' + encodeURIComponent(appId), {cache: 'no-store'});
    return new Map(await res.json());
}

function setGatewayReplicas(select, names, primary, previous = '') {
    select.replaceChildren(new Option('Yoxdur', ''));
    for (const [id, name] of names) {
        if (id !== primary) select.add(new Option(name, id));
    }
    const empty = select.options.length === 1;
    select.disabled = empty;
    select.closest('label').style.display = empty ? 'none' : '';
    if (previous && previous !== primary && names.has(previous)) select.value = previous;
}

let gatewayRefreshId = 0;
async function refreshGateways() {
    const appId = currentAppDetailsId;
    const box=document.getElementById('app-public-gateway');
    const requestId = ++gatewayRefreshId;
    const current = () => requestId === gatewayRefreshId && appId === currentAppDetailsId && box.isConnected;
    const local=document.getElementById('gateway-local');
    if(local && local.dataset.app!==appId){
        local.open=false;
        local.dataset.app=appId;
    }
    await Promise.all([box && renderProjectUrls(box,appId,current), local?.open && refreshLocalGateways()]);
}

let localRefreshId = 0;
async function refreshLocalGateways() {
    const appId = currentAppDetailsId;
    const form = document.getElementById('gateway-form');
    if(!form || !appId)return;
    const requestId = ++localRefreshId;
    const current = () => requestId === localRefreshId && appId === currentAppDetailsId && form.isConnected;
    form.hidden = true;
    form.dataset.app = '';
    document.getElementById('gateway-list').replaceChildren();
    const message = document.getElementById('gateway-message');
    message.classList.add('md-loading');
    message.textContent = 'Yerli portlar yüklənir…';
    try {
        const [names, routes] = await Promise.all([
            gatewayReplicaNames(appId),
            gatewayRequest('').then(res => res.json())
        ]);
        if (!current()) return;
        setGatewayReplicas(document.getElementById('gateway-secondary'), names, appId);
        const used = new Set(routes.map(r => r.route.port));
        let port = 18080;
        while (used.has(port) && port < 19000) port++;
        if (port === 19000) {
            port = 18000;
            while (used.has(port) && port < 18080) port++;
        }
        document.getElementById('gateway-port').value = port;
        form.dataset.app = appId;
        form.hidden = used.has(port);
        message.textContent = form.hidden ? 'Boş port yoxdur.' : 'Yerli yönləndirmə · yalnız MasterDeploy kompüterində';
        const list = document.getElementById('gateway-list');
        list.replaceChildren();
        for (const {route, listening, host} of routes) {
            if (route.app_id !== appId) continue;
            const row = document.createElement('div');
            row.style.cssText = 'display:flex;flex-wrap:wrap;align-items:center;gap:12px;margin-top:12px';
            const link = document.createElement('a');
            link.textContent = (host === '127.0.0.1' ? '127.0.0.1:' : '127.0.0.2:') + route.port;
            link.style.color = 'var(--accent-color)';
            if (listening && names.has(route.app_id) && ['localhost','127.0.0.1','[::1]'].includes(location.hostname)) {
                link.href = 'http://' + link.textContent + '/';
                link.target = '_blank';
                link.rel = 'noopener noreferrer';
            }
            const remove = document.createElement('button');
            remove.className = 'btn btn-secondary';
            remove.textContent = 'Ayır';
            remove.onclick = async () => {
                try {
                    await gatewayRequest('/' + route.port, {method:'DELETE'});
                    if (currentAppDetailsId === appId) await refreshLocalGateways();
                } catch (error) { if (currentAppDetailsId === appId) message.textContent = error.message; }
            };
            const primary = names.get(route.app_id) || 'Layihə tapılmadı';
            const fallback = route.fallback ? ' / ' + (names.get(route.fallback) || 'Ehtiyat nüsxə artıq uyğun deyil') : '';
            row.append(link, primary + fallback, listening ? 'Port açıqdır' : 'Port bağlıdır', remove);
            list.append(row);
        }
    } catch (error) {
        if (current()) message.textContent = error.status === 403 && error.message.includes('MasterGateway aktiv deyil')
            ? 'Modullar bölməsində MasterGateway quraşdırın.' : error.message;
    } finally {
        if(current()) message.classList.remove('md-loading');
    }
}

async function saveGateway(event) {
    event.preventDefault();
    const appId = event.currentTarget.dataset.app;
    if (!appId || appId !== currentAppDetailsId) return;
    const button = event.currentTarget.querySelector('button');
    button.disabled = true;
    try {
        await gatewayRequest('', {
            method: 'POST',
            headers: {'Content-Type':'application/json'},
            body: JSON.stringify({
                app_id: appId,
                fallback: document.getElementById('gateway-secondary').value || null,
                port: Number(document.getElementById('gateway-port').value)
            })
        });
        if (currentAppDetailsId === appId) await refreshLocalGateways();
    } catch (error) {
        if (currentAppDetailsId === appId) document.getElementById('gateway-message').textContent = error.message;
    } finally { button.disabled = false; }
}