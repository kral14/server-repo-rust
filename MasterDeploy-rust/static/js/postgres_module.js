// PostgreSQL Database Manager Frontend Module

let currentPgServerId = null;
let currentPgStatus = null;

// Modalı açır və ilkin məlumatları yükləyir
// showModal özü loadPgServers + fetchMyIpAddress-i avtomatik çağırır (window_manager.js hooks)
async function openPostgresModal(preferredServerId = null) {
    // Əgər pəncərə artıq açıqdırsa, yalnız ön plana gətirib data-nı yenilə
    const backdrop = document.getElementById('postgres-modal');
    if (backdrop && backdrop.classList.contains('active')) {
        bringToFront('postgres-modal');
        await loadPgServers(preferredServerId);
        fetchMyIpAddress();
        return;
    }
    // showModal özü hook vasitəsilə loadPgServers + fetchMyIpAddress çağıracaq
    await showModal('postgres-modal');
    // preferredServerId varsa, açıldıqdan sonra tətbiq et
    if (preferredServerId) {
        const sel = document.getElementById('pg-server-select');
        if (sel && preferredServerId) {
            sel.value = preferredServerId;
            currentPgServerId = preferredServerId;
            await refreshPgStatus();
        }
    }
}

// Serverlərin siyahısını gətirir və dropdown-a doldurur
async function loadPgServers(preferredServerId = null) {
    const select = document.getElementById('pg-server-select');
    if (!select) return;

    select.innerHTML = '<option value="">Serverlər yüklənir...</option>';

    try {
        const resp = await fetch('/api/servers');
        if (!resp.ok) throw new Error('Serverləri yükləmək mümkün olmadı');
        const servers = await resp.json();

        if (!servers || servers.length === 0) {
            select.innerHTML = '<option value="">Heç bir server qoşulmayıb</option>';
            updatePgEngineStatusUI({ installed: false, running: false, not_found: true });
            return;
        }

        select.innerHTML = '';
        servers.forEach((s) => {
            const opt = document.createElement('option');
            opt.value = s.id;
            opt.textContent = `${s.name} (${s.ip}) [${s.ssh_user}]`;
            select.appendChild(opt);
        });

        if (preferredServerId && servers.some(s => s.id === preferredServerId)) {
            select.value = preferredServerId;
        } else {
            const remoteServer = servers.find(s => s.ip !== 'local' && s.ip !== '127.0.0.1');
            select.value = remoteServer ? remoteServer.id : servers[0].id;
        }

        currentPgServerId = select.value;

        // Port nəzarət düyməsini dərhal aktivləşdir və statusunu gətir
        const portWrapper = document.getElementById('pg-port-control-wrapper');
        if (portWrapper) {
            portWrapper.style.display = 'inline-flex';
            loadPgPortStatus(currentPgServerId);
        }

        // ✅ ANİ YÜKLƏNMƏ: Local DB-dən bazaları dərhal göstər (SSH gözləmə!)
        loadPgDatabases(currentPgServerId);

        // ✅ Arxa planda SSH status yoxla (yavaş — bloklamır)
        refreshPgStatus();

    } catch (e) {
        console.error('loadPgServers xətası:', e);
        select.innerHTML = `<option value="">Xəta: ${e.message}</option>`;
    }
}


// Server dəyişdirildikdə
async function onPgServerSelectChange() {
    const select = document.getElementById('pg-server-select');
    if (!select || !select.value) return;
    currentPgServerId = select.value;
    const resBox = document.getElementById('pg-result-box');
    if (resBox) resBox.style.display = 'none';

    // Port nəzarət düyməsini yenilə
    const portWrapper = document.getElementById('pg-port-control-wrapper');
    if (portWrapper) {
        portWrapper.style.display = 'inline-flex';
        loadPgPortStatus(currentPgServerId);
    }

    // Ani: local DB-dən dərhal bazaları göstər
    loadPgDatabases(currentPgServerId);
    // Arxa planda SSH status yoxla
    refreshPgStatus();
}


// Seçilmiş serverdə PostgreSQL statusunu yoxlayır (arxa planda çalışır)
async function refreshPgStatus() {
    const targetServerId = currentPgServerId;
    if (!targetServerId) return;

    const installWrapper = document.getElementById('pg-install-action-wrapper');
    const createSection = document.getElementById('pg-create-section');

    try {
        const resp = await fetch(`/api/plugins/postgres/status/${targetServerId}`);
        if (!resp.ok) throw new Error(await resp.text());
        const data = await resp.json();
        if (currentPgServerId !== targetServerId) return;
        currentPgStatus = data;

        updatePgEngineStatusUI(data);
        // Əgər running olarsa bazaları yenidən yüklə (artıq yükləniblər, bu sadəcə yeniləyir)
        if (data.running) {
            loadPgDatabases(targetServerId);
        }
    } catch (err) {
        if (currentPgServerId !== targetServerId) return;
        console.error('refreshPgStatus xətası:', err);
        if (typeof showToast === 'function') {
            showToast('PostgreSQL statusu alınmadı', 'error');
        }
    }
}

// UI status kartını yeniləyir
function updatePgEngineStatusUI(data) {
    const installWrapper = document.getElementById('pg-install-action-wrapper');
    const createSection = document.getElementById('pg-create-section');

    // Pəncərə çərçivəsinin üstünə (titlebar-a) zərif status pill əlavə edirik
    const winHeader = document.querySelector('#postgres-modal .win-header');
    let titlebarPill = null;
    if (winHeader) {
        titlebarPill = winHeader.querySelector('.pg-titlebar-pill');
        if (!titlebarPill) {
            titlebarPill = document.createElement('span');
            titlebarPill.className = 'pg-titlebar-pill';
            titlebarPill.style.cssText = 'font-size:10px; padding:1px 7px; border-radius:12px; font-weight:600; margin-left:8px; display:inline-flex; align-items:center; gap:4px; vertical-align:middle; line-height:1.4;';
            const titleArea = winHeader.querySelector('.win-title-text');
            if (titleArea) titleArea.appendChild(titlebarPill);
        }
    }

    if (data.not_found) {
        if (titlebarPill) {
            titlebarPill.style.background = 'rgba(239,68,68,0.12)';
            titlebarPill.style.border = '1px solid rgba(239,68,68,0.3)';
            titlebarPill.style.color = '#f87171';
            titlebarPill.innerHTML = '<span style="width:5px;height:5px;border-radius:50%;background:#ef4444;"></span> Server Tapılmadı';
        }
        if (createSection) createSection.style.display = 'none';
        return;
    }

    if (data.running) {
        if (titlebarPill) {
            titlebarPill.style.background = 'rgba(16,185,129,0.12)';
            titlebarPill.style.border = '1px solid rgba(16,185,129,0.3)';
            titlebarPill.style.color = '#34d399';
            titlebarPill.innerHTML = '<span style="width:5px;height:5px;border-radius:50%;background:#10b981;"></span> Aktiv (16-alpine)';
        }
        if (installWrapper) installWrapper.style.display = 'none';
        if (createSection) createSection.style.display = 'inline-flex';
    } else if (data.installed && !data.running) {
        if (titlebarPill) {
            titlebarPill.style.background = 'rgba(249,115,22,0.12)';
            titlebarPill.style.border = '1px solid rgba(249,115,22,0.3)';
            titlebarPill.style.color = '#fb923c';
            titlebarPill.innerHTML = '<span style="width:5px;height:5px;border-radius:50%;background:#f97316;"></span> Dayandırılıb';
        }
        if (installWrapper) {
            installWrapper.style.display = 'inline-flex';
            const btn = document.getElementById('pg-install-btn');
            if (btn) btn.innerHTML = '<i data-lucide="play" style="width:11px;height:11px;"></i><span>Başlat</span>';
        }
        if (createSection) createSection.style.display = 'none';
    } else {
        if (titlebarPill) {
            titlebarPill.style.background = 'rgba(239,68,68,0.12)';
            titlebarPill.style.border = '1px solid rgba(239,68,68,0.3)';
            titlebarPill.style.color = '#f87171';
            titlebarPill.innerHTML = '<span style="width:5px;height:5px;border-radius:50%;background:#ef4444;"></span> Quraşdırılmayıb';
        }
        if (installWrapper) {
            installWrapper.style.display = 'inline-flex';
            const btn = document.getElementById('pg-install-btn');
            if (btn) btn.innerHTML = '<i data-lucide="download" style="width:11px;height:11px;"></i><span>Quraşdır</span>';
        }
        if (createSection) createSection.style.display = 'none';
    }

    const portWrapper = document.getElementById('pg-port-control-wrapper');
    if (data.running) {
        if (portWrapper) {
            portWrapper.style.display = 'inline-flex';
            loadPgPortStatus(currentPgServerId);
        }
    } else {
        if (portWrapper) portWrapper.style.display = 'none';
    }

    if (window.lucide && typeof lucide.createIcons === 'function') {
        lucide.createIcons();
    }
}

// Xarici port 5432 status dəyişəni və funksiyaları
let currentPgPortOpen = false;

async function loadPgPortStatus(serverId) {
    const wrapper = document.getElementById('pg-port-control-wrapper');
    const btn = document.getElementById('pg-port-toggle-btn');
    const dot = document.getElementById('pg-port-dot');
    const txt = document.getElementById('pg-port-text');
    if (!wrapper || !btn || !serverId) return;

    try {
        const resp = await fetch(`/api/plugins/postgres/port-status/${serverId}`);
        if (!resp.ok) return;
        const res = await resp.json();
        currentPgPortOpen = res.is_open;

        if (res.is_open) {
            btn.style.background = 'rgba(16, 185, 129, 0.12)';
            btn.style.borderColor = 'rgba(16, 185, 129, 0.35)';
            btn.style.color = '#34d399';
            if (dot) dot.style.background = '#10b981';
            if (txt) {
                txt.setAttribute('data-i18n', 'pg.portOpen');
                txt.textContent = window.mdI18n?.t('pg.portOpen') ?? 'Port 5432: Açıq (Bağla)';
            }
            btn.title = 'Port 5432 xaricə açıqdır. Bağlamaq üçün klikləyin.';
        } else {
            btn.style.background = 'rgba(239, 68, 68, 0.1)';
            btn.style.borderColor = 'rgba(239, 68, 68, 0.3)';
            btn.style.color = '#f87171';
            if (dot) dot.style.background = '#ef4444';
            if (txt) {
                txt.setAttribute('data-i18n', 'pg.portClosed');
                txt.textContent = window.mdI18n?.t('pg.portClosed') ?? 'Port 5432: Bağlı (Xaricə Aç)';
            }
            btn.title = 'Port 5432 xaricə bağlıdır (yalnız daxili əlaqə). Xaricə açmaq üçün klikləyin.';
        }
    } catch (e) {
        console.error('loadPgPortStatus xətası:', e);
    }
}

async function togglePgPortAccess() {
    if (!currentPgServerId) return;
    const btn = document.getElementById('pg-port-toggle-btn');
    const txt = document.getElementById('pg-port-text');

    const targetOpen = !currentPgPortOpen;
    const confirmMsg = targetOpen
        ? "⚠️ PostgreSQL portunu (5432) xaricə açmaq istəyirsiniz?\nBu zaman xarici IP ilə birbaşa (məs: DBeaver, Python skript) qoşulmaq mümkün olacaq."
        : "🔒 PostgreSQL portunu (5432) xaricə bağlamaq istəyirsiniz?\nBu zaman yalnız server daxilindəki Docker konteynerləri və localhost qoşula biləcək.";

    const serverId = currentPgServerId;
    if (!await showConfirmModal({ title: 'PostgreSQL', message: confirmMsg, type: 'danger',
        confirmText: targetOpen ? 'Portu aç' : 'Portu bağla' }) || currentPgServerId !== serverId) return;

    if (btn) btn.disabled = true;
    if (txt) txt.textContent = targetOpen ? 'Açılır...' : 'Bağlanır...';

    try {
        const resp = await fetch(`/api/plugins/postgres/toggle-port/${currentPgServerId}`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ open: targetOpen, port: 5432 })
        });
        if (!resp.ok) throw new Error(await resp.text());
        const res = await resp.json();
        
        await loadPgPortStatus(currentPgServerId);
        alert(res.message || (targetOpen ? 'Port açıldı' : 'Port bağlandı'));
    } catch (err) {
        alert('❌ Xəta baş verdi: ' + err.message);
        await loadPgPortStatus(currentPgServerId);
    } finally {
        if (btn) btn.disabled = false;
    }
}

// Serverdə PostgreSQL mühərrikini quraşdırır
async function installPgEngineOnServer() {
    if (!currentPgServerId) return;

    const btn = document.getElementById('pg-install-btn');
    const oldText = btn ? btn.innerHTML : '';
    if (btn) {
        btn.disabled = true;
        btn.innerHTML = '<span class="md-loader" aria-hidden="true"></span> Quraşdırılır (Docker + UFW)...';
    }

    try {
        const resp = await fetch(`/api/plugins/postgres/install/${currentPgServerId}`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ port: 5432 })
        });

        if (!resp.ok) {
            const err = await resp.text();
            throw new Error(err);
        }

        const res = await resp.json();
        alert('✅ ' + (res.message || 'PostgreSQL uğurla quraşdırıldı və aktivləşdirildi!'));
        await refreshPgStatus();
    } catch (e) {
        alert('❌ Quraşdırma zamanı xəta baş verdi:\n' + e.message);
    } finally {
        if (btn) {
            btn.disabled = false;
            btn.innerHTML = oldText;
        }
    }
}

// İstifadəçinin xarici IP-sini avtomatik tapır
async function fetchMyIpAddress() {
    const ipInput = document.getElementById('pg-client-ip');
    if (!ipInput) return;

    try {
        const resp = await fetch('https://api.ipify.org?format=json', { signal: AbortSignal.timeout(4000) });
        if (resp.ok) {
            const data = await resp.json();
            if (data.ip) {
                ipInput.value = data.ip;
                return;
            }
        }
    } catch (_) {}

    // Fallback: əgər ipify işləməzsə icanhazip
    try {
        const resp2 = await fetch('https://icanhazip.com', { signal: AbortSignal.timeout(3000) });
        if (resp2.ok) {
            const ipText = (await resp2.text()).trim();
            if (ipText) {
                ipInput.value = ipText;
            }
        }
    } catch (_) {}
}

// Yeni layihə üçün baza və connection string generasiya edir
async function generateNewPgDatabase() {
    if (!currentPgServerId) {
        alert('Zəhmət olmasa server seçin');
        return;
    }

    const nameInput = document.getElementById('pg-new-app-name');
    const btn = document.getElementById('pg-generate-btn');

    const appName = nameInput ? nameInput.value.trim() : '';

    if (!appName) {
        alert('Zəhmət olmasa layihənin adını daxil edin (məs: floorgame, ecommerce)');
        if (nameInput) nameInput.focus();
        return;
    }

    const oldBtnText = btn ? btn.innerHTML : '';
    if (btn) {
        btn.disabled = true;
        btn.innerHTML = '<span class="md-loader" aria-hidden="true"></span> Baza və şifrə yaradılır...';
    }

    try {
        const resp = await fetch(`/api/plugins/postgres/create-db/${currentPgServerId}`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({
                app_name: appName
            })
        });

        if (!resp.ok) {
            const err = await resp.text();
            throw new Error(err);
        }

        const data = await resp.json();

        // Nəticə qutusunu doldurub göstəririk
        const resBox = document.getElementById('pg-result-box');
        const connStrInput = document.getElementById('pg-result-conn-str');
        const resDb = document.getElementById('pg-res-db');
        const resUser = document.getElementById('pg-res-user');
        const resPass = document.getElementById('pg-res-pass');

        if (connStrInput) {
            connStrInput.value = data.connection_string;
            connStrInput.setAttribute('data-real', data.connection_string);
        }
        if (resDb) resDb.textContent = data.db_name;
        if (resUser) resUser.textContent = data.db_user;
        if (resPass) resPass.textContent = data.db_password;

        if (resBox) {
            resBox.style.display = 'block';
            resBox.scrollIntoView({ behavior: 'smooth', block: 'center' });
        }

        // Giriş sahəsini təmizləyirik
        if (nameInput) nameInput.value = '';

        // Bazalar cədvəlini yeniləyirik
        await loadPgDatabases(currentPgServerId);
    } catch (e) {
        alert('❌ Baza yaradılarkən xəta baş verdi:\n' + e.message);
    } finally {
        if (btn) {
            btn.disabled = false;
            btn.innerHTML = oldBtnText;
        }
    }
}

// HTTP və qeyri-təhlükəsiz bağlantılarda da işləyən etibarlı kopyalama funksiyası
function pgSafeCopyText(text, callback) {
    if (!text) return;
    if (navigator.clipboard && window.isSecureContext) {
        navigator.clipboard.writeText(text).then(() => {
            if (callback) callback();
        }).catch(() => {
            pgFallbackCopy(text);
            if (callback) callback();
        });
    } else {
        pgFallbackCopy(text);
        if (callback) callback();
    }
}

function pgFallbackCopy(text) {
    const ta = document.createElement('textarea');
    ta.value = text;
    ta.style.position = 'fixed';
    ta.style.left = '-9999px';
    ta.style.top = '-9999px';
    ta.style.opacity = '0';
    document.body.appendChild(ta);
    ta.focus();
    ta.select();
    try {
        document.execCommand('copy');
    } catch (e) {
        console.warn('Fallback copy error:', e);
    }
    ta.remove();
}

// Nəticə connection string-ini kopyalayır (həmişə real, maskalanmamış string)
function copyResultConnStr() {
    const input = document.getElementById('pg-result-conn-str');
    const btn = document.getElementById('pg-copy-result-btn');
    if (!input) return;

    // data-real atributundan real string-i götür (mövcud deyilsə, input.value-dan)
    const realStr = input.getAttribute('data-real') || input.value;
    if (!realStr) return;

    pgSafeCopyText(realStr, () => {
        if (btn) {
            const old = btn.innerHTML;
            btn.innerHTML = '✓ Kopyalandı!';
            btn.style.background = '#059669';
            setTimeout(() => {
                btn.innerHTML = old;
                btn.style.background = '#10b981';
            }, 2000);
        }
    });
}


// Bu serverdəki mövcud bazaları gətirir və cədvələ doldurur
async function loadPgDatabases(serverId) {
    const tbody = document.getElementById('pg-databases-tbody');
    const countBadge = document.getElementById('pg-db-count-badge');
    if (!tbody) return;

    // Inline SVG ikonlar (Lucide-dən asılı olmadan çalışır)
    const SVG = {
        db: `<svg xmlns="http://www.w3.org/2000/svg" width="11" height="11" viewBox="0 0 24 24" fill="none" stroke="#38bdf8" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><ellipse cx="12" cy="5" rx="9" ry="3"/><path d="M3 5v14c0 1.66 4.03 3 9 3s9-1.34 9-3V5"/><path d="M3 12c0 1.66 4.03 3 9 3s9-1.34 9-3"/></svg>`,
        eye: `<svg xmlns="http://www.w3.org/2000/svg" width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M1 12s4-8 11-8 11 8 11 8-4 8-11 8-11-8-11-8z"/><circle cx="12" cy="12" r="3"/></svg>`,
        eyeOff: `<svg xmlns="http://www.w3.org/2000/svg" width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M17.94 17.94A10.07 10.07 0 0 1 12 20c-7 0-11-8-11-8a18.45 18.45 0 0 1 5.06-5.94M9.9 4.24A9.12 9.12 0 0 1 12 4c7 0 11 8 11 8a18.5 18.5 0 0 1-2.16 3.19m-6.72-1.07a3 3 0 1 1-4.24-4.24"/><line x1="1" y1="1" x2="23" y2="23"/></svg>`,
        copy: `<svg xmlns="http://www.w3.org/2000/svg" width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="9" y="9" width="13" height="13" rx="2" ry="2"/><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"/></svg>`,
        link: `<svg xmlns="http://www.w3.org/2000/svg" width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6"/><polyline points="15 3 21 3 21 9"/><line x1="10" y1="14" x2="21" y2="3"/></svg>`,
        trash: `<svg xmlns="http://www.w3.org/2000/svg" width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><polyline points="3 6 5 6 21 6"/><path d="M19 6l-1 14a2 2 0 0 1-2 2H8a2 2 0 0 1-2-2L5 6"/><path d="M10 11v6"/><path d="M14 11v6"/><path d="M9 6V4a1 1 0 0 1 1-1h4a1 1 0 0 1 1 1v2"/></svg>`,
        check: `<svg xmlns="http://www.w3.org/2000/svg" width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="#10b981" stroke-width="3" stroke-linecap="round" stroke-linejoin="round"><polyline points="20 6 9 17 4 12"/></svg>`,
    };

    try {
        const resp = await fetch(`/api/plugins/postgres/list-dbs/${serverId}`);
        if (!resp.ok) throw new Error('Bazaları gətirmək mümkün olmadı');
        const list = await resp.json();

        if (countBadge) countBadge.textContent = `${list.length} baza`;

        if (!list || list.length === 0) {
            tbody.innerHTML = `
                <tr>
                    <td colspan="5" style="padding: 24px; text-align: center; color: var(--text-secondary);">
                        Bu serverdə hələ heç bir layihə bazası yaradılmayıb.
                    </td>
                </tr>
            `;
            return;
        }

        tbody.innerHTML = '';
        list.forEach(item => {
            const tr = document.createElement('tr');
            tr.style.borderBottom = '1px solid rgba(255,255,255,0.04)';

            const itemJsonStr = encodeURIComponent(JSON.stringify(item));
            const realConnStr = item.connection_string;
            const safeConnStr = escapeHtml(realConnStr);

            tr.innerHTML = `
                <td style="padding: 5px 8px; font-weight: 600; color: #fff; vertical-align: middle; white-space: nowrap;">
                    <span style="display: inline-flex; align-items: center; gap: 4px;">
                        ${SVG.db}
                        <span style="font-size: 0.74rem;">${escapeHtml(item.app_name)}</span>
                    </span>
                </td>
                <td style="padding: 5px 8px; vertical-align: middle; white-space: nowrap;">
                    <span style="color: #60a5fa; font-family: monospace; font-weight: 600; font-size: 0.74rem;">${escapeHtml(item.db_name)}</span>
                    <span style="font-size: 0.68rem; color: #64748b; margin-left: 4px;">(${escapeHtml(item.db_user)})</span>
                </td>
                <td style="padding: 5px 8px; font-family: monospace; color: #94a3b8; font-size: 0.72rem; vertical-align: middle;">
                    ${item.port || 5432}
                </td>
                <td style="padding: 5px 8px; vertical-align: middle;">
                    <div style="display: flex; align-items: center; gap: 4px; width: 100%;">
                        <input type="password"
                               value="${safeConnStr}"
                               data-real="${safeConnStr}"
                               readonly
                               onclick="this.select()"
                               title="Klikləyərək seçə bilərsiniz"
                               style="height: 24px; padding: 0 6px; border-radius: 4px; background: rgba(0,0,0,0.45); border: 1px solid rgba(255,255,255,0.1); color: #38bdf8; font-size: 0.72rem; font-family: monospace; flex: 1; min-width: 200px; letter-spacing: 2px;"
                               id="cs-${item.id}">
                        <button type="button"
                                title="Göstər / Gizlə"
                                onclick="pgToggleEye('cs-${item.id}', this)"
                                style="height: 24px; width: 26px; padding: 0; display: inline-flex; align-items: center; justify-content: center; border-radius: 4px; background: rgba(255,255,255,0.06); border: 1px solid rgba(255,255,255,0.1); cursor: pointer; color: #94a3b8; flex-shrink: 0;">
                            ${SVG.eye}
                        </button>
                        <button type="button"
                                title="Kopyala"
                                onclick="pgCopyStr('cs-${item.id}', this)"
                                style="height: 24px; width: 26px; padding: 0; display: inline-flex; align-items: center; justify-content: center; border-radius: 4px; background: #3b82f6; border: none; cursor: pointer; color: #fff; flex-shrink: 0;">
                            ${SVG.copy}
                        </button>
                        <button type="button"
                                title="Tam baxış və fərqli hostlar"
                                onclick="openPgDbDetails('${itemJsonStr}')"
                                style="height: 24px; width: 26px; padding: 0; display: inline-flex; align-items: center; justify-content: center; border-radius: 4px; background: rgba(255,255,255,0.06); border: 1px solid rgba(255,255,255,0.1); cursor: pointer; color: #94a3b8; flex-shrink: 0;">
                            ${SVG.link}
                        </button>
                    </div>
                </td>
                <td style="padding: 5px 8px; text-align: right; vertical-align: middle; white-space: nowrap;">
                    <button type="button"
                            title="Bazanı sil"
                            onclick="deletePgDatabasePrompt('${serverId}', '${escapeHtml(item.db_name)}', '${escapeHtml(item.app_name)}')"
                            style="color: #f87171; background: rgba(239,68,68,0.1); border: 1px solid rgba(239,68,68,0.2); border-radius: 4px; width: 24px; height: 24px; display: inline-flex; align-items: center; justify-content: center; cursor: pointer;">
                        ${SVG.trash}
                    </button>
                </td>
            `;
            tbody.appendChild(tr);
        });
    } catch (e) {
        console.error('loadPgDatabases xətası:', e);
        tbody.innerHTML = `
            <tr>
                <td colspan="5" style="padding: 16px; text-align: center; color: #ef4444; font-size: 0.75rem;">
                    Xəta: ${e.message}
                </td>
            </tr>
        `;
    }
}

// Host maskalama funksiyası — istifadəçinin tələbi ilə maskalanma ləğv edildi, birbaşa real connection string qaytarılır
function maskConnStringHost(connStr) {
    return connStr;
}

// Eye toggle — inline SVG ilə (şifrələnmiş nöqtələr / real dəyəri toogle edir)
function pgToggleEye(inputId, btn) {
    const el = document.getElementById(inputId);
    if (!el) return;
    const SVG_EYE = `<svg xmlns="http://www.w3.org/2000/svg" width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M1 12s4-8 11-8 11 8 11 8-4 8-11 8-11-8-11-8z"/><circle cx="12" cy="12" r="3"/></svg>`;
    const SVG_EYEOFF = `<svg xmlns="http://www.w3.org/2000/svg" width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M17.94 17.94A10.07 10.07 0 0 1 12 20c-7 0-11-8-11-8a18.45 18.45 0 0 1 5.06-5.94M9.9 4.24A9.12 9.12 0 0 1 12 4c7 0 11 8 11 8a18.5 18.5 0 0 1-2.16 3.19m-6.72-1.07a3 3 0 1 1-4.24-4.24"/><line x1="1" y1="1" x2="23" y2="23"/></svg>`;
    const realVal = el.getAttribute('data-real') || el.value;
    if (el.type === 'password') {
        el.type = 'text';
        el.value = realVal;
        el.style.letterSpacing = 'normal';
        btn.innerHTML = SVG_EYEOFF;
        btn.title = 'Gizlət';
        btn.style.color = '#38bdf8';
    } else {
        el.type = 'password';
        el.value = realVal;
        el.style.letterSpacing = '2px';
        btn.innerHTML = SVG_EYE;
        btn.title = 'Göstər';
        btn.style.color = '#94a3b8';
    }
}

// Copy — data-real atributundan real connection string-i kopyala
function pgCopyStr(inputId, btn) {
    const el = document.getElementById(inputId);
    if (!el) return;
    const str = el.getAttribute('data-real') || el.value;
    const SVG_CHECK = `<svg xmlns="http://www.w3.org/2000/svg" width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="#fff" stroke-width="3" stroke-linecap="round" stroke-linejoin="round"><polyline points="20 6 9 17 4 12"/></svg>`;
    const SVG_COPY = `<svg xmlns="http://www.w3.org/2000/svg" width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><rect x="9" y="9" width="13" height="13" rx="2" ry="2"/><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"/></svg>`;
    
    pgSafeCopyText(str, () => {
        btn.innerHTML = SVG_CHECK;
        btn.style.background = '#10b981';
        setTimeout(() => {
            btn.innerHTML = SVG_COPY;
            btn.style.background = '#3b82f6';
        }, 1500);
    });
}

// Baza üçün detallı baxış və host dəyişdirici (Xarici IP vs Localhost vs Docker)
function openPgDbDetails(itemJsonEncoded) {
    try {
        const item = JSON.parse(decodeURIComponent(itemJsonEncoded));
        
        let existingModal = document.getElementById('pg-db-detail-dialog');
        if (existingModal) existingModal.remove();

        // Xarici IP, localhost və docker üçün linklər hazırlayırıq
        const rawUrl = item.connection_string;
        const hostMatch = rawUrl.match(/@([^:/]+):/);
        const currentHost = hostMatch ? hostMatch[1] : '';

        const urlWithLocalhost = currentHost ? rawUrl.replace(`@${currentHost}:`, '@localhost:') : rawUrl;
        const urlWithDocker = currentHost ? rawUrl.replace(`@${currentHost}:`, '@172.17.0.1:') : rawUrl;

        const dialog = document.createElement('div');
        dialog.id = 'pg-db-detail-dialog';
        dialog.className = 'modal-backdrop active';
        dialog.style.zIndex = '10005';
        dialog.innerHTML = `
            <div class="modal-card" style="max-width: 620px; width: 95%; padding: 14px 18px; animation: fadeIn 0.15s ease;">
                <div style="display: flex; justify-content: space-between; align-items: center; margin-bottom: 12px; border-bottom: 1px solid var(--card-border); padding-bottom: 8px;">
                    <div style="display: flex; align-items: center; gap: 6px;">
                        <i data-lucide="database" style="width: 14px; height: 14px; color: #38bdf8;"></i>
                        <h3 style="margin: 0; font-size: 0.88rem; font-weight: 600; color: #fff;">${escapeHtml(item.app_name)} — Connection String</h3>
                    </div>
                    <button type="button" class="btn-icon" onclick="document.getElementById('pg-db-detail-dialog').remove()" style="border:none; background:transparent; color:#94a3b8; cursor:pointer; padding: 2px;">
                        <i data-lucide="x" style="width: 14px; height: 14px;"></i>
                    </button>
                </div>

                <!-- Host rejimi seçimi -->
                <div style="margin-bottom: 10px;">
                    <label style="display: block; font-size: 0.72rem; color: #64748b; margin-bottom: 5px; font-weight: 600; text-transform: uppercase;">Host / Qoşulma Növü:</label>
                    <div style="display: grid; grid-template-columns: 1fr 1fr 1fr; gap: 6px;">
                        <button type="button" id="pg-mode-ip" class="btn btn-secondary" onclick="switchPgDetailMode('ip')" style="padding: 5px 8px; font-size: 0.73rem; border-color: #3b82f6; background: rgba(59,130,246,0.12); color: #60a5fa; font-weight: 600; border-radius: 5px; display: inline-flex; align-items: center; justify-content: center; gap: 4px;">
                            <i data-lucide="globe" style="width: 11px; height: 11px;"></i>
                            <span>Xarici IP</span>
                        </button>
                        <button type="button" id="pg-mode-local" class="btn btn-secondary" onclick="switchPgDetailMode('local')" style="padding: 5px 8px; font-size: 0.73rem; border-radius: 5px; display: inline-flex; align-items: center; justify-content: center; gap: 4px;">
                            <i data-lucide="cpu" style="width: 11px; height: 11px;"></i>
                            <span>Localhost</span>
                        </button>
                        <button type="button" id="pg-mode-docker" class="btn btn-secondary" onclick="switchPgDetailMode('docker')" style="padding: 5px 8px; font-size: 0.73rem; border-radius: 5px; display: inline-flex; align-items: center; justify-content: center; gap: 4px;">
                            <i data-lucide="container" style="width: 11px; height: 11px;"></i>
                            <span>Docker</span>
                        </button>
                    </div>
                </div>

                <!-- Tam Connection String qutusu -->
                <div style="margin-bottom: 12px;">
                    <div style="position: relative;">
                        <textarea id="pg-detail-conn-box" readonly onclick="this.select()" rows="2" style="width: 100%; padding: 8px 10px; border-radius: 6px; background: #06090e; border: 1px solid rgba(59,130,246,0.3); color: #38bdf8; font-family: monospace; font-size: 0.75rem; resize: none; word-break: break-all; line-height: 1.4;">${escapeHtml(rawUrl)}</textarea>
                    </div>
                    <div style="display: flex; justify-content: flex-end; margin-top: 6px;">
                        <button type="button" class="btn btn-primary" onclick="copyPgDetailBox()" id="pg-copy-detail-btn" style="height: 26px; padding: 0 12px; background: #10b981; font-weight: 500; font-size: 0.75rem; border-radius: 4px; display: inline-flex; align-items: center; gap: 4px;">
                            <i data-lucide="copy" style="width: 11px; height: 11px;"></i>
                            <span>Kopyala</span>
                        </button>
                    </div>
                </div>

                <!-- Ayrı-ayrı parametrlər -->
                <div style="background: rgba(255,255,255,0.02); border: 1px solid var(--card-border); border-radius: 6px; padding: 8px 12px; font-size: 0.73rem;">
                    <div style="display: grid; grid-template-columns: 1fr 1fr; gap: 6px;">
                        <div><span style="color: #64748b;">Host:</span> <b id="pg-detail-host" style="color: #fff; font-family: monospace;">${escapeHtml(currentHost || 'Xarici IP')}</b></div>
                        <div><span style="color: #64748b;">Port:</span> <b style="color: #fff; font-family: monospace;">${item.port || 5432}</b></div>
                        <div><span style="color: #64748b;">Baza:</span> <b style="color: #fff; font-family: monospace;">${escapeHtml(item.db_name)}</b></div>
                        <div><span style="color: #64748b;">User:</span> <b style="color: #fff; font-family: monospace;">${escapeHtml(item.db_user)}</b></div>
                    </div>
                    <div style="margin-top: 4px; padding-top: 4px; border-top: 1px solid rgba(255,255,255,0.04);">
                        <span style="color: #64748b;">Password:</span> <b style="color: #34d399; font-family: monospace;">${escapeHtml(item.db_password)}</b>
                        <span style="display: block; font-size: 0.68rem; color: #94a3b8; margin-top: 2px;">Təhlükəsizlik üçün şifrə yalnız baza yaradılarkən göstərilir; bu siyahıda maskalıdır.</span>
                    </div>
                </div>

                <div style="display: flex; justify-content: flex-end; margin-top: 10px;">
                    <button type="button" class="btn btn-secondary" onclick="document.getElementById('pg-db-detail-dialog').remove()" style="height: 26px; padding: 0 12px; font-size: 0.73rem; border-radius: 4px;">Bağla</button>
                </div>
            </div>
        `;

        document.body.appendChild(dialog);
        if (window.lucide) lucide.createIcons();

        // Rejim dəyişmə funksiyaları
        window._pgDetailUrls = {
            ip: rawUrl,
            local: urlWithLocalhost,
            docker: urlWithDocker,
            currentHost: currentHost,
            currentMode: 'ip'
        };

        window.switchPgDetailMode = function(mode) {
            const box = document.getElementById('pg-detail-conn-box');
            const hostEl = document.getElementById('pg-detail-host');
            const bIp = document.getElementById('pg-mode-ip');
            const bLocal = document.getElementById('pg-mode-local');
            const bDocker = document.getElementById('pg-mode-docker');

            window._pgDetailUrls.currentMode = mode;

            [bIp, bLocal, bDocker].forEach(b => {
                if (b) {
                    b.style.borderColor = 'var(--card-border)';
                    b.style.background = 'transparent';
                    b.style.color = '#ccc';
                    b.style.fontWeight = 'normal';
                }
            });

            if (mode === 'ip') {
                if (box) box.value = window._pgDetailUrls.ip;
                if (hostEl) hostEl.textContent = window._pgDetailUrls.currentHost || 'Xarici IP';
                if (bIp) { bIp.style.borderColor = '#3b82f6'; bIp.style.background = 'rgba(59,130,246,0.15)'; bIp.style.color = '#60a5fa'; bIp.style.fontWeight = '600'; }
            } else if (mode === 'local') {
                if (box) box.value = window._pgDetailUrls.local;
                if (hostEl) hostEl.textContent = 'localhost';
                if (bLocal) { bLocal.style.borderColor = '#3b82f6'; bLocal.style.background = 'rgba(59,130,246,0.15)'; bLocal.style.color = '#60a5fa'; bLocal.style.fontWeight = '600'; }
            } else if (mode === 'docker') {
                if (box) box.value = window._pgDetailUrls.docker;
                if (hostEl) hostEl.textContent = '172.17.0.1 (Docker)';
                if (bDocker) { bDocker.style.borderColor = '#3b82f6'; bDocker.style.background = 'rgba(59,130,246,0.15)'; bDocker.style.color = '#60a5fa'; bDocker.style.fontWeight = '600'; }
            }
        };

        window.copyPgDetailBox = function() {
            const btn = document.getElementById('pg-copy-detail-btn');
            const mode = window._pgDetailUrls ? window._pgDetailUrls.currentMode : 'ip';
            let strToCopy = window._pgDetailUrls.ip;
            if (mode === 'local') strToCopy = window._pgDetailUrls.local;
            if (mode === 'docker') strToCopy = window._pgDetailUrls.docker;

            pgSafeCopyText(strToCopy, () => {
                if (btn) {
                    const old = btn.innerHTML;
                    btn.innerHTML = '✓ Kopyalandı!';
                    setTimeout(() => { btn.innerHTML = old; }, 1500);
                }
            });
        };

    } catch (err) {
        console.error('openPgDbDetails xətası:', err);
    }
}

async function deletePgDatabasePrompt(serverId, dbName, appName) {
    if (!await showConfirmModal({
        title: 'Verilənlər bazasını sil', subtitle: appName,
        message: `“${dbName}” bazası bütün məlumatları ilə birlikdə silinsin?`,
        warning: 'Bu əməliyyatı geri qaytarmaq mümkün deyil.', type: 'danger', confirmText: 'Sil'
    })) {
        return;
    }

    try {
        const resp = await fetch(`/api/plugins/postgres/delete-db/${serverId}/${dbName}`, {
            method: 'DELETE'
        });

        if (!resp.ok) {
            const err = await resp.text();
            throw new Error(err);
        }

        alert(`✅ '${dbName}' bazası uğurla silindi.`);
        await loadPgDatabases(serverId);
    } catch (e) {
        alert('❌ Baza silinərkən xəta: ' + e.message);
    }
}

function escapeHtml(str) {
    if (!str) return '';
    return String(str)
        .replace(/&/g, '&amp;')
        .replace(/</g, '&lt;')
        .replace(/>/g, '&gt;')
        .replace(/"/g, '&quot;')
        .replace(/'/g, '&#039;');
}
