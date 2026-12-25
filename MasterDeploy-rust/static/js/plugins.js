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
async function loadPlugins() {
    const version = ++pluginReadVersion;
    try {
        const res = await fetch('/api/plugins',{cache:'no-store'});
        const plugins = await res.json();
        const container = document.getElementById('plugins-list');
        if (version !== pluginReadVersion || !container || !Array.isArray(plugins)) return;
        const snapshot = JSON.stringify([plugins,document.documentElement.lang]);
        if (pluginRenderState?.container === container && pluginRenderState.snapshot === snapshot &&
            container.firstElementChild === pluginRenderState.first && container.firstElementChild) return;

        container.innerHTML = plugins.map(p => {
            installedPlugins[p.id] = p.installed;
            if (p.id === 'mastergateway') return `
                <section class="plugin-card" style="border:1px solid var(--card-border);border-radius:12px;flex:none">
                    <div style="display:flex;align-items:center;gap:12px;flex-wrap:wrap;padding:15px">
                        <div style="flex:1 1 200px"><strong>MasterGateway</strong>
                        <p style="color:var(--text-secondary);margin:6px 0">${p.installed ? '<span id="gateway-installed" style="color:var(--accent-color)">Quraşdırılıb</span> · Yerli portlar üçün Layihələr → Ümumi → MasterGateway' : 'Bir dəfə quraşdırın. Layihələri sonra ayrı-ayrılıqda qoşa bilərsiniz.'}</p></div>
                        ${p.installed ? '<button class="btn btn-secondary" id="gateway-uninstall">Modulu sil</button>' : '<button class="btn btn-primary" id="gateway-install">Quraşdır</button>'}
                    </div>
                </section>`;
            return `
            <div class="plugin-card" style="display: flex; justify-content: space-between; align-items: center; background: rgba(255,255,255,0.02); border: 1px solid var(--card-border); padding: 15px; border-radius: 12px; margin-bottom: 8px;">
                <div class="plugin-info-block">
                    <h3 style="margin: 0 0 5px 0; font-size: 1.05rem; display: flex; align-items: center; gap: 8px;">${p.name} <span class="plugin-version" style="font-size: 0.8rem; opacity: 0.6; font-family: monospace;">v${p.version}</span> </h3>
                    <p style="margin: 0; font-size: 0.85rem; color: var(--text-secondary);">${['postgres'].includes(p.id)
                        ? `<span data-i18n="plugins.description.${p.id}">${p.description}</span>`
                        : p.description}</p>
                </div>
                <div style="display: flex; align-items: center; gap: 10px;">
                    ${p.installed ?
                    `
                         <button class="btn btn-secondary" onclick="installPlugin('${p.id}')" style="padding: 6px 12px; font-size: 0.8rem; border-color: rgba(59, 130, 246, 0.4); color: #93c5fd;" title="Serverlər üzrə idarəetmə və terminal" data-i18n-title="plugins.manageTitle"><span data-i18n="plugins.manageServers">🖥️ Serverlər</span></button>
                         <button class="btn btn-secondary" onclick="uninstallPlugin('${p.id}')" style="color: var(--danger-color) !important; padding: 6px 12px; font-size: 0.8rem;"><span data-i18n="plugins.uninstall"><span data-i18n="plugins.uninstall">Modulu sil</span></span></button>
                        ` :
                    `<button class="btn btn-primary" onclick="installPlugin('${p.id}')" style="padding: 6px 12px; font-size: 0.8rem;"><span data-i18n="plugins.install"><span data-i18n="plugins.install">Quraşdır</span></span></button>`
                }
                </div>

            </div>
            `;
        }).join('');
        if (typeof mountWireGuard === 'function') mountWireGuard(container);
        pluginRenderState = {container,snapshot,first:container.firstElementChild};
        const install = container.querySelector('#gateway-install');
        if (install) install.onclick = async () => {
            install.disabled = true;
            try {
                const res = await fetch('/api/plugins/mastergateway/install',{method:'POST'});
                if (!res.ok) throw new Error(await res.text());
                await loadPlugins();
            } catch (e) { showToast(e.message,'error'); }
            finally { install.disabled = false; }
        };
        const remove = container.querySelector('#gateway-uninstall');
        if (remove) {
            remove.onclick = () => uninstallPlugin('mastergateway');
            const box=document.createElement('div');
            remove.closest('.plugin-card').append(box);
            if(typeof mountPublicGateway==='function') mountPublicGateway(box);
            await showGatewayDemo(remove.closest('.plugin-card'));

        }

    } catch (e) {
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
            return `
            <div style="display:flex; justify-content:space-between; align-items:center; background:rgba(255,255,255,0.03); border:1px solid var(--card-border); padding:10px 14px; border-radius:8px;">
                <div>
                    <div style="font-weight:600; font-size:0.92rem; color:var(--text-primary); display:flex; align-items:center; gap:6px;">
                        <span>🖥️ ${s.server_name}</span>
                        <span style="font-size:0.75rem; color:var(--text-secondary); font-family:monospace;">(${s.server_ip})</span>
                    </div>
                    <div style="font-size:0.78rem; margin-top:2px;">
                        ${s.installed ? '<span style="color:#00e676;"><span data-i18n="plugins.activeHere">🟢 Bu serverdə aktivdir</span></span>' : '<span style="color:var(--text-secondary);"><span data-i18n="plugins.notInstalled">⚪ Quraşdırılmayıb</span></span>'}
                    </div>
                </div>
                <div>
                    ${s.installed ?
                        `<button class="btn btn-secondary" onclick="uninstallPluginFromServer('${id}', '${s.server_id}')" style="color:var(--danger-color)!important; padding:4px 10px; font-size:0.75rem;">Sil</button>` :
                        `<button class="btn btn-primary" onclick="installPluginToServer('${id}', '${s.server_id}')" style="padding:4px 10px; font-size:0.75rem;"><span data-i18n="plugins.install">Quraşdır</span></button>`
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
