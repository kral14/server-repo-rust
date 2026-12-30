// --- Modul (Plugins) Menecment Sistemi ---
let installedPlugins = {};

function pluginText(key, fallback) {
    return window.mdI18n?.t(key) ?? fallback;
}

function setPluginLabel(element, key, fallback) {
    element.dataset.i18n = key;
    element.textContent = pluginText(key, fallback);
}


let pluginRenderState;
let pluginReadVersion = 0;
let gwPollTimer = null;

function escapePluginHtml(val) {
    return String(val ?? '').replace(/[&<>"']/g, ch => (
        { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[ch]
    ));
}

function safeTailscaleAuthUrl(url) {
    if (typeof url !== 'string') return '';
    return /^https:\/\/login\.tailscale\.com\/[A-Za-z0-9_./?=&-]+$/.test(url) ? url : '';
}

function gatewayStateMeta(plugin) {
    const raw = plugin.runtime_state || (plugin.installed ? 'missing_helper' : 'not_installed');
    const map = {
        checking: { label: 'Yoxlanılır', kind: 'pending' },
        probe_failed: { label: 'Status alınmadı', kind: 'warn' },
        ready: { label: 'Hazır', kind: 'ready' },
        installing: { label: 'Quraşdırılır', kind: 'pending' },
        uninstalling: { label: 'Silinir', kind: 'pending' },
        provider_login_required: { label: 'Giriş lazımdır', kind: 'warn' },
        funnel_setup_required: { label: 'Funnel gözləyir', kind: 'warn' },
        blocked: { label: 'Bloklanıb', kind: 'error' },
        missing_helper: { label: 'Helper əksik', kind: 'warn' },
        helper_outdated: { label: 'Helper köhnəlib', kind: 'warn' },
        failed: { label: 'Xəta', kind: 'error' },
        not_installed: { label: 'Quraşdırılmayıb', kind: 'idle' },
    };
    return { raw, ...(map[raw] || map.not_installed) };
}

const GW_CHECK_LABELS = [
    ['docker', 'Docker'],
    ['host_helper', 'Host Helper'],
    ['md_vpn_network', 'md-vpn'],
    ['mdpublic_service', 'mdpublic'],
    ['mdhttps_container', 'mdhttps'],
    ['nginx_config_loaded', 'Nginx conf'],
    ['report_fresh', 'Status təzə'],
    ['trusted_proxy', 'Proxy etibarı'],
    ['port_80_free', 'Port 80'],
    ['port_443_free', 'Port 443'],
    ['tailscale_logged_in', 'TS girişi'],
    ['funnel_active', 'Funnel aktiv'],
];

function renderGatewayChecks(checks, conflicts) {
    if (!checks || typeof checks !== 'object') return '';
    const conflictSet = new Set(Array.isArray(conflicts) ? conflicts : []);
    return GW_CHECK_LABELS.map(([key, label]) => {
        if (!(key in checks)) return '';
        let ok = !!checks[key];
        let cls = ok ? 'ok' : 'miss';
        let prefix = ok ? '✓' : '×';
        if ((key === 'port_80_free' && conflictSet.has(80)) || (key === 'port_443_free' && conflictSet.has(443))) {
            cls = 'warn';
            prefix = '!';
        }
        return `<span class="gw-prov-chip" data-state="${cls}" title="${escapePluginHtml(label)}">${prefix} ${escapePluginHtml(label)}</span>`;
    }).join('');
}

function renderMasterGatewayCard(p) {
    const meta = gatewayStateMeta(p);
    const conflicts = Array.isArray(p.port_conflicts) ? p.port_conflicts : [];
    const hasConflict = conflicts.length > 0;
    const checksHtml = renderGatewayChecks(p.checks, conflicts);
    const message = meta.raw === 'missing_helper' ? 'Panel hostuna bağlantı yoxdur. Uzaq tətbiq serveri üçün Serverlər → Serveri hazırla seçin. Gateway üçün Linux hostunda MasterDeploy qurulmalıdır.' : p.status_message || (p.installed ? 'Host gateway statusu yoxlanılır…' : 'Bir dəfə quraşdırın. Layihələri sonra ayrı-ayrılıqda qoşa bilərsiniz.');
    const safeUrl = safeTailscaleAuthUrl(p.funnel_login_url);
    const safeEnableUrl = safeTailscaleAuthUrl(p.funnel_enable_url);
    const isInstalling = meta.raw === 'installing' || meta.raw === 'uninstalling';
    const isReady = meta.raw === 'ready';
    const isMissingHelper = meta.raw === 'missing_helper' || meta.raw === 'helper_outdated';
    const isLoginReq = meta.raw === 'provider_login_required';
    const isFunnelSetupReq = meta.raw === 'funnel_setup_required';
    const isFailed = meta.raw === 'failed';
    const canRepair = !isMissingHelper && !isInstalling && (isReady || isFailed || isFunnelSetupReq || meta.raw === 'blocked');
    const directDisabled = hasConflict ? 'disabled' : '';
    const progressPct = ({
        checking_deps: 15,
        creating_network: 35,
        configuring_mdpublic: 55,
        configuring_mdhttps: 75,
        configuring_mdlinks: 88,
        verifying: 95,
    })[p.progress_step] || 25;
    const actionLabel = isFailed || meta.raw === 'blocked'
        ? 'Təkrar cəhd et'
        : (isReady ? 'Yenidən yoxla' : 'Quraşdır');

    return `
    <section class="plugin-card gw-prov-card" data-state="${escapePluginHtml(meta.raw)}" aria-label="MasterGateway">
        <div class="gw-prov-head">
            <div class="gw-prov-title-row">
                <strong>MasterGateway</strong>
                <span class="gw-prov-badge" id="gateway-state-badge" data-kind="${escapePluginHtml(meta.kind)}">${escapePluginHtml(meta.label)}</span>
                ${p.updater_version ? `<span class="plugin-version">helper v${escapePluginHtml(p.updater_version)}</span>` : ''}
                ${hasConflict ? `<span class="gw-prov-conflict">:${conflicts.join(', :')} tutulub (qorunur)</span>` : ''}
            </div>
            <div class="gw-prov-head-actions">
                <button type="button" class="btn btn-secondary btn-sm" id="gateway-recheck">Yenilə</button>
                ${canRepair ? '<button type="button" class="btn btn-secondary btn-sm" id="gateway-repair">Təmir et</button>' : ''}
                ${p.installed ? '<button type="button" class="btn btn-secondary btn-sm gw-stop-btn" id="gateway-uninstall">Modulu sil</button>' : ''}
            </div>
        </div>
        <p class="gw-prov-msg ${meta.raw === 'checking' || isInstalling ? 'gw-loading' : ''}" role="status" aria-live="polite" id="gateway-status-msg">${escapePluginHtml(message)}</p>
        ${checksHtml ? `<div class="gw-prov-chips" aria-label="Asılılıqlar">${checksHtml}</div>` : ''}
        ${isInstalling ? `
            <div class="gw-prov-progress" role="progressbar" aria-valuemin="0" aria-valuemax="100" aria-valuenow="${progressPct}" aria-label="MasterGateway quraşdırma irəliləyişi">
                <div class="gw-prov-progress-bar" style="width:${progressPct}%"></div>
            </div>` : ''}
        ${isMissingHelper && meta.raw === 'missing_helper' ? '<details class="gw-prov-migration"><summary>Çatışmazlıqları aradan qaldır</summary><p>Setup Assistant → VM-də tam quraşdırma. SSH profilində panelin yerləşəcəyi Ubuntu VM-ni seçin. Quraşdırmadan sonra həmin paneli SSH tuneli ilə açın. Lokal Docker Desktop bu VM-nin xidmətlərini idarə etmir.</p></details>' : isMissingHelper && p.migration_hint ? `
            <details class="gw-prov-migration">
                <summary>Miqrasiya / Bootstrap bələdçisi</summary>
                <p>${escapePluginHtml(p.migration_hint)}</p>
            </details>` : ''}
        ${isLoginReq ? `
            <div class="gw-prov-login">
                <button type="button" class="btn btn-primary btn-sm" id="gateway-funnel-login">Tailscale Girişini Başlat</button>
                ${safeUrl ? `<a class="btn btn-secondary btn-sm" id="gateway-funnel-link" href="${escapePluginHtml(safeUrl)}" target="_blank" rel="noopener noreferrer">Giriş səhifəsini aç ↗</a>` : ''}
                <span>Girişdən sonra «Yenilə» düyməsini sıxın.</span>
            </div>` : ''}
        ${isFunnelSetupReq ? `
            <div class="gw-prov-login">
                <button type="button" class="btn btn-primary btn-sm" id="gateway-funnel-setup">Funnel-i aktivləşdir</button>
                ${safeEnableUrl ? `<a class="btn btn-secondary btn-sm" id="gateway-funnel-enable-link" href="${escapePluginHtml(safeEnableUrl)}" target="_blank" rel="noopener noreferrer">Tailnet-də Funnel aç ↗</a>` : ''}
            </div>` : ''}
        ${!isMissingHelper && !isReady && !isInstalling && !isLoginReq && !isFunnelSetupReq && meta.raw !== 'checking' ? `
            <form class="gw-prov-form" id="gateway-provision-form">
                <label for="gw-prov-mode">Rejim
                    <select id="gw-prov-mode" name="mode" ${isMissingHelper ? 'disabled' : ''}>
                        <option value="funnel" selected>Tailscale Funnel (Caddy qorunur)</option>
                        <option value="direct" ${directDisabled}>Birbaşa HTTPS (${hasConflict ? 'Port konflikti' : '80/443'})</option>
                    </select>
                </label>
                <label for="gw-prov-suffix">Suffix (istəyə bağlı)
                    <input id="gw-prov-suffix" name="suffix" type="text" placeholder="məs. example.sslip.io" maxlength="200" ${isMissingHelper ? 'disabled' : ''}>
                </label>
                <button type="submit" class="btn btn-primary btn-sm" id="gateway-install" ${isMissingHelper ? 'disabled title="Əvvəlcə VM-də install.sh bootstrap icra edin"' : ''}>${escapePluginHtml(actionLabel)}</button>
            </form>` : ''}
    </section>`;
}

let gatewayBusy = false;
async function gatewayAction(button, text, action) {
    if (gatewayBusy) return;
    gatewayBusy = true;
    stopGatewayStatusPoll();
    ++pluginReadVersion;
    const card = button.closest('.gw-prov-card');
    const msg = card.querySelector('#gateway-status-msg');
    const label = button.textContent;
    const controls = [...card.querySelectorAll('button:enabled')];
    controls.forEach(b => b.disabled = true);
    button.setAttribute('aria-busy','true');
    button.textContent = text;
    msg.textContent = text;
    try {
        if (action) {
            const r = await fetch('/api/plugins/mastergateway/' + action, {method:'POST'});
            if (!r.ok) throw new Error((await r.text()) || 'HTTP ' + r.status);
            const data = await r.json();
            msg.textContent = data.message || 'Status yoxlanılır…';
            const url = safeTailscaleAuthUrl(data.auth_url);
            if (url) {
                let a = card.querySelector('#gateway-funnel-link');
                if (!a) {
                    a = document.createElement('a');
                    Object.assign(a,{id:'gateway-funnel-link',className:'btn btn-secondary btn-sm',target:'_blank',rel:'noopener noreferrer',textContent:'Giriş səhifəsini aç ↗'});
                    button.after(a);
                }
                a.href = url;
                return;
            }
        }
        pluginRenderState = null;
        await loadPlugins(true);
    } catch (err) {
        msg.textContent = 'Xəta · ' + err.message;
        pluginRenderState = null;
    } finally {
        gatewayBusy = false;
        button.removeAttribute('aria-busy');
        controls.forEach(b => b.disabled = false);
        button.textContent = label;
    }
}
window.addEventListener('focus', () => {
    const link = document.querySelector('#gateway-funnel-link, #gateway-funnel-enable-link');
    if (link?.getClientRects().length && !gatewayBusy) document.getElementById('gateway-recheck')?.click();
});

let gatewayTask = null;
function gatewayTerminal(title) {
    if (gatewayTask?.active) {
        if (!gatewayTask.box.isConnected) document.body.append(gatewayTask.box);
        if (!gatewayTask.box.open) gatewayTask.box.showModal();
        return null;
    }
    const box = document.createElement('dialog');
    box.setAttribute('aria-label', 'MasterGateway terminalı');
    box.style.cssText = 'margin:auto;background:#101723;color:#edf6ff;width:min(680px,94vw);padding:16px;border:1px solid #39485e;border-radius:14px;box-shadow:0 0 0 100vmax #03081199';
    box.innerHTML = '<header style="display:flex;align-items:center;justify-content:space-between;gap:8px"><strong></strong><button class="btn btn-secondary btn-sm" type="button">Bağla</button></header><pre role="log" aria-live="polite" style="background:#080e18;border-radius:8px;padding:12px;margin:12px 0 0;height:min(330px,54dvh);overflow:auto;white-space:pre-wrap;overflow-wrap:anywhere;font:13px/1.65 monospace"></pre>';
    box.querySelector('strong').textContent = 'MasterGateway · ' + title;
    const log = box.querySelector('pre');
    box.querySelector('button').onclick = () => box.close();
    box.onclose = () => { if (!box.open) box.remove(); };
    document.body.append(box);
    box.showModal();
    const task = gatewayTask = { box, active:true, write(message, color='#96e8d0') {
        const row = document.createElement('div');
        row.style.color = color;
        row.textContent = new Date().toLocaleTimeString('az-AZ') + '  ' + message;
        log.append(row);
        log.scrollTop = log.scrollHeight;
    }};
    task.write('Sorğu göndərilir…', '#91cbff');
    return task;
}

async function runGatewayTask(title, url, body) {
    const task = gatewayTerminal(title);
    if (!task) return;
    stopGatewayStatusPoll();
    try {
        const response = await fetch(url, {method:'POST', ...(body && {headers:{'Content-Type':'application/json'},body:JSON.stringify(body)})});
        if (!response.ok) {
            const error = await response.text();
            let msg = error;
            try { msg = JSON.parse(error).error || response.statusText; } catch {}
            throw new Error(msg || 'HTTP ' + response.status);
        }
        task.write('Server sorğunu qəbul etdi.');
        let seen = 0, failures = 0, last = '';
        for (;;) {
            await new Promise(resolve => setTimeout(resolve, 1200));
            let data;
            try {
                const r = await fetch('/api/plugins/mastergateway/status', {cache:'no-store'});
                if (!r.ok) throw new Error('HTTP ' + r.status);
                data = await r.json();
                if (data.state === 'missing_helper' || data.runtime_state === 'missing_helper') throw new Error(data.message);
                failures = 0;
            } catch (err) {
                if (++failures >= 4) throw new Error('Nəticə təsdiqlənmədi. ' + err.message);
                task.write('Status alınmadı, yenidən yoxlanılır…', '#ffc466');
                continue;
            }
            for (const event of (data.events || []).slice(seen)) {
                last = event;
                task.write(event);
                seen++;
            }
            const state = data.runtime_state || data.state;
            const busy = ['installing','uninstalling','checking'].includes(state);
            const ok = url.endsWith('/uninstall') ? state === 'not_installed' : state === 'ready';
            const color = busy ? '#96e8d0' : ok ? '#66ee99' : ['provider_login_required','funnel_setup_required'].includes(state) ? '#ffc466' : '#ff8994';
            if (data.message && last !== data.message) task.write(data.message, color);
            last = data.message;
            if (!busy) {
                task.write(ok ? 'Əməliyyat tamamlandı.' : 'Yekun status · ' + state, color);
                break;
            }
        }
    } catch (err) {
        task.write('Xəta · ' + err.message, '#ff8994');
    } finally {
        task.active = false;
        pluginRenderState = null;
        await loadPlugins();
    }
}

function stopGatewayStatusPoll() {
    if (gwPollTimer) {
        clearTimeout(gwPollTimer);
        gwPollTimer = null;
    }
}

function scheduleGatewayStatusPoll() {
    stopGatewayStatusPoll();
    if (gatewayTask?.active) return;
    gwPollTimer = setTimeout(async () => {
        if (document.querySelector('.gw-prov-card') && !gatewayBusy) {
            pluginRenderState = null;
            await loadPlugins();
        }
    }, 2000);
}

async function loadPlugins(manual = false) {
    if (gatewayBusy && !manual) return;
    const list = document.getElementById('plugins-list');
    if (list && !list.firstElementChild) list.innerHTML = '<p class="gw-loading" role="status">Modullar yüklənir…</p>';
    const version = ++pluginReadVersion;
    try {
        const res = await fetch('/api/plugins',{cache:'no-store'});
        if (!res.ok) throw new Error('HTTP ' + res.status);
        const plugins = await res.json();
        const container = document.getElementById('plugins-list');
        if (version !== pluginReadVersion || !container || !Array.isArray(plugins)) return;
        const snapshot = JSON.stringify([plugins,document.documentElement.lang]);
        if (pluginRenderState?.container === container && pluginRenderState.snapshot === snapshot &&
            container.firstElementChild === pluginRenderState.first && container.firstElementChild) return;

        container.innerHTML = plugins.map(p => {
            installedPlugins[p.id] = p.installed;
            if (p.id === 'mastergateway') return renderMasterGatewayCard(p);
            return `
            <div class="plugin-card plugin-card-compact">
                <div class="plugin-info-block">
                    <h3>${escapePluginHtml(p.name)} <span class="plugin-version">v${escapePluginHtml(p.version)}</span></h3>
                    <p>${['postgres'].includes(p.id)
                        ? `<span data-i18n="plugins.description.${escapePluginHtml(p.id)}">${escapePluginHtml(p.description)}</span>`
                        : escapePluginHtml(p.description)}</p>
                </div>
                <div class="plugin-card-actions">
                    ${p.installed ?
                    `
                         <button type="button" class="btn btn-secondary btn-sm" onclick="installPlugin('${escapePluginHtml(p.id)}')" style="border-color: rgba(59, 130, 246, 0.4); color: #93c5fd;" title="Serverlər üzrə idarəetmə və terminal" data-i18n-title="plugins.manageTitle"><span data-i18n="plugins.manageServers">🖥️ Serverlər</span></button>
                         <button type="button" class="btn btn-secondary btn-sm gw-stop-btn" onclick="uninstallPlugin('${escapePluginHtml(p.id)}')"><span data-i18n="plugins.uninstall">Modulu sil</span></button>
                        ` :
                    `<button type="button" class="btn btn-primary btn-sm" onclick="installPlugin('${escapePluginHtml(p.id)}')"><span data-i18n="plugins.install">Quraşdır</span></button>`
                }
                </div>
            </div>
            `;
        }).join('');
        if (typeof mountWireGuard === 'function') mountWireGuard(container);
        pluginRenderState = {container,snapshot,first:container.firstElementChild};

        const gwCard = container.querySelector('.gw-prov-card');
        const gwPlugin = plugins.find(x => x.id === 'mastergateway');
        if (gwCard && gwPlugin) {
            const recheckBtn = gwCard.querySelector('#gateway-recheck');
            if (recheckBtn) recheckBtn.onclick = async () => {
                await gatewayAction(recheckBtn, 'Status yoxlanılır…');
            };

            const provForm = gwCard.querySelector('#gateway-provision-form');
            if (provForm) provForm.onsubmit = async (ev) => {
                ev.preventDefault();
                const choice = provForm.elements.mode;
                const mode = choice.value === 'direct' && !choice.selectedOptions[0]?.disabled ? 'direct' : 'funnel';
                const suffix = (provForm.elements.suffix?.value || '').trim();
                const body = suffix ? { mode, suffix } : { mode };
                await runGatewayTask(mode === 'funnel' ? 'Tailscale Funnel' : 'Birbaşa HTTPS', '/api/plugins/mastergateway/provision', body);
            };

            const loginBtn = gwCard.querySelector('#gateway-funnel-login');
            if (loginBtn) loginBtn.onclick = () => gatewayAction(loginBtn, 'Giriş linki hazırlanır…', 'funnel-login');
            const setupBtn = gwCard.querySelector('#gateway-funnel-setup');
            if (setupBtn) setupBtn.onclick = () => gatewayAction(setupBtn, 'Funnel aktivləşdirilir…', 'funnel-setup');

            const repairBtn = gwCard.querySelector('#gateway-repair');
            if (repairBtn) repairBtn.onclick = async () => {
                // Provision also enables the module after a previous uninstall.
                if (provForm) return provForm.requestSubmit();
                await runGatewayTask('Bərpa', '/api/plugins/mastergateway/repair');
            };

            if (gwPlugin.runtime_state === 'checking' || gwPlugin.runtime_state === 'installing' || gwPlugin.runtime_state === 'uninstalling') {
                scheduleGatewayStatusPoll();
            } else {
                stopGatewayStatusPoll();
            }

            const remove = gwCard.querySelector('#gateway-uninstall');
            if (remove) {
                remove.onclick = () => uninstallPlugin('mastergateway');
            }
            if (gwPlugin.installed && gwPlugin.runtime_state === 'ready') {
                const hint = document.createElement('p');
                hint.textContent = 'Link yaratmaq və yayımı idarə etmək üçün layihəni açın.';
                gwCard.append(hint);
            } else if (gwPlugin.installed && gwPlugin.runtime_state !== 'ready') {
                const note = document.createElement('p');
                note.className = 'gw-prov-subnote';
                note.textContent = 'Host gateway hazır deyil — ictimai HTTPS linkləri gizlədildi.';
                gwCard.append(note);
            }
        }
    } catch (e) {
        if (manual) throw e;
        if (list?.querySelector('.gw-loading')) list.textContent = 'Modullar yüklənmədi · ' + e.message;
        console.error("Failed to load plugins", e);
    }
}

let currentSelectedPluginId = null;

async function installPlugin(id) {
    currentSelectedPluginId = id;
    const modal = document.getElementById('plugin-server-select-modal');
    const listContainer = document.getElementById('plugin-servers-list');
    const titleEl = document.getElementById('plugin-select-title');
    
    if (titleEl) {
        titleEl.textContent = `🌐 ${id.toUpperCase()} · `;
        const label = document.createElement('span');
        setPluginLabel(label, 'plugins.selectServer', 'Modul üçün server seçin');
        titleEl.appendChild(label);
    }
    
    if (listContainer) {
        listContainer.innerHTML = '<div style="color:var(--text-secondary); font-size:0.85rem; padding:10px;"><span data-i18n="plugins.serverLoading">Serverlər yoxlanılır...</span></div>';
    }
    
    // Sistem pəncərə meneceri ilə tam hüquqlu desktop pəncərəsi kimi açırıq
    if (typeof showModal === 'function') {
        await showModal('plugin-server-select-modal');
    } else if (modal) {
        modal.classList.add('active');
    }

    try {

        const res = await fetch(`/api/plugins/${id}/servers`);
        const servers = await res.json();

        if (!listContainer) return;
        if (!Array.isArray(servers) || servers.length === 0) {
            listContainer.innerHTML = '<div style="color:var(--text-secondary); font-size:0.85rem; padding:10px;"><span data-i18n="plugins.noServers">Heç bir server tapılmadı. Əvvəlcə Serverlər bölməsindən server əlavə edin.</span></div>';
            return;
        }

        listContainer.innerHTML = servers.map(s => {
            const safeName = escapePluginHtml(s.server_name);
            const safeIp = escapePluginHtml(s.server_ip);
            const safeId = escapePluginHtml(s.server_id);
            const safePlugin = escapePluginHtml(id);
            return `
            <div style="display:flex; justify-content:space-between; align-items:center; gap:8px; flex-wrap:wrap; background:rgba(255,255,255,0.03); border:1px solid var(--card-border); padding:8px 12px; border-radius:8px;">
                <div style="min-width:0;">
                    <div style="font-weight:600; font-size:0.88rem; color:var(--text-primary); display:flex; align-items:center; gap:6px; flex-wrap:wrap;">
                        <span>🖥️ ${safeName}</span>
                        <span style="font-size:0.74rem; color:var(--text-secondary); font-family:monospace;">(${safeIp})</span>
                    </div>
                    <div style="font-size:0.76rem; margin-top:2px;">
                        ${s.installed ? '<span style="color:#00e676;"><span data-i18n="plugins.activeHere">🟢 Bu serverdə aktivdir</span></span>' : '<span style="color:var(--text-secondary);"><span data-i18n="plugins.notInstalled">⚪ Quraşdırılmayıb</span></span>'}
                    </div>
                </div>
                <div>
                    ${s.installed ?
                        `<button class="btn btn-secondary" onclick="uninstallPluginFromServer('${safePlugin}', '${safeId}')" style="color:var(--danger-color)!important; padding:4px 10px; font-size:0.75rem;">Sil</button>` :
                        `<button class="btn btn-primary" onclick="installPluginToServer('${safePlugin}', '${safeId}')" style="padding:4px 10px; font-size:0.75rem;"><span data-i18n="plugins.install">Quraşdır</span></button>`
                    }
                </div>
            </div>
            `;
        }).join('');
    } catch (e) {
        if (listContainer) {
            listContainer.innerHTML = `<div style="color:var(--danger-color); font-size:0.85rem; padding:10px;">Xəta: ${e.message}</div>`;
        }
    }
}

function appendPluginTerminalLog(text, color = '#4ade80') {
    const term = document.getElementById('plugin-terminal-body');
    if (!term) return;
    const line = document.createElement('div');
    line.style.color = color;
    line.style.marginBottom = '4px';
    const timestamp = new Date().toLocaleTimeString();
    line.textContent = `[${timestamp}] ${text}`;
    term.appendChild(line);
    term.scrollTop = term.scrollHeight;
}

function clearPluginTerminal() {
    const term = document.getElementById('plugin-terminal-body');
    if (term) {
        term.innerHTML = '<span style="color:#64748b;"><span data-i18n="plugins.terminalCleared">[SİSTEM] Terminal təmizləndi. Hazırdır...</span></span>';
    }
}

async function installPluginToServer(pluginId, serverId) {
    appendPluginTerminalLog(pluginText('plugins.installStart', "🚀 Quraşdırma başladılır") + ': ' + (pluginId + ' → ' + serverId), '#38bdf8');

    try {
        const res = await fetch(`/api/plugins/${pluginId}/install`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ server_id: serverId, install_all: false })
        });
        if (res.ok) {
            setTimeout(() => {
                appendPluginTerminalLog(pluginText('plugins.installSuccess', "✅ Modul serverdə aktivləşdirildi") + ': ' + (pluginId), '#00e676');
                addActivityLog(`Modul serverə quraşdırıldı: ${pluginId}`, 'setup');
                installPlugin(pluginId); // Siyahını yeniləyirik
                loadPlugins();
                loadApplications();
            }, 600);
        } else {
            const err = await res.text();
            appendPluginTerminalLog(pluginText('plugins.installError', "❌ Quraşdırma xətası") + ': ' + (err), '#ff1744');
        }
    } catch (e) {
        appendPluginTerminalLog(pluginText('plugins.networkError', "❌ Şəbəkə xətası") + ': ' + (e.message), '#ff1744');
        console.error("Quraşdırma xətası:", e);
    }
}

async function installPluginAllServers() {
    if (!currentSelectedPluginId) return;
    appendPluginTerminalLog(pluginText('plugins.installAllStart', "🚀 Bütün aktiv serverlərdə quraşdırma başladıldı") + ': ' + (currentSelectedPluginId), '#38bdf8');
    try {
        const res = await fetch(`/api/plugins/${currentSelectedPluginId}/install`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ install_all: true })
        });
        if (res.ok) {
            appendPluginTerminalLog(pluginText('plugins.installAllSuccess', "✅ Bütün serverlərdə quraşdırma tamamlandı"), '#00e676');
            addActivityLog(`Modul bütün serverlərə quraşdırıldı: ${currentSelectedPluginId}`, 'setup');
            installPlugin(currentSelectedPluginId);
            loadPlugins();
            loadApplications();
        } else {
            const err = await res.text();
            appendPluginTerminalLog(pluginText('plugins.installError', "❌ Quraşdırma xətası") + ': ' + (err), '#ff1744');
        }
    } catch (e) {
        appendPluginTerminalLog(pluginText('plugins.networkError', "❌ Şəbəkə xətası") + ': ' + (e.message), '#ff1744');
        console.error("Qlobal quraşdırma xətası:", e);
    }
}

async function uninstallPluginFromServer(pluginId, serverId) {
    appendPluginTerminalLog(pluginText('plugins.removeStart', "🗑️ Modul serverdən silinir") + ': ' + (pluginId + ' → ' + serverId), '#f59e0b');
    try {
        const res = await fetch(`/api/plugins/${pluginId}/uninstall`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ server_id: serverId })
        });
        if (res.ok) {
            appendPluginTerminalLog(pluginText('plugins.removeSuccess', "✅ Modul serverdən silindi"), '#00e676');
            addActivityLog(`Modul serverdən silindi: ${pluginId}`, 'delete');
            installPlugin(pluginId); // Siyahını yeniləyirik
            loadPlugins();
            loadApplications();
        } else {
            const err = await res.text();
            appendPluginTerminalLog(pluginText('plugins.removeError', "❌ Silinmə xətası") + ': ' + (err), '#ff1744');
        }
    } catch (e) {
        appendPluginTerminalLog(pluginText('plugins.networkError', "❌ Şəbəkə xətası") + ': ' + (e.message), '#ff1744');
        console.error("Silinmə xətası:", e);
    }
}

async function uninstallPlugin(id) {
    const confirmed = await showConfirmModal({
        title: pluginText('plugins.uninstall', 'Modulu sil'),
        subtitle: id,
        message: id === 'mastergateway' ? 'MasterGateway modulunu silmək istəyirsiniz?' : pluginText('plugins.confirmRemoval', 'Modulu bütün serverlərdən silmək istəyirsiniz?'),
        warning: id === 'mastergateway' ? 'Bütün HTTPS yayımları dayanacaq. Yerli portlar bağlanacaq. Yönləndirmələr yenidən quraşdırma üçün saxlanacaq.' : pluginText('plugins.removalWarning', 'Bu əməliyyat həmin modula aid bütün servisləri dayandıracaq.'),
        confirmText: pluginText('plugins.uninstall', 'Modulu sil'),
        type: 'danger',
        icon: '🗑️'
    });
    if (!confirmed) return;
    if (id === 'mastergateway') return runGatewayTask('Silmə', '/api/plugins/mastergateway/uninstall');
    try {
        const res = await fetch(`/api/plugins/${id}/uninstall`, { method: 'POST' });
        if (!res.ok) throw new Error(await res.text());
        if (res.ok) {
            await loadPlugins();
            loadApplications();
            addActivityLog(`Modul tamamilə silindi: ${id}`, 'delete');
            if (typeof showToast === 'function') showToast(`'${id}' modulu uğurla ləğv edildi!`, 'success');
        }
    } catch (e) {
        console.error(e);
        if (typeof showToast === 'function') showToast(`Xəta: ${e.message}`, 'error');
    }
}


function toggleAppMenu(event, appId) {
    event.stopPropagation();
    // Bütün digər açıq menyuları bağla və z-indexləri sıfırla
    document.querySelectorAll('.app-dropdown-menu').forEach(m => m.style.display = 'none');
    document.querySelectorAll('.list-item').forEach(item => item.style.zIndex = 'auto');

    const menu = document.getElementById(`app-menu-${appId}`);
    if (menu) {
        const isClosed = menu.style.display === 'none' || menu.style.display === '';
        if (isClosed) {
            menu.style.display = 'flex';
            const listItem = menu.closest('.list-item');
            if (listItem) {
                listItem.style.zIndex = '1000';
            }
        } else {
            menu.style.display = 'none';
        }
    }
}

// Global click event ilə drop menyularını kənara basanda bağlamaq
document.addEventListener('click', () => {
    document.querySelectorAll('.app-dropdown-menu').forEach(m => m.style.display = 'none');
    document.querySelectorAll('.list-item').forEach(item => item.style.zIndex = 'auto');
});

// Modallar açılanda pluginləri yüklə
const originalShowModal = showModal;
showModal = async function (id) {
    await originalShowModal(id);
    if (id === 'plugins-modal') {
        if (typeof loadPlugins === 'function') await loadPlugins();
    }
};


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
