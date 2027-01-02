// --- Help Center & System Update ---
async function fetchChangelog() {
    try {
        const res = await fetch('/api/system/changelog');
        return await res.json();
    } catch (e) { return []; }
}

async function fetchDocs() {
    try {
        const res = await fetch('/api/system/docs');
        return await res.json();
    } catch (e) { return {}; }
}

let systemVersions = [];
let _currentPanelVersion = '';

// Versiya rəqəmlərini müqayisə üçün çevir (v1.0.19 -> 10019)
function parseVersionNum(v) {
    const clean = v.replace(/^v/, '').replace(/[^0-9.]/g, '');
    const parts = clean.split('.');
    return (parseInt(parts[0] || 0) * 10000) +
        (parseInt(parts[1] || 0) * 100) +
        parseInt(parts[2] || 0);
}

async function initSystemUpdates() {
    resumePanelUpdate();
    try {
        const changelog = await fetchChangelog();
        if (changelog && Array.isArray(changelog) && changelog.length > 0) {
            systemVersions = changelog;
        }

        const vRes = await fetch('/api/version');
        const vData = await vRes.json();
        _currentPanelVersion = vData.version;
        const currentNum = parseVersionNum(_currentPanelVersion);

        let latestVer = '';
        let hasNewer = false;
        if (systemVersions.length > 0) {
            latestVer = systemVersions[0].version;
            if (parseVersionNum(latestVer) > currentNum) {
                hasNewer = true;
            }
        }

        // Badge məntiqi — yalnız burada, fetchAppVersion-da deyil
        const badge = document.getElementById('version-badge');
        if (badge) {
            if (hasNewer) {
                badge.innerHTML = `<span onclick="openSystemUpdateModal()" style="background: linear-gradient(135deg, #ff416c, #ff4b2b); color: white; border-radius: 5px; padding: 2px 7px; font-size: 0.52rem; margin-left: 4px; cursor: pointer; font-weight: 700; letter-spacing: 0.5px; box-shadow: 0 2px 8px rgba(255,65,108,0.4); animation: pulse-badge 2s infinite;" title="${latestVer} mövcuddur — klikləyin">UPDATE</span>`;
            } else {
                badge.innerHTML = '';
            }
        }

        // Əgər pəncərə açıqdırsa, dərhal kartları göstər!
        const modal = document.getElementById('system-update-modal');
        if (modal && modal.style.display !== 'none' && !modal.classList.contains('minimized')) {
            renderVersionCards();
        }
    } catch (e) { }
}

async function openSystemUpdateModal() {
    showModal('system-update-modal');
    if (systemVersions && systemVersions.length > 0) {
        renderVersionCards();
    } else {
        const container = document.getElementById('version-cards-list');
        if (container) {
            container.innerHTML = '<div style="text-align:center; padding:30px; color:var(--text-secondary);"><span class="md-loader" aria-hidden="true"></span> Versiyalar yoxlanılır...</div>';
        }
    }
    await initSystemUpdates();
    renderVersionCards();
}

function renderVersionCards() {
    const container = document.getElementById('version-cards-list');
    if (!container) return;
    if (systemVersions.length === 0) {
        container.innerHTML = '<div style="text-align:center; padding:20px; color:var(--text-secondary);">Versiya məlumatı tapılmadı.</div>';
        return;
    }

    const currentNum = parseVersionNum(_currentPanelVersion);
    const latestNum = parseVersionNum(systemVersions[0].version);

    container.innerHTML = systemVersions.map((v, idx) => {
        const vNum = parseVersionNum(v.version);
        const isCurrent = (vNum === currentNum);
        const isLatest = (idx === 0);
        const isNewer = vNum > currentNum;
        const isOlder = vNum < currentNum;

        // Kart rəng və border
        let borderColor = 'var(--card-border)';
        let bgColor = 'var(--card-bg)';
        if (isCurrent) {
            borderColor = 'rgba(0, 210, 255, 0.5)';
            bgColor = 'rgba(0, 210, 255, 0.05)';
        } else if (isLatest && isNewer) {
            borderColor = 'rgba(255, 65, 108, 0.4)';
            bgColor = 'rgba(255, 65, 108, 0.05)';
        }

        // Badge
        let badgeHtml = '';
        if (isLatest && isNewer) {
            badgeHtml = `<span style="background: linear-gradient(135deg, #ff416c, #ff4b2b); color: white; border-radius: 4px; padding: 2px 8px; font-size: 0.65rem; font-weight: 700;">⭐ Ən Son</span>`;
        } else if (isLatest && isCurrent) {
            badgeHtml = `<span style="background: linear-gradient(135deg, #00c851, #007e33); color: white; border-radius: 4px; padding: 2px 8px; font-size: 0.65rem; font-weight: 700;">⭐ Ən Son</span>`;
        } else if (isCurrent) {
            badgeHtml = `<span style="background: rgba(0,210,255,0.2); color: #00d2ff; border: 1px solid rgba(0,210,255,0.4); border-radius: 4px; padding: 2px 8px; font-size: 0.65rem; font-weight: 600;">✅ Hazırki</span>`;
        }

        // Düymə
        let btnHtml = '';
        if (isCurrent) {
            btnHtml = `<button class="btn btn-secondary" disabled style="opacity:0.4; cursor:not-allowed; padding: 6px 14px; font-size: 0.8rem;">Hazırki</button>`;
        } else if (isNewer) {
            btnHtml = `<button class="btn btn-primary" onclick="confirmVersionSwitch('${v.version}', false)" style="padding: 6px 14px; font-size: 0.8rem; background: linear-gradient(135deg, #ff416c, #ff4b2b);">⬆ Yüksəlt</button>`;
        } else {
            btnHtml = `<button class="btn btn-secondary" onclick="confirmVersionSwitch('${v.version}', true)" style="padding: 6px 14px; font-size: 0.8rem;">↩ Qayıt</button>`;
        }

        // Tarix badge
        const dateBadge = v.date
            ? `<span style="font-size: 0.72rem; color: #94a3b8; background: rgba(255,255,255,0.06); padding: 2px 7px; border-radius: 4px; display: inline-flex; align-items: center; gap: 4px; border: 1px solid rgba(255,255,255,0.08);">📅 ${v.date}</span>`
            : '';

        // Changelog sətirləri
        const changesHtml = v.changes && v.changes.length > 0
            ? `<ul style="margin: 8px 0 0; padding-left: 18px; color: var(--text-secondary); font-size: 0.8rem; line-height: 1.6;">${v.changes.map(c => `<li>${c}</li>`).join('')}</ul>`
            : '';

        return `
        <div style="
            background: ${bgColor};
            border: 1px solid ${borderColor};
            border-radius: 10px;
            padding: 14px 16px;
            transition: all 0.2s ease;
        ">
            <div style="display: flex; justify-content: space-between; align-items: center; gap: 10px;">
                <div style="display: flex; align-items: center; gap: 8px; flex-wrap: wrap;">
                    <span style="font-weight: 700; font-size: 1rem; color: var(--text-primary); font-family: monospace;">${v.version}</span>
                    ${badgeHtml}
                    ${dateBadge}
                </div>
                ${btnHtml}
            </div>
            ${changesHtml}
        </div>`;
    }).join('');
}

function classifyUpdateErrorTitle(status, errMsg) {
    const msg = String(errMsg || '').toLowerCase();
    if (status === 401 || status === 403) {
        return 'İcazə / Sessiya Xətası';
    }
    if (msg.includes('yolverilməz') || msg.includes('tapılmadı') || msg.includes('təsdiqlənmədi') || msg.includes('manifest')) {
        return 'Versiya / Reyestr Xətası';
    }
    if (msg.includes('docker pull') || msg.includes('pull')) {
        return 'Docker Pull Xətası';
    }
    return 'Yeniləmə Xətası';
}

async function confirmVersionSwitch(version, isRollback) {
    const versionObj = systemVersions.find(x => x.version === version);
    const action = isRollback ? 'geri qayıtmaq' : 'yüksəltmək';
    const actionLabel = isRollback ? '↩ Qayıt' : '⬆ Yüksəlt';

    let bodyHtml = `<strong>${version}</strong> versiyasına ${action} istəyirsiniz.`;
    if (versionObj && versionObj.changes && versionObj.changes.length > 0) {
        bodyHtml += `<br><br><strong>Bu versiyada:</strong><ul style="margin: 6px 0 0; padding-left: 18px;">${versionObj.changes.map(c => `<li>${c}</li>`).join('')}</ul>`;
    }

    showConfirmCard({
        icon: isRollback ? '↩' : '⬆️',
        title: isRollback ? 'Köhnə Versiyaya Qayıt' : 'Versiyaya Yüksəlt',
        subtitle: version,
        body: bodyHtml,
        warning: 'Panel yenidən başlayanda bağlantı qısa müddətə kəsilə bilər.',
        confirmText: actionLabel,
        confirmStyle: isRollback ? '' : 'background: linear-gradient(135deg,#ff416c,#ff4b2b);',
        onConfirm: () => {
            closeModal('system-update-modal');
            showVersionSwitchProgress(version);
        }
    });
}

// Older host helpers expose only the current step. New ones also replay steps
// completed while the web container was offline.
const updateMilestones = {
    queued: 1, resolving: 3, inspecting: 8, pulling: 15, verifying_image: 43,
    compatibility: 48, backing_up: 53, checking_backup: 59, replacing: 65,
    snapshot: 70, creating: 75, starting: 81, validating: 87, checking_db: 94, gateway_sync: 96, gateway_check: 98
};
const updateResumeKey = 'md-panel-update-v1';
let panelUpdate = null;

function updateLogText(value) {
    return String(value || '').replace(/(bearer|basic)\s+[^\s"']+/ig, '$1 ***')
        .replace(/(gh[pousr]_|github_pat_)[\w]+/gi, '***')
        .replace(/(https?:\/\/)[^/\s]+@/ig, '$1***@')
        .replace(/((?:password|token|secret)\s*[=:]\s*)[^\s]+/ig, '$1***')
        .replace(/[\x00-\x1f]+/g, ' ').slice(0, 700);
}

function updateIdentity(status) {
    return status.operation_id || status.started_at || '';
}

async function updateRequest(path, options = {}, timeout = 5500) {
    const ctrl = new AbortController();
    const timer = setTimeout(() => ctrl.abort(), timeout);
    try {
        const response = await fetch(path, {...options, signal: ctrl.signal, cache: 'no-store'});
        const raw = await response.text();
        let data;
        try { data = JSON.parse(raw); } catch { data = {}; }
        if (!response.ok) {
            const message = data?.error || data?.message || (/^\s*</.test(raw) ? '' : raw);
            throw Object.assign(new Error(updateLogText(message || ('HTTP ' + response.status))), {status:response.status});
        }
        return data || {};
    } finally { clearTimeout(timer); }
}

function showVersionSwitchProgress(target, resume = null) {
    if (panelUpdate && !panelUpdate.finished) {
        panelUpdate.open();
        return;
    }
    if (panelUpdate) panelUpdate.remove();
    if (!document.querySelector('link[data-update-terminal]')) {
        const css = document.createElement('link');
        css.rel = 'stylesheet';
        css.href = '/update-terminal.css?v=1';
        css.dataset.updateTerminal = '';
        document.head.append(css);
    }
    const op = resume || {target, start:Date.now(), previous:'', id:''};
    const version = value => String(value || '').replace(/^v/, '');
    const getStatus = (timeout) => updateRequest('/api/system/update/status?t=' + Date.now(), {}, timeout);
    const dialog = document.createElement('dialog');
    dialog.id = 'update-overlay';
    dialog.setAttribute('aria-labelledby','md-update-title');
    dialog.innerHTML = `
      <header><div class="mu-brand"><svg width="19" height="19" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="m3 6 6 6-6 6m10 0h8"/></svg>
        <h2 id="md-update-title">Yeniləmə terminalı</h2></div>
        <button type="button" class="mu-close" title="Bağla" aria-label="Bağla">×</button></header>
      <section><div class="mu-target"><span></span><time>00:00</time></div>
        <div class="mu-state" role="status"><canvas class="md-meter" aria-hidden="true"></canvas><strong></strong><b>0%</b></div>
        <progress max="100" value="0" title="Faiz tamamlanan mərhələlərə əsaslanır" aria-label="Yeniləmə mərhələləri"></progress>
        <div class="mu-note">İrəliləyiş tamamlanan mərhələlərə əsaslanır.</div>
      </section>
      <div class="mu-log" role="log" tabindex="0" aria-label="Əməliyyat jurnalı"></div>
      <footer><button type="button" class="mu-copy">Jurnalı kopyala</button>
        <button type="button" class="mu-action">Gizlət</button></footer>`;
    document.body.append(dialog);
    const $ = sel => dialog.querySelector(sel);
    const log = $('.mu-log');
    const bar = $('progress');
    const meter = $('.md-meter');
    import('/js/crystal-progress.js').then(m => m.mount(meter)).catch(() => {
        // The CSS flight loop and numeric progress remain available without WebGL.
    });
    const action = $('.mu-action');
    const badge = document.createElement('button');
    badge.type = 'button';
    badge.className = 'mu-reopen';
    badge.hidden = true;
    document.body.append(badge);
    const state = panelUpdate = {
        open() {
            badge.hidden = true;
            if (!dialog.open) dialog.showModal();
            log.scrollTop = log.scrollHeight;
        },
        remove() {
            dialog.remove();
            badge.remove();
            if (panelUpdate === state) panelUpdate = null;
        },
        finished:false
    };
    let clock, retry, offline = false, cursor = 0, lastStep = '';
    let deadline = Date.now() + 15 * 60 * 1000;
    const tick = () => {
        const s = Math.max(0,Math.floor((Date.now()-op.start)/1000));
        $('time').textContent = [Math.floor(s/60),s%60].map(x=>String(x).padStart(2,'0')).join(':');
    };
    const remember = () => {
        try { sessionStorage.setItem(updateResumeKey,JSON.stringify(op)); } catch {}
    };
    function line(message, tone = '', at) {
        const follow = log.scrollHeight - log.scrollTop - log.clientHeight < 32;
        const row = document.createElement('div');
        const stamp = document.createElement('time');
        const body = document.createElement('span');
        const ms = Date.parse(at);
        const timestamp = Number.isFinite(ms) ? ms : Date.now();
        row.dataset.time = String(timestamp);
        stamp.textContent = new Date(timestamp).toLocaleTimeString('az-AZ',{hour12:false});
        body.textContent = updateLogText(message);
        row.className = tone;
        row.append(stamp,body);
        // Replay entries from the outage in chronological order.
        const next = Array.from(log.children).find(item => Number(item.dataset.time) > timestamp);
        log.insertBefore(row, next || null);
        if (log.childElementCount > 150) log.firstChild.remove();
        if (follow || tone === 'error' || tone === 'ok') log.scrollTop = log.scrollHeight;
    }
    function progress(title, percent = 0, mode = 'running') {
        const next = Math.max(bar.value, Math.min(mode === 'success' ? 100 : 99, Number(percent) || 0));
        dialog.dataset.mode = mode;
        $('strong').textContent = title;
        bar.value = next;
        meter.dataset.state = mode;
        meter.dataset.percent = next;
        $('b').textContent = next + '%';
        badge.textContent = title + ' · ' + next + '%';
    }
    function finish(title, message, ok = false) {
        state.finished = true;
        clearTimeout(retry);
        clearInterval(clock);
        try { sessionStorage.removeItem(updateResumeKey); } catch {}
        progress(title, ok ? 100 : 0, ok ? 'success' : 'error');
        line(message, ok ? 'ok' : 'error');
        action.textContent = ok ? 'Paneli yenilə' : 'Bağla';
        action.onclick = () => ok ? location.reload() : dismiss();
        $('.mu-note').textContent = ok ? 'Versiya və serverin yekun cavabı təsdiqləndi.' : 'Ətraflı məlumat üçün jurnala baxın.';
        if (typeof addActivityLog === 'function') addActivityLog(target + ' · ' + title, ok ? 'success' : 'error');
    }
    function dismiss() {
        dialog.close();
        if (state.finished) state.remove();
        else badge.hidden = false;
    }
    $('.mu-close').onclick = dismiss;
    dialog.oncancel = event => {event.preventDefault(); dismiss();};
    badge.onclick = state.open;
    action.onclick = dismiss;
    $('.mu-copy').onclick = async function() {
        const text = Array.from(log.children, row => row.firstChild.textContent + '  ' + row.lastChild.textContent).join('\n');
        try {
            if (navigator.clipboard) await navigator.clipboard.writeText(text);
            else {
                const field = document.createElement('textarea');
                field.value = text;
                dialog.append(field);
                field.select();
                try { if (!document.execCommand('copy')) throw Error(); } finally { field.remove(); }
            }
            this.textContent = 'Kopyalandı';
        } catch { this.textContent = 'Kopyalama alınmadı'; }
        setTimeout(()=>this.textContent='Jurnalı kopyala',2200);
    };
    function lost() {
        if (!offline) line('Panelə bağlantı kəsildi. Yenidən qoşulma gözlənilir.', 'warn');
        offline = true;
        progress('Yenidən qoşulur', 0, 'waiting');
        $('.mu-note').textContent = 'Son təsdiqlənmiş mərhələ göstərilir. Panelin cavabı gözlənilir.';
    }
    function ingest(st) {
        const entries = Array.isArray(st.events) ? st.events : [];
        if (st.state === 'running' && st.message) {
            $('.mu-note').textContent = updateLogText(st.message);
        }
        for (const entry of entries.slice(cursor)) {
            const tone = entry.step === 'rolling_back' ? 'warn' : '';
            if (entry.state === 'running') line(entry.message, tone, entry.at);
        }
        cursor = entries.length;
        if (!cursor && st.state === 'running' && lastStep !== st.step) line(st.message, '', st.updated_at);
        lastStep = st.step;
        progress(st.step === 'rolling_back' ? 'Geri qaytarılır' : 'Panel yenilənir',
            st.progress ?? updateMilestones[st.step]);
    }
    async function poll() {
        try {
            const st = await getStatus();
            if (offline) {
                offline = false;
                line('Panelə bağlantı bərpa olundu.', 'ok');
                progress('Vəziyyət yoxlanılır');
            }
            const id = updateIdentity(st);
            const matching = version(st.target_version) === version(target);
            if (op.id && id && (op.id !== id || !matching)) {
                return finish('Əməliyyat dəyişdi', 'Server artıq başqa yeniləməni göstərir. Əvvəlki nəticə təsdiqlənmədi.');
            }
            if (matching && (!id || id !== op.previous) && ['running','failed','rolled_back','succeeded'].includes(st.state)) {
                if (!op.id && id) { op.id = id; remember(); }
                ingest(st);
                if (st.state === 'failed' || st.state === 'rolled_back') {
                    return finish(st.state === 'rolled_back' ? 'Əvvəlki versiya bərpa edildi' : 'Yeniləmə alınmadı', st.message || 'Server əməliyyatı dayandırdı.');
                }
                if (st.state === 'succeeded') {
                    const active = await updateRequest('/api/version?t=' + Date.now());
                    if (version(active.version) === version(target)) return finish('Yeniləmə tamamlandı', target + ' aktivdir.', true);
                    progress('Versiya təsdiqlənir',99);
                }
            } else if (st.state === 'missing_helper') {
                return finish('Yeniləyici əlçatan deyil',st.recovery_hint || st.message);
            }
        } catch (error) {
            if ([401,403].includes(error.status)) return finish('Giriş tələb olunur','Sessiyanı yoxlayın. Yeniləmənin nəticəsi hələ təsdiqlənməyib.');
            lost();
        }
        if (Date.now() >= deadline) {
            progress('Cavab təsdiqlənmədi',0,'waiting');
            line('Gözləmə vaxtı bitdi. Əməliyyat serverdə davam edə bilər.', 'warn');
            action.textContent = 'Yenidən yoxla';
            action.onclick = () => {
                deadline = Date.now()+120000;
                action.textContent = 'Gizlət';
                action.onclick = dismiss;
                poll();
            };
            return;
        }
        retry = setTimeout(poll, offline ? 2000 : document.hidden ? 4000 : 1000);
    }
    $('.mu-target span').textContent = 'MasterDeploy  ·  ' + target;
    progress('Vəziyyət yoxlanılır');
    state.open();
    tick();
    clock = setInterval(tick,1000);
    if (resume) {
        line('Jurnal bərpa olunur. Yeniləmə sorğusu təkrarlanmayacaq.');
        return poll();
    }
    line(target + ' üçün yeniləmə hazırlanır.');
    (async () => {
        try {
            const old = await getStatus(2200);
            op.previous = updateIdentity(old);
            const recent = Date.now() - Date.parse(old.updated_at || old.started_at) < 15 * 60 * 1000;
            if (old.state === 'running' && recent && version(old.target_version) === version(target)) {
                op.id = op.previous;
                op.previous = '';
                remember();
                line('Davam edən yeniləməyə qoşuldu.');
                return poll();
            }
        } catch { /* POST provides the authoritative error if the helper is missing. */ }
        remember();
        progress('Sorğu göndərilir');
        line('Sorğu göndərilir…');
        try {
            await updateRequest('/api/system/update',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({version:target})},15000);
            progress('Sorğu qəbul edildi',1);
            line('Server sorğunu qəbul etdi.','ok');
        } catch (error) {
            if (error.status) return finish(classifyUpdateErrorTitle(error.status,error.message),'HTTP ' + error.status + ' · ' + error.message);
            lost();
        }
        poll();
    })();
}

function resumePanelUpdate() {
    if (panelUpdate) return;
    try {
        const op = JSON.parse(sessionStorage.getItem(updateResumeKey));
        if (op && /^v?\d+\.\d+\.\d+$/.test(op.target) && Date.now()-op.start<1800000) showVersionSwitchProgress(op.target,op);
    } catch {}
}

// Köhnə funksiyalar — uyğunluq üçün saxlanılır
async function quickUpdate(version) {
    await confirmVersionSwitch(version, false);
}
async function confirmSystemUpdate() {
    const select = document.getElementById('system-version-select');
    if (select) await confirmVersionSwitch(select.value, false);
}
function updateSelectedVersionChanges() { }

// ─── Custom Kart Modal (confirm / alert yerinə) ───────────────────────────────────
function showConfirmCard(opts) {
    if (typeof showConfirmModal === 'function') {
        return showConfirmModal(opts);
    }
}

function showInfoCard(title, subtitle, body) {
    if (typeof showAlertModal === 'function') {
        return showAlertModal({ title, subtitle, message: body });
    }
}

// ─── Fəaliyyət Jurnalı & Canlı Debug Monitoru ──────────────────────────────
const LOG_ICONS = {
    deploy: { icon: '<i data-lucide="zap" style="width:16px;height:16px;color:#00d2ff;"></i>', color: '#00d2ff', tagClass: 'term-tag-deploy', label: 'Deploy' },
    update: { icon: '<i data-lucide="refresh-cw" style="width:16px;height:16px;color:#7c3aed;"></i>', color: '#7c3aed', tagClass: 'term-tag-info', label: 'Yenilənmə' },
    server: { icon: '<i data-lucide="server" style="width:16px;height:16px;color:#00e676;"></i>', color: '#00e676', tagClass: 'term-tag-info', label: 'Server' },
    app: { icon: '<i data-lucide="box" style="width:16px;height:16px;color:#ff9800;"></i>', color: '#ff9800', tagClass: 'term-tag-info', label: 'Layihə' },
    error: { icon: '<i data-lucide="alert-circle" style="width:16px;height:16px;color:#ff1744;"></i>', color: '#ff1744', tagClass: 'term-tag-error', label: 'Xəta' },
    warning: { icon: '<i data-lucide="alert-triangle" style="width:16px;height:16px;color:#ffb86c;"></i>', color: '#ffb86c', tagClass: 'term-tag-warning', label: 'Xəbərdarlıq' },
    success: { icon: '<i data-lucide="check-circle-2" style="width:16px;height:16px;color:#00e676;"></i>', color: '#00e676', tagClass: 'term-tag-success', label: 'Uğurlu' },
    info: { icon: '<i data-lucide="info" style="width:16px;height:16px;color:#38bdf8;"></i>', color: '#9aa0a6', tagClass: 'term-tag-info', label: 'Məlumat' },
    delete: { icon: '<i data-lucide="trash-2" style="width:16px;height:16px;color:#ff1744;"></i>', color: '#ff1744', tagClass: 'term-tag-error', label: 'Silinmə' },
    setup: { icon: '<i data-lucide="settings" style="width:16px;height:16px;color:#00e676;"></i>', color: '#00e676', tagClass: 'term-tag-success', label: 'Qurulum' },
};

let activityLogsState = {
    allLogs: [],
    filteredLogs: [],
    levelFilter: 'all',
    moduleFilter: 'all',
    projectFilter: 'all',
    searchQuery: '',
    isStreaming: true,
    viewMode: 'cards', // 'cards' | 'terminal'
    autoScroll: true,
    pollInterval: null,
    lastHash: '',
    isFetching: false
};
