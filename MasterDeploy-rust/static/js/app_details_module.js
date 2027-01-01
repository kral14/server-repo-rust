// Server Stats fetching logic
let serverStatsCache = {};

let statsTimer = null;
let statsFlight = null;
let statsFailures = 0;

function stopStatsCycle() {
    clearTimeout(statsTimer);
    statsTimer=null;
    statsFlight?.controller.abort();
    statsFlight=null;
}
function scheduleStatsCycle(delay=10000) {
    clearTimeout(statsTimer);
    if (!mdViewVisible('tab-applications')) return;
    statsTimer=setTimeout(fetchServerStats,delay);
}
function fetchServerStats(){
    if (!mdViewVisible('tab-applications')) return;
    if (statsFlight) return statsFlight.promise;
    clearTimeout(statsTimer);
    const controller=new AbortController();
    const flight={controller};
    statsFlight=flight;
    flight.promise=collectServerStats(controller).finally(()=>{
        if(statsFlight!==flight)return;
        statsFlight=null;
        scheduleStatsCycle(Math.min(60000,10000 * 2**statsFailures));
    });
    return flight.promise;
}
async function collectServerStats(controller){
    const {signal}=controller;
    const timeout=setTimeout(()=>controller.abort(),20000);
    let failed=false;
    try {
        const res=await fetch('/api/servers');
        if(!res.ok)throw Error('HTTP '+res.status);
        const servers=await res.json();
        if(!Array.isArray(servers))throw Error('Invalid server list');
        const queue=servers.values();
        async function worker(){
            for(const server of queue){
                if(signal.aborted || !mdViewVisible('tab-applications'))return;
                try {
                    const response=await fetch('/api/servers/'+encodeURIComponent(server.id)+'/stats',{signal});
                    if(!response.ok)throw Error('HTTP '+response.status);
                    const stats=await response.json();
                    if(signal.aborted || !mdViewVisible('tab-applications'))return;
                    serverStatsCache[server.id]=stats;
                    updateStatsUI([server]);
                }catch{failed=true}
            }
        }
        await Promise.all(Array.from({length:Math.min(3,servers.length)},worker));
    }catch{failed=true}
    finally{
        clearTimeout(timeout);
        if(statsFlight?.controller===controller)
            statsFailures=failed?Math.min(3,statsFailures+1):0;
    }
}

function updateStatsUI(servers) {
    if (!Array.isArray(servers)) return;

    const setTextIfChanged = (el, nextText) => {
        if (el && el.textContent !== nextText) {
            el.textContent = nextText;
        }
    };

    servers.forEach(server => {
        const stats = serverStatsCache[server.id];
        if (!stats) return;

        // Auto-update server status badge to connected if metrics respond
        const statusEl = document.getElementById(`status-${server.id}`);
        if (statusEl && (stats.total_ram_mb > 0 || stats.cores > 0)) {
            setTextIfChanged(statusEl, 'Qoşulub ✅');
            statusEl.style.color = '#00e676';
            statusEl.style.background = 'rgba(0, 230, 118, 0.1)';
        }

        // Update CPU badge
        const cpuEl = document.getElementById(`srv-stats-cpu-${server.id}`);
        if (cpuEl) {
            let cpuStrong = cpuEl.querySelector('strong');
            if (!cpuStrong) {
                cpuEl.textContent = 'CPU: ';
                cpuStrong = document.createElement('strong');
                cpuEl.appendChild(cpuStrong);
            }
            setTextIfChanged(cpuStrong, `${stats.cores} Nüvə`);
        }

        // Update RAM badge
        const ramEl = document.getElementById(`srv-stats-ram-${server.id}`);
        if (ramEl) {
            let ramStrong = ramEl.querySelector('strong');
            if (!ramStrong) {
                ramEl.textContent = 'RAM: ';
                ramStrong = document.createElement('strong');
                ramEl.appendChild(ramStrong);
            }
            setTextIfChanged(ramStrong, `${stats.used_ram_mb} / ${stats.total_ram_mb} MB`);

            const ramPercent = stats.used_ram_mb / stats.total_ram_mb;
            if (ramPercent > 0.85) {
                ramEl.style.color = '#ff1744'; // Red
            } else if (ramPercent > 0.6) {
                ramEl.style.color = '#ffb300'; // Orange
            } else {
                ramEl.style.color = '#00e676'; // Green
            }
        }

        // Update individual application badges scoped to this server group
        const srvGroup = document.querySelector(`.server-group[data-server-id="${server.id}"]`);
        if (srvGroup) {
            const containers = stats.containers && typeof stats.containers === 'object' ? stats.containers : null;
            const badges = srvGroup.querySelectorAll('.app-load-badge');
            badges.forEach(badge => {
                const appName = badge.getAttribute('data-app-name');
                const cstats = containers && appName && Object.prototype.hasOwnProperty.call(containers, appName)
                    ? containers[appName]
                    : null;
                const cpuStr = (cstats && cstats.cpu) ? String(cstats.cpu) : '0%';
                const memStr = (cstats && cstats.memory) ? String(cstats.memory) : '0 MB';

                let cpuNum = badge.querySelector('.cpu-chip .metric-num');
                let ramNum = badge.querySelector('.ram-chip .metric-num');

                if (!cpuNum || !ramNum) {
                    const cpuChip = document.createElement('span');
                    cpuChip.className = 'metric-chip cpu-chip';
                    const cpuTag = document.createElement('span');
                    cpuTag.className = 'metric-tag';
                    cpuTag.textContent = 'CPU';
                    cpuNum = document.createElement('strong');
                    cpuNum.className = 'metric-num';
                    cpuChip.append(cpuTag, cpuNum);

                    const ramChip = document.createElement('span');
                    ramChip.className = 'metric-chip ram-chip';
                    const ramTag = document.createElement('span');
                    ramTag.className = 'metric-tag';
                    ramTag.textContent = 'RAM';
                    ramNum = document.createElement('strong');
                    ramNum.className = 'metric-num';
                    ramChip.append(ramTag, ramNum);

                    badge.replaceChildren(cpuChip, ramChip);
                }

                setTextIfChanged(cpuNum, cpuStr);
                setTextIfChanged(ramNum, memStr);
            });
        }
    });
}

function goToServerSettings(serverId) {
    if (event) event.stopPropagation();
    switchTab('servers');
    editServer(serverId);
}


// Accordion toggle logic
function toggleAccordion(contentId, headerElement) {
    const content = document.getElementById(contentId);
    const icon = headerElement.querySelector('.accordion-icon');

    if (!content) return;

    // Check if the clicked one is currently closed
    const isClosed = content.style.display === 'none';

    // Keep the accessibility state aligned with the visible panels.
    document.querySelectorAll('.accordion-header[aria-expanded]').forEach(el => {
        el.setAttribute('aria-expanded', 'false');
    });
    headerElement.setAttribute('aria-expanded', String(isClosed));

    // Close all accordions first
    document.querySelectorAll('.accordion-content').forEach(el => {
        el.style.display = 'none';
    });
    document.querySelectorAll('.accordion-icon').forEach(el => {
        if (el.classList.contains('toggle-text-btn')) {
            el.setAttribute('data-i18n', 'core.1');
            el.innerText = window.mdI18n ? window.mdI18n.t('core.1') : 'Göstər';
            el.style.background = 'rgba(255,255,255,0.1)';
        } else {
            el.style.transform = 'rotate(0deg)';
        }
    });

    // If it was closed, open it. Otherwise, it stays closed (toggle behavior)
    if (isClosed) {
        content.style.display = 'flex';
        if (icon.classList.contains('toggle-text-btn')) {
            icon.setAttribute('data-i18n', 'core.2');
            icon.innerText = window.mdI18n ? window.mdI18n.t('core.2') : 'Gizlət';
            icon.style.background = 'var(--accent-color)';
        } else {
            icon.style.transform = 'rotate(180deg)';
        }
        if (contentId === 'wiz-source-content' && typeof loadWizGithubRepos === 'function') {
            loadWizGithubRepos();
        }
    }
}

// Switch Log Panels (Build vs Live)
function switchLogPanel(panelId) {
    const buildBtn = document.getElementById('btn-show-build');
    const liveBtn = document.getElementById('btn-show-live');
    const buildCont = document.getElementById('build-content');
    const liveCont = document.getElementById('live-content');

    if (!buildBtn || !liveBtn || !buildCont || !liveCont) return;

    if (panelId === 'build') {
        buildBtn.classList.add('active');
        liveBtn.classList.remove('active');
        buildCont.style.display = 'flex';
        liveCont.style.display = 'none';
        stopRuntimeLogPolling();
    } else {
        liveBtn.classList.add('active');
        buildBtn.classList.remove('active');
        buildCont.style.display = 'none';
        liveCont.style.display = 'flex';
        if (currentAppId) {
            stopRuntimeLogPolling();
            fetchRuntimeLogs(currentAppId);
        }
    }


}

// Auto-fill and advisor for Server Stats
async function updateServerStatsAdvisor(selectId, advisorDivId, memInputId, cpuInputId) {
    const serverId = document.getElementById(selectId).value;
    const advisorDiv = document.getElementById(advisorDivId);

    if (!serverId) {
        advisorDiv.style.display = 'none';
        return;
    }

    advisorDiv.style.display = 'block';
    advisorDiv.innerHTML = `
        <div style="display: flex; align-items: center; gap: 8px; font-size: 0.8rem; color: #94a3b8;">
            <svg class="spin-icon" style="width: 14px; height: 14px; stroke: #00d2ff; fill: none; stroke-width: 2;" viewBox="0 0 24 24"><path d="M21 12a9 9 0 1 1-6.219-8.56"/></svg>
            <span>Serverin boş resursları yoxlanılır...</span>
        </div>
    `;

    try {
        const controller = new AbortController();
        const timeoutId = setTimeout(() => controller.abort(), 10000);
        const res = await fetch(`/api/servers/${serverId}/stats`, { signal: controller.signal });
        clearTimeout(timeoutId);
        if (!res.ok) throw new Error("Stats fetch failed");
        const stats = await res.json();

        const freeRam = stats.total_ram_mb - stats.used_ram_mb;
        const freeCores = stats.cores;

        let recommendedRam = '256m';
        if (freeRam > 1000) recommendedRam = '512m';
        if (freeRam > 2000) recommendedRam = '1g';

        let recommendedCpu = '0.5';
        if (freeCores >= 2) recommendedCpu = '1';

        advisorDiv.innerHTML = `
            <div style="display: flex; justify-content: space-between; align-items: center; gap: 1rem; flex-wrap: wrap;">
                <div style="display: flex; flex-direction: column; gap: 4px;">
                    <div style="display: flex; align-items: center; gap: 6px;">
                        <svg style="width: 13px; height: 13px; stroke: #00d2ff; fill: none; stroke-width: 2;" viewBox="0 0 24 24"><rect width="18" height="18" x="3" y="3" rx="2"/><path d="M3 9h18"/><path d="M9 21V9"/></svg>
                        <span style="color: #f1f5f9; font-weight: 500; font-size: 0.82rem;">Serverin Cari Vəziyyəti:</span>
                    </div>
                    <div style="font-size: 0.78rem; color: #94a3b8; display: flex; gap: 12px; flex-wrap: wrap;">
                        <span>Boş RAM: <strong style="color: #00e676; font-weight: 500;">${freeRam} MB</strong> (Cəmi: ${stats.total_ram_mb} MB)</span>
                        <span>Nüvə: <strong style="color: #f1f5f9; font-weight: 500;">${stats.cores} Core</strong></span>
                    </div>
                    <div style="font-size: 0.74rem; color: #64748b; margin-top: 1px;">
                        Tövsiyə olunan limit: <strong style="color: #cbd5e1; font-weight: 500;">${recommendedRam}</strong> RAM, <strong style="color: #cbd5e1; font-weight: 500;">${recommendedCpu}</strong> CPU
                    </div>
                </div>
                <button type="button" class="btn btn-secondary btn-sm" style="padding: 0.35rem 0.85rem; font-size: 0.75rem; font-weight: 500; border: 1px solid rgba(0,210,255,0.3); color: #00d2ff; background: rgba(0,210,255,0.06); border-radius: 6px; transition: all 0.2s;" onmouseover="this.style.background='rgba(0,210,255,0.15)'" onmouseout="this.style.background='rgba(0,210,255,0.06)'" onclick="
                    document.getElementById('${memInputId}').value = '${recommendedRam}';
                    document.getElementById('${cpuInputId}').value = '${recommendedCpu}';
                ">Tövsiyəni Tətbiq Et</button>
            </div>
        `;
    } catch (e) {
        if (e.name !== 'AbortError') {
            console.error(e);
        }
        advisorDiv.innerHTML = `
            <div style="display: flex; align-items: center; gap: 6px; font-size: 0.78rem; color: #fbbf24;">
                <svg style="width: 14px; height: 14px; stroke: currentColor; fill: none; stroke-width: 2;" viewBox="0 0 24 24"><path d="m21.73 18-8-14a2 2 0 0 0-3.48 0l-8 14A2 2 0 0 0 4 21h16a2 2 0 0 0 1.73-3Z"/><line x1="12" x2="12" y1="9" y2="13"/><line x1="12" x2="12.01" y1="17"/></svg>
                <span>Server məlumatları alına bilmədi. Serverin aktiv olduğuna əmin olun.</span>
            </div>
        `;
    }
}
let runtimeLogTimeout = null;
let runtimeLogSeq = 0;

function stopRuntimeLogPolling() {
    runtimeLogSeq++;
    if (runtimeLogTimeout) {
        clearTimeout(runtimeLogTimeout);
        runtimeLogTimeout = null;
    }
}

async function fetchRuntimeLogs(appId) {
    if (!mdViewVisible('live-content')) return;
    const seq = ++runtimeLogSeq;
    try {
        const res = await fetch(`/api/runtime-logs/${appId}`);
        if (res.ok) {
            const logs = await res.json();
            if (seq !== runtimeLogSeq || appId !== currentAppId) return;
            const liveTerminal = document.getElementById('live-terminal-body');
            const isNearBottom = liveTerminal.innerHTML === '' || liveTerminal.scrollHeight - liveTerminal.scrollTop <= liveTerminal.clientHeight + 50;
            const markup=formatLogsToHtml(logs);
            if(liveTerminal._lastRuntime!==markup || !liveTerminal.hasChildNodes()){
                liveTerminal.innerHTML=markup;
                liveTerminal._lastRuntime=markup;
            }
            if (isNearBottom) {
                liveTerminal.scrollTop = liveTerminal.scrollHeight;
            }
        }
    } catch (e) {
        console.error("Error fetching runtime logs:", e);
    }

    if (seq !== runtimeLogSeq) return;
    // Schedule next run only if polling is still active and it matches the current app
    const content = document.getElementById('live-content');
    if (content && (content.style.display === 'flex' || content.style.display === 'block') && appId === currentAppId) {
        stopRuntimeLogPolling(); // clear any previous scheduled timeout
        runtimeLogTimeout = setTimeout(() => fetchRuntimeLogs(appId), 3000);
    }
}

// Modify toggleAccordion to start/stop polling
const originalToggleAccordion = toggleAccordion;
toggleAccordion = function (contentId, headerElement) {
    originalToggleAccordion(contentId, headerElement);

    // If the live content was just opened, start polling runtime logs
    if (contentId === 'live-content') {
        const content = document.getElementById(contentId);
        if (content.style.display === 'flex' || content.style.display === 'block') {
            if (currentAppId) {
                stopRuntimeLogPolling();
                fetchRuntimeLogs(currentAppId);
            }
        } else {
            stopRuntimeLogPolling();
        }
    }
};

function downloadLogs(targetId = 'terminal-body', filename = 'logs.txt') {
    const el = document.getElementById(targetId);
    if (!el) return;
    const text = el.innerText || el.textContent || '';
    if (!text.trim()) {
        alert('Endirmək üçün heç bir loq tapılmadı!');
        return;
    }
    const blob = new Blob([text], { type: 'text/plain;charset=utf-8' });
    const url = URL.createObjectURL(blob);
    const a = document.createElement('a');
    a.href = url;
    a.download = filename;
    document.body.appendChild(a);
    a.click();
    document.body.removeChild(a);
    URL.revokeObjectURL(url);
}

let currentAppId = null;



let currentAppDetailsId = null;
let currentAppDetailsName = null;
let currentAppDetailsRequestSeq = 0;
let appDetailsAbortController = null;
let runtimeStatusPollTimer = null;

const APP_STATUS_I18N = {
    az: {
        checking: 'Yoxlanılır...',
        fresh: 'Təzə',
        stale: 'Köhnəlmiş',
        unreachable: 'Əlaqə xətası',
        busy: 'Məşğuldur (təxirə salındı)',
        unknown: 'Yoxlanılmayıb',
        last_checked: 'Son yoxlama',
        never: 'hələ yoxlanılmayıb',
        refresh: 'Statusu Yenilə',
        refreshing: 'Yoxlanılır...',
        unreachable_title: '⚠️ Serverlə əlaqə xətası — son məlum status göstərilir (tətbiq dayandırılmış sayılmır)',
        backoff_until: 'Növbəti avtomatik cəhd'
    },
    en: {
        checking: 'Checking...',
        fresh: 'Fresh',
        stale: 'Stale',
        unreachable: 'Unreachable',
        busy: 'Busy (deferred)',
        unknown: 'Unknown',
        last_checked: 'Last check',
        never: 'not checked yet',
        refresh: 'Refresh Status',
        refreshing: 'Checking...',
        unreachable_title: '⚠️ Server unreachable — showing last known status (app is not marked stopped)',
        backoff_until: 'Next automatic retry'
    },
    tr: {
        checking: 'Kontrol ediliyor...',
        fresh: 'Güncel',
        stale: 'Eskimiş',
        unreachable: 'Bağlantı hatası',
        busy: 'Meşgul (ertelendi)',
        unknown: 'Kontrol edilmedi',
        last_checked: 'Son kontrol',
        never: 'henüz kontrol edilmedi',
        refresh: 'Durumu Yenile',
        refreshing: 'Kontrol ediliyor...',
        unreachable_title: '⚠️ Sunucu erişilemiyor — son bilinen durum gösteriliyor',
        backoff_until: 'Sonraki otomatik deneme'
    },
    ru: {
        checking: 'Проверка...',
        fresh: 'Актуально',
        stale: 'Устарело',
        unreachable: 'Нет связи',
        busy: 'Занято (отложено)',
        unknown: 'Не проверялось',
        last_checked: 'Последняя проверка',
        never: 'ещё не проверялось',
        refresh: 'Обновить статус',
        refreshing: 'Проверка...',
        unreachable_title: '⚠️ Сервер недоступен — показан последний известный статус',
        backoff_until: 'Следующая авто-попытка'
    }
};

function getAppStatusDict() {
    const lang = (localStorage.getItem('md_lang') || 'az').toLowerCase();
    return APP_STATUS_I18N[lang] || APP_STATUS_I18N.az;
}

function formatRuntimeTimestamp(ts) {
    if (!ts) return null;
    const norm = ts.includes('T') ? ts : ts.trim().replace(' ', 'T') + 'Z';
    const d = new Date(norm);
    if (isNaN(d.getTime())) return ts;
    return d.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' });
}

function stopRuntimeStatusPolling() {
    if (runtimeStatusPollTimer) {
        clearTimeout(runtimeStatusPollTimer);
        runtimeStatusPollTimer = null;
    }
}

function renderRuntimeStatusState(app) {
    const dict = getAppStatusDict();
    const statusColors = {
        'running': '#00e676', 'success': '#00e676', 'restarting': '#f59e0b',
        'failed': '#ff1744', 'deploying': '#38bdf8',
        'building': '#00d2ff', 'queued': '#f59e0b',
        'cancelled': '#ff9800', 'idle': '#9aa0a6',
        'stopped': '#757575'
    };
    const sc = statusColors[app.status] || '#9aa0a6';
    const statBadge = document.getElementById('detail-app-status');
    if (statBadge) {
        statBadge.innerText = (app.status || '').toUpperCase();
        statBadge.style.color = sc;
        statBadge.style.background = sc + '20';
        statBadge.style.border = `1px solid ${sc}50`;
    }

    const freshness = app.runtime_freshness || (app.status_checking ? 'checking' : 'unknown');
    const freshBadge = document.getElementById('detail-runtime-freshness-badge');
    if (freshBadge) {
        const freshMap = {
            checking: { color: '#38bdf8', label: dict.checking },
            fresh: { color: '#00e676', label: dict.fresh },
            stale: { color: '#fbbf24', label: dict.stale },
            unreachable: { color: '#f59e0b', label: dict.unreachable },
            busy: { color: '#fb923c', label: dict.busy },
            unknown: { color: '#94a3b8', label: dict.unknown }
        };
        const cfg = freshMap[freshness] || freshMap.unknown;
        freshBadge.style.display = 'inline-flex';
        freshBadge.setAttribute('data-freshness', freshness);
        freshBadge.innerText = cfg.label;
        freshBadge.style.color = cfg.color;
        freshBadge.style.background = cfg.color + '1a';
        freshBadge.style.border = `1px solid ${cfg.color}55`;
    }

    const lastEl = document.getElementById('detail-runtime-last-checked');
    if (lastEl) {
        const formatted = formatRuntimeTimestamp(app.runtime_checked_at);
        lastEl.innerText = `${dict.last_checked}: ${formatted || dict.never}`;
    }

    const errBanner = document.getElementById('detail-runtime-error-banner');
    const errTitle = document.getElementById('detail-runtime-error-title');
    const errMsg = document.getElementById('detail-runtime-error-msg');
    const isUnreachable = app.runtime_status === 'unreachable' || freshness === 'unreachable';
    if (errBanner) {
        if (isUnreachable) {
            errBanner.style.display = 'flex';
            if (errTitle) errTitle.innerText = dict.unreachable_title;
            if (errMsg) {
                const retryTxt = app.probe_backoff_until
                    ? ` (${dict.backoff_until}: ${formatRuntimeTimestamp(app.probe_backoff_until)})`
                    : '';
                errMsg.innerText = `${app.runtime_error || dict.unreachable}${retryTxt}`;
            }
        } else {
            errBanner.style.display = 'none';
            if (errMsg) errMsg.innerText = '';
        }
    }

    const refBtn = document.getElementById('btn-refresh-app-status');
    const refText = document.getElementById('btn-refresh-app-status-text');
    if (refBtn && refText) {
        const busy = Boolean(app.status_checking);
        refBtn.disabled = busy;
        refText.innerText = busy ? dict.refreshing : dict.refresh;
    }
}

function scheduleRuntimeStatusPoll(appId, reqSeq, attempt = 0) {
    stopRuntimeStatusPolling();
    if (attempt >= 15 || reqSeq !== currentAppDetailsRequestSeq || currentAppDetailsId !== appId) {
        return;
    }
    clearTimeout(runtimeStatusPollTimer);
    runtimeStatusPollTimer = setTimeout(async () => {
        if(!mdViewVisible('tab-app-details'))return;
        if (reqSeq !== currentAppDetailsRequestSeq || currentAppDetailsId !== appId) {
            return;
        }
        try {
            const res = await fetch(`/api/applications/${appId}`, { headers: { 'Cache-Control': 'no-cache' } });
            if (reqSeq !== currentAppDetailsRequestSeq || currentAppDetailsId !== appId) {
                return;
            }
            if (!res.ok) return;
            const latest = await res.json();
            if (reqSeq !== currentAppDetailsRequestSeq || currentAppDetailsId !== appId) {
                return;
            }
            renderRuntimeStatusState(latest);
            if (latest.status_checking) {
                scheduleRuntimeStatusPoll(appId, reqSeq, attempt + 1);
            }
        } catch (e) {
            if (e.name !== 'AbortError') console.warn('Runtime status poll error:', e);
        }
    }, 650);
}

async function refreshAppRuntimeStatus() {
    if (!currentAppDetailsId) return;
    const targetAppId = currentAppDetailsId;
    const reqSeq = currentAppDetailsRequestSeq;
    const dict = getAppStatusDict();
    const refBtn = document.getElementById('btn-refresh-app-status');
    const refText = document.getElementById('btn-refresh-app-status-text');
    if (refBtn) refBtn.disabled = true;
    if (refText) refText.innerText = dict.refreshing;

    try {
        const res = await fetch(`/api/applications/${targetAppId}/refresh-status`, {
            method: 'POST',
            headers: { 'X-MD-CSRF': '1', 'Cache-Control': 'no-cache' }
        });
        if (reqSeq !== currentAppDetailsRequestSeq || currentAppDetailsId !== targetAppId) {
            return;
        }
        if (res.ok) {
            const updated = await res.json();
            if (reqSeq !== currentAppDetailsRequestSeq || currentAppDetailsId !== targetAppId) {
                return;
            }
            renderRuntimeStatusState(updated);
            if (typeof loadApplications === 'function') loadApplications();
        }
    } catch (e) {
        console.error('refreshAppRuntimeStatus error', e);
    } finally {
        if (reqSeq === currentAppDetailsRequestSeq && currentAppDetailsId === targetAppId) {
            if (refBtn) refBtn.disabled = false;
            if (refText && refText.innerText === dict.refreshing) {
                refText.innerText = dict.refresh;
            }
        }
    }
}

function setDetailsLoading(message) {
    const panel = document.getElementById('tab-app-details');
    if (!panel) return;
    let notice = panel.querySelector('.md-project-status');
    if (!message) {
        notice?.remove();
        panel.inert = false;
        panel.removeAttribute('aria-busy');
        panel.style.visibility = '';
        return;
    }
    delete panel.dataset.renderedProject;
    panel.inert = true;
    panel.setAttribute('aria-busy','true');
    panel.style.visibility = 'hidden';
    if (!notice) {
        notice = document.createElement('div');
        notice.className = 'md-project-status';
        notice.style.cssText = 'visibility:visible;position:absolute;inset:0;display:grid;place-items:center;pointer-events:none;color:var(--text-secondary)';
        panel.prepend(notice);
    }
    notice.textContent = message;
}
async function openAppDetails(appId, autoSwitchToOverview = true) {
    const changed = document.getElementById('tab-app-details')?.dataset.renderedProject !== appId;
    if (changed && settingsDirty()) {
        if (settingsEditor.busy || !await showConfirmModal({
            message: settingsEditor.root.firstElementChild.words[6]+' — '+settingsEditor.root.firstElementChild.words[5]+'?',
            type: 'danger'
        })) return;
        settingsEditor=null;
    }
    if (changed) {
        if (typeof stopLogPolling === 'function') stopLogPolling();
        stopRuntimeLogPolling();
        if (typeof stopOverviewDeploymentsPolling === 'function') stopOverviewDeploymentsPolling();
        currentSettingsRequestSeq++;
        currentSettingsAppId = null;
        currentAppDetailsName = '';
        setDetailsLoading('Layihə yüklənir…');
        for (const id of ['terminal-body','live-terminal-body','log-deployment-selector','overview-deployments-list']) {
            document.getElementById(id)?.replaceChildren();
        }
    }
    console.time("[TIMER] openAppDetails TOTAL");
    console.log("[DEBUG] openAppDetails started for App:", appId);
    stopRuntimeStatusPolling();
    if (appDetailsAbortController) {
        try { appDetailsAbortController.abort(); } catch (_) {}
    }
    const controller = new AbortController();
    appDetailsAbortController = controller;
    const reqSeq = ++currentAppDetailsRequestSeq;

    if (sessionStorage.getItem('active_app_id') !== appId) {
        sessionStorage.removeItem('md.project.view');
        sessionStorage.setItem('active_app_subtab', 'overview');
    }
    sessionStorage.setItem('active_app_id', appId);
    currentAppDetailsId = appId;
    const gatewayPanel = document.getElementById('gateway-panel');
    if (gatewayPanel) gatewayPanel.open = false;
    try {
        // First, ensure app-details tab HTML is loaded and switched into view
        if (typeof switchTab === 'function') {
            await switchTab('app-details');
        } else if (typeof ensureTabLoaded === 'function') {
            await ensureTabLoaded('app-details');
        }
        if (reqSeq !== currentAppDetailsRequestSeq || currentAppDetailsId !== appId) {
            return;
        }

        if (!document.getElementById('tab-app-details') || sessionStorage.getItem('active_tab') !== 'app-details') return;
        if (changed) setDetailsLoading('Layihə yüklənir…');
        console.time("[FETCH] Application Details");
        const res = await fetch(`/api/applications/${appId}`, {
            signal: controller.signal,
            headers: { 'Cache-Control': 'no-cache' }
        });
        console.timeEnd("[FETCH] Application Details");
        if (reqSeq !== currentAppDetailsRequestSeq || currentAppDetailsId !== appId) {
            return;
        }

        if (sessionStorage.getItem('active_tab') !== 'app-details') return;
        if (res.status === 404) {
            sessionStorage.removeItem('active_app_id');
            sessionStorage.removeItem('active_app_subtab');
            sessionStorage.removeItem('md.project.view');
            currentAppDetailsId = null;
            if (typeof showToast === 'function') showToast('Layihə tapılmadı.', 'warning');
            await switchTab('applications');
            return;
        }
        if (!res.ok) throw Error('HTTP ' + res.status);
        const app = await res.json();
        if (reqSeq !== currentAppDetailsRequestSeq || currentAppDetailsId !== appId) {
            return;
        }
        if (app.id !== appId) throw Error('Project ID mismatch');
        currentAppDetailsName = app.name;

        const setSafeText = (id, val) => {
            const el = document.getElementById(id);
            if (el) el.innerText = val != null ? val : '-';
        };

        // Populate Header + Runtime Freshness
        setSafeText('detail-app-name', app.name);
        const appLabel = document.getElementById('detail-app-name');
        if (appLabel && typeof showProjectLinks === 'function') {
            let linkAction = document.getElementById('detail-link-action');
            if (!linkAction) {
                linkAction = document.createElement('button');
                linkAction.id = 'detail-link-action';
                linkAction.type = 'button';
                linkAction.className = 'btn btn-secondary';
                linkAction.textContent = 'Link yarat / aç';
                linkAction.style.cssText = 'font-size:.78rem;padding:4px 9px';
                appLabel.after(linkAction);
            }
            linkAction.onclick = () => showProjectLinks(appId);
        }
        renderRuntimeStatusState(app);

        // Overview + Settings dərhal əldə olunmuş `app` obyekti ilə doldurulur (2-ci fetch yoxdur!)
        setSafeText('detail-overview-repo', app.repo_url);
        setSafeText('detail-overview-branch', app.branch);
        setSafeText('detail-overview-port', app.port);

        const quickAppUrl = "…";
        setSafeText('detail-app-url', quickAppUrl);
        const linkEl = document.getElementById('detail-app-link');
        if (linkEl) linkEl.removeAttribute('href');
        setSafeText('detail-overview-server', app.server_id);

        // Populate Auto-Deploy Overview
        const adToggleEl = document.getElementById('overview-autodeploy-toggle');
        if (adToggleEl) {
            adToggleEl.checked = app.auto_deploy_enabled === 1;
        }
        const adStatusEl = document.getElementById('detail-overview-autodeploy-status');
        if (adStatusEl) {
            if (app.auto_deploy_enabled === 1) {
                adStatusEl.innerHTML = '<span style="color: #00e676; display: inline-flex; align-items: center; gap: 4px;"><span style="width:7px;height:7px;border-radius:50%;background:#00e676;display:inline-block;"></span> Aktivdir</span>';
            } else {
                adStatusEl.innerHTML = '<span style="color: #94a3b8; display: inline-flex; align-items: center; gap: 5px;"><span style="width:6px;height:6px;border-radius:50%;background:#64748b;display:inline-block;"></span> Sönülüdür</span>';
            }
        }
        const adIntervalEl = document.getElementById('detail-overview-autodeploy-interval');
        if (adIntervalEl) {
            const intVal = app.auto_deploy_interval || 15;
            adIntervalEl.innerText = intVal >= 60 ? `${Math.round(intVal / 60)} saat` : `${intVal} dəqiqə`;
        }
        const adTimeoutEl = document.getElementById('detail-overview-autodeploy-timeout');
        if (adTimeoutEl) {
            adTimeoutEl.innerText = `${app.auto_deploy_timeout || 10} saniyə`;
        }
        const adLastEl = document.getElementById('detail-overview-autodeploy-last');
        if (adLastEl) {
            adLastEl.innerText = app.last_auto_deploy_check ? app.last_auto_deploy_check : 'Hələ yoxlanılmayıb';
        }

        // Artıq çəkilmiş `app` obyektini ötürürük — əlavə GET /api/applications/:id sorğusu atmır
        console.time("[CALL] openAppSettings");
        if (typeof openAppSettings === 'function') {
            if(settingsEditor?.app.id!==appId || !settingsDirty()) await openAppSettings(appId, false, app);
            if (reqSeq !== currentAppDetailsRequestSeq) return;
        }
        console.timeEnd("[CALL] openAppSettings");

        if (typeof markRedeployPending === 'function') {
            const hasPending = localStorage.getItem(`pending_redeploy_${appId}`) === 'true';
            markRedeployPending(hasPending);
        }

        const panel = document.getElementById('tab-app-details');
        if (panel) panel.dataset.renderedProject = appId;
        setDetailsLoading('');
        if (!autoSwitchToOverview && typeof loadAppDeployments === 'function') {
            loadAppDeployments(appId);
        }

        if (autoSwitchToOverview && typeof switchAppTab === 'function') {
            switchAppTab('overview');
        }

        if (typeof lucide !== 'undefined') lucide.createIcons();

        // Fon status yoxlaması gedirsə qısa polling ilə yenilə
        if (app.status_checking) {
            scheduleRuntimeStatusPoll(appId, reqSeq, 0);
        }

        // Server detalını arxada çəkib Link və Server adını yenilə (race guard ilə)
        fetch(`/api/servers/${app.server_id}`, { signal: controller.signal })
            .then(async (srvRes) => {
                if (reqSeq !== currentAppDetailsRequestSeq || currentAppDetailsId !== appId) return;
                if (!srvRes.ok) return;
                const srv = await srvRes.json();
                if (reqSeq !== currentAppDetailsRequestSeq || currentAppDetailsId !== appId) return;
                const serverIp = srv.ip || 'localhost';
                setSafeText('detail-overview-server', srv.name + ' (' + serverIp + ')');
                const resolvedIp = (serverIp === 'local' || serverIp === 'localhost') ? 'localhost' : serverIp;
                const appUrl = `http://${resolvedIp}:${app.port}`;
                setSafeText('detail-app-url', appUrl);
                if (linkEl) linkEl.href = appUrl;
            })
            .catch((err) => {
                if (err.name !== 'AbortError') {
                    console.warn('Server details fetch error:', err);
                }
            });

    } catch (e) {
        if (e.name !== 'AbortError') {
            if (reqSeq !== currentAppDetailsRequestSeq) return;
            if (changed) {
                setDetailsLoading('Layihə yüklənmədi. Bağlantını yoxlayın.');
                const panel = document.getElementById('tab-app-details');
                const notice = panel?.querySelector('.md-project-status');
                if (notice) {
                    panel.inert = false;
                    panel.removeAttribute('aria-busy');
                    notice.style.cssText = 'visibility:visible;display:flex;align-items:center;gap:12px;flex-wrap:wrap';
                    const retry = document.createElement('button');
                    retry.type = 'button';
                    retry.className = 'btn btn-secondary';
                    retry.textContent = 'Yenidən yoxla';
                    retry.onclick = () => resumeProject(appId);
                    notice.append(retry);
                }
            }
            console.error("openAppDetails error", e);
        }
    }
    console.timeEnd("[TIMER] openAppDetails TOTAL");
}

function switchAppTab(tabId) {
    if (!['overview', 'settings', 'logs'].includes(tabId)) tabId = 'overview';
    sessionStorage.setItem('active_app_subtab', tabId);
    if(typeof recordView==='function' && sessionStorage.getItem('active_tab')==='app-details')
        recordView('app-details',tabId);

    // The compact overview uses .active for its flex layout. Keep it in sync
    // with inline visibility, which is also read by deployment polling.
    document.querySelectorAll('#tab-app-details .subtab-content').forEach(panel => {
        const selected = panel.id === 'subtab-' + tabId;
        panel.classList.toggle('active', selected);
        panel.style.display = selected ? (tabId === 'logs' ? 'flex' : 'block') : 'none';
    });
    document.querySelectorAll('#tab-app-details .subtab-btn').forEach(button => {
        button.classList.toggle('active', button.dataset.subtab === tabId);
    });

    // Handle specific tab actions
    if (tabId === 'logs' && currentAppDetailsId) {
        // If switching to logs, and we aren't already viewing logs, we could fetch recent. 
        // For now, viewLogs sets up the intervals if an active deploy exists, otherwise just polls runtime logs.
        viewLogs(currentAppDetailsId, false); // false = don't switch main tabs
    } else {
        stopLogPolling();
        stopRuntimeLogPolling();
    }
}

function deleteAppFromDetails() {
    if (!currentAppDetailsId) return;
    const appName = currentAppDetailsName || 'Tətbiq';
    deleteApp(currentAppDetailsId, appName);
}

// ── Actions dropdown (More menu) ──────────────────────
function toggleBuildMenu(event) {
    if (event) event.stopPropagation();
    closeActionsMenu();
    const menu = document.getElementById('app-build-dropdown');
    if (menu) {
        menu.classList.toggle('open');
        if (typeof lucide !== 'undefined') lucide.createIcons();
    }
}
function closeBuildMenu() {
    const menu = document.getElementById('app-build-dropdown');
    if (menu) menu.classList.remove('open');
}

function toggleActionsMenu() {
    closeBuildMenu();
    const menu = document.getElementById('app-actions-dropdown');
    if (menu) menu.classList.toggle('open');
}
function closeActionsMenu() {
    const menu = document.getElementById('app-actions-dropdown');
    if (menu) menu.classList.remove('open');
}
// Close dropdowns if user clicks outside
document.addEventListener('click', function(e) {
    const moreBtn  = document.getElementById('btn-more-actions');
    const moreMenu = document.getElementById('app-actions-dropdown');
    if (moreMenu && moreBtn && !moreBtn.contains(e.target) && !moreMenu.contains(e.target)) {
        moreMenu.classList.remove('open');
    }

    const buildBtn  = document.getElementById('btn-app-redeploy');
    const buildMenu = document.getElementById('app-build-dropdown');
    if (buildMenu && buildBtn && !buildBtn.contains(e.target) && !buildMenu.contains(e.target)) {
        buildMenu.classList.remove('open');
    }
});

// ── Initialize Lucide icons after DOM is ready ────────
document.addEventListener('DOMContentLoaded', () => {
    if (typeof lucide !== 'undefined') lucide.createIcons();
});



// ── Custom Searchable Repo Dropdown for Settings ───────────────────────────────
function showSettingsRepoDropdown() {
    const listEl = document.getElementById('settings-repo-dropdown-list');
    if (listEl) {
        listEl.style.display = 'block';
        renderSettingsRepoList(gitHubRepos);
    }
}

function filterSettingsRepos(val) {
    const filtered = gitHubRepos.filter(r => r.full_name.toLowerCase().includes(val.toLowerCase()));
    renderSettingsRepoList(filtered);
}

function selectSettingsRepo(fullName) {
    const searchInput = document.getElementById('settings-repo-search');
    const urlInput = document.getElementById('settings-repo-url');
    if (searchInput) searchInput.value = fullName;
    if (urlInput) urlInput.value = 'https://github.com/' + fullName;
    
    const listEl = document.getElementById('settings-repo-dropdown-list');
    if (listEl) listEl.style.display = 'none';
}

function renderSettingsRepoList(repos) {
    const listEl = document.getElementById('settings-repo-dropdown-list');
    if (!listEl) return;
    if (repos.length === 0) {
        listEl.innerHTML = '<div style="padding:10px; color:var(--text-secondary); text-align:center; font-size:0.9rem;">Heç bir repo tapılmadı</div>';
        return;
    }
    listEl.innerHTML = repos.map(repo => {
        const isPrivate = repo.private ? "🔒" : "🔓";
        return `
            <div onclick="selectSettingsRepo('${repo.full_name}')" style="padding:10px 15px; cursor:pointer; border-bottom:1px solid rgba(255,255,255,0.02); display:flex; align-items:center; justify-content:space-between; transition:background 0.2s; font-size:0.92rem;" onmouseover="this.style.background='rgba(255,255,255,0.05)'" onmouseout="this.style.background='transparent'">
                <span style="color:#f5f5f7; display:flex; align-items:center; gap:8px;">${isPrivate} ${repo.full_name}</span>
                <span style="font-size:0.8rem; padding:2px 6px; border-radius:4px; background:${repo.private ? 'rgba(235,94,85,0.1)' : 'rgba(46,204,113,0.1)'}; color:${repo.private ? '#eb5e55' : '#2ecc71'};">${repo.private ? 'Private' : 'Public'}</span>
            </div>
        `;
    }).join('');
}

// Close settings repo dropdown on click outside
document.addEventListener('click', function(e) {
    const list = document.getElementById('settings-repo-dropdown-list');
    const search = document.getElementById('settings-repo-search');
    if (list && search && !search.contains(e.target) && !list.contains(e.target)) {
        list.style.display = 'none';
    }
});


// ── App Settings Modal Functions ──
// ============================================================
// App Settings Modal Functions
// ============================================================

let currentSettingsAppId = null;
let currentSettingsRequestSeq = 0;

async function openAppSettings(appId, showModalBool = true, preloadedApp = null) {
    console.time("  -> openAppSettings TOTAL");
    const reqSeq = ++currentSettingsRequestSeq;
    currentSettingsAppId = appId;
    try {
        let app = preloadedApp;
        if (!app || app.id !== appId) {
            console.time("  -> [FETCH] openAppSettings application");
            const res = await fetch(`/api/applications/${appId}`);
            console.timeEnd("  -> [FETCH] openAppSettings application");
            if (reqSeq !== currentSettingsRequestSeq || currentSettingsAppId !== appId) {
                return;
            }
            if (!res.ok) { alert('Layihə məlumatları yüklənmədi.'); return; }
            app = await res.json();
            if (reqSeq !== currentSettingsRequestSeq || currentSettingsAppId !== appId) {
                return;
            }
        }

        if (githubToken && gitHubRepos.length === 0) {
            console.time("  -> [CALL] loadGithubRepos");
            loadGithubRepos();
            console.timeEnd("  -> [CALL] loadGithubRepos");
        }

        const nameLabel = document.getElementById('settings-app-name-label');
        if (nameLabel) nameLabel.innerText = `🚀 ${app.name}`;

        document.getElementById('settings-repo-url').value = app.repo_url || '';
        
        let repoNameOnly = '';
        if (app.repo_url) {
            repoNameOnly = app.repo_url.replace('https://github.com/', '').replace('https://', '');
            if (repoNameOnly.endsWith('.git')) {
                repoNameOnly = repoNameOnly.slice(0, -4);
            }
        }
        const searchInput = document.getElementById('settings-repo-search');
        if (searchInput) {
            searchInput.value = repoNameOnly || '';
        }

        document.getElementById('settings-branch').value = app.branch || 'main';
        document.getElementById('settings-port').value = app.port || 8080;
        const cPortEl = document.getElementById('settings-container-port');
        if (cPortEl) cPortEl.value = app.container_port != null ? String(app.container_port) : '';
        const ctxEl = document.getElementById('settings-build-context');
        if (ctxEl) ctxEl.value = app.build_context || '.';
        const healthEl = document.getElementById('settings-health-path');
        if (healthEl) healthEl.value = app.health_path || '/';
        const healthExpEl = document.getElementById('settings-health-expected');
        if (healthExpEl) healthExpEl.value = app.health_expected_status || '2xx';
        const svcKindEl = document.getElementById('settings-service-kind');
        if (svcKindEl) svcKindEl.value = app.service_kind || 'web';
        const readyBadge = document.getElementById('settings-readiness-badge');
        if (readyBadge) {
            const shaShort = (app.active_built_sha || app.last_built_sha) ? String(app.active_built_sha || app.last_built_sha).slice(0, 7) : '';
            const readyText = app.app_ready === 1 ? 'Aktiv V1 hazır' : (app.app_ready === 0 ? 'Hazır deyil' : 'Yoxlanmayıb');
            const lastAttempt = app.last_deploy_status && app.last_deploy_status !== 'success'
                ? ` • Son cəhd: ${app.last_deploy_status}${app.last_deploy_error ? ` (${String(app.last_deploy_error).slice(0, 48)})` : ''}`
                : '';
            const dt = app.last_deploy_downtime_ms != null ? ` • Keçid: ${app.last_deploy_downtime_ms}ms` : '';
            readyBadge.textContent = `${readyText}${app.last_health_code ? ` (${app.last_health_code})` : ''}${shaShort ? ` • SHA ${shaShort}` : ''}${lastAttempt}${dt}`;
        }
        populateSettingsEnvVars(app.env_vars || '');
        document.getElementById('settings-build-command').value = app.build_command || '';
        document.getElementById('settings-run-command').value = app.run_command || '';
        document.getElementById('settings-dockerfile-path').value = app.dockerfile_path || '';
        document.getElementById('settings-entrypoint').value = app.entrypoint || '';
        document.getElementById('settings-command').value = app.command || '';
        const workDirEl = document.getElementById('settings-work-dir');
        if (workDirEl) workDirEl.value = app.work_dir || '';
        document.getElementById('settings-memory-limit').value = app.memory_limit || '';
        document.getElementById('settings-cpu-limit').value = app.cpu_limit || '';

        const depType = app.deploy_type || 'git';
        const regImg = app.registry_image || '';
        const depTypeEl = document.getElementById('settings-deploy-type');
        if (depTypeEl) {
            depTypeEl.value = depType;
            toggleDeployTypeFields('settings');
        }
        const regImgEl = document.getElementById('settings-registry-image');
        if (regImgEl) regImgEl.value = regImg;

        // Auto-Deploy Fields
        const autoEnabledEl = document.getElementById('settings-autodeploy-enabled');
        if (autoEnabledEl) {
            autoEnabledEl.checked = app.auto_deploy_enabled === 1;
            const badge = document.getElementById('settings-autodeploy-badge');
            if (badge) {
                const statusKey = autoEnabledEl.checked ? 'appSettings.autoEnabled' : 'appSettings.autoDisabled';
                badge.dataset.i18n = statusKey;
                badge.innerText = window.mdI18n?.t(statusKey) ?? (autoEnabledEl.checked ? 'Aktivdir' : 'Sönülüdür');
                badge.style.color = autoEnabledEl.checked ? '#38bdf8' : '#94a3b8';
                badge.style.background = autoEnabledEl.checked ? 'rgba(56, 189, 248, 0.15)' : 'rgba(148, 163, 184, 0.15)';
            }
        }
        const autoIntervalEl = document.getElementById('settings-autodeploy-interval');
        if (autoIntervalEl) {
            autoIntervalEl.value = app.auto_deploy_interval != null ? String(app.auto_deploy_interval) : '15';
        }
        const autoTimeoutEl = document.getElementById('settings-autodeploy-timeout');
        if (autoTimeoutEl) {
            autoTimeoutEl.value = app.auto_deploy_timeout != null ? String(app.auto_deploy_timeout) : '10';
        }

        const bpt = app.build_mode || app.build_pack_type || 'auto';
        settingsSelectBuild(bpt);
        initSettingsV2(app);

        if (showModalBool) showModal('app-settings-modal');
    } catch (e) {
        if (preloadedApp) throw e;
        console.error('openAppSettings error', e);
    }
    console.timeEnd("  -> openAppSettings TOTAL");
}

function settingsSelectBuild(type) {
    const autoBtn = document.getElementById('settings-auto-btn');
    const bpBtn = document.getElementById('settings-bp-btn');
    const dfBtn = document.getElementById('settings-df-btn');
    const bpFields = document.getElementById('settings-bp-fields');
    const dfFields = document.getElementById('settings-df-fields');
    const normType = type === 'buildpack' || type === 'dockerfile' ? type : 'auto';
    const isAuto = normType === 'auto';
    const isBp = normType === 'buildpack';
    const isDf = normType === 'dockerfile';

    if (autoBtn) {
        autoBtn.classList.toggle('active', isAuto);
        autoBtn.setAttribute('aria-pressed', String(isAuto));
        autoBtn.removeAttribute('style');
    }
    if (bpBtn) {
        bpBtn.classList.toggle('active', isBp);
        bpBtn.setAttribute('aria-pressed', String(isBp));
        bpBtn.removeAttribute('style');
    }
    if (dfBtn) {
        dfBtn.classList.toggle('active', isDf);
        dfBtn.setAttribute('aria-pressed', String(isDf));
        dfBtn.removeAttribute('style');
    }
    if (bpFields) bpFields.style.display = (isBp || isAuto) ? '' : 'none';
    if (dfFields) dfFields.style.display = (isDf || isAuto) ? '' : 'none';
    if (settingsCurrentBuildType !== normType) {
        const card = document.getElementById('settings-plan-card');
        if (card) card.style.display = 'none';
    }
    settingsCurrentBuildType = normType;
}

let settingsCurrentBuildType = 'auto';

function buildSettingsPayload() {
    const isImage = document.getElementById('settings-deploy-type').value === 'image';
    const cPortEl = document.getElementById('settings-container-port');
    const ctxEl = document.getElementById('settings-build-context');
    const healthEl = document.getElementById('settings-health-path');
    const healthExpEl = document.getElementById('settings-health-expected');
    const svcKindEl = document.getElementById('settings-service-kind');
    return {
        repo_url: isImage ? "" : document.getElementById('settings-repo-url').value.trim() || "",
        branch: document.getElementById('settings-branch').value.trim() || "",
        port: parseInt(document.getElementById('settings-port').value) || null,
        container_port: cPortEl && cPortEl.value.trim() ? parseInt(cPortEl.value) || null : null,
        build_context: isImage ? null : (ctxEl ? ctxEl.value.trim() || null : null),
        health_path: healthEl ? healthEl.value.trim() || null : null,
        health_expected_status: healthExpEl ? healthExpEl.value.trim() || null : null,
        service_kind: svcKindEl ? svcKindEl.value || 'web' : 'web',
        env_vars: getSettingsEnvVarsString() || null,
        build_mode: isImage ? 'image' : settingsCurrentBuildType,
        build_pack_type: isImage ? 'image' : settingsCurrentBuildType,
        build_command: document.getElementById('settings-build-command').value.trim() || null,
        run_command: document.getElementById('settings-run-command').value.trim() || null,
        dockerfile_path: document.getElementById('settings-dockerfile-path').value.trim() || null,
        entrypoint: document.getElementById('settings-entrypoint').value.trim() || null,
        command: document.getElementById('settings-command').value.trim() || null,
        work_dir: document.getElementById('settings-work-dir').value.trim() || null,
        memory_limit: document.getElementById('settings-memory-limit').value.trim() || null,
        cpu_limit: parseFloat(document.getElementById('settings-cpu-limit').value.trim()) || null,
        deploy_type: document.getElementById('settings-deploy-type').value,
        registry_image: !isImage ? null : document.getElementById('settings-registry-image').value.trim() || null,
        auto_deploy_enabled: document.getElementById('settings-autodeploy-enabled')?.checked ? 1 : 0,
        auto_deploy_interval: parseInt(document.getElementById('settings-autodeploy-interval')?.value) || 15,
        auto_deploy_timeout: parseInt(document.getElementById('settings-autodeploy-timeout')?.value) || 10,
    };
}

async function runSettingsBuildPlanAnalysis() {
    const card = document.getElementById('settings-plan-card');
    if (card) { card.style.display = 'block'; card.textContent = 'Plan analiz edilir...'; }
    const editor = settingsEditor;
    const p = buildSettingsPayload();
    try {
        const res = await fetch('/api/applications/analyze', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({
                deploy_type: p.deploy_type,
                repo_url: p.repo_url || null,
                branch: p.branch || 'main',
                registry_image: p.registry_image || null,
                build_mode: p.build_mode,
                build_context: p.build_context || '.',
                dockerfile_path: p.dockerfile_path || null,
                host_port: p.port || 8080,
                container_port: p.container_port,
                health_path: p.health_path === '/' ? null : p.health_path,
                health_expected_status: p.health_expected_status || '2xx',
                service_kind: p.service_kind || 'web',
                explicit_legacy_buildpack: p.build_mode === 'buildpack',
            }),
        });
        if (!res.ok) {
            const msg = await res.text();
            if (card) card.textContent = `Analiz xətası: ${msg}`;
            return;
        }
        const plan = await res.json();
        if (editor !== settingsEditor || editor?.busy || JSON.stringify(p) !== JSON.stringify(buildSettingsPayload())) {
            if (editor === settingsEditor && card) card.textContent = 'Ayarlar dəyişdi. Planı yenidən analiz edin.';
            return;
        }
        if (typeof renderBuildPlanSummary === 'function') {
            renderBuildPlanSummary(card, plan);
            applyDockerPlanHints(card, plan, "settings");
        } else if (card) {
            card.textContent = `Plan: ${plan.resolved_mode} / ${plan.project_kind} (kontekst: ${plan.build_context || '.'})`;
        }
    } catch (e) {
        if (card) card.textContent = `Analiz xətası: ${e.message}`;
    }
}



let settingsEditor;
function initSettingsV2(app) {
    const root = document.getElementById('subtab-settings');
    const box = root.firstElementChild;
    const panels = [...box.querySelectorAll('.accordion-content')];
    const old = settingsEditor;
    const editor = settingsEditor = {app, baseline:buildSettingsPayload(), root};
    const planCard = document.getElementById('settings-plan-card');
    if (planCard) planCard.style.display = 'none';
    if (!box.classList.contains('sv2')) {
        box.classList.add('sv2');
        const nav = document.createElement('nav');
        nav.className = 'sv-nav';
        const toggleBtn = document.createElement('button');
        toggleBtn.type = 'button';
        toggleBtn.className = 'sv-nav-toggle';
        const applyNavState = (collapsed) => {
            box.classList.toggle('is-nav-collapsed', collapsed);
            toggleBtn.setAttribute('aria-expanded', String(!collapsed));
            toggleBtn.title = collapsed ? 'Menyunu aç' : 'Menyunu yığ';
            toggleBtn.setAttribute('aria-label', toggleBtn.title);
            toggleBtn.innerHTML = collapsed
                ? '<svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="3" width="18" height="18" rx="2"/><line x1="9" y1="3" x2="9" y2="21"/><polyline points="13 9 16 12 13 15"/></svg>'
                : '<svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="3" width="18" height="18" rx="2"/><line x1="9" y1="3" x2="9" y2="21"/><polyline points="15 9 12 12 15 15"/></svg><span>Yığ</span>';
        };
        toggleBtn.onclick = () => {
            const next = !box.classList.contains('is-nav-collapsed');
            try { localStorage.setItem('md.sv_nav_collapsed', next ? '1' : '0'); } catch (_) {}
            applyNavState(next);
        };
        nav.append(toggleBtn);
        nav.addEventListener('dblclick', (e) => {
            if (e.target === nav) toggleBtn.click();
        });
        applyNavState(localStorage.getItem('md.sv_nav_collapsed') === '1');
        box.prepend(nav);
        const footer = box.lastElementChild;
        footer.className = 'sv-footer';
        footer.insertAdjacentHTML('afterbegin','<output aria-live="polite"></output><button type="button" class="btn sv-reset"></button>');
        footer.querySelector('.sv-reset').onclick = () => openAppSettings(settingsEditor.app.id,false,settingsEditor.app);
        panels.forEach((panel,i)=>{
            const button = document.createElement('button');
            button.type = 'button';
            button.setAttribute('aria-controls',panel.id);
            button.innerHTML = '<i data-lucide="'+['git-branch','hammer','key-round','cpu','refresh-cw'][i]+'"></i><span></span>';
            nav.append(button);
            button.onclick = panel.previousElementSibling.onclick = () => {
                panels.forEach((p,j)=>{
                    p.style.display = i===j?'flex':'none';
                    p.parentElement.style.setProperty('display',i===j?'block':'none','important');
                    nav.querySelectorAll('button[aria-controls]')[j]?.setAttribute('aria-pressed',String(i===j));
                });
                root.scrollTop=0;
            };
            panel.insertAdjacentHTML('afterbegin','<h4></h4>');
        });
        const translate = () => {
            const words = ({
                en:'Source|Builder|Environment|Resources|Auto-Deploy|Discard|Unsaved changes|Saved|Save failed',
                tr:'Kaynak|Derleyici|Ortam|Kaynaklar|Otomatik dağıtım|Vazgeç|Kaydedilmemiş değişiklikler|Kaydedildi|Kaydedilemedi',
                ru:'Источник|Сборка|Среда|Ресурсы|Автодеплой|Отменить|Есть изменения|Сохранено|Ошибка сохранения'
            }[document.documentElement.lang] || 'Mənbə|Qurucu|ENV|Resurslar|Auto-Deploy|Geri al|Saxlanılmamış dəyişikliklər|Saxlanıldı|Saxlama alınmadı').split('|');
            box.words=words;
            panels.forEach((p,i)=>{
                const btn=nav.querySelectorAll('button[aria-controls]')[i];
                if(btn){
                    btn.querySelector('span').textContent=words[i];
                    btn.title=words[i];
                    btn.setAttribute('aria-label',words[i]);
                }
                p.querySelector('h4').textContent=words[i];
            });
            footer.querySelector('.sv-reset').textContent=words[5];
            settingsStatus();
        };
        translate();
        document.addEventListener('md:language-changed',translate);
        root.addEventListener('input',()=>{settingsEditor.error='';settingsEditor.message='';settingsStatus();});
        root.addEventListener('change',()=>settingsStatus());
        root.addEventListener('click',()=>queueMicrotask(()=>settingsStatus()));
        window.addEventListener('beforeunload',e=>{
            if(window._mdAuthenticated!==false && settingsDirty()){e.preventDefault();e.returnValue='';}
        });
        document.addEventListener('keydown',e=>{
            if(root.getClientRects().length && (e.ctrlKey||e.metaKey) && e.key.toLowerCase()==='s'){
                e.preventDefault();
                if(settingsDirty()) saveAppSettings();
            }
        });
        window.lucide?.createIcons();
    }
    const selected = old?.app.id===app.id ? box.querySelector('.sv-nav [aria-pressed=true]') : null;
    (selected||box.querySelector('.sv-nav button[aria-controls]')).click();
    editor.message='';
    settingsStatus();
}
function settingsDirty() {
    return settingsEditor && JSON.stringify(settingsEditor.baseline)!==JSON.stringify(buildSettingsPayload());
}
function settingsStatus() {
    const ed=settingsEditor;
    if(!ed)return;
    const box=ed.root.firstElementChild;
    const footer=box.querySelector('.sv-footer');
    const dirty=settingsDirty();
    const showBar=!!(dirty||ed.busy||ed.error||ed.message);
    if(footer){
        footer.hidden=!showBar;
        footer.classList.toggle('is-visible',showBar);
    }
    box.querySelector('output').textContent=ed.busy?'…':ed.error||(dirty?box.words[6]:ed.message||'');
    box.querySelectorAll('.sv-footer button').forEach(b=>b.disabled=!!ed.busy||!dirty);
}
async function saveAppSettings() {
    const ed=settingsEditor;
    if(!ed||ed.busy||ed.app.id!==currentSettingsAppId||!settingsDirty())return;
    const snapshot=buildSettingsPayload();
    const invalid = [...ed.root.querySelectorAll('input[type=number]')].find(el=>!el.validity.valid);
    if(invalid){
        invalid.closest('.accordion-content')?.previousElementSibling.click();
        invalid.reportValidity();
        return;
    }
    const {id}=ed.app;
    // PUT supports omitted fields. Send explicit null only when the user cleared a value.
    const payload=Object.fromEntries(Object.entries(snapshot).filter(([key,value])=>value!==ed.baseline[key]));
    if (payload.deploy_type) {
        for (const key of ['repo_url','branch','registry_image','build_mode','build_pack_type','build_context']) {
            payload[key]=snapshot[key];
        }
    }
    const box=ed.root.firstElementChild;
    ed.error='';
    if(snapshot.deploy_type==='git' && (!snapshot.repo_url||!snapshot.branch)){
        box.querySelector('.sv-nav button[aria-controls]').click();
        document.getElementById(snapshot.repo_url?'settings-branch':'settings-repo-url').focus();
        ed.error='Git URL / Branch '+box.words[8];
        return settingsStatus();
    }
    ed.busy=true;
    settingsStatus();
    try {
        const res=await fetch('/api/applications/'+encodeURIComponent(id),{
            method:'PUT',headers:{'Content-Type':'application/json'},body:JSON.stringify(payload)
        });
        if(!res.ok){
            const type=res.headers.get('content-type')||'';
            let detail='';
            if([400,409,422].includes(res.status) && type.includes('text/plain')){
                detail=(await res.text()).trim().replace(/\s+/g,' ').slice(0,320);
            }
            throw new Error('HTTP '+res.status+(detail?' · '+detail:''));
        }
        localStorage.setItem('pending_redeploy_'+id,'true');
        if(ed!==settingsEditor)return;
        ed.baseline=snapshot;
        ed.app={...ed.app,...payload};
        ed.message=box.words[7];
        markRedeployPending(true);
        loadApplications();
        if(!settingsDirty())await openAppDetails(id,false);
        if(settingsEditor?.app.id===id && !ed.error)settingsEditor.message=box.words[7];
    } catch(e){
        ed.error=box.words[8]+' · '+e.message;
    } finally {
        ed.busy=false;
        settingsStatus();
    }
}


async function redeployApp() {
    const appId = currentSettingsAppId || currentAppId;
    if (!appId) {
        alert("Layihə seçilməyib!");
        return;
    }
    // Pending redeploy bayrağını sıfırla
    localStorage.removeItem(`pending_redeploy_${appId}`);
    markRedeployPending(false);
    deployApp(appId, true); // no_cache=true → tam təmiz yığım
}

async function cacheDeployApp() {
    const appId = currentSettingsAppId || currentAppId;
    if (!appId) {
        alert("Layihə seçilməyib!");
        return;
    }
    localStorage.removeItem(`pending_redeploy_${appId}`);
    markRedeployPending(false);
    deployApp(appId, false); // no_cache=false → Docker keşini istifadə edir (sürətli)
}

function handleAutoDeployToggleChange(checked) {
    const badge = document.getElementById('settings-autodeploy-badge');
    if (badge) {
        const statusKey = checked ? 'appSettings.autoEnabled' : 'appSettings.autoDisabled';
        badge.dataset.i18n = statusKey;
        badge.innerText = window.mdI18n?.t(statusKey) ?? (checked ? 'Aktivdir' : 'Sönülüdür');
        badge.style.color = checked ? '#38bdf8' : '#94a3b8';
        badge.style.background = checked ? 'rgba(56, 189, 248, 0.15)' : 'rgba(148, 163, 184, 0.15)';
    }
}

async function quickToggleAutoDeploy(checked) {
    const appId = currentAppDetailsId || currentAppId || currentSettingsAppId;
    if (!appId) {
        alert("Layihə tapılmadı!");
        return;
    }
    try {
        const res = await fetch(`/api/applications/${appId}`);
        if (!res.ok) return;
        const app = await res.json();
        app.auto_deploy_enabled = checked ? 1 : 0;
        
        const updateRes = await fetch(`/api/applications/${appId}`, {
            method: 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(app)
        });
        
        if (updateRes.ok) {
            // Sazlamalar səhifəsindəki switch və badge-i də sinxronlaşdır
            const settingsSwitch = document.getElementById('settings-autodeploy-enabled');
            if (settingsSwitch) {
                settingsSwitch.checked = checked;
                handleAutoDeployToggleChange(checked);
            }
            // Overview statusunu dərhal vizual yenilə
            const adStatusEl = document.getElementById('detail-overview-autodeploy-status');
            if (adStatusEl) {
                if (checked) {
                    adStatusEl.innerHTML = '<span style="color: #00e676; display: inline-flex; align-items: center; gap: 4px;"><span style="width:7px;height:7px;border-radius:50%;background:#00e676;display:inline-block;"></span> Aktivdir</span>';
                } else {
                    adStatusEl.innerHTML = '<span style="color: #94a3b8; display: inline-flex; align-items: center; gap: 5px;"><span style="width:6px;height:6px;border-radius:50%;background:#64748b;display:inline-block;"></span> Sönülüdür</span>';
                }
            }
            showToast(checked ? '✅ Auto-Deploy aktivləşdirildi!' : '⚪ Auto-Deploy söndürüldü!', 'info');
        } else {
            alert('Statusu dəyişmək mümkün olmadı.');
        }
    } catch (e) {
        console.error('quickToggleAutoDeploy error', e);
        alert('Serverlə əlaqə xətası: ' + e);
    }
}

// ============================================================
// Auto-Deploy: Manual Check Trigger (⚡ İndi Yoxla)
// ============================================================
let isManualDeployChecking = false;

async function triggerManualDeployCheck(appId) {
    if (!appId) {
        appId = currentSettingsAppId || currentAppId || currentAppDetailsId;
    }
    if (!appId) {
        showToast('Zəhmət olmasa yoxlamaq üçün layihə seçin.', 'warning');
        return;
    }
    if (isManualDeployChecking) {
        showToast('Yoxlanış artıq aparılır, zəhmət olmasa gözləyin...', 'info');
        return;
    }

    isManualDeployChecking = true;

    // UI Düyməsinin vəziyyətini dəyişirik
    const checkBtns = [document.getElementById('btn-app-check-deploy')];
    const originalTexts = [];

    checkBtns.forEach(btn => {
        if (btn) {
            btn.disabled = true;
            btn.style.opacity = '0.6';
            btn.style.cursor = 'not-allowed';
            const txtEl = btn.querySelector('#btn-app-check-deploy-text') || btn;
            originalTexts.push({ btn, html: btn.innerHTML });
            btn.innerHTML = `<svg class="spin-icon" style="width:14px;height:14px;stroke:currentColor;fill:none;stroke-width:2.5;stroke-linecap:round;stroke-linejoin:round;animation:spin 1s linear infinite;" viewBox="0 0 24 24"><path d="M21 12a9 9 0 1 1-6.219-8.56"/></svg> <span>Yoxlanılır...</span>`;
        }
    });

    showToast('🔎 Auto-Deploy yoxlanışı başladı... Cavab gözlənilir.', 'info');

    try {
        const res = await fetch(`/api/applications/${appId}/check-deploy`, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' }
        });

        if (res.ok) {
            const data = await res.json();
            if (data.status === 'new_version') {
                showToast(`🚀 ${data.message}`, 'success');
            } else if (data.status === 'up_to_date') {
                showToast(`✅ ${data.message}`, 'success');
            } else if (data.status === 'timeout') {
                showToast(`⏳ ${data.message}`, 'warning');
            } else {
                showToast(`⚠️ ${data.message || 'Yoxlanış başa çatdı.'}`, 'warning');
            }
        } else {
            const errText = await res.text();
            showToast(`❌ Yoxlama xətası: ${errText}`, 'error');
        }

        // Fəaliyyət jurnalını və Overview detallarını yeniləyirik
        if (typeof renderActivityLogs === 'function') {
            renderActivityLogs();
        }
        // Əgər app details açıqdırsa məlumatları yenidən yükləyirik
        if (typeof openAppDetails === 'function' && currentAppDetailsId === appId) {
            openAppDetails(appId, false);
        }

    } catch (e) {
        console.error('triggerManualDeployCheck error', e);
        showToast(`❌ Şəbəkə xətası: ${e.message}`, 'error');
    } finally {
        // Təhlükəsizlik üçün ən azı 3 saniyə düyməni blokda saxlayırıq
        setTimeout(() => {
            isManualDeployChecking = false;
            originalTexts.forEach(item => {
                if (item.btn) {
                    item.btn.disabled = false;
                    item.btn.style.opacity = '1';
                    item.btn.style.cursor = 'pointer';
                    item.btn.innerHTML = item.html;
                }
            });
            if (typeof lucide !== 'undefined') lucide.createIcons();
        }, 3000);
    }
}

// Redeploy düyməsinə pending sinifini əlavə et / sil
function markRedeployPending(isPending) {
    const btn = document.getElementById('btn-app-redeploy');
    if (!btn) return;
    if (isPending) {
        btn.classList.add('pending-redeploy');
    } else {
        btn.classList.remove('pending-redeploy');
    }
}

async function stopApp() {
    const appId = currentSettingsAppId || currentAppId;
    if (!appId) return;
    const btn = document.getElementById('btn-app-stop');
    const orig = btn.innerText;
    btn.innerText = window.mdI18n?.t('appSettings.stopPending') ?? '⏳ Dayandırılır...';
    btn.disabled = true;
    try {
        const res = await fetch(`/api/applications/${appId}/stop`, { method: 'POST' });
        if (res.ok) {
            alert('Layihə uğurla dayandırıldı!');
            loadApplications();
            if (typeof openAppDetails === 'function') openAppDetails(appId);
        } else {
            const err = await res.text();
            alert('Dayandırmaqda xəta: ' + err);
        }
    } catch (e) {
        alert('Serverlə əlaqə xətası: ' + e);
    } finally {
        btn.innerText = orig;
        btn.disabled = false;
    }
}

async function restartApp() {
    const appId = currentSettingsAppId || currentAppId;
    if (!appId) return;
    const btn = document.getElementById('btn-app-restart');
    const orig = btn.innerText;
    btn.innerText = window.mdI18n?.t('appSettings.restartPending') ?? '⏳ Yenidən başladılır...';
    btn.disabled = true;
    try {
        const res = await fetch(`/api/applications/${appId}/restart`, { method: 'POST' });
        if (res.ok) {
            alert('Layihə uğurla yenidən başladıldı!');
            loadApplications();
            if (typeof openAppDetails === 'function') openAppDetails(appId);
        } else {
            const err = await res.text();
            alert('Yenidən başlatmaqda xəta: ' + err);
        }
    } catch (e) {
        alert('Serverlə əlaqə xətası: ' + e);
    } finally {
        btn.innerText = orig;
        btn.disabled = false;
    }
}


// GitHub Integration Functions
async function loadGithubToken() {
    try {
        const res = await fetch('/api/settings/github-token');
        if (res.ok) {
            const data = await res.json();
            const ghInput = document.getElementById('gh-token');
            const statusText = document.getElementById('gh-status');
            const delBtn = document.getElementById('gh-delete-btn');
            if (ghInput) {
                ghInput.value = '';
                ghInput.placeholder = data.configured
                    ? `${data.masked_token || '******'} (dəyişmək üçün yenisini daxil edin)`
                    : 'ghp_...';
            }
            if (data.configured) {
                if (statusText) {
                    statusText.innerText = `Təyin edilib (${data.masked_token || '******'}) ✅`;
                    statusText.style.color = "#00e676";
                }
                if (delBtn) delBtn.style.display = 'inline-block';
            } else {
                githubToken = '';
                if (statusText) {
                    statusText.innerText = "Token quraşdırılmayıb";
                    statusText.style.color = "#94a3b8";
                }
                if (delBtn) delBtn.style.display = 'none';
            }
        }
    } catch (e) {
        console.error("Failed to load GitHub token", e);
    }
}

async function saveGithubToken() {
    const ghInput = document.getElementById('gh-token');
    const token = ghInput ? ghInput.value.trim() : '';
    if (!token) {
        if (typeof showToast === 'function') {
            showToast('Yeni token daxil edilmədi; mövcud token qorundu.', 'info');
        }
        return;
    }
    try {
        const res = await fetch('/api/settings/github-token', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ token })
        });
        if (res.ok) {
            const data = await res.json();
            githubToken = token;
            if (ghInput) ghInput.value = '';
            const statusText = document.getElementById('gh-status');
            if (statusText) {
                statusText.innerText = `Təyin edilib (${data.masked_token || '******'}) ✅`;
                statusText.style.color = "#00e676";
            }
            const delBtn = document.getElementById('gh-delete-btn');
            if (delBtn) delBtn.style.display = 'inline-block';
            if (typeof loadGithubTokenStatus === 'function') loadGithubTokenStatus();
            verifyGithubToken(token);
        } else {
            showInfoCard("❌ Xəta", "GitHub tokeni yadda saxlanıla bilmədi.");
        }
    } catch (e) {
        console.error("Failed to save GitHub token", e);
        showInfoCard("❌ Xəta", "Serverlə əlaqə qurulmadı.", e.message);
    }
}

async function deleteGithubToken() {
    try {
        const res = await fetch('/api/settings/github-token', { method: 'DELETE' });
        if (res.ok) {
            githubToken = '';
            const ghInput = document.getElementById('gh-token');
            if (ghInput) {
                ghInput.value = '';
                ghInput.placeholder = 'ghp_...';
            }
            const statusEl = document.getElementById('gh-status');
            if (statusEl) {
                statusEl.innerText = "Token silindi";
                statusEl.style.color = "#94a3b8";
            }
            const delBtn = document.getElementById('gh-delete-btn');
            if (delBtn) delBtn.style.display = 'none';
            const repoSel = document.getElementById('app-repo-select');
            if (repoSel) repoSel.innerHTML = '<option value="">Token quraşdırılmayıb</option>';
            gitHubRepos = [];
            if (typeof loadGithubTokenStatus === 'function') loadGithubTokenStatus();
        } else {
            showInfoCard("❌ Xəta", "GitHub tokeni silinə bilmədi.");
        }
    } catch (e) {
        showInfoCard("❌ Xəta", "Serverlə əlaqə qurulmadı.", e.message);
    }
}

async function verifyGithubToken(token) {
    const statusText = document.getElementById('gh-status');
    if (statusText) {
        statusText.innerText = "Yoxlanılır...";
        statusText.style.color = "#00d2ff";
    }

    try {
        const res = await fetch('https://api.github.com/user', {
            headers: { 'Authorization': `token ${token}` }
        });
        if (res.ok) {
            const user = await res.json();
            if (statusText) {
                statusText.innerText = `Qoşulub: @${user.login} ✅`;
                statusText.style.color = "#00e676";
            }
            if (typeof activeSourceMode !== 'undefined' && activeSourceMode === 'github') {
                loadGithubRepos();
            }
            // Auto close modal after successful save
            setTimeout(() => {
                closeModal('github-modal');
            }, 1000);
        } else {
            if (statusText) {
                statusText.innerText = "Token səhvdir ❌";
                statusText.style.color = "#ff1744";
            }
        }
    } catch (e) {
        if (statusText) {
            statusText.innerText = "Bağlantı xətası ❌";
            statusText.style.color = "#ff1744";
        }
    }
}

async function loadGithubRepos() {
    let token = typeof githubToken !== 'undefined' ? githubToken : '';
    if (!token) {
        try {
            const tokenRes = await fetch('/api/settings/github-token');
            if (tokenRes.ok) {
                const tokenData = await tokenRes.json();
                token = tokenData.token || '';
                if (typeof githubToken !== 'undefined') githubToken = token;
            }
        } catch (e) {
            console.error("loadGithubRepos token fetch error:", e);
        }
    }
    const repoSelect = document.getElementById('app-repo-select');
    const settingsRepoSelect = document.getElementById('settings-repo-select');
    const wizardReposList = document.getElementById('github-repos-list');

    if (repoSelect) {
        if (!token) {
            repoSelect.innerHTML = '<option value="">Öncə GitHub Token daxil edin</option>';
        } else {
            repoSelect.innerHTML = '<option value="">Repolar yüklənir...</option>';
        }
    }

    if (settingsRepoSelect) {
        if (!token) {
            settingsRepoSelect.innerHTML = '<option value="">Öncə GitHub Token daxil edin</option>';
        } else {
            settingsRepoSelect.innerHTML = '<option value="">Repolar yüklənir...</option>';
        }
    }

    if (wizardReposList) {
        if (!token) {
            wizardReposList.innerHTML = '<div class="no-data">Token quraşdırılmayıb. Lütfən əvvəlcə GitHub Ayarlarını edin.</div>';
            return;
        }
        wizardReposList.innerHTML = '<div class="no-data">Repolar yüklənir...</div>';
    }

    if (!token) return;

    try {
        const res = await fetch('https://api.github.com/user/repos?per_page=100&sort=updated', {
            headers: { 'Authorization': `token ${token}` }
        });

        if (res.ok) {
            gitHubRepos = await res.json();

            const optionsHtml = '<option value="">Repozitoriya seçin...</option>' +
                gitHubRepos.map(repo => {
                    const isPrivate = repo.private ? "🔒" : "🔓";
                    return `<option value="${repo.full_name}" data-private="${repo.private}">${isPrivate} ${repo.full_name}</option>`;
                }).join('');

            if (repoSelect) {
                repoSelect.innerHTML = optionsHtml;
            }

            if (settingsRepoSelect) {
                settingsRepoSelect.innerHTML = optionsHtml;
            }

            // Populate custom searchable list
            renderSettingsRepoList(gitHubRepos);
            if (currentSettingsAppId) {
                const repoUrlInput = document.getElementById('settings-repo-url');
                if (repoUrlInput && repoUrlInput.value) {
                    let repoNameOnly = repoUrlInput.value.replace('https://github.com/', '').replace('https://', '');
                    if (repoNameOnly.endsWith('.git')) {
                        repoNameOnly = repoNameOnly.slice(0, -4);
                    }
                    const searchInput = document.getElementById('settings-repo-search');
                    if (searchInput) {
                        searchInput.value = repoNameOnly || '';
                    }
                }
            }

            if (wizardReposList) {
                renderReposList(gitHubRepos);
            }
        } else {
            if (repoSelect) repoSelect.innerHTML = '<option value="">Repoları yükləmək alınmadı ❌</option>';
            if (settingsRepoSelect) settingsRepoSelect.innerHTML = '<option value="">Repoları yükləmək alınmadı ❌</option>';
            if (wizardReposList) wizardReposList.innerHTML = '<div class="no-data" style="color: var(--danger-color);">Repoları yükləmək alınmadı ❌</div>';
        }
    } catch (e) {
        console.error(e);
        if (repoSelect) repoSelect.innerHTML = '<option value="">Bağlantı xətası ❌</option>';
        if (settingsRepoSelect) settingsRepoSelect.innerHTML = '<option value="">Bağlantı xətası ❌</option>';
        if (wizardReposList) wizardReposList.innerHTML = '<div class="no-data" style="color: var(--danger-color);">Bağlantı xətası ❌</div>';
    }
}

async function handleRepoSelectChange() {
    const repoSelect = document.getElementById('app-repo-select');
    const selectedRepoName = repoSelect.value;
    const branchSelect = document.getElementById('app-branch-select');

    if (!selectedRepoName) {
        branchSelect.innerHTML = '<option value="main">main</option>';
        return;
    }

    branchSelect.innerHTML = '<option value="">Budaqlar yüklənir...</option>';
    const token = githubToken;

    try {
        const res = await fetch(`https://api.github.com/repos/${selectedRepoName}/branches`, {
            headers: token ? { 'Authorization': `token ${token}` } : {}
        });

        if (res.ok) {
            const branches = await res.json();
            branchSelect.innerHTML = branches.map(b => `<option value="${b.name}">${b.name}</option>`).join('');

            const hasMain = branches.some(b => b.name === 'main');
            const hasMaster = branches.some(b => b.name === 'master');
            if (hasMain) {
                branchSelect.value = 'main';
            } else if (hasMaster) {
                branchSelect.value = 'master';
            }
        } else {
            branchSelect.innerHTML = '<option value="main">main (yüklənmədi)</option>';
        }
    } catch (e) {
        console.error(e);
        branchSelect.innerHTML = '<option value="main">main (xəta)</option>';
    }
}

// Dynamic Environment Variables Builder (Koyeb-style)
function addEnvVarRow(key = '', val = '') {
    const container = document.getElementById('env-vars-container');
    const row = document.createElement('div');
    row.className = 'env-var-row';
    row.style.display = 'flex';
    row.style.gap = '0.5rem';
    row.style.marginBottom = '0.5rem';
    row.style.alignItems = 'center';

    row.innerHTML = `
        <input type="text" placeholder="Açar (Key)" class="env-key"  style="flex: 1; padding: 0.6rem 0.8rem; font-size: 0.85rem;" required>
        <input type="text" placeholder="Dəyər (Value)" class="env-value"  style="flex: 2; padding: 0.6rem 0.8rem; font-size: 0.85rem;" required>
        <button type="button" onclick="this.parentElement.remove()" style="background: transparent; border: none; color: var(--danger-color); font-size: 1.2rem; cursor: pointer; padding: 0 0.5rem; transition: transform 0.2s;" onmouseover="this.style.transform='scale(1.2)'" onmouseout="this.style.transform='scale(1)'">✕</button>
    `;
    container.appendChild(row);
}

function resetEnvVarsContainer() {
    const container = document.getElementById('env-vars-container');
    if (container) {
        container.innerHTML = '';
        addEnvVarRow(); // Add one default empty row
    }
}

// Dynamic Environment Variables Builder for Settings Tab
function addSettingsEnvVarRow(key = '', val = '') {
    const container = document.getElementById('settings-env-vars-container');
    if (!container) return;
    const row = document.createElement('div');
    row.className = 'env-var-row-settings';

    const keyInput = document.createElement('input');
    keyInput.type = 'text';
    keyInput.className = 'env-key uc-mono';
    keyInput.placeholder = 'Açar (Key)';
    keyInput.value = key;
    keyInput.required = true;
    keyInput.setAttribute('aria-label', 'ENV açar');
    keyInput.spellcheck = false;

    const valInput = document.createElement('input');
    valInput.type = 'password';
    valInput.className = 'env-value uc-mono';
    valInput.placeholder = 'Dəyər (Value)';
    valInput.autocomplete = 'new-password';
    valInput.value = val;
    valInput.required = true;
    valInput.setAttribute('aria-label', 'ENV dəyər');

    const eyeSvg = '<svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M2 12s3-7 10-7 10 7 10 7-3 7-10 7-10-7-10-7Z"/><circle cx="12" cy="12" r="3"/></svg>';
    const eyeOffSvg = '<svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M9.88 9.88a3 3 0 1 0 4.24 4.24"/><path d="M10.73 5.08A10.43 10.43 0 0 1 12 5c7 0 10 7 10 7a13.16 13.16 0 0 1-1.67 2.68"/><path d="M6.61 6.61A13.526 13.526 0 0 0 2 12s3 7 10 7a9.74 9.74 0 0 0 5.39-1.61"/><line x1="2" y1="2" x2="22" y2="22"/></svg>';
    const copySvg = '<svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="9" y="9" width="13" height="13" rx="2"/><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"/></svg>';
    const checkSvg = '<svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round"><polyline points="20 6 9 17 4 12"/></svg>';
    const delSvg = '<svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><line x1="18" y1="6" x2="6" y2="18"/><line x1="6" y1="6" x2="18" y2="18"/></svg>';

    const makeCopyField = (input, label) => {
        const wrap = document.createElement('div');
        wrap.className = 'uc-env-field';
        const copyBtn = document.createElement('button');
        copyBtn.type = 'button';
        copyBtn.className = 'uc-env-copy-btn';
        copyBtn.title = label;
        copyBtn.setAttribute('aria-label', label);
        copyBtn.innerHTML = copySvg;
        let resetTimer;
        copyBtn.onclick = async (e) => {
            e.preventDefault();
            e.stopPropagation();
            const text = input.value;
            if (!text) return;
            let ok = false;
            try {
                if (navigator.clipboard && window.isSecureContext) {
                    await navigator.clipboard.writeText(text);
                    ok = true;
                }
            } catch (_) {}
            if (!ok) {
                try {
                    const ta = document.createElement('textarea');
                    ta.value = text;
                    ta.setAttribute('readonly', '');
                    ta.style.cssText = 'position:fixed;left:-9999px;top:0;opacity:0';
                    document.body.appendChild(ta);
                    ta.select();
                    ok = document.execCommand('copy');
                    ta.remove();
                } catch (_) {}
            }
            if (ok) {
                copyBtn.innerHTML = checkSvg;
                copyBtn.classList.add('is-copied');
                clearTimeout(resetTimer);
                resetTimer = setTimeout(() => {
                    copyBtn.innerHTML = copySvg;
                    copyBtn.classList.remove('is-copied');
                }, 1400);
            }
        };
        wrap.append(input, copyBtn);
        return wrap;
    };

    const keyWrap = makeCopyField(keyInput, 'Açarı kopyala');
    keyWrap.classList.add('is-key');
    const valWrap = makeCopyField(valInput, 'Dəyəri kopyala');
    valWrap.classList.add('is-val');

    const toggle = document.createElement('button');
    toggle.type = 'button';
    toggle.className = 'uc-env-icon-btn';
    toggle.title = 'Göstər / gizlət';
    toggle.setAttribute('aria-label', 'ENV · Göstər / gizlət');
    toggle.innerHTML = eyeSvg;
    toggle.onclick = () => {
        const show = valInput.type === 'password';
        valInput.type = show ? 'text' : 'password';
        toggle.innerHTML = show ? eyeOffSvg : eyeSvg;
        toggle.setAttribute('aria-pressed', String(show));
    };

    const removeBtn = document.createElement('button');
    removeBtn.type = 'button';
    removeBtn.className = 'uc-env-icon-btn is-del';
    removeBtn.title = 'Sil';
    removeBtn.setAttribute('aria-label', 'ENV sətirini sil');
    removeBtn.innerHTML = delSvg;
    removeBtn.onclick = () => {
        row.remove();
        if (typeof settingsStatus === 'function') settingsStatus();
    };

    row.append(keyWrap, valWrap, toggle, removeBtn);
    container.appendChild(row);
}

function populateSettingsEnvVars(envString) {
    const container = document.getElementById('settings-env-vars-container');
    if (!container) return;
    container.innerHTML = '';
    if (!envString) {
        addSettingsEnvVarRow(); // default empty row
        return;
    }
    const lines = envString.split(/\r?\n/);
    lines.forEach(line => {
        const parts = line.split('=');
        if (parts.length >= 2) {
            const key = parts[0].trim();
            const val = parts.slice(1).join('=');
            if (key) addSettingsEnvVarRow(key, val);
        }
    });
    if (container.children.length === 0) {
        addSettingsEnvVarRow();
    }
}

function getSettingsEnvVarsString() {
    const container = document.getElementById('settings-env-vars-container');
    if (!container) return '';
    const rows = container.querySelectorAll('.env-var-row-settings');
    const vars = [];
    rows.forEach(row => {
        const key = row.querySelector('.env-key').value.trim();
        const val = row.querySelector('.env-value').value;
        if (key) {
            vars.push(`${key}=${val}`);
        }
    });
    return vars.join('\n');
}
