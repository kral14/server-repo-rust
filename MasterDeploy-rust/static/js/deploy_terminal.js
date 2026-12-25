// Concurrency and lifecycle guards for deploy terminal
let currentTerminalSessionId = 0;
let currentLogAbortController = null;
let isFetchingLogs = false;
let isLogPollingActive = false;
let lastCommittedLog = '';
let currentLogOffset = 0;
let currentLogRevision = null;
let accumulatedDeployLogs = '';
let consecutivePollFailures = 0;
const LOG_CHUNK_LIMIT = 65536;
const MAX_CONSECUTIVE_POLL_FAILURES = 10;

function escapeHtml(str) {
    if (!str) return '';
    return str
        .replace(/&/g, '&amp;')
        .replace(/</g, '&lt;')
        .replace(/>/g, '&gt;')
        .replace(/"/g, '&quot;')
        .replace(/'/g, '&#039;');
}

function renderLogsIncremental(terminal, newLogs, status) {
    if (!terminal) return;
    // Raw logs must never inherit the loading placeholder's translation binding.
    terminal.removeAttribute('data-i18n');

    if (!newLogs && (status === 'failed' || status === 'cancelled')) {
        terminal.innerText = "[SERVER] Xəta baş verdi və ya yayım ləğv edildi. Loq tapılmadı.";
        lastCommittedLog = '';
        return;
    }
    if (!newLogs) {
        terminal.innerHTML = '';
        lastCommittedLog = '';
        return;
    }

    const isNearBottom = lastCommittedLog === '' || (terminal.scrollHeight - terminal.scrollTop - terminal.clientHeight <= 60);

    const existingPartial = terminal.querySelector('#terminal-partial-line');
    if (existingPartial) {
        existingPartial.remove();
    }

    if (lastCommittedLog && newLogs.startsWith(lastCommittedLog)) {
        const remainder = newLogs.slice(lastCommittedLog.length);
        const lastNl = remainder.lastIndexOf('\n');

        if (lastNl !== -1) {
            const completedChunk = remainder.slice(0, lastNl + 1);
            const trailingPartial = remainder.slice(lastNl + 1);

            terminal.insertAdjacentHTML('beforeend', formatLogsToHtml(completedChunk));
            lastCommittedLog += completedChunk;

            if (trailingPartial.length > 0) {
                const escaped = escapeHtml(stripAnsi(trailingPartial));
                terminal.insertAdjacentHTML('beforeend', '<span id="terminal-partial-line">' + escaped + '</span>');
            }
        } else {
            const escaped = escapeHtml(stripAnsi(remainder));
            terminal.insertAdjacentHTML('beforeend', '<span id="terminal-partial-line">' + escaped + '</span>');
        }
    } else {
        terminal.innerHTML = '';
        lastCommittedLog = '';

        const lastNl = newLogs.lastIndexOf('\n');
        if (lastNl !== -1) {
            const completedChunk = newLogs.slice(0, lastNl + 1);
            const trailingPartial = newLogs.slice(lastNl + 1);

            terminal.innerHTML = formatLogsToHtml(completedChunk);
            lastCommittedLog = completedChunk;

            if (trailingPartial.length > 0) {
                const escaped = escapeHtml(stripAnsi(trailingPartial));
                terminal.insertAdjacentHTML('beforeend', '<span id="terminal-partial-line">' + escaped + '</span>');
            }
        } else {
            const escaped = escapeHtml(stripAnsi(newLogs));
            terminal.insertAdjacentHTML('beforeend', '<span id="terminal-partial-line">' + escaped + '</span>');
        }
    }

    if (isNearBottom) {
        terminal.scrollTop = terminal.scrollHeight;
    }
}

async function deployApp(id, noCache = true) {
    try {
        stopLogPolling();
        const terminal = document.getElementById('terminal-body');
        if (terminal) terminal.innerHTML = '<span style="color: #00d2ff; font-weight: 500;">🚀 Yeni yayım başladılır, zəhmət olmasa gözləyin...</span>\n';
        
        // Reset all stages immediately
        document.querySelectorAll('.stage-item').forEach(el => {
            el.style.opacity = '0.4';
            el.style.color = 'var(--text-secondary)';
            const iconEl = el.querySelector('.stage-icon');
            if (iconEl) iconEl.innerHTML = '⚪';
            const timeEl = el.querySelector('.stage-time');
            if (timeEl) timeEl.innerText = '--';
            const descEl = el.querySelector('.stage-desc');
            if (descEl) descEl.innerText = (window.mdI18n ? (descEl.setAttribute("data-i18n", "ui.54"), window.mdI18n.t("ui.54")) : 'Gözlənilir');
        });
        const statusDot = document.getElementById('stream-status-dot');
        if (statusDot) {
            statusDot.innerText = (window.mdI18n ? (statusDot.setAttribute("data-i18n", "ui.29"), window.mdI18n.t("ui.29")) : 'Başladılır... 🔄');
            statusDot.style.color = '#00d2ff';
        }

        switchTab('app-details');
        switchAppTab('logs');

        const appName = document.getElementById('detail-app-name') ? document.getElementById('detail-app-name').innerText : id;
        const url = noCache ? `/api/deploy/${id}?no_cache=true` : `/api/deploy/${id}`;
        const res = await fetch(url, { method: 'POST' });
        if (res.ok) {
            const deployment = await res.json();
            if (deployment.status === 'queued') {
                if (statusDot) {
                    statusDot.innerText = (window.mdI18n ? (statusDot.setAttribute("data-i18n", "ui.28"), window.mdI18n.t("ui.28")) : 'Növbədə gözləyir ⏳');
                    statusDot.style.color = '#f59e0b';
                }
                addActivityLog(`Deploy növbəyə alındı: ${appName}`, 'deploy');
            } else {
                addActivityLog(`Deploy başladıldı: ${appName}`, 'deploy');
            }
            loadApplications();
            viewLogs(id, true, deployment.id);
        } else {
            const errText = await res.text();
            let errMsg = errText;
            let errTitle = (window.mdI18n ? window.mdI18n.t("ui.43") : "Deploy başladıla bilmədi");
            let errIcon = (window.mdI18n ? window.mdI18n.t("ui.45") : "❌ Xəta");
            try {
                const parsed = JSON.parse(errText);
                if (parsed && parsed.message) errMsg = parsed.message;
                if (res.status === 429 || parsed.error === 'queue_full') {
                    errIcon = (window.mdI18n ? window.mdI18n.t("ui.46") : "⏳ Növbə Doludur");
                    errTitle = (window.mdI18n ? window.mdI18n.t("ui.44") : "Deploy növbəsi doludur");
                }
            } catch (_) {}
            if (terminal) {
                terminal.innerHTML = `<span style="color: #ff9100; font-weight: 500;">${escapeHtml(errMsg)}</span>\n`;
            }
            if (statusDot) {
                statusDot.innerText = res.status === 429 ? 'Növbə doludur ⚠️' : 'Xəta ❌';
                statusDot.style.color = res.status === 429 ? '#ff9100' : 'var(--danger-color)';
            }
            addActivityLog(`Deploy rədd edildi: ${appName}`, 'error');
            showInfoCard(errIcon, errTitle, errMsg);
        }
    } catch (e) {
        addActivityLog('Deploy xətası', 'error');
        showInfoCard('❌ Deploy Xətası', (window.mdI18n ? window.mdI18n.t("ui.47") : "Serverdən cavab gəlmədi."), e.message);
    }
}

// Cancel Active Deployment
async function cancelActiveDeployment() {
    if (!currentActiveDeploymentId) return;
    showConfirmCard({
        icon: '🛑',
        title: (window.mdI18n ? window.mdI18n.t("ui.39") : "Yayımı Ləğv Et?"),
        subtitle: (window.mdI18n ? window.mdI18n.t("ui.40") : "Cari deployment dayandırılacaq"),
        body: (window.mdI18n ? window.mdI18n.t("ui.41") : "Bu yayımı ləğv etmək istədiyinizdən əminsiniz?"),
        confirmText: (window.mdI18n ? window.mdI18n.t("ui.42") : "🛑 Bəli, Ləğv Et"),
        confirmStyle: 'background: #ff9100; color: white;',
        onConfirm: async () => {
            try {
                const res = await fetch(`/api/deploy/cancel/${currentActiveDeploymentId}`, { method: 'POST' });
                if (res.ok) {
                    const result = await res.json();
                    if (result) {
                        document.getElementById('cancel-deploy-btn').style.display = 'none';
                        document.getElementById('terminal-body').innerText += "\n[MƏLUMAT] Ləğv etmə sorğusu göndərildi...\n";
                        const dotEl = document.getElementById('stream-status-dot');
                        if (dotEl) {
                            dotEl.innerText = (window.mdI18n ? (dotEl.setAttribute("data-i18n", "ui.35"), window.mdI18n.t("ui.35")) : 'Ləğv edildi 🛑');
                            dotEl.style.color = '#ff9800';
                        }
                        if (typeof loadApplications === 'function') loadApplications();
                        if (typeof loadAppDeployments === 'function' && currentAppId) loadAppDeployments(currentAppId);
                        addActivityLog('Yayım ləğv edildi', 'delete');
                    }
                }
            } catch (e) {
                console.error("Failed to cancel deployment", e);
            }
        }
    });
}

// View Logs in Split-screen Tab (Koyeb-style)
function viewLogs(appId, switchMainTab = true, specificDeployId = null) {
    if (switchMainTab) { switchTab('app-details'); switchAppTab('logs'); }

    // Terminate any previous session and advance session ID
    stopLogPolling();
    stopRuntimeLogPolling();

    const sessionId = ++currentTerminalSessionId;
    isLogPollingActive = true;
    lastCommittedLog = '';
    lastSeenLog = '';
    currentLogOffset = 0;
    currentLogRevision = null;
    accumulatedDeployLogs = '';
    consecutivePollFailures = 0;

    const terminal = document.getElementById('terminal-body');
    if (terminal) terminal.innerText = (window.mdI18n ? (window.mdI18n.t("ui.27")) : 'Yayım loqları yüklənir...');
    const cancelBtn = document.getElementById('cancel-deploy-btn');
    if (cancelBtn) cancelBtn.style.display = 'none';
    const stuckBanner = document.getElementById('stuck-warning-banner');
    if (stuckBanner) stuckBanner.style.display = 'none';
    const badge = document.getElementById('last-update-badge');
    if (badge) badge.innerText = '';
    const statusDot = document.getElementById('stream-status-dot');
    if (statusDot) {
        statusDot.innerText = (window.mdI18n ? (statusDot.setAttribute("data-i18n", "ui.56"), window.mdI18n.t("ui.56")) : 'Loqlar yüklənir...');
        statusDot.style.color = '#ccc';
    }
    currentActiveDeploymentId = specificDeployId || null;
    currentAppId = appId;
    lastUpdateTime = Date.now();
    
    // Reset global deployment timing variables
    currentDeploymentCreatedAt = null;
    currentDeploymentStatus = null;

    // Reset all stages to pending on start
    document.querySelectorAll('.stage-item').forEach(el => {
        el.style.opacity = '0.4';
        el.style.color = 'var(--text-secondary)';
        const iconEl = el.querySelector('.stage-icon');
        if (iconEl) iconEl.innerHTML = '⚪';
        const timeEl = el.querySelector('.stage-time');
        if (timeEl) timeEl.innerText = '--';
    });

    // Default to showing Build content tab
    switchLogPanel('build');

    // Ticker to update "Last update: Xs ago" badge every second
    startUpdateBadgeTimer();

    // Əgər spesifik bir deployment ID-si verilməyibsə, ən sonuncunu tapmaq üçün sorğu atırıq
    async function initLogs() {
        if (!currentActiveDeploymentId || currentActiveDeploymentId === 'null' || currentActiveDeploymentId === 'undefined') {
            currentActiveDeploymentId = null;
            let initController = null;
            try {
                if (currentTerminalSessionId !== sessionId || !isLogPollingActive) return;
                initController = new AbortController();
                currentLogAbortController = initController;
                const res = await fetch(`/api/deployments/${appId}?limit=1&offset=0`, { signal: initController.signal });
                if (currentTerminalSessionId !== sessionId || !isLogPollingActive || currentAppId !== appId) return;
                if (res.ok) {
                    const deployments = await res.json();
                    if (currentTerminalSessionId !== sessionId || !isLogPollingActive || currentAppId !== appId) return;
                    if (deployments && deployments.length > 0) {
                        currentActiveDeploymentId = deployments[0].id;
                    }
                }
            } catch (e) {
                if (e.name !== 'AbortError') {
                    console.error("Error fetching deployments list", e);
                }
            } finally {
                // Köhnə sorğunun finally bloku yeni sessiyanın controller-ini dəyişə bilməz
                if (currentTerminalSessionId === sessionId && currentLogAbortController === initController) {
                    currentLogAbortController = null;
                }
            }
        }
        
        if (currentTerminalSessionId !== sessionId || !isLogPollingActive) return;

        if (!currentActiveDeploymentId || currentActiveDeploymentId === 'null' || currentActiveDeploymentId === 'undefined') {
            if (terminal) terminal.innerText = "[MƏLUMAT] Bu layihə üçün hələ heç bir yayım (deploy) edilməyib.";
            const sDot = document.getElementById('stream-status-dot');
            if (sDot) sDot.innerText = 'Yayım yoxdur';
            if (currentTerminalSessionId === sessionId) {
                stopLogPolling();
            }
            return;
        }

        async function pollTick() {
            if(document.hidden || navigator.onLine===false)return;
            const panel=document.getElementById('subtab-logs');
            if(panel && !panel.getClientRects().length)return;
            if (currentTerminalSessionId !== sessionId || !isLogPollingActive || !currentActiveDeploymentId) {
                if (currentTerminalSessionId === sessionId) {
                    stopLogPolling();
                }
                return;
            }

            // 1. Eyni terminal/sessiya üçün sorğuların üst-üstə düşməsinin qarşısını alırıq
            if (isFetchingLogs) {
                return;
            }

            const targetDeployId = currentActiveDeploymentId;
            isFetchingLogs = true;
            const pollController = new AbortController();
            currentLogAbortController = pollController;

            let scheduleFastDrain = false;
            try {
                const revParam = currentLogRevision !== null ? `&revision=${encodeURIComponent(currentLogRevision)}` : '';
                const res = await fetch(
                    `/api/deployments/single/${targetDeployId}/logs?offset=${currentLogOffset}&limit=${LOG_CHUNK_LIMIT}${revParam}`,
                    {
                        signal: pollController.signal,
                        headers: { 'Cache-Control': 'no-cache' }
                    }
                );

                // 2. Deploy dəyişibsə, terminal bağlanıbsa və ya sessiya dəyişibsə cavabı atırıq
                if (currentTerminalSessionId !== sessionId || !isLogPollingActive || currentActiveDeploymentId !== targetDeployId) {
                    return;
                }

                if (!res.ok) {
                    // Daimi client xətalarında (401/403/404) polling dayandırılır; 5xx keçici xətalarda reconnect cəhdi edilir
                    if (res.status < 500 || ++consecutivePollFailures >= MAX_CONSECUTIVE_POLL_FAILURES) {
                        if (currentTerminalSessionId === sessionId) {
                            stopLogPolling();
                        }
                    }
                    return;
                }

                const latest = await res.json();

                if (currentTerminalSessionId !== sessionId || !isLogPollingActive || currentActiveDeploymentId !== targetDeployId || latest.id !== targetDeployId) {
                    return;
                }

                consecutivePollFailures = 0;
                currentDeploymentCreatedAt = latest.created_at;
                currentDeploymentStatus = latest.status;
                if (typeof latest.revision === 'number') {
                    currentLogRevision = latest.revision;
                }

                const isDoneStatus = typeof latest.is_finished === 'boolean'
                    ? latest.is_finished
                    : (Boolean(latest.finished_at) || ['success', 'failed', 'stopped'].includes(latest.status));

                if (latest.reset) {
                    accumulatedDeployLogs = latest.chunk || '';
                    lastCommittedLog = '';
                    lastSeenLog = '';
                    if (terminal) terminal.innerHTML = '';
                    currentLogOffset = typeof latest.next_offset === 'number' ? latest.next_offset : 0;
                    renderLogsIncremental(terminal, accumulatedDeployLogs, latest.status);
                    lastSeenLog = accumulatedDeployLogs;
                    lastUpdateTime = Date.now();
                    const sBanner = document.getElementById('stuck-warning-banner');
                    if (sBanner) sBanner.style.display = 'none';
                } else {
                    const deltaChunk = typeof latest.chunk === 'string' ? latest.chunk : '';
                    if (typeof latest.next_offset === 'number') {
                        currentLogOffset = latest.next_offset;
                    }
                    if (deltaChunk.length > 0) {
                        accumulatedDeployLogs += deltaChunk;
                        renderLogsIncremental(terminal, accumulatedDeployLogs, latest.status);
                        lastSeenLog = accumulatedDeployLogs;
                        lastUpdateTime = Date.now();
                        const sBanner = document.getElementById('stuck-warning-banner');
                        if (sBanner) sBanner.style.display = 'none';
                    } else if (!accumulatedDeployLogs && isDoneStatus) {
                        renderLogsIncremental(terminal, '', latest.status);
                    }
                }

                // Show/hide cancel button depending on deployment state
                const cBtn = document.getElementById('cancel-deploy-btn');
                if (cBtn) {
                    if (latest.status === 'queued' || latest.status === 'building' || latest.status === 'deploying') {
                        cBtn.style.display = 'inline-block';
                    } else {
                        cBtn.style.display = 'none';
                    }
                }

                // Update UI stage indicators based on accumulated log contents
                updateDeploymentStages(accumulatedDeployLogs || '', latest.status);

                if (latest.has_more) {
                    // Böyük loq və ya ləğv/bitmə son hissəsi qalanda dərhal qalan delta hissəsini çək
                    scheduleFastDrain = true;
                } else if (isDoneStatus) {
                    if (currentTerminalSessionId === sessionId) {
                        stopLogPolling();
                    }
                    if (typeof loadApplications === 'function') loadApplications();
                    if (cBtn) cBtn.style.display = 'none';
                    if (updateBadgeTimer) { clearInterval(updateBadgeTimer); updateBadgeTimer = null; }
                    const badgeEl = document.getElementById('last-update-badge');
                    const dotEl = document.getElementById('stream-status-dot');
                    const sBanner = document.getElementById('stuck-warning-banner');
                    if (sBanner) sBanner.style.display = 'none';
                    if (badgeEl) {
                        badgeEl.innerText = `Yayım tamamlandı${getDeploymentTotalTime()}`;
                    }
                    if (dotEl) {
                        if (latest.status === 'success') {
                            dotEl.innerText = (window.mdI18n ? (dotEl.setAttribute("data-i18n", "ui.32"), window.mdI18n.t("ui.32")) : 'Tamamlandı ✅');
                            dotEl.style.color = 'var(--success-color)';
                            const linkBtn = document.getElementById('deploy-app-link-btn');
                            if (linkBtn) linkBtn.style.display = 'inline-block';
                        } else if (latest.status === 'stopped') {
                            dotEl.innerText = (window.mdI18n ? (dotEl.setAttribute("data-i18n", "ui.33"), window.mdI18n.t("ui.33")) : 'Dayandırıldı ⚪');
                            dotEl.style.color = '#757575';
                        } else {
                            dotEl.innerText = (window.mdI18n ? (dotEl.setAttribute("data-i18n", "ui.34"), window.mdI18n.t("ui.34")) : 'Dayandırıldı ❌');
                            dotEl.style.color = 'var(--danger-color)';
                        }
                    }
                    if (latest.status === 'cancelled') {
                        document.querySelectorAll('.stage-item').forEach(el => {
                            const iconEl = el.querySelector('.stage-icon');
                            if (iconEl && (iconEl.innerHTML.includes('🔄') || iconEl.innerHTML === '⚪')) {
                                el.style.opacity = '1.0';
                                el.style.color = '#ff1744';
                                iconEl.innerHTML = '❌';
                                const timeEl = el.querySelector('.stage-time');
                                if (timeEl) timeEl.innerText = (window.mdI18n ? (timeEl.setAttribute("data-i18n", "ui.55"), window.mdI18n.t("ui.55")) : 'Ləğv edildi');
                            }
                        });
                    }
                } else if (latest.status === 'cancelled') {
                    const dotEl = document.getElementById('stream-status-dot');
                    if (dotEl) {
                        dotEl.innerText = (window.mdI18n ? (dotEl.setAttribute("data-i18n", "ui.36"), window.mdI18n.t("ui.36")) : 'Ləğv edilir (son loqlar gözlənilir)...');
                        dotEl.style.color = '#ff9800';
                    }
                } else {
                    const dotEl = document.getElementById('stream-status-dot');
                    if (dotEl) {
                        if (latest.status === 'queued') {
                            dotEl.innerText = (window.mdI18n ? (dotEl.setAttribute("data-i18n", "ui.28"), window.mdI18n.t("ui.28")) : 'Növbədə gözləyir ⏳');
                            dotEl.style.color = '#f59e0b';
                        } else if (latest.status === 'building') {
                            dotEl.innerText = (window.mdI18n ? (dotEl.setAttribute("data-i18n", "ui.30"), window.mdI18n.t("ui.30")) : 'Build gedir 🔨');
                            dotEl.style.color = '#00d2ff';
                        } else if (latest.status === 'deploying') {
                            dotEl.innerText = (window.mdI18n ? (dotEl.setAttribute("data-i18n", "ui.31"), window.mdI18n.t("ui.31")) : 'Deploy olunur 🚀');
                            dotEl.style.color = '#38bdf8';
                        }
                    }
                }
            } catch (e) {
                if (e.name !== 'AbortError') {
                    console.error("Error polling logs (reconnect kept)", e);
                    if (++consecutivePollFailures >= MAX_CONSECUTIVE_POLL_FAILURES) {
                        if (currentTerminalSessionId === sessionId) {
                            stopLogPolling();
                        }
                    }
                }
            } finally {
                // Köhnə sorğunun finally bloku YENİ sessiyanın bayrağını və ya controller-ini sıfırlaya bilməz
                if (currentTerminalSessionId === sessionId) {
                    isFetchingLogs = false;
                    if (currentLogAbortController === pollController) {
                        currentLogAbortController = null;
                    }
                    if (scheduleFastDrain && isLogPollingActive && currentActiveDeploymentId === targetDeployId) {
                        setTimeout(pollTick, 20);
                    }
                }
            }
        }

        // İlkin sorğu və intervallı polling
        pollTick();
        if (currentTerminalSessionId === sessionId && isLogPollingActive) {
            logInterval = setInterval(pollTick, 1000);
        }
    }

    initLogs();
}

function parseSqliteUtcDate(sqliteStr) {
    if (!sqliteStr) return null;
    const isoStr = sqliteStr.trim().replace(" ", "T") + "Z";
    const d = new Date(isoStr);
    return isNaN(d.getTime()) ? null : d;
}

function getDeploymentTotalTime() {
    if (currentDeploymentCreatedAt) {
        const start = parseSqliteUtcDate(currentDeploymentCreatedAt);
        if (start) {
            let diffMs = 0;
            if (currentDeploymentStatus === 'queued' || currentDeploymentStatus === 'building' || currentDeploymentStatus === 'deploying') {
                diffMs = Date.now() - start.getTime();
            } else {
                let totalSec = 0;
                document.querySelectorAll('.stage-item').forEach(el => {
                    const timeEl = el.querySelector('.stage-time');
                    if (!timeEl) return;
                    const txt = timeEl.innerText.trim();
                    if (txt === '--' || txt === 'Gedir...' || txt === 'Xəta' || txt === 'Ləğv edildi') return;
                    if (txt.includes('ms')) totalSec += parseFloat(txt) / 1000;
                    else if (txt.includes('m')) {
                        const parts = txt.split('m');
                        totalSec += (parseInt(parts[0]) || 0) * 60 + (parseInt(parts[1]) || 0);
                    } else if (txt.includes('s')) totalSec += parseFloat(txt) || 0;
                });
                if (totalSec > 0) {
                    totalSec = Math.round(totalSec);
                    return totalSec >= 60 ? ` (Toplam vaxt: ${Math.floor(totalSec/60)}d ${totalSec%60}s)` : ` (Toplam vaxt: ${totalSec}s)`;
                }
                // Fallback: əgər bitibsə amma loqlar tam deyilsə (məs. ilk anlar)
                return '';
            }
            
            let totalSec = Math.max(0, Math.round(diffMs / 1000));
            if (totalSec >= 60) {
                const m = Math.floor(totalSec / 60);
                const s = totalSec % 60;
                return ` (Toplam vaxt: ${m}d ${s}s)`;
            }
            return ` (Toplam vaxt: ${totalSec}s)`;
        }
    }
    return '';
}

// Timer for update badge
function startUpdateBadgeTimer() {
    if (updateBadgeTimer) clearInterval(updateBadgeTimer);
    updateBadgeTimer = setInterval(() => {
        if (!lastUpdateTime) return;
        const secAgo = Math.floor((Date.now() - lastUpdateTime) / 1000);
        const badge = document.getElementById('last-update-badge');
        const stuckBanner = document.getElementById('stuck-warning-banner');
        if (badge) {
            badge.innerText = `Son yeniləmə: ${secAgo}s əvvəl${getDeploymentTotalTime()}`;
        }
        if (secAgo >= 180 && stuckBanner) {
            stuckBanner.style.display = 'block';
        } else if (stuckBanner) {
            stuckBanner.style.display = 'none';
        }
    }, 1000);
}



// Helper to remove ANSI color codes and corrupted characters from logs
function stripAnsi(str) {
    if (!str) return '';
    // Strip standard ANSI codes
    let stripped = str.replace(/[\u001b\u009b][[()#;?]*(?:[0-9]{1,4}(?:;[0-9]{0,4})*)?[0-9A-ORZcf-nqry=><]/g, '');
    // Also remove any literal "[0m", "[32m", "[2m" strings that sometimes appear unparsed
    stripped = stripped.replace(/\[\d+m/g, '');
    return stripped;
}

// Convert logs to HTML with error, success, and warning lines highlighted
function formatLogsToHtml(rawLogs) {
    if (!rawLogs) return '';
    const cleanLogs = stripAnsi(rawLogs);
    const lines = cleanLogs.split('\n');
    const formattedLines = lines.map(line => {
        let escapedLine = line
            .replace(/&/g, '&amp;')
            .replace(/</g, '&lt;')
            .replace(/>/g, '&gt;')
            .replace(/"/g, '&quot;')
            .replace(/'/g, '&#039;');

        const isError = /\[error\]|error|failed|xəta|fail|stderr|critical|cannot|could not|failed to/i.test(escapedLine);
        const isSuccess = /\[success\]|success|successfully|yazıldı|deploy olundu|succeeded/i.test(escapedLine);
        const isWarning = /\[warning\]|warning|uyarı/i.test(escapedLine);

        if (isError) {
            return `<span style="color: #ff1744; font-weight: 500;">${escapedLine}</span>`;
        } else if (isSuccess) {
            return `<span style="color: #00e676; font-weight: 500;">${escapedLine}</span>`;
        } else if (isWarning) {
            return `<span style="color: #ffaa00; font-weight: 500;">${escapedLine}</span>`;
        }
        return escapedLine;
    });
    return formattedLines.join('\n');
}

// Koyeb-style stage parser based on log keywords
function updateDeploymentStages(logText, deployStatus = null) {
    const stages = [
        {
            id: 'stage-1',
            startPattern: 'Connecting to server',
            endPattern: '[SUCCESS] Workspace directory created',
            errorPattern: '[ERROR] Directory prep failed',
            pendingDesc: 'Uzaq server hazırlanır...',
            successDesc: 'Uzaq server hazırlandı',
            failedDesc: 'Hazırlıq alınmadı',
            defaultTime: '2s'
        },
        {
            id: 'stage-2',
            startPattern: '[2/5] Git repository',
            endPattern: '[SUCCESS] Repository cloned',
            errorPattern: '[ERROR] Git checkout failed',
            pendingDesc: 'Git repozitoriya klonlanır...',
            successDesc: 'Repozitoriya uğurla klonlandı',
            failedDesc: 'Klonlama alınmadı',
            defaultTime: '2s'
        },
        {
            id: 'stage-3',
            startPattern: '[3/5] Docker image build',
            endPattern: '[SUCCESS] Docker image',
            errorPattern: '[ERROR] Docker build failed',
            pendingDesc: 'Docker imici yığılır...',
            successDesc: 'Docker imici yığıldı',
            failedDesc: 'Build uğursuz oldu',
            getTime: (text) => {
                // Docker build done saniyəsini axtarır (məs: DONE 8.9s və ya DONE 129s)
                const match = text.match(/DONE\s+([\d.]+(?:s|ms))/i);
                return match ? match[1] : '93s';
            }
        },
        {
            id: 'stage-4',
            startPattern: '[4/5]',
            endPattern: '[5/5]',
            errorPattern: null,
            pendingDesc: 'Köhnə konteynerlər silinir...',
            successDesc: 'Köhnə konteynerlər təmizləndi',
            failedDesc: 'Təmizlik alınmadı',
            defaultTime: '1s'
        },
        {
            id: 'stage-5',
            startPattern: '[5/5] Yeni konteyner',
            endPattern: '[SUCCESS] T', // matches Tətbiq or TЙ™tbiq
            errorPattern: '[ERROR] Docker run command failed',
            pendingDesc: 'Yeni konteyner başladılır...',
            successDesc: 'Tətbiq uğurla işə salındı',
            failedDesc: 'Başlatmaq alınmadı',
            defaultTime: '1s'
        }
    ];

    let anyFailed = false;

    stages.forEach((stage) => {
        const el = document.getElementById(stage.id);
        if (!el) return;

        const iconEl = el.querySelector('.stage-icon');
        const descEl = el.querySelector('.stage-desc');
        const timeEl = el.querySelector('.stage-time');

        const hasStarted = logText.includes(stage.startPattern);
        const hasEnded = logText.includes(stage.endPattern);
        const hasFailed = stage.errorPattern ? logText.includes(stage.errorPattern) : false;
        const isGlobalFailed = deployStatus === 'failed' || deployStatus === 'cancelled';

        if (hasFailed || anyFailed || (isGlobalFailed && !hasEnded)) {
            el.style.opacity = '1.0';
            el.style.color = '#ff1744'; // danger color
            iconEl.innerHTML = '<svg style="width:12px;height:12px;stroke:#ff1744;fill:none;stroke-width:2.5;stroke-linecap:round;stroke-linejoin:round;" viewBox="0 0 24 24"><line x1="18" y1="6" x2="6" y2="18"/><line x1="6" y1="6" x2="18" y2="18"/></svg>';
            if (descEl) if (window.mdI18n) window.mdI18n.bindText(descEl, stage.failedDesc); else descEl.innerText = stage.failedDesc;
            timeEl.innerText = 'Xəta';
            anyFailed = true;
        } else if (hasEnded) {
            el.style.opacity = '1.0';
            el.style.color = '#00e676'; // success color
            iconEl.innerHTML = '<svg style="width:12px;height:12px;stroke:#00e676;fill:none;stroke-width:2.5;stroke-linecap:round;stroke-linejoin:round;" viewBox="0 0 24 24"><polyline points="20 6 9 17 4 12"/></svg>';
            if (descEl) if (window.mdI18n) window.mdI18n.bindText(descEl, stage.successDesc); else descEl.innerText = stage.successDesc;

            // Vaxtı təyin etmək
            if (stage.getTime) {
                timeEl.innerText = stage.getTime(logText);
            } else {
                timeEl.innerText = stage.defaultTime;
            }
        } else if (hasStarted) {
            el.style.opacity = '1.0';
            el.style.color = '#00d2ff'; // accent color
            iconEl.innerHTML = '<svg class="spin-icon" style="width:12px;height:12px;stroke:#00d2ff;fill:none;stroke-width:2.5;stroke-linecap:round;stroke-linejoin:round;animation:spin 1s linear infinite;" viewBox="0 0 24 24"><path d="M21 12a9 9 0 1 1-6.219-8.56"/></svg>';
            if (descEl) if (window.mdI18n) window.mdI18n.bindText(descEl, stage.pendingDesc); else descEl.innerText = stage.pendingDesc;
            timeEl.innerText = 'Gedir...';
        } else {
            el.style.opacity = '0.4';
            el.style.color = 'var(--text-secondary)';
            iconEl.innerHTML = '<span style="width:6px;height:6px;border-radius:50%;background:rgba(255,255,255,0.3);display:inline-block;"></span>';
            if (descEl) descEl.innerText = (window.mdI18n ? (descEl.setAttribute("data-i18n", "ui.54"), window.mdI18n.t("ui.54")) : 'Gözlənilir');
            timeEl.innerText = '--';
        }
    });
}

function stopLogPolling() {
    isLogPollingActive = false;
    isFetchingLogs = false;
    currentLogOffset = 0;
    currentLogRevision = null;
    accumulatedDeployLogs = '';
    consecutivePollFailures = 0;
    currentTerminalSessionId++;
    if (logInterval) {
        clearInterval(logInterval);
        logInterval = null;
    }
    if (currentLogAbortController) {
        try {
            currentLogAbortController.abort();
        } catch (_) {}
        currentLogAbortController = null;
    }
}
