// Concurrency and lifecycle guards for deploy terminal
let currentTerminalSessionId = 0;
let currentLogAbortController = null;
let isFetchingLogs = false;
let isLogPollingActive = false;
let lastCommittedLog = '';
let currentLogOffset = 0;
let currentLogRevision = null;
let accumulatedDeployLogs = '';
let currentDeploymentFinishedAt = null;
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
        updateDeploymentStages('');
        const statusDot = document.getElementById('stream-status-dot');
        if (statusDot) {
            statusDot.innerText = (window.mdI18n ? (statusDot.setAttribute("data-i18n", "ui.29"), window.mdI18n.t("ui.29")) : 'Başladılır...');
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
                    statusDot.innerText = (window.mdI18n ? (statusDot.setAttribute("data-i18n", "ui.28"), window.mdI18n.t("ui.28")) : 'Növbədə gözləyir');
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
                statusDot.removeAttribute('data-i18n');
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
    currentDeploymentFinishedAt = null;
    currentDeploymentStatus = null;

    // Reset all stages to pending on start
    updateDeploymentStages('');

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
            if (sDot) { sDot.removeAttribute('data-i18n'); sDot.innerText = 'Yayım yoxdur'; }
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
                currentDeploymentFinishedAt = latest.finished_at || null;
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
                updateDeploymentStages(accumulatedDeployLogs || '', latest.has_more ? null : latest.status);

                if (latest.has_more) {
                    // Böyük loq və ya ləğv/bitmə son hissəsi qalanda dərhal qalan delta hissəsini çək
                    scheduleFastDrain = true;
                } else if (isDoneStatus) {
                    if (currentTerminalSessionId === sessionId) {
                        stopLogPolling();
                    }
                    if (typeof loadApplications === 'function') loadApplications();
                    if (cBtn) cBtn.style.display = 'none';
                    const badgeEl = document.getElementById('last-update-badge');
                    const dotEl = document.getElementById('stream-status-dot');
                    const sBanner = document.getElementById('stuck-warning-banner');
                    if (sBanner) sBanner.style.display = 'none';
                    if (badgeEl) {
                        badgeEl.innerText = getDeploymentTotalTime();
                    }
                    if (dotEl) {
                        if (latest.status === 'success') {
                            dotEl.innerText = (window.mdI18n ? (dotEl.setAttribute("data-i18n", "ui.32"), window.mdI18n.t("ui.32")) : 'Tamamlandı ✅');
                            dotEl.style.color = 'var(--success-color)';
                            const linkBtn = document.getElementById('deploy-app-link-btn');
                            if (linkBtn) linkBtn.style.display = 'inline-block';
                        } else if (latest.status === 'cancelled' || latest.status === 'failed') {
                            setPipelineText(dotEl, latest.status === 'cancelled' ? 'ui.55' : 'pipeline.error',
                                latest.status === 'cancelled' ? 'Ləğv edildi' : 'Xəta');
                            dotEl.style.color = latest.status === 'cancelled' ? '#f59e0b' : 'var(--danger-color)';
                        } else if (latest.status === 'stopped') {
                            dotEl.innerText = (window.mdI18n ? (dotEl.setAttribute("data-i18n", "ui.33"), window.mdI18n.t("ui.33")) : 'Dayandırıldı ⚪');
                            dotEl.style.color = '#757575';
                        } else {
                            dotEl.innerText = (window.mdI18n ? (dotEl.setAttribute("data-i18n", "ui.34"), window.mdI18n.t("ui.34")) : 'Dayandırıldı ❌');
                            dotEl.style.color = 'var(--danger-color)';
                        }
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
                            dotEl.innerText = (window.mdI18n ? (dotEl.setAttribute("data-i18n", "ui.28"), window.mdI18n.t("ui.28")) : 'Növbədə gözləyir');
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

function parseSqliteUtcDate(value) {
    if (!value) return null;
    const iso = value.trim().replace(' ', 'T');
    const date = new Date(/(?:Z|[+-]\d\d:\d\d)$/i.test(iso) ? iso : iso + 'Z');
    return Number.isNaN(date.getTime()) ? null : date;
}

function getDeploymentTotalTime() {
    const start = parseSqliteUtcDate(currentDeploymentCreatedAt);
    const live = ['queued', 'building', 'deploying'].includes(currentDeploymentStatus);
    const end = parseSqliteUtcDate(currentDeploymentFinishedAt) || (live ? new Date() : null);
    if (!start || !end || end < start) return '';
    const seconds = Math.floor((end - start) / 1000);
    const mm = Math.floor(seconds / 60) % 60;
    const parts = [mm, seconds % 60];
    if (seconds >= 3600) parts.unshift(Math.floor(seconds / 3600));
    return (window.mdI18n?.t('pipeline.duration') || 'Müddət') + ' ' +
        parts.map(part => String(part).padStart(2, '0')).join(':');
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
            const updated = window.mdI18n?.t('pipeline.updated') || 'Son yeniləmə';
            const clock = new Date(lastUpdateTime).toTimeString().slice(0, 8);
            badge.innerText = [updated + ' ' + clock, getDeploymentTotalTime()].filter(Boolean).join(' · ');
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
function setPipelineText(el, key, fallback) {
    if (!el) return;
    el.setAttribute('data-i18n', key);
    el.textContent = window.mdI18n?.t(key) || fallback;
}

// Match controller markers only, not Docker build output like "#7 [2/5] COPY".
function deploymentStageStates(logText, status) {
    let current = /^(?:Connecting to server|\[0\/5\])/m.test(logText) ? 1 : 0;
    for (const match of logText.matchAll(/^\[([1-5])\/5\]\s/gm)) {
        current = Math.max(current, Number(match[1]));
    }
    const image = /^\[2\/5\] Registry |^\[3\/5\] Docker build mərhələsi keçildi/m.test(logText);
    const closed = ['failed', 'cancelled', 'stopped'].includes(status);
    return [1, 2, 3, 4, 5].map(step => {
        if (step === 3 && image && (current >= 3 || status === 'success')) return 'skipped';
        if (status === 'success' || step < current) return 'done';
        if (step === current) {
            if (status === 'failed') return 'error';
            return closed ? 'cancelled' : 'running';
        }
        return closed ? 'skipped' : 'waiting';
    });
}

function updateDeploymentStages(logText, deployStatus = null) {
    const captions = {
        waiting: 'Gözlənilir', running: 'İcra olunur', done: 'Tamamlandı',
        skipped: 'Buraxıldı', cancelled: 'Ləğv edildi', error: 'Xəta'
    };
    const icons = {
        waiting: '<circle cx="10" cy="10" r="5"/>',
        skipped: '<path d="M5 10h10"/>',
        cancelled: '<rect x="5" y="5" width="10" height="10" rx="2"/>'
    };
    deploymentStageStates(logText, deployStatus).forEach((state, index) => {
        const el = document.getElementById('stage-' + (index + 1));
        if (!el) return;
        const icon = el.querySelector('.stage-icon');
        if (el.dataset.state === state && icon.firstElementChild) return;
        const live = el.dataset.state === 'running';
        el.dataset.state = state;
        if (state === 'done' || state === 'error') {
            // History shows the resting frame. Only a live stage plays the outcome.
            const result = document.createElement('span');
            result.className = 'md-stage-result' + (live ? ' is-playing' : '');
            icon.replaceChildren(result);
        } else {
            icon.innerHTML = state === 'running' ? '<span class="md-loader"></span>' :
                '<svg viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">' + icons[state] + '</svg>';
        }
        setPipelineText(el.querySelector('.stage-desc'), state === 'cancelled' ? 'ui.55' : 'pipeline.' + state, captions[state]);
    });
}

function stopLogPolling() {
    if (updateBadgeTimer) { clearInterval(updateBadgeTimer); updateBadgeTimer = null; }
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
