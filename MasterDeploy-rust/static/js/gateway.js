const gatewayEndpoint = '/api/gateway';

async function gatewayRequest(path, options) {
    const response = await fetch(gatewayEndpoint + path, options);
    if (!response.ok) throw new Error(await response.text() || 'Gateway sorğusu uğursuz oldu');
    return response;
}

async function refreshGateways() {
    const appId = currentAppDetailsId;
    const form = document.getElementById('gateway-form');
    const box=document.getElementById('app-public-gateway');
    if(box) box.replaceChildren();
    form.hidden = true;
    form.dataset.app = '';
    document.getElementById('gateway-list').replaceChildren();
    const message = document.getElementById('gateway-message');
    message.textContent = 'Yoxlanılır…';
    try {
        const status = await fetch('/api/plugins',{cache:'no-store'});
        if (!status.ok) throw new Error('Modullar yüklənmədi');
        if (!(await status.json()).some(p => p.id === 'mastergateway' && p.installed)) {
            if (appId === currentAppDetailsId) message.textContent = 'Modullar bölməsində MasterGateway quraşdırın.';
            return;
        }
        if (box && currentAppDetailsId===appId && typeof mountPublicGateway==='function') mountPublicGateway(box,appId);
        const [response, routes] = await Promise.all([
            fetch('/api/applications', {cache: 'no-store'}),
            gatewayRequest('').then(res => res.json())
        ]);
        if (!response.ok) throw new Error('Layihələr yüklənmədi');
        const apps = await response.json();
        const names = new Map(apps.map(app => [app.id, app.name]));
        if (appId !== currentAppDetailsId) return;
        const select = document.getElementById('gateway-secondary');
        select.replaceChildren(new Option('Yoxdur', ''));
        for (const app of apps) if (app.id !== appId) select.add(new Option(app.name, app.id));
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
        for (const {route, listening} of routes) {
            if (route.app_id !== appId) continue;
            const row = document.createElement('div');
            row.style.cssText = 'display:flex;flex-wrap:wrap;align-items:center;gap:12px;margin-top:12px';
            const link = document.createElement('a');
            link.textContent = '127.0.0.2:' + route.port;
            link.style.color = 'var(--accent-color)';
            if (listening && names.has(route.app_id)) {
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
                    if (currentAppDetailsId === appId) await refreshGateways();
                } catch (error) { if (currentAppDetailsId === appId) message.textContent = error.message; }
            };
            const primary = names.get(route.app_id) || 'Layihə tapılmadı';
            const fallback = route.fallback ? ' / ' + (names.get(route.fallback) || 'Ehtiyat tapılmadı') : '';
            row.append(link, primary + fallback, listening ? 'Port açıqdır' : 'Port bağlıdır', remove);
            list.append(row);
        }
    } catch (error) { if (currentAppDetailsId === appId) message.textContent = error.message; }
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
        if (currentAppDetailsId === appId) await refreshGateways();
    } catch (error) {
        if (currentAppDetailsId === appId) document.getElementById('gateway-message').textContent = error.message;
    } finally { button.disabled = false; }
}