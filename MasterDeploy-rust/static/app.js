let githubToken = '';
let currentDeploymentCreatedAt = null;
let currentDeploymentStatus = null;
let globalApps = [];
let deletionLogsCache = {};

// Deploy növü seçimindən asılı olaraq sahələri gizlədib-göstərir
// prefix: 'app' | 'settings' | 'wiz'
function toggleDeployTypeFields(prefix) {
    const deployType = document.getElementById(`${prefix}-deploy-type`)?.value;
    const imageInputs = document.getElementById(`${prefix}-image-inputs`);
    const gitWrapper = document.getElementById(`${prefix}-git-section-wrapper`);

    if (!deployType) return;

    const buildModeGroup = document.getElementById(`${prefix}-build-mode-group`);
    const buildCtxGroup = document.getElementById(`${prefix}-build-context-group`);
    if (deployType === 'image') {
        if (imageInputs) imageInputs.style.display = 'block';
        if (gitWrapper) gitWrapper.style.display = 'none';
        if (buildModeGroup) buildModeGroup.style.display = 'none';
        if (buildCtxGroup) buildCtxGroup.style.display = 'none';
    } else {
        if (imageInputs) imageInputs.style.display = 'none';
        if (gitWrapper) gitWrapper.style.display = 'block';
        if (buildModeGroup) buildModeGroup.style.display = '';
        if (buildCtxGroup) buildCtxGroup.style.display = '';
    }
}

// Keep browser entries small: only identifiers, never field values or credentials.
let mdHistoryReady=false;
let mdPopSequence=0;
let mdRestoringRoute=false;
function recordView(tab, sub=null, replace=false) {
    if (!mdHistoryReady || mdRestoringRoute || !Object.hasOwn(tabFilesMap,tab)) return;
    const id=tab==='app-details' ? sessionStorage.getItem('active_app_id') : null;
    if(tab==='app-details' && !id) return;
    const view={tab,id,sub};
    const prev=history.state?.mdView;
    if(prev && prev.tab===tab && prev.id===id && prev.sub===sub) return;
    history[replace?'replaceState':'pushState']({...history.state,mdView:view},'');
}
window.addEventListener('md:session-end',()=>{mdHistoryReady=false;mdPopSequence++;});
function recordActiveView(replace=false){
    const tab=sessionStorage.getItem('active_tab')||'dashboard';
    recordView(tab,tab==='app-details'?sessionStorage.getItem('active_app_subtab')||'overview':null,replace);
}
window.addEventListener('popstate', async event=>{
    const view=event.state?.mdView;
    if(!mdHistoryReady || !view || !Object.hasOwn(tabFilesMap,view.tab)) return;
    const seq=++mdPopSequence;
    mdRestoringRoute=true;
    try {
        if(view.tab==='app-details' && view.id){
            const panel=document.getElementById('tab-app-details');
            if(panel?.dataset.renderedProject===view.id && !panel.inert){
                await switchTab(view.tab);
            } else {
                await openAppDetails(view.id,false);
            }
            if(seq===mdPopSequence && sessionStorage.getItem('active_tab')===view.tab &&
                document.getElementById('tab-app-details')?.dataset.renderedProject===view.id)
                switchAppTab(view.sub);
        } else await switchTab(view.tab);
    } finally {
        if(seq===mdPopSequence){
            mdRestoringRoute=false;
            recordActiveView(true);
        }
    }
});

    if (sessionStorage.getItem('active_tab') === 'app-details') {
        const dashboard = document.getElementById('tab-dashboard');
        if (dashboard) dashboard.style.display = 'none';
    }
    // Fail-safe: if tab restore fails or switches to dashboard, unhide smoothly
    setTimeout(() => document.documentElement.classList.remove('md-restoring-tab'), 1200);

// Store only UI positions, never form values, log text or credentials.
window.addEventListener('pagehide', () => {
    if(!mdHistoryReady)return;
    const panel = document.querySelector('#tab-app-details.active');
    const id = panel?.dataset.renderedProject;
    if (!id || panel.inert || id !== sessionStorage.getItem('active_app_id')) return;
    const tab = panel.querySelector('.subtab-btn.active')?.dataset.subtab;
    const section = [...panel.querySelectorAll('#subtab-settings .accordion-content')]
        .find(el => el.style.display && el.style.display !== 'none');
    sessionStorage.setItem('md.project.view', JSON.stringify({
        id, tab, section:section?.id, gateway:!!panel.querySelector('#gateway-panel[open]'),
        live:!!panel.querySelector('#btn-show-live.active'),
        top:panel.querySelector('.subtab-content.active')?.scrollTop || 0,
        panelTop:panel.scrollTop
    }));
});

// One foreground lifecycle per browser tab. Never replay mutations on reconnect.
function mdCanPoll() {
    return window._mdAuthenticated === true && !document.hidden && navigator.onLine !== false;
}
function mdViewVisible(id) {
    const el=document.getElementById(id);
    return mdCanPoll() && !!el?.getClientRects().length && !el.closest('.minimized');
}
let resumeTimer;
function syncForeground(event) {
    clearTimeout(resumeTimer);
    if (!mdCanPoll() || event.type==='pagehide' || event.type==='md:session-end') {
        stopStatsCycle();
        stopRuntimeLogPolling();
        stopRuntimeStatusPolling();
        stopOverviewDeploymentsPolling();
        pauseActivityPolling();
        return;
    }
    resumeTimer=setTimeout(async()=>{
        if (!mdCanPoll()) return;
        if (activityLogsState.isStreaming && mdViewVisible('activity-log-modal')) {
            window.mdApiCache?.invalidate(['/api/activity-logs']);
            resumeActivityPolling();
        }
        if (mdViewVisible('tab-applications')) scheduleStatsCycle(0);
        if (!mdHistoryReady) return;
        // A watchdog form contains editable values. Its own save/refresh controls own them.
        const editingWatchdog=mdViewVisible('tab-background-services') && currentBgSubTab==='watchdog';
        if (!editingWatchdog) await refreshCurrentView();
    },120);
}
document.addEventListener('visibilitychange',syncForeground);
for (const event of ['offline','online','pagehide','md:session-end']) window.addEventListener(event,syncForeground);
window.addEventListener('pageshow',e=>{if(e.persisted)syncForeground(e)});

// Refresh data in place. Never re-enter navigation or form initialization.
const pendingViewRefreshes = new Map();
async function refreshVisibleData(tab, project, sequence) {
    const cache = window.mdApiCache;
    if (['dashboard','applications','servers'].includes(tab)) {
        cache?.invalidate(['/api/servers']);
        if (tab === 'servers') return loadServers({manual:true});
        cache?.invalidate(['/api/applications']);
        return loadApplications({manual:true});
    }
    if (tab === 'app-details' && project) {
        const response = await fetch('/api/applications/'+encodeURIComponent(project), {cache:'no-store'});
        if (!response.ok) throw Error('HTTP '+response.status);
        const latest = await response.json();
        if (sequence !== currentAppDetailsRequestSeq || project !== currentAppDetailsId ||
            !document.querySelector('#tab-app-details.active') || latest.id !== project) return;
        renderRuntimeStatusState(latest);
        if (latest.status_checking) scheduleRuntimeStatusPoll(project,sequence);
        if (document.querySelector('#subtab-overview.active')) return loadAppDeployments(project);
        if (document.querySelector('#subtab-logs.active #btn-show-live.active')) return fetchRuntimeLogs(project);
        return;
    }
    if (tab === 'keys-tokens') {
        await Promise.all([loadSshKeys(),loadLocalSshKey(),loadGithubTokenStatus()]);
        filterCoolifyKeys();
    } else if (tab === 'background-services') {
        if (currentBgSubTab === 'autodeploy') return loadAutoDeployCenter(true);
        if (currentBgSubTab === 'watchdog') return loadBackgroundServicesSettings();
        if (currentBgSubTab === 'logs') return loadBackgroundActivityLogs();
    }
}

function refreshCurrentView() {
    const active = document.querySelector('.main-content > .tab-section.active, .main-content > [id^="tab-"].active');
    if (!active) return;
    const tab = active.id.slice(4);
    const project = active.dataset.renderedProject;
    const seq = tab === 'app-details' ? currentAppDetailsRequestSeq : 0;
    const key = [tab,project,seq].join(':');
    if (pendingViewRefreshes.has(key)) return pendingViewRefreshes.get(key);
    const btn = document.getElementById('md-refresh-data');
    btn?.setAttribute('aria-busy','true');
    const plugins = document.getElementById('plugins-modal');
    const work = (plugins?.getClientRects().length && typeof loadPlugins === 'function'
        ? loadPlugins() : refreshVisibleData(tab,project,seq)).catch(() => {
        if (active.classList.contains('active') && active.dataset.renderedProject === project)
            showToast('Yeniləmə alınmadı. Yenidən yoxlayın.', 'error');
    }).finally(() => {
        pendingViewRefreshes.delete(key);
        if (!pendingViewRefreshes.size) btn?.removeAttribute('aria-busy');
    });
    pendingViewRefreshes.set(key,work);
    return work;
}

// Keep native hard reload shortcuts available.
document.addEventListener('keydown', event => {
    if (!mdHistoryReady || event.defaultPrevented || event.altKey || event.shiftKey || event.isComposing) return;
    if ((event.key === 'F5' && !event.ctrlKey && !event.metaKey) ||
        ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'r')) {
        event.preventDefault();
        if (!event.repeat) refreshCurrentView();
    }
});

// Support previously compiled dashboard templates during the rollout.
document.addEventListener('DOMContentLoaded', () => {
    const btn = document.querySelector('#md-refresh-data, .topbar-action-btn[onclick*="location.reload"]');
    if (!btn) return;
    btn.id='md-refresh-data';
    btn.removeAttribute('onclick');
    btn.onclick=refreshCurrentView;
    btn.addEventListener('mousedown', e=>e.preventDefault());
});

function navigationRetry(text, retry) {
    const container = document.querySelector('.main-content');
    if (!container) return;
    document.getElementById('md-navigation-retry')?.remove();
    const notice = document.createElement('div');
    notice.id = 'md-navigation-retry';
    notice.setAttribute('role','status');
    notice.textContent = text + ' ';
    const button = document.createElement('button');
    button.className = 'btn btn-secondary';
    button.textContent = 'Yenidən yoxla';
    button.onclick = retry;
    notice.append(button);
    container.prepend(notice);
}

async function resumeProject(appId) {
    const sub = sessionStorage.getItem('active_app_subtab') || 'overview';
    let view;
    try { view = JSON.parse(sessionStorage.getItem('md.project.view')); } catch {}
    await openAppDetails(appId, false);
    const panel = document.getElementById('tab-app-details');
    if (currentAppDetailsId !== appId || sessionStorage.getItem('active_tab') !== 'app-details' ||
        panel?.dataset.renderedProject !== appId || panel.inert) return;
    switchAppTab(sub);
    if (view?.id !== appId || view.tab !== sub) return;
    const gateway = document.getElementById('gateway-panel');
    if (gateway && view.gateway) gateway.open = true;
    if (sub === 'settings' && view.section) {
        const navBtn = document.querySelector(`#subtab-settings .sv-nav button[aria-controls="${view.section}"]`);
        if (navBtn) {
            navBtn.click();
        } else {
            const section = document.getElementById(view.section);
            if (section?.matches('#subtab-settings .accordion-content') && section.style.display === 'none')
                section.previousElementSibling?.click();
        }
    }
    document.documentElement.classList.remove('md-restoring-tab');
    if (sub === 'logs' && view.live) switchLogPanel('live');
    const content = panel.querySelector('.subtab-content.active');
    if (content) content.scrollTop = view.top || 0;
    panel.scrollTop = view.panelTop || 0;
}

document.addEventListener('DOMContentLoaded', async () => {
    try {
    if (typeof ensureModalsLoaded === 'function') ensureModalsLoaded();
    initTabs();
    const isAuthenticated = typeof window.checkSystemAuthStatus === 'function'
        ? await window.checkSystemAuthStatus()
        : true;

    if (isAuthenticated) {
        const initialTab = sessionStorage.getItem('active_tab');
        const initialLoads = [];
        if (initialTab !== 'servers') initialLoads.push(loadServers());
        if (initialTab !== 'applications') initialLoads.push(loadApplications());
        window.mdDashboardReady = Promise.allSettled(initialLoads);
        loadGithubToken();
        fetchAppVersion();
        if (typeof initSystemUpdates === 'function') initSystemUpdates();

    } else if (document.getElementById('md-dashboard-page')) {
        navigationRetry('Sessiyanı yoxlamaq mümkün olmadı.', async () => {
            if (!await window.checkSystemAuthStatus()) return;
            const tab=sessionStorage.getItem('active_tab');
            const id=sessionStorage.getItem('active_app_id');
            if (tab==='app-details' && id) return resumeProject(id);
            await switchTab(Object.hasOwn(tabFilesMap,tab) ? tab : 'dashboard');
            await refreshCurrentView();
        });
    }
    resetEnvVarsContainer();

    // Topbar Kontekstual Axtarış Qutusunun Tənzimlənməsi (Brauzer şifrə/login avtodoldurmasından 100% azad)
    const searchInp = document.getElementById('topbar-context-search');
    if (searchInp) {
        if (!Object.getOwnPropertyDescriptor(searchInp, 'value')) {
            Object.defineProperty(searchInp, 'value', {
                get() {
                    return (this.innerText || '').replace(/[\r\n]+/g, ' ').trim();
                },
                set(val) {
                    this.innerText = val || '';
                    if (!val) this.innerHTML = '';
                    const clearBtn = document.getElementById('topbar-search-clear-btn');
                    if (clearBtn) clearBtn.style.display = val ? 'block' : 'none';
                },
                configurable: true
            });
        }
        if (!Object.getOwnPropertyDescriptor(searchInp, 'placeholder')) {
            Object.defineProperty(searchInp, 'placeholder', {
                get() {
                    return this.getAttribute('data-placeholder') || '';
                },
                set(val) {
                    this.setAttribute('data-placeholder', val || '');
                },
                configurable: true
            });
        }

        // İlkin təmizlik
        searchInp.value = '';

        // İstifadəçi daxilində yazdıqda dərhal axtarış işə düşsün
        searchInp.addEventListener('input', () => {
            const val = searchInp.value;
            if (!val) searchInp.innerHTML = '';
            if (typeof onHeaderContextSearch === 'function') {
                onHeaderContextSearch(val);
            }
        });

        // Enter basıldıqda yeni sətir yaratmasın
        searchInp.addEventListener('keydown', (e) => {
            if (e.key === 'Enter') {
                e.preventDefault();
                searchInp.blur();
            }
        });

        // Kopyalanıb yapışdırıldıqda yalnız sadə mətn kimi qəbul etsin
        searchInp.addEventListener('paste', (e) => {
            e.preventDefault();
            const text = (e.clipboardData || window.clipboardData).getData('text');
            document.execCommand('insertText', false, text);
        });

        // Əlavə qoruyucu timer: kənar avtodoldurma cəhdi olarsa silinsin
        let killCount = 0;
        const killTimer = setInterval(() => {
            if (searchInp.value.includes('@')) {
                searchInp.value = '';
                if (typeof onHeaderContextSearch === 'function') onHeaderContextSearch('');
            }
            killCount++;
            if (killCount > 30) clearInterval(killTimer);
        }, 80);
    }

    // Inject Taskbar / Footer
    const taskbar = document.createElement('div');
    taskbar.id = 'desktop-taskbar';
    taskbar.style.cssText = `
        position: fixed; bottom: 10px; left: 10px; right: 10px; height: 36px; 
        background: rgba(30, 30, 30, 0.85); backdrop-filter: blur(12px); 
        border: 1px solid #333; border-radius: 8px; display: flex; align-items: center; 
        justify-content: space-between; padding: 0 20px; z-index: 10000; 
        box-shadow: 0 4px 20px rgba(0,0,0,0.3);
    `;
    taskbar.innerHTML = `
        <div id="taskbar-windows" style="display: flex; gap: 8px; align-items: center; flex: 1; overflow-x: auto;"></div>
        <div style="font-size: 0.8rem; color: #888; display: flex; align-items: center; gap: 15px; font-family: monospace;">
            <span id="footer-time">00:00:00</span>
        </div>
    `;
    document.body.appendChild(taskbar);

    setInterval(() => {
        const timeEl = document.getElementById('footer-time');
        if (timeEl) {
            timeEl.innerText = new Date().toLocaleTimeString();
        }
    }, 1000);

    // Restore active tab immediately
    if (isAuthenticated) {
        const tab = sessionStorage.getItem('active_tab');
        const activeTab = Object.hasOwn(tabFilesMap, tab) ? tab : 'dashboard';
        const appId = sessionStorage.getItem('active_app_id');
        if (activeTab === 'app-details' && appId) {
            await resumeProject(appId);
        } else {
            await switchTab(activeTab === 'app-details' ? 'applications' : activeTab);
        }
        // A saved desktop window must not cover the project on reload.
        mdHistoryReady=true;
        recordActiveView(true);
        await restoreDesktopWindowsState();
    }

    } finally {
        clearTimeout(window.mdRestoreTimeout);
        if (document.documentElement.classList.contains('md-restoring')) {
            void document.body.offsetHeight;
            document.documentElement.classList.remove('md-restoring');
        }
    }

    // Sidebar Collapse / Expand Toggle Logic (İki dəfə kliklədikdə açılır / yığılır)
    const sidebar = document.getElementById('app-sidebar');
    if (sidebar) {
        const isCollapsed = localStorage.getItem('sidebar_collapsed') === 'true';
        if (isCollapsed) {
            sidebar.classList.add('collapsed');
            document.documentElement.classList.add('sidebar-is-collapsed');
        }

        sidebar.addEventListener('dblclick', () => {
            sidebar.classList.toggle('collapsed');
            const nowCollapsed = sidebar.classList.contains('collapsed');
            localStorage.setItem('sidebar_collapsed', nowCollapsed ? 'true' : 'false');
            document.documentElement.classList.toggle('sidebar-is-collapsed', nowCollapsed);
            if (typeof showToast === 'function') {
                showToast(nowCollapsed ? 'Menyu yığıldı (Yalnız ikonlar) ◀' : 'Menyu genişləndirildi ▶', 'info');
            }
        });
    }



    // Theme Toggle Logic
    const themeBtn = document.getElementById('theme-toggle-btn');
    if (themeBtn) {
        updateThemeUI();
        themeBtn.addEventListener('click', () => {
            const currentTheme = document.documentElement.getAttribute('data-theme');
            const newTheme = currentTheme === 'light' ? 'dark' : 'light';
            document.documentElement.setAttribute('data-theme', newTheme);
            localStorage.setItem('theme', newTheme);
            updateThemeUI();
        });
    }
});

function updateThemeUI() {
    const theme = document.documentElement.getAttribute('data-theme');
    const icon = document.getElementById('theme-icon');
    const btn = document.getElementById('theme-toggle-btn');
    const text = document.getElementById('theme-text');
    if (theme === 'light') {
        if (icon) icon.innerHTML = '<i data-lucide="moon" style="width: 14px; height: 14px; color: #38bdf8;"></i>';
        if (text) text.innerText = 'Qara Tema';
        if (btn) btn.title = 'Qara Temaya keç';
    } else {
        if (icon) icon.innerHTML = '<i data-lucide="sun" style="width: 14px; height: 14px; color: #fbbf24;"></i>';
        if (text) text.innerText = 'Açıq Tema';
        if (btn) btn.title = 'Açıq Temaya keç';
    }
    if (window.lucide && typeof lucide.createIcons === 'function') {
        lucide.createIcons();
    }
}

window.addEventListener('md:language-changed', () => {
    const activeTab = sessionStorage.getItem('active_tab') || 'dashboard';
    const tr = (k, fb) => (window.mdI18n ? window.mdI18n.t(k) : fb);
    const tabNamesMap = {
        'dashboard': tr('nav.dashboard', 'Dashboard'),
        'servers': tr('nav.servers', 'Serverlər'),
        'applications': tr('nav.apps', 'Layihələr'),
        'background-services': tr('nav.autodeployShort', 'Auto-Deploy'),
        'keys-tokens': tr('nav.keysShort', 'Açarlar'),
        'app-details': 'Layihə Detalları'
    };
    const topbarBadge = document.getElementById('topbar-active-title');
    if (topbarBadge) topbarBadge.innerText = tabNamesMap[activeTab] || activeTab;
});

async function fetchAppVersion() {
    try {
        const res = await fetch('/api/version');
        if (res.ok) {
            const data = await res.json();
            const el = document.getElementById('app-version');
            if (el && data.version) {
                const localVersion = data.version;
                // Yalnız versiya mətnini göstər, kliklenebilir et
                // Badge məntiqi initSystemUpdates() tərəfindən idarə olunur
                el.innerHTML = `<span id="version-text" onclick="openSystemUpdateModal()" style="cursor:pointer; text-decoration:underline; text-underline-offset:3px;" title="Versiyalara bax">v${localVersion}</span> <span id="version-badge"></span>`;
            }
        }
    } catch (e) {
        // silently ignore
    }
}

function copyTerminalLogs(elementId) {
    const el = document.getElementById(elementId);
    if (!el) return;
    const text = el.innerText || el.textContent;

    function showSuccess() {
        const btn = document.getElementById('copy-logs-btn');
        if (btn) {
            const orig = btn.innerHTML;
            btn.innerHTML = '✅ Kopyalandı!';
            btn.style.color = 'var(--success-color)';
            setTimeout(() => {
                btn.innerHTML = orig;
                btn.style.color = 'var(--text-secondary)';
            }, 2000);
        }
    }

    if (navigator.clipboard && navigator.clipboard.writeText) {
        navigator.clipboard.writeText(text).then(showSuccess).catch(() => fallbackCopy(text));
    } else {
        fallbackCopy(text);
    }

    function fallbackCopy(text) {
        const ta = document.createElement('textarea');
        ta.value = text;
        ta.style.position = 'fixed';
        ta.style.left = '-9999px';
        document.body.appendChild(ta);
        ta.select();
        try {
            document.execCommand('copy');
            showSuccess();
        } catch (e) {
            console.error('Copy failed', e);
        }
        document.body.removeChild(ta);
    }
}

// Tab Switching Logic (Orijinal Tam Səhifə Rejimi)
function initTabs() {
    const navButtons = document.querySelectorAll('.nav-btn');

    navButtons.forEach(btn => {
        const targetTab = btn.getAttribute('data-tab');
        if (!targetTab) return; // Skip buttons without data-tab (like modal triggers)

        btn.addEventListener('click', () => {
            switchTab(targetTab);
        });
    });
}

const loadedTabs = new Set(['dashboard']);
const tabFilesMap = {
    'dashboard': 'dashboard.html',
    'servers': 'servers.html',
    'keys-tokens': 'keys_tokens.html',
    'applications': 'applications.html',
    'app-details': 'app_details.html',
    'background-services': 'background_services.html'
};

async function ensureTabLoaded(tabId) {
    if (document.getElementById(`tab-${tabId}`)) return true;
    const fileName = tabFilesMap[tabId];
    if (!fileName) return false;

    try {
        const resp = await fetch(`/tabs/${fileName}?v=${Date.now()}`);
        if (!resp.ok) throw new Error(`Status ${resp.status}`);
        const html = await resp.text();
        const main = document.querySelector('.main-content');
        if (main) {
            if (document.getElementById('tab-' + tabId)) return true;
            main.insertAdjacentHTML('beforeend', html);
            loadedTabs.add(tabId);
            if (window.mdI18n) {
                window.mdI18n.apply(main);
            }
            if (window.lucide && typeof lucide.createIcons === 'function') {
                lucide.createIcons();
            }
            return true;
        }
    } catch (e) {
        console.error(`Tab yüklənərkən xəta (${tabId}):`, e);
    }
    return false;
}

let navigationSequence = 0;
async function switchTab(tabId) {
    const sequence = ++navigationSequence;
    if (tabId === 'autodeploy') {
        tabId = 'background-services';
    }
    sessionStorage.setItem('active_tab', tabId);

    // Əgər həmin tab hazırda pəncərə daxilindədirsə, pəncərəni bağlayıb əsas səhifəyə qaytarırıq
    const winId = 'win-' + tabId;
    if (typeof closeModal === 'function') {
        closeModal(winId);
    }
    const targetSection = document.getElementById(`tab-${tabId}`);
    const mainContent = document.querySelector('.main-content');
    if (targetSection && mainContent && targetSection.parentElement !== mainContent) {
        mainContent.appendChild(targetSection);
    }

    // Update nav buttons active state
    document.querySelectorAll('.nav-btn').forEach(btn => {
        if (btn.getAttribute('data-tab') === tabId) {
            btn.classList.add('active');
        } else {
            btn.classList.remove('active');
        }
    });

    // Update topbar quick-nav chips active state
    const tr = (k, fb) => (window.mdI18n ? window.mdI18n.t(k) : fb);
    const tabNamesMap = {
        'dashboard': tr('nav.dashboard', 'Dashboard'),
        'servers': tr('nav.servers', 'Serverlər'),
        'applications': tr('nav.apps', 'Layihələr'),
        'background-services': tr('nav.autodeployShort', 'Auto-Deploy'),
        'keys-tokens': tr('nav.keysShort', 'Açarlar'),
        'app-details': 'Layihə Detalları'
    };
    const activeTitle = tabNamesMap[tabId] || tabId;
    const topbarBadge = document.getElementById('topbar-active-title');
    if (topbarBadge) topbarBadge.innerText = activeTitle;

    document.querySelectorAll('.topbar-nav-chip').forEach(chip => {
        if (chip.getAttribute('data-topbar-tab') === tabId) {
            chip.classList.add('active');
        } else {
            chip.classList.remove('active');
        }
    });

    // Remove initial tab lock if present
    const initLock = document.getElementById('initial-tab-lock');
    if (initLock) initLock.remove();

    // Ensure tab content is loaded
    const loaded = await ensureTabLoaded(tabId);
    if (sequence !== navigationSequence) return;
    if (!loaded) {
        navigationRetry('Bölmə yüklənmədi. Bağlantını yoxlayın.', () => switchTab(tabId));
        return;
    }

    document.getElementById('md-navigation-retry')?.remove();
    // Update tab sections visibility
    document.querySelectorAll('.main-content > .tab-section').forEach(section => {
        section.classList.remove('active');
        section.style.setProperty('display', 'none', 'important');
    });

    const activeSec = document.getElementById(`tab-${tabId}`);
    if (activeSec && activeSec.parentElement === mainContent) {
        activeSec.classList.add('active');
        activeSec.style.setProperty('display', 'flex', 'important');
        activeSec.style.setProperty('flex-direction', 'column', 'important');
        activeSec.style.setProperty('flex', '1', 'important');
        activeSec.style.setProperty('min-height', '0', 'important');
    }

    if(tabId!=='app-details') recordView(tabId);
    if (mdViewVisible('tab-applications')) scheduleStatsCycle(250);
    else stopStatsCycle();
    if (!mdViewVisible('tab-app-details')){
        stopOverviewDeploymentsPolling();
        stopRuntimeStatusPolling();
        stopRuntimeLogPolling();
    }
    let tabLoading;
    // Trigger tab-specific loaders
    if (tabId === 'background-services') {
        if (typeof switchBgSubTab === 'function') {
            const savedBgSub = sessionStorage.getItem('active_bg_subtab') || (typeof currentBgSubTab !== 'undefined' ? currentBgSubTab : 'autodeploy');
            tabLoading = switchBgSubTab(savedBgSub);
        }
    } else {
        if (tabId === 'applications') {
            if (typeof loadApplications === 'function') tabLoading = loadApplications();
        } else if (tabId === 'servers') {
            if (typeof loadServers === 'function') tabLoading = loadServers();
        } else if (tabId === 'keys-tokens') {
            if (typeof initKeysTokens === 'function') tabLoading = initKeysTokens();
        }
    }

    // Update Context Search Placeholder & re-apply current search if active
    if (typeof updateHeaderSearchPlaceholder === 'function') {
        updateHeaderSearchPlaceholder(tabId);
    }
    const curSearchVal = document.getElementById('topbar-context-search')?.value;
    if (curSearchVal && typeof onHeaderContextSearch === 'function') {
        setTimeout(() => onHeaderContextSearch(curSearchVal), 150);
    }

    if (window.lucide && typeof lucide.createIcons === 'function') {
        lucide.createIcons();
    }
    if (document.documentElement.classList.contains('md-restoring')) {
        await (tabId === 'dashboard' ? window.mdDashboardReady : tabLoading);
    }
}

window.addEventListener('md:language-changed', () => {
    const activeTab = sessionStorage.getItem('active_tab') || 'dashboard';
    const tr = (k, fb) => (window.mdI18n ? window.mdI18n.t(k) : fb);
    const tabNamesMap = {
        'dashboard': tr('nav.dashboard', 'Dashboard'),
        'servers': tr('nav.servers', 'Serverlər'),
        'applications': tr('nav.apps', 'Layihələr'),
        'background-services': tr('nav.autodeployShort', 'Auto-Deploy'),
        'keys-tokens': tr('nav.keysShort', 'Açarlar'),
        'app-details': 'Layihə Detalları'
    };
    const topbarBadge = document.getElementById('topbar-active-title');
    if (topbarBadge) topbarBadge.innerText = tabNamesMap[activeTab] || activeTab;
});

// ==========================================================================
// Qlobal Kontekstual Axtarış Sistemi (Header Search Bar)
// ==========================================================================
function onHeaderContextSearch(query) {
    const q = (query || '').trim().toLowerCase();
    const clearBtn = document.getElementById('topbar-search-clear-btn');
    if (clearBtn) {
        clearBtn.style.display = q ? 'block' : 'none';
    }

    const activeTab = sessionStorage.getItem('active_tab') || 'dashboard';

    // 1. Arxa Plan və Auto-Deploy (background-services)
    if (activeTab === 'background-services') {
        const bgSub = sessionStorage.getItem('active_bg_subtab') || 'autodeploy';
        if (bgSub === 'autodeploy') {
            const input = document.getElementById('autodeploy-search-input');
            if (input) {
                input.value = query;
                if (typeof filterAutoDeployApps === 'function') filterAutoDeployApps();
            }
            return;
        } else if (bgSub === 'logs') {
            const searchInput = document.getElementById('bg-activity-search');
            if (searchInput) {
                searchInput.value = query;
                if (typeof filterBgActivityLogs === 'function') filterBgActivityLogs();
            }
            return;
        }
    }

    // 2. Layihələr (Applications)
    if (activeTab === 'applications') {
        const appItems = document.querySelectorAll('#apps-list .list-item, #apps-list .app-row');
        appItems.forEach(item => {
            const text = (item.innerText || '').toLowerCase();
            item.style.display = (!q || text.includes(q)) ? 'block' : 'none';
        });
        return;
    }

    // 3. Serverlər (Servers)
    if (activeTab === 'servers') {
        const srvItems = document.querySelectorAll('#servers-list .card, #servers-list .server-card');
        srvItems.forEach(item => {
            const text = (item.innerText || '').toLowerCase();
            item.style.display = (!q || text.includes(q)) ? 'block' : 'none';
        });
        return;
    }

    // 4. Açarlar (Keys & Tokens)
    if (activeTab === 'keys-tokens') {
        const keysInput = document.getElementById('coolify-search-keys');
        if (keysInput) {
            keysInput.value = query;
            if (typeof filterCoolifyKeys === 'function') filterCoolifyKeys();
        }
        return;
    }
}

function clearHeaderContextSearch() {
    const input = document.getElementById('topbar-context-search');
    if (input) {
        input.value = '';
        input.innerHTML = '';
        if (typeof onHeaderContextSearch === 'function') {
            onHeaderContextSearch('');
        }
        input.focus();
    }
}

function updateHeaderSearchPlaceholder(tabId) {
    const input = document.getElementById('topbar-context-search');
    if (!input) return;
    const currentTab = tabId || sessionStorage.getItem('active_tab') || 'dashboard';

    if (currentTab === 'background-services') {
        const bgSub = sessionStorage.getItem('active_bg_subtab') || 'autodeploy';
        if (bgSub === 'autodeploy') {
            input.placeholder = 'Auto-Deploy tətbiqi axtar...';
        } else if (bgSub === 'logs') {
            input.placeholder = 'Loqlarda axtar...';
        } else {
            input.placeholder = 'Sistem servisi axtar...';
        }
    } else if (currentTab === 'applications') {
        input.placeholder = 'Layihə adı / port axtar...';
    } else if (currentTab === 'servers') {
        input.placeholder = 'Server adı / IP axtar...';
    } else if (currentTab === 'keys-tokens') {
        input.placeholder = 'Açar / Token axtar...';
    } else {
        input.placeholder = 'Dashboard-da axtar...';
    }
}


