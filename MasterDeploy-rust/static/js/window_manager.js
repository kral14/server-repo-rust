// --- Desktop Window Management System ---
const activeWindows = {};
const minimizedWindows = {};
let maxZIndex = 1000;

// =========================================================================
// Modal Open Hooks Registry
// Hər modal açıldıqda avtomatik çağırılacaq refresh funksiyaları buraya qeyd edilir.
// İstifadə: window.modalOpenHooks['modal-id'] = async () => { ... };
// =========================================================================
window.modalOpenHooks = window.modalOpenHooks || {};

const windowNames = {
    'github-modal': '⚙️ GitHub Ayarları',
    'activity-log-modal': '📋 Fəaliyyət Jurnalı',
    'server-modal': '🖥️ Server Əlavə Et',
    'server-edit-modal': '✏️ Server Redaktə Et',
    'server-conn-modal': '🔌 Server Bağlantı Ayarları',
    'server-host-key-modal': '🔑 SSH Host-Key Təsdiqi',
    'server-console-modal': '💻 SSH Konsolu',
    'server-volumes-modal': '💾 Docker Volumları & Disk',
    'app-settings-modal': '⚙️ Layihə Ayarları',
    'logs-modal': '📋 Layihə Loqları',
    'system-update-modal': '🔄 Sistem Yeniləmələri',
    'help-modal': '💡 Kömək Mərkəzi',
    'create-service-modal': '🚀 Yeni Layihə',
    'delete-terminal-modal': '🗑️ Layihə Silinməsi',
    'ssh-key-modal': '🔑 SSH Açar Əlavə Et',
    'rsa-result-modal': '🔑 RSA Açar Cütü',
    'kt-rsa-overlay': '🔐 RSA 4096-bit Açar',
    'kt-ssh-overlay': '🔑 Yeni SSH Açarı',
    'kt-edit-ssh-overlay': '✏️ SSH Açarı Redaktə',
    'server-clean-modal': '🧹 Server Dərindən Təmizləmə',
    'plugin-server-select-modal': '🌐 Modul Quraşdırma Mərkəzi',
    'plugins-modal': '🧩 Modullar (Plugins)',
    'postgres-modal': '<i data-lucide="database" style="width:13px;height:13px;margin-right:6px;vertical-align:-2px;color:#38bdf8;"></i>PostgreSQL',
    'win-dashboard': '📊 İdarəetmə Paneli (Dashboard)',
    'win-servers': '🖥️ Serverlər',
    'win-applications': '🚀 Layihələr',
    'win-background-services': '⚡ Auto-Deploy & Tünellər',
    'win-keys-tokens': '🔑 Açarlar və Tokenlər',
    'win-app-details': '📦 Layihə Detalları'
};


function saveWindowPosition(id, card) {
    if (card.classList.contains('maximized')) return;
    const pos = {
        width: card.style.width,
        height: card.style.height,
        top: card.style.top,
        left: card.style.left
    };
    localStorage.setItem(`win_pos_${id}`, JSON.stringify(pos));
}

// Pəncərənin ekran hüdudlarından (xüsusilə yuxarıdan və kənarlardan) kənara qaçmasının qarşısını alan funksiya
function clampWindowToScreen(card) {
    if (!card || card.classList.contains('maximized')) return;
    const headerHeight = 42;
    const minTop = 54; // Qlobal Topbar 46px olduğu üçün pəncərələr heç vaxt onun altına girə bilməz
    const winWidth = window.innerWidth;
    const winHeight = window.innerHeight;

    // Mövcud koordinatlar
    let top = card.offsetTop;
    let left = card.offsetLeft;
    const width = card.offsetWidth || 530;
    const height = card.offsetHeight || 400;

    // Yuxarı başlıq heç vaxt Topbar-ın altına girə bilməz
    if (top < minTop || isNaN(top)) {
        top = minTop;
    }
    // Aşağı taskbar-ın altına düşə bilməz
    if (top > winHeight - headerHeight - 30) {
        top = Math.max(minTop, winHeight - headerHeight - 50);
    }

    // Sağa və ya sola tam qaçmasının qarşısını al
    const minVisible = 120;
    if (left + width < minVisible) {
        left = minVisible - width;
    }
    if (left > winWidth - minVisible) {
        left = winWidth - minVisible;
    }

    card.style.top = `${top}px`;
    card.style.left = `${left}px`;
}

// Pəncərə daxilindəki təkrar başlıq bağlama (X) düymələrini avtomatik təmizləyən qlobal funksiya
// QEYD: Yalnız explicit close-btn/data-close-modal/closeModal handler olan düymələr silinir.
// İkon düymələri (eye, copy, trash, external-link, rotate-cw və s.) silinmir!
function cleanDuplicateWindowCloseButtons(root) {
    if (!root) return;
    const body = root.classList?.contains('win-body') ? root : root.querySelector('.win-body');
    if (!body) return;

    // Yalnız explicit bağlama düymələrini hədəfə al
    const candidates = body.querySelectorAll('button.close-btn, [data-close-modal]');
    candidates.forEach(btn => {
        if (btn.closest('.win-header')) return;
        btn.remove();
    });

    // closeModal/hideOverlay çağıran düymələri də yoxla — amma ANCAQ
    // title-bar-da göründüyü kimi "modal bağlayan" düymə olduğu aydın olanlardır.
    // Cədvəl/form içindəki ikon düymələrinə TOXUNMA.
    const allBtns = body.querySelectorAll('button');
    allBtns.forEach(btn => {
        if (btn.closest('.win-header')) return;
        // Yalnız onclick-i tam olaraq closeModal çağıran düymələri sil
        const oc = btn.getAttribute('onclick') || '';
        // Məsələn: closeModal('postgres-modal') — başqa heç nə yoxdur
        if (/^closeModal\s*\(/.test(oc.trim()) || /^hideOverlay\s*\(/.test(oc.trim())) {
            btn.remove();
        }
    });
}

window.cleanDuplicateWindowCloseButtons = cleanDuplicateWindowCloseButtons;


// İstənilən pəncərəni tən ortada bərpa etmə (Emergency Center Reset)
function centerWindow(windowId) {
    const backdrop = document.getElementById(windowId);
    if (!backdrop) return;
    const card = backdrop.querySelector('.modal-card');
    if (!card) return;

    card.classList.remove('maximized');
    card.style.width = card.dataset.prevWidth || (window.innerWidth < 700 ? '94vw' : '650px');
    card.style.height = 'auto';
    card.style.borderRadius = '16px';
    
    // Mərkəzə yerləşdir (Həmişə topbar-dan 56px aşağıda)
    const cardWidth = card.offsetWidth || 650;
    const cardHeight = card.offsetHeight || 450;
    const left = Math.max(15, Math.floor((window.innerWidth - cardWidth) / 2));
    const top = Math.max(56, Math.floor((window.innerHeight - cardHeight) / 2.5));

    card.style.left = `${left}px`;
    card.style.top = `${top}px`;
    saveWindowPosition(windowId, card);
    clampWindowToScreen(card);
    bringToFront(windowId);
    showToast('Pəncərə mövqeyi mərkəzə qaytarıldı', 'info');
}

function applySavedPosition(id, card) {
    const saved = localStorage.getItem(`win_pos_${id}`);
    if (saved) {
        try {
            const pos = JSON.parse(saved);
            if (pos.width) card.style.width = pos.width;
            if (pos.height) card.style.height = pos.height;
            if (pos.top) {
                let parsedTop = parseInt(pos.top, 10);
                // Əgər yaddaşda köhnə 52px-dən kiçik koordinat qalıbsa, dərhal 56px-ə düzəlt
                if (isNaN(parsedTop) || parsedTop < 52) {
                    parsedTop = 56;
                }
                card.style.top = `${parsedTop}px`;
            } else {
                card.style.top = '56px';
            }
            if (pos.left) card.style.left = pos.left;
        } catch (e) {
            console.error("Error parsing saved position", e);
        }
    } else {
        if (!card.style.top || parseInt(card.style.top, 10) < 52) {
            card.style.top = '56px';
        }
    }
    // Həmişə təhlükəsizlik üçün ekran hüdudlarını yoxla
    setTimeout(() => clampWindowToScreen(card), 10);
}

// =========================================================================
// Window Zoom / Scale Management (Desktop App Experience)
// =========================================================================
function getSavedWindowZoom(backdropId) {
    const saved = localStorage.getItem(`win_zoom_${backdropId}`);
    if (saved) {
        const val = parseInt(saved, 10);
        if (!isNaN(val) && val >= 50 && val <= 200) {
            return val;
        }
    }
    return 100;
}

function applySavedZoom(backdropId, card) {
    if (!card) {
        const backdrop = document.getElementById(backdropId);
        if (!backdrop) return;
        card = backdrop.querySelector('.modal-card');
    }
    if (!card) return;
    const zoomVal = getSavedWindowZoom(backdropId);
    applyWindowZoom(backdropId, card, zoomVal, false);
}

function applyWindowZoom(backdropId, card, zoomVal, saveToStorage = false) {
    zoomVal = Math.min(Math.max(parseInt(zoomVal, 10) || 100, 50), 200);
    if (!card) {
        const backdrop = document.getElementById(backdropId);
        if (!backdrop) return;
        card = backdrop.querySelector('.modal-card');
    }
    if (!card) return;

    const winBody = card.querySelector('.win-body');
    if (winBody) {
        winBody.style.zoom = (zoomVal / 100);
    }

    // UI indikatorlarını yenilə
    const label = card.querySelector('.win-zoom-label');
    if (label) label.textContent = `${zoomVal}%`;

    const badge = card.querySelector('.win-zoom-pop-badge');
    if (badge) badge.textContent = `${zoomVal}%`;

    const slider = card.querySelector('.win-zoom-slider');
    if (slider) slider.value = zoomVal;

    const manualInput = card.querySelector('.win-zoom-manual-input');
    if (manualInput) manualInput.value = zoomVal;

    const presets = card.querySelectorAll('.win-zoom-preset-btn');
    presets.forEach(btn => {
        btn.classList.toggle('active', parseInt(btn.dataset.zoom, 10) === zoomVal);
    });

    if (saveToStorage) {
        localStorage.setItem(`win_zoom_${backdropId}`, zoomVal.toString());
        if (typeof showToast === 'function') {
            showToast(`Görünüş miqyası ${zoomVal}% olaraq yadda saxlanıldı`, 'success');
        }
    }
}

function toggleWindowZoomMenu(backdropId, event) {
    if (event) event.stopPropagation();
    // Digər pəncərələrin menyularını bağla
    document.querySelectorAll('.win-zoom-popover.open').forEach(el => {
        if (el.id !== `win-zoom-pop-${backdropId}`) {
            el.classList.remove('open');
        }
    });

    const pop = document.getElementById(`win-zoom-pop-${backdropId}`);
    if (pop) {
        pop.classList.toggle('open');
    }
}

function closeAllWindowZoomMenus() {
    document.querySelectorAll('.win-zoom-popover.open').forEach(el => el.classList.remove('open'));
}

function setWindowZoomPreset(backdropId, zoomVal) {
    const backdrop = document.getElementById(backdropId);
    const card = backdrop ? backdrop.querySelector('.modal-card') : null;
    applyWindowZoom(backdropId, card, zoomVal, false);
}

function onWindowZoomSliderChange(backdropId, zoomVal) {
    const backdrop = document.getElementById(backdropId);
    const card = backdrop ? backdrop.querySelector('.modal-card') : null;
    applyWindowZoom(backdropId, card, zoomVal, false);
}

function onWindowZoomManualChange(backdropId, zoomVal) {
    const backdrop = document.getElementById(backdropId);
    const card = backdrop ? backdrop.querySelector('.modal-card') : null;
    applyWindowZoom(backdropId, card, zoomVal, false);
}

function saveCurrentWindowZoom(backdropId) {
    const backdrop = document.getElementById(backdropId);
    const card = backdrop ? backdrop.querySelector('.modal-card') : null;
    if (!card) return;
    const manualInput = card.querySelector('.win-zoom-manual-input');
    const zoomVal = manualInput ? parseInt(manualInput.value, 10) : getSavedWindowZoom(backdropId);
    applyWindowZoom(backdropId, card, zoomVal, true);
    const pop = document.getElementById(`win-zoom-pop-${backdropId}`);
    if (pop) pop.classList.remove('open');
}

function resetWindowZoom(backdropId) {
    const backdrop = document.getElementById(backdropId);
    const card = backdrop ? backdrop.querySelector('.modal-card') : null;
    applyWindowZoom(backdropId, card, 100, true);
    const pop = document.getElementById(`win-zoom-pop-${backdropId}`);
    if (pop) pop.classList.remove('open');
}

// Qlobal funksiyaları təyin et
window.toggleWindowZoomMenu = toggleWindowZoomMenu;
window.closeAllWindowZoomMenus = closeAllWindowZoomMenus;
window.setWindowZoomPreset = setWindowZoomPreset;
window.onWindowZoomSliderChange = onWindowZoomSliderChange;
window.onWindowZoomManualChange = onWindowZoomManualChange;
window.saveCurrentWindowZoom = saveCurrentWindowZoom;
window.resetWindowZoom = resetWindowZoom;

// Sənəddə kənara klikləyəndə popover-ləri bağla
document.addEventListener('click', (e) => {
    if (!e.target.closest('.win-btn-zoom-container')) {
        closeAllWindowZoomMenus();
    }
});

const WINDOWS_STATE_STORAGE_KEY = 'desktop_windows_state';
const RESTORABLE_MODAL_IDS = new Set([
    'help-modal',
    'plugins-modal',
    'activity-log-modal'
]);
const EXCLUDED_DESKTOP_WINDOW_IDS = new Set([
    'win-app-details'
]);
let desktopWindowsRestoreCompleted = false;
let isRestoringDesktopWindows = false;

function normalizeTabId(tabId) {
    if (!tabId || typeof tabId !== 'string') return null;
    const trimmed = tabId.trim();
    if (!trimmed) return null;
    return trimmed === 'autodeploy' ? 'background-services' : trimmed;
}

function getCurrentActiveTabId() {
    try {
        const activeTabs = document.querySelectorAll('[id^="tab-"].active');
        for (const el of activeTabs) {
            if (!el.closest('.desktop-tab-window') && !el.closest('.modal-backdrop')) {
                const style = window.getComputedStyle(el);
                if (style.display !== 'none' && style.visibility !== 'hidden') {
                    return normalizeTabId(el.id.slice(4));
                }
            }
        }
        if (typeof currentTab === 'string' && currentTab) {
            return normalizeTabId(currentTab);
        }
        if (typeof window !== 'undefined' && typeof window.currentTab === 'string' && window.currentTab) {
            return normalizeTabId(window.currentTab);
        }
        const stored = sessionStorage.getItem('activeTab')
            || sessionStorage.getItem('active_tab');
        if (stored) {
            return normalizeTabId(stored);
        }
    } catch (e) {}
    return null;
}

function isSafeRestorableWindowId(winId) {
    if (!winId || typeof winId !== 'string') return false;
    if (RESTORABLE_MODAL_IDS.has(winId)) return true;
    if (winId.startsWith('win-')) {
        const tabId = normalizeTabId(winId.slice(4));
        if (!tabId || !Object.hasOwn(tabFilesMap,tabId)) return false;
        return !EXCLUDED_DESKTOP_WINDOW_IDS.has(`win-${tabId}`);
    }
    return false;
}

function isRestorableDesktopWindow(winId, currentTabId) {
    if (!isSafeRestorableWindowId(winId)) return false;
    if (winId.startsWith('win-')) {
        const tabId = normalizeTabId(winId.slice(4));
        if (currentTabId && tabId === currentTabId) return false;
    }
    return true;
}

// Səhifə yenilənəndə yalnız təhlükəsiz açıq və kiçildilmiş pəncərələrin statusunu cari tab üzrə yadda saxla
function saveActiveWindowsState() {
    if (!desktopWindowsRestoreCompleted || isRestoringDesktopWindows) return;
    try {
        const restorableActive = Object.keys(activeWindows).filter(isSafeRestorableWindowId);
        const restorableSet = new Set(restorableActive);
        const state = {
            active: restorableActive,
            minimized: Object.keys(minimizedWindows).filter(id => restorableSet.has(id)),
            maximized: restorableActive.filter(id => {
                const b = document.getElementById(id);
                const c = b ? b.querySelector('.modal-card') : null;
                return !!(c && c.classList.contains('maximized'));
            })
        };
        sessionStorage.setItem(WINDOWS_STATE_STORAGE_KEY, JSON.stringify(state));
    } catch (e) {
        console.error("Failed to save windows state", e);
    }
}

// Səhifə yeniləndikdə əvvəl açıq olan təhlükəsiz pəncərələri avtomatik aç və bərpa et
async function restoreDesktopWindowsState() {
    if (isRestoringDesktopWindows) return;
    isRestoringDesktopWindows = true;
    try {
        const raw = sessionStorage.getItem(WINDOWS_STATE_STORAGE_KEY);
        if (!raw) return;
        const state = JSON.parse(raw);
        if (!state || typeof state !== 'object' || !Array.isArray(state.active) || state.active.length === 0) return;

        const currentTabId = getCurrentActiveTabId();
        const activeToRestore = [...new Set(
            state.active.filter(winId => isRestorableDesktopWindow(winId, currentTabId))
        )];
        if (activeToRestore.length === 0) return;

        const maximizedSet = new Set(Array.isArray(state.maximized) ? state.maximized : []);
        const minimizedSet = new Set(Array.isArray(state.minimized) ? state.minimized : []);

        if (typeof ensureModalsLoaded === 'function') {
            await ensureModalsLoaded();
        }

        for (const winId of activeToRestore) {
            if (winId.startsWith('win-')) {
                const tabId = winId.slice(4);
                if (typeof openDesktopWindow === 'function') {
                    await openDesktopWindow(tabId);
                }
            } else {
                const backdrop = document.getElementById(winId);
                if (backdrop) {
                    await showModal(winId);
                }
            }
            if (activeWindows[winId]) {
                if (maximizedSet.has(winId)) {
                    const b = document.getElementById(winId);
                    const c = b ? b.querySelector('.modal-card') : null;
                    if (c && !c.classList.contains('maximized')) {
                        maximizeWindow(winId);
                    }
                }
                if (minimizedSet.has(winId) && !minimizedWindows[winId]) {
                    minimizeWindow(winId);
                }
            }
        }
    } catch (e) {
        console.error("Failed to restore desktop windows", e);
    } finally {
        isRestoringDesktopWindows = false;
        desktopWindowsRestoreCompleted = true;
        saveActiveWindowsState();
    }
}

function initializeWindow(backdropId, titleText) {
    const backdrop = document.getElementById(backdropId);
    if (!backdrop || backdrop.dataset.windowInitialized) return;

    backdrop.dataset.windowInitialized = "true";
    backdrop.style.pointerEvents = 'none';
    backdrop.style.background = 'transparent';
    backdrop.style.backdropFilter = 'none';
    backdrop.style.position = 'fixed';

    let card = backdrop.querySelector('.modal-card');
    if (!card) return;

    // Save existing elements inside modal-card
    const existingContent = document.createDocumentFragment();
    while (card.firstChild) {
        existingContent.appendChild(card.firstChild);
    }

    // Set standard styles on card
    card.style.pointerEvents = 'auto';
    card.style.position = 'fixed';
    card.style.margin = '0';
    card.style.display = 'flex';
    card.style.flexDirection = 'column';
    card.style.overflow = 'hidden';
    card.style.maxWidth = 'none';
    card.style.maxHeight = 'none';

    applySavedPosition(backdropId, card);
    if (!card.style.top || card.style.top === '') {
        const isTerminal = ['deploy-modal', 'cf-terminal-modal', 'logs-modal'].includes(backdropId);
        card.style.top = isTerminal ? '54px' : '90px';
        const cardWidth = card.offsetWidth || 530;
        // Pəncərənin sağ tərəfə girməməsi üçün 60px sola çəkirik
        card.style.left = `calc(50vw - ${cardWidth / 2}px - 60px)`;
    }

    // Reconstruct card layout with standard Header, Body, and Resizers
    card.innerHTML = `
        <!-- Window Header -->
        <div class="win-header">
            <div style="display: flex; align-items: center; gap: 10px;">
                <div class="neuro-logo"></div>
                <span class="win-title-text">${titleText}</span>
            </div>
            <div class="window-controls" style="display: flex; gap: 8px; align-items: center;">
                <!-- Window Zoom / Scale Control -->
                <div class="win-btn-zoom-container">
                    <button type="button" class="win-btn-zoom" title="Görünüş Miqyası (Zoom)" onclick="toggleWindowZoomMenu('${backdropId}', event)">
                        <svg viewBox="0 0 24 24" fill="none" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
                            <circle cx="11" cy="11" r="8"></circle>
                            <line x1="21" y1="21" x2="16.65" y2="16.65"></line>
                        </svg>
                        <span class="win-zoom-label">100%</span>
                    </button>
                    <div class="win-zoom-popover" id="win-zoom-pop-${backdropId}" onclick="event.stopPropagation()" onmousedown="event.stopPropagation()">
                        <div class="win-zoom-pop-header">
                            <span class="win-zoom-pop-title">
                                <svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="#38bdf8" stroke-width="2"><circle cx="11" cy="11" r="8"></circle><line x1="21" y1="21" x2="16.65" y2="16.65"></line></svg>
                                Miqyas
                            </span>
                            <span class="win-zoom-pop-badge">100%</span>
                        </div>
                        <div class="win-zoom-presets-grid">
                            <button type="button" class="win-zoom-preset-btn" data-zoom="75" onclick="setWindowZoomPreset('${backdropId}', 75)">75%</button>
                            <button type="button" class="win-zoom-preset-btn" data-zoom="85" onclick="setWindowZoomPreset('${backdropId}', 85)">85%</button>
                            <button type="button" class="win-zoom-preset-btn" data-zoom="90" onclick="setWindowZoomPreset('${backdropId}', 90)">90%</button>
                            <button type="button" class="win-zoom-preset-btn" data-zoom="100" onclick="setWindowZoomPreset('${backdropId}', 100)">100%</button>
                            <button type="button" class="win-zoom-preset-btn" data-zoom="110" onclick="setWindowZoomPreset('${backdropId}', 110)">110%</button>
                            <button type="button" class="win-zoom-preset-btn" data-zoom="125" onclick="setWindowZoomPreset('${backdropId}', 125)">125%</button>
                        </div>
                        <div class="win-zoom-input-row">
                            <input type="range" class="win-zoom-slider" min="50" max="150" value="100" oninput="onWindowZoomSliderChange('${backdropId}', this.value)" onmousedown="event.stopPropagation()">
                            <div class="win-zoom-manual-wrap" onmousedown="event.stopPropagation()">
                                <input type="number" class="win-zoom-manual-input" min="50" max="200" value="100" onchange="onWindowZoomManualChange('${backdropId}', this.value)" onmousedown="event.stopPropagation()">
                                <span class="win-zoom-manual-unit">%</span>
                            </div>
                        </div>
                        <div class="win-zoom-actions">
                            <button type="button" class="win-zoom-btn-save" onclick="saveCurrentWindowZoom('${backdropId}')">
                                💾 Yadda Saxla
                            </button>
                            <button type="button" class="win-zoom-btn-reset" onclick="resetWindowZoom('${backdropId}')" title="100%-ə qaytar">
                                ↺ Sıfırla
                            </button>
                        </div>
                    </div>
                </div>

                <button class="win-btn-min" title="Kiçilt"></button>
                <div class="win-btn-max-container">
                    <button class="win-btn-max" title="Böyüt"></button>
                    <div class="snap-layout-menu">
                        <!-- Split Layout Block (Sola / Sağa 2 Böyük Pəncərə Seçimi) -->
                        <div class="snap-block split-layout" style="display: flex; flex-direction: row; gap: 4px; padding: 4px; width: 60px; height: 45px;">
                            <div class="snap-zone zone-left" onclick="snapWindow('${backdropId}', 'left'); event.stopPropagation();" title="Sola yerləşdir (50%)" style="flex: 1; height: 100%; background: rgba(255, 255, 255, 0.2); border-radius: 3px; cursor: pointer; transition: all 0.2s;"></div>
                            <div class="snap-zone zone-right" onclick="snapWindow('${backdropId}', 'right'); event.stopPropagation();" title="Sağa yerləşdir (50%)" style="flex: 1; height: 100%; background: rgba(255, 255, 255, 0.2); border-radius: 3px; cursor: pointer; transition: all 0.2s;"></div>
                        </div>
                        
                        <!-- Full Screen Layout Block -->
                        <div class="snap-block full-layout" onclick="snapWindow('${backdropId}', 'full'); event.stopPropagation();" title="Tam Ekran" style="display: block; padding: 4px; width: 60px; height: 45px;">
                            <div class="snap-zone zone-full" style="width: 100%; height: 100%; background: rgba(255, 255, 255, 0.2); border-radius: 3px; cursor: pointer; transition: all 0.2s;"></div>
                        </div>
                        
                        <!-- Centered Layout Block -->
                        <div class="snap-block center-layout" onclick="snapWindow('${backdropId}', 'center'); event.stopPropagation();" title="Mərkəzə yerləşdir" style="display: flex; justify-content: center; align-items: center; padding: 4px; width: 60px; height: 45px;">
                            <div class="snap-zone zone-center" style="width: 70%; height: 100%; background: rgba(255, 255, 255, 0.2); border-radius: 3px; cursor: pointer; transition: all 0.2s;"></div>
                        </div>
                    </div>
                </div>
                <button class="win-btn-close" title="Bağla"></button>
            </div>
        </div>
        
        <!-- Window Body Container -->
        <div class="win-body">
            <!-- Content goes here -->
        </div>
        
        <!-- Resize Handles -->
        <div class="resize-handle resizer-t" style="position: absolute; top: 0; left: 0; right: 0; height: 6px; cursor: n-resize; z-index: 10;"></div>
        <div class="resize-handle resizer-b" style="position: absolute; bottom: 0; left: 0; right: 0; height: 6px; cursor: s-resize; z-index: 10;"></div>
        <div class="resize-handle resizer-l" style="position: absolute; top: 0; bottom: 0; left: 0; width: 6px; cursor: w-resize; z-index: 10;"></div>
        <div class="resize-handle resizer-r" style="position: absolute; top: 0; bottom: 0; right: 0; width: 6px; cursor: e-resize; z-index: 10;"></div>
        <div class="resize-handle resizer-tl" style="position: absolute; top: 0; left: 0; width: 10px; height: 10px; cursor: nw-resize; z-index: 11;"></div>
        <div class="resize-handle resizer-tr" style="position: absolute; top: 0; right: 0; width: 10px; height: 10px; cursor: ne-resize; z-index: 11;"></div>
        <div class="resize-handle resizer-bl" style="position: absolute; bottom: 0; left: 0; width: 10px; height: 10px; cursor: sw-resize; z-index: 11;"></div>
        <div class="resize-handle resizer-br" style="position: absolute; bottom: 0; right: 0; width: 10px; height: 10px; cursor: se-resize; z-index: 11;"></div>
    `;

    card.querySelector('.win-body').appendChild(existingContent);
    applySavedZoom(backdropId, card);

    // Hide duplicate H2 titles in content
    const oldH2 = card.querySelector('.win-body h2');
    if (oldH2) oldH2.style.display = 'none';

    // Avtomatik olaraq məzmun daxilindəki təkrar başlıq bağlama (X) düymələrini təmizlə və izlə
    const winBody = card.querySelector('.win-body');
    if (winBody) {
        cleanDuplicateWindowCloseButtons(winBody);
        try {
            const obs = new MutationObserver(() => cleanDuplicateWindowCloseButtons(winBody));
            obs.observe(winBody, { childList: true, subtree: true });
        } catch (e) {}
    }

    // Bind controls
    card.querySelector('.win-btn-min').onclick = (e) => { e.stopPropagation(); minimizeWindow(backdropId); };
    card.querySelector('.win-btn-max').onclick = (e) => { e.stopPropagation(); maximizeWindow(backdropId); };
    card.querySelector('.win-btn-close').onclick = (e) => { e.stopPropagation(); closeModal(backdropId); };
    const header = card.querySelector('.win-header');
    let isDragging = false;
    let startX, startY, initialLeft, initialTop;

    // Double click to maximize/restore window
    header.addEventListener('dblclick', (e) => {
        if (e.target.closest('button') || e.target.closest('input') || e.target.closest('.win-zoom-popover')) return;
        maximizeWindow(backdropId);
    });

    header.addEventListener('mousedown', (e) => {
        bringToFront(backdropId);
        if (e.target.closest('button') || e.target.closest('input') || e.target.closest('.win-zoom-popover') || e.target.closest('.window-controls')) return;
        isDragging = true;
        startX = e.clientX;
        startY = e.clientY;
        initialLeft = card.offsetLeft;
        initialTop = card.offsetTop;

        const onMouseMove = (ev) => {
            if (!isDragging) return;
            const dx = ev.clientX - startX;
            const dy = ev.clientY - startY;
            
            let nextLeft = initialLeft + dx;
            let nextTop = initialTop + dy;
            
            // Constrain within screen boundaries so the header is always reachable
            const cardWidth = card.offsetWidth || 530;
            const headerHeight = header.offsetHeight || 40;
            const minVisibleSide = 120;
            
            if (nextTop < 50) nextTop = 50; // Başlıq heç vaxt yuxarıdakı Topbar Header-i keçə bilməz
            if (nextTop > window.innerHeight - headerHeight - 35) nextTop = window.innerHeight - headerHeight - 35; // Taskbar altına düşə bilməz
            if (nextLeft < -cardWidth + minVisibleSide) nextLeft = -cardWidth + minVisibleSide;
            if (nextLeft > window.innerWidth - minVisibleSide) nextLeft = window.innerWidth - minVisibleSide;
            
            card.style.left = nextLeft + 'px';
            card.style.top = nextTop + 'px';
        };

        const onMouseUp = () => {
            isDragging = false;
            document.removeEventListener('mousemove', onMouseMove);
            document.removeEventListener('mouseup', onMouseUp);
            saveWindowPosition(backdropId, card); // Yadda saxla
        };

        document.addEventListener('mousemove', onMouseMove);
        document.addEventListener('mouseup', onMouseUp);
        e.preventDefault();
    });

    // Bind resizing handles
    setupWindowResize(card);

    card.addEventListener('mousedown', () => {
        bringToFront(backdropId);
    });
}

function setupWindowResize(card) {
    const resizers = card.querySelectorAll('.resize-handle');
    resizers.forEach(resizer => {
        resizer.addEventListener('mousedown', (e) => {
            e.preventDefault();
            e.stopPropagation();

            const rect = card.getBoundingClientRect();
            const startX = e.clientX;
            const startY = e.clientY;

            const onMouseMove = (ev) => {
                let dx = ev.clientX - startX;
                let dy = ev.clientY - startY;

                if (resizer.classList.contains('resizer-r')) {
                    card.style.width = (rect.width + dx) + 'px';
                }
                if (resizer.classList.contains('resizer-b')) {
                    card.style.height = (rect.height + dy) + 'px';
                }
                if (resizer.classList.contains('resizer-l')) {
                    card.style.width = (rect.width - dx) + 'px';
                    card.style.left = (rect.left + dx) + 'px';
                }
                if (resizer.classList.contains('resizer-t')) {
                    card.style.height = (rect.height - dy) + 'px';
                    card.style.top = (rect.top + dy) + 'px';
                }
                if (resizer.classList.contains('resizer-br')) {
                    card.style.width = (rect.width + dx) + 'px';
                    card.style.height = (rect.height + dy) + 'px';
                }
                if (resizer.classList.contains('resizer-tr')) {
                    card.style.width = (rect.width + dx) + 'px';
                    card.style.height = (rect.height - dy) + 'px';
                    card.style.top = (rect.top + dy) + 'px';
                }
                if (resizer.classList.contains('resizer-bl')) {
                    card.style.width = (rect.width - dx) + 'px';
                    card.style.left = (rect.left + dx) + 'px';
                    card.style.height = (rect.height + dy) + 'px';
                }
                if (resizer.classList.contains('resizer-tl')) {
                    card.style.width = (rect.width - dx) + 'px';
                    card.style.left = (rect.left + dx) + 'px';
                    card.style.height = (rect.height - dy) + 'px';
                    card.style.top = (rect.top + dy) + 'px';
                }

                // Resize əsnasında terminal yazılarının sürüşməsini təmin edirik
                const terminals = card.querySelectorAll('.terminal-body, #cf-terminal-body, #live-terminal-body');
                terminals.forEach(t => t.scrollTop = t.scrollHeight);
            };

            const onMouseUp = () => {
                document.removeEventListener('mousemove', onMouseMove);
                document.removeEventListener('mouseup', onMouseUp);
                const backdropId = card.closest('.modal-backdrop')?.id;
                if (backdropId) {
                    saveWindowPosition(backdropId, card);
                }

                // Resize bitdikdə son sətirlərə sürüşdür
                const terminals = card.querySelectorAll('.terminal-body, #cf-terminal-body, #live-terminal-body');
                terminals.forEach(t => t.scrollTop = t.scrollHeight);
            };

            document.addEventListener('mousemove', onMouseMove);
            document.addEventListener('mouseup', onMouseUp);
        });
    });
}

function bringToFront(windowId) {
    const backdrop = document.getElementById(windowId);
    if (!backdrop) return;
    const card = backdrop.querySelector('.modal-card, .kt-overlay-card');

    maxZIndex++;
    if (card) card.style.zIndex = maxZIndex;
    backdrop.style.zIndex = maxZIndex;

    // Header nav chip aktivliyini yenilə
    if (windowId.startsWith('win-')) {
        const tabId = windowId.replace('win-', '');
        document.querySelectorAll('.topbar-nav-chip').forEach(chip => {
            const chipTab = chip.getAttribute('data-topbar-tab');
            if (chipTab === tabId) {
                chip.classList.add('active');
            } else if (chipTab && !activeWindows['win-' + chipTab]) {
                chip.classList.remove('active');
            }
        });
        if (typeof updateHeaderSearchPlaceholder === 'function') {
            updateHeaderSearchPlaceholder(tabId);
        }
    }
}

function minimizeWindow(windowId) {
    const backdrop = document.getElementById(windowId);
    if (!backdrop) return;
    backdrop.classList.add('minimized');
    minimizedWindows[windowId] = true;
    if(windowId==='activity-log-modal')pauseActivityPolling();
    saveActiveWindowsState();
    updateTaskbar();
}

function restoreWindow(windowId) {
    const backdrop = document.getElementById(windowId);
    if (!backdrop) return;
    backdrop.classList.remove('minimized');
    if (windowId.startsWith('kt-')) {
        backdrop.style.display = 'flex';
    }
    bringToFront(windowId);
    delete minimizedWindows[windowId];
    if(windowId==='activity-log-modal')resumeActivityPolling();
    if(windowId==='win-applications')scheduleStatsCycle(0);
    saveActiveWindowsState();
    updateTaskbar();
}

function maximizeWindow(windowId) {
    const backdrop = document.getElementById(windowId);
    if (!backdrop) return;
    const card = backdrop.querySelector('.modal-card');
    if (!card) return;

    if (card.classList.contains('maximized')) {
        card.classList.remove('maximized');
        card.style.width = card.dataset.prevWidth || '530px';
        card.style.height = card.dataset.prevHeight || 'auto';
        card.style.top = card.dataset.prevTop || '80px';
        card.style.left = card.dataset.prevLeft || '30%';
        card.style.maxWidth = 'none';
        card.style.maxHeight = 'none';
        card.style.borderRadius = '12px';
    } else {
        card.dataset.prevWidth = card.style.width || '';
        card.dataset.prevHeight = card.style.height || '';
        card.dataset.prevTop = card.style.top || '';
        card.dataset.prevLeft = card.style.left || '';

        card.classList.add('maximized');
        card.style.width = '100vw';
        card.style.height = 'calc(100vh - 56px - 46px)';
        card.style.top = '46px';
        card.style.left = '0';
        card.style.maxWidth = 'none';
        card.style.maxHeight = 'none';
        card.style.borderRadius = '0';
    }
    saveActiveWindowsState();
}

function snapWindow(windowId, direction) {
    const backdrop = document.getElementById(windowId);
    if (!backdrop) return;
    const card = backdrop.querySelector('.modal-card');
    if (!card) return;

    if (!card.classList.contains('maximized')) {
        card.dataset.prevWidth = card.style.width || '';
        card.dataset.prevHeight = card.style.height || '';
        card.dataset.prevTop = card.style.top || '';
        card.dataset.prevLeft = card.style.left || '';
    }

    card.classList.remove('maximized');
    card.style.maxWidth = 'none';
    card.style.maxHeight = 'none';
    card.style.borderRadius = '12px';

    if (direction === 'left') {
        card.style.width = '50vw';
        card.style.height = 'calc(100vh - 56px - 46px)';
        card.style.top = '46px';
        card.style.left = '0';
        card.style.borderRadius = '0';
    } else if (direction === 'right') {
        card.style.width = '50vw';
        card.style.height = 'calc(100vh - 56px - 46px)';
        card.style.top = '46px';
        card.style.left = '50vw';
        card.style.borderRadius = '0';
    } else if (direction === 'full') {
        maximizeWindow(windowId);
    } else if (direction === 'center') {
        card.style.width = card.dataset.prevWidth || '530px';
        card.style.height = card.dataset.prevHeight || 'auto';
        card.style.top = '80px';
        const cardWidth = card.offsetWidth || 530;
        card.style.left = `calc(50vw - ${cardWidth / 2}px)`;
    }
    saveActiveWindowsState();
}

function updateTaskbar() {
    const container = document.getElementById('taskbar-windows');
    if (!container) return;

    container.innerHTML = '';

    Object.keys(activeWindows).forEach(winId => {
        const isMin = minimizedWindows[winId] || false;
        const name = windowNames[winId] || '💻 Pəncərə';

        const btn = document.createElement('button');
        btn.style.cssText = `
            background: ${isMin ? 'rgba(255,255,255,0.08)' : 'rgba(0, 210, 255, 0.15)'};
            color: #fff;
            border: 1px solid ${isMin ? '#444' : 'var(--accent-color)'};
            border-radius: 6px;
            padding: 5px 12px;
            cursor: pointer;
            font-size: 0.8rem;
            display: flex;
            align-items: center;
            gap: 6px;
            transition: all 0.2s;
        `;
        btn.innerHTML = `
            <span style="width: 6px; height: 6px; border-radius: 50%; background: ${isMin ? '#ff9800' : '#00e676'};"></span>
            ${name}
        `;

        btn.title = "Sol klik: Gizlət / Göstər | Sağ klik: Ekranın mərkəzinə gətir";

        btn.onclick = () => {
            if (isMin) {
                restoreWindow(winId);
                const b = document.getElementById(winId);
                const c = b ? b.querySelector('.modal-card') : null;
                if (c) clampWindowToScreen(c);
            } else {
                minimizeWindow(winId);
            }
        };

        // Sağ klik ilə itmiş və ya kənarda qalmış pəncərəni dərhal mərkəzə qaytar
        btn.oncontextmenu = (e) => {
            e.preventDefault();
            if (isMin) restoreWindow(winId);
            centerWindow(winId);
        };

        container.appendChild(btn);
    });
}

// Premium Toast Notifications System
function showToast(message, type = 'info') {
    let container = document.getElementById('toast-container');
    if (!container) {
        container = document.createElement('div');
        container.id = 'toast-container';
        container.style.cssText = `
            position: fixed;
            top: 56px;
            right: 20px;
            z-index: 10000005;
            display: flex;
            flex-direction: column;
            gap: 10px;
            pointer-events: none;
        `;
        document.body.appendChild(container);
    }

    const toast = document.createElement('div');
    toast.style.cssText = `
        min-width: 280px;
        padding: 12px 20px;
        border-radius: 8px;
        background: rgba(18, 20, 30, 0.9);
        backdrop-filter: blur(10px);
        -webkit-backdrop-filter: blur(10px);
        box-shadow: 0 10px 25px rgba(0,0,0,0.5);
        color: #fff;
        font-family: inherit;
        font-size: 0.88rem;
        display: flex;
        align-items: center;
        gap: 10px;
        pointer-events: auto;
        opacity: 0;
        transform: translateY(-20px);
        transition: all 0.35s cubic-bezier(0.68, -0.55, 0.27, 1.55);
        border: 1px solid rgba(255,255,255,0.08);
    `;

    let icon = 'ℹ️';
    if (type === 'success') {
        icon = '✅';
        toast.style.borderLeft = '4px solid #00e676';
    } else if (type === 'warning') {
        icon = '⚠️';
        toast.style.borderLeft = '4px solid #ff9800';
    } else if (type === 'error') {
        icon = '❌';
        toast.style.borderLeft = '4px solid #ff1744';
    } else {
        toast.style.borderLeft = '4px solid #00d2ff';
    }

    toast.innerHTML = `<span style="font-size: 1.1rem; line-height: 1;">${icon}</span><span style="flex:1;">${message}</span>`;
    container.appendChild(toast);

    setTimeout(() => {
        toast.style.opacity = '1';
        toast.style.transform = 'translateY(0)';
    }, 10);

    setTimeout(() => {
        toast.style.opacity = '0';
        toast.style.transform = 'translateY(-20px) scale(0.9)';
        setTimeout(() => {
            toast.remove();
            if (container.children.length === 0) {
                container.remove();
            }
        }, 350);
    }, 4000);
}

// ==========================================================================
// Universal Custom Confirm & Alert Dialog System (Modern Premium Modals)
// ==========================================================================

const modalOpenerMap = {};

function getVisibleFocusableElements(container) {
    if (!container) return [];
    const selector = [
        'a[href]',
        'button:not([disabled])',
        'input:not([type="hidden"]):not([disabled])',
        'select:not([disabled])',
        'textarea:not([disabled])',
        '[tabindex]:not([tabindex="-1"])'
    ].join(', ');
    return Array.from(container.querySelectorAll(selector)).filter((el) => {
        if (el.disabled || el.getAttribute('aria-hidden') === 'true') return false;
        const style = window.getComputedStyle(el);
        if (style.display === 'none' || style.visibility === 'hidden') return false;
        return el.getClientRects().length > 0;
    });
}

function getTopActiveModalId() {
    let topWindowId = null;
    let maxZ = -1;
    Object.keys(activeWindows).forEach((winId) => {
        if (activeWindows[winId] && !minimizedWindows[winId]) {
            const backdrop = document.getElementById(winId);
            if (backdrop && window.getComputedStyle(backdrop).display !== 'none') {
                const card = backdrop.querySelector('.modal-card');
                const z = card ? (parseInt(card.style.zIndex, 10) || 0) : 0;
                if (z >= maxZ) {
                    maxZ = z;
                    topWindowId = winId;
                }
            }
        }
    });
    return topWindowId;
}

function isConfirmModalOpen() {
    const confirmEl = document.getElementById('confirm-card-modal');
    return !!(confirmEl && window.getComputedStyle(confirmEl).display !== 'none');
}

function trapModalTabKey(e, container) {
    if (e.key !== 'Tab' || !container) return;
    const focusables = getVisibleFocusableElements(container);
    if (focusables.length === 0) {
        e.preventDefault();
        return;
    }
    const first = focusables[0];
    const last = focusables[focusables.length - 1];
    const active = document.activeElement;
    if (!container.contains(active)) {
        e.preventDefault();
        (e.shiftKey ? last : first).focus();
        return;
    }
    if (e.shiftKey && active === first) {
        e.preventDefault();
        last.focus();
    } else if (!e.shiftKey && active === last) {
        e.preventDefault();
        first.focus();
    }
}

function focusInitialModalElement(container) {
    const focusables = getVisibleFocusableElements(container);
    if (focusables.length === 0) return;
    const preferred = focusables.find((el) => {
        const tag = el.tagName;
        return tag === 'INPUT' || tag === 'SELECT' || tag === 'TEXTAREA';
    });
    (preferred || focusables[0]).focus();
}

/**
 * Modern Custom Confirm Modal (Promise-based)
 * @param {string|Object} options
 * @returns {Promise<boolean>}
 */
async function showConfirmModal(options) {
    if (!document.getElementById('confirm-card-modal')) await ensureModalsLoaded();
    let opts = {};
    if (typeof options === 'string') {
        opts = { message: options };
    } else if (typeof options === 'object' && options !== null) {
        opts = options;
    }

    const tr = (k, fb) => (window.mdI18n ? window.mdI18n.t(k) : fb);
    const title = opts.title || tr('confirm.defaultTitle', 'Təsdiq Tələb Olunur');
    const message = opts.message || opts.body || '';
    const subtitle = opts.subtitle || '';
    const warning = opts.warning || '';
    const confirmText = opts.confirmText || tr('confirm.confirmBtn', 'Təsdiqlə');
    const cancelText = opts.cancelText || tr('confirm.cancelBtn', 'Ləğv Et');
    const type = opts.type || (warning || opts.danger ? 'danger' : 'primary'); // 'danger' | 'warning' | 'primary' | 'info'
    const defaultIcon = type === 'danger' ? '⚠️' : (type === 'warning' ? '⚡' : '❓');
    const icon = opts.icon || defaultIcon;

    return new Promise((resolve) => {
        const modal = document.getElementById('confirm-card-modal');
        if (!modal || isConfirmModalOpen()) {
            if (!modal && typeof showToast === 'function') showToast('Təsdiq kartı yüklənmədi. Yenidən cəhd edin.', 'error');
            resolve(false);
            return;
        }

        const iconEl = document.getElementById('confirm-card-icon');
        const iconWrap = document.getElementById('confirm-card-icon-wrap');
        const titleEl = document.getElementById('confirm-card-title');
        const subEl = document.getElementById('confirm-card-subtitle');
        const bodyEl = document.getElementById('confirm-card-body');
        const warnEl = document.getElementById('confirm-card-warning');
        const yesBtn = document.getElementById('confirm-card-yes');
        const noBtn = document.getElementById('confirm-card-no');

        if (iconEl) iconEl.textContent = icon;
        if (iconWrap) {
            if (type === 'danger') {
                iconWrap.style.background = 'rgba(239,68,68,0.14)';
                iconWrap.style.borderColor = 'rgba(239,68,68,0.35)';
            } else if (type === 'warning') {
                iconWrap.style.background = 'rgba(245,158,11,0.14)';
                iconWrap.style.borderColor = 'rgba(245,158,11,0.35)';
            } else {
                iconWrap.style.background = 'rgba(0,210,255,0.14)';
                iconWrap.style.borderColor = 'rgba(0,210,255,0.35)';
            }
        }

        if (titleEl) { if (window.mdI18n) window.mdI18n.bindText(titleEl, title); else titleEl.textContent = title; }
        if (subEl) {
            if (subtitle) {
                subEl.style.display = 'block';
                if (window.mdI18n) window.mdI18n.bindText(subEl, subtitle); else subEl.textContent = subtitle;
            } else {
                subEl.style.display = 'none';
            }
        }

        if (bodyEl) {
            bodyEl.removeAttribute('data-i18n');
            // Only legacy card templates use body. Messages may contain project or server input.
            bodyEl.style.whiteSpace = opts.body ? 'normal' : 'pre-line';
            if (opts.body && !opts.message) bodyEl.innerHTML = opts.body;
            else bodyEl.textContent = message;
            if (window.mdI18n && !String(message).includes('<')) window.mdI18n.bindText(bodyEl, message);
            bodyEl.style.display = message ? 'block' : 'none';
        }

        if (warnEl) {
            if (warning) {
                warnEl.style.display = 'block';
                warnEl.textContent = warning;
            } else {
                warnEl.style.display = 'none';
            }
        }

        if (noBtn) {
            noBtn.style.display = 'inline-block';
            if (window.mdI18n) window.mdI18n.bindText(noBtn, cancelText); else noBtn.textContent = cancelText;
        }

        if (yesBtn) {
            if (window.mdI18n) window.mdI18n.bindText(yesBtn, confirmText); else yesBtn.textContent = confirmText;
            if (type === 'danger') {
                yesBtn.style.background = 'linear-gradient(135deg, #ef4444, #dc2626)';
                yesBtn.style.color = '#fff';
            } else if (type === 'warning') {
                yesBtn.style.background = 'linear-gradient(135deg, #f59e0b, #d97706)';
                yesBtn.style.color = '#000';
            } else {
                yesBtn.style.background = 'linear-gradient(135deg, #7c3aed, #00d2ff)';
                yesBtn.style.color = '#fff';
            }
            if (opts.confirmStyle) {
                yesBtn.style.cssText += opts.confirmStyle;
            }
        }

        const openerEl = (document.activeElement && document.activeElement !== document.body)
            ? document.activeElement
            : null;
        modal.setAttribute('role', 'dialog');
        modal.setAttribute('aria-modal', 'true');
        modal.style.display = 'flex';
        modal.style.zIndex = '10000010';
        // A project link dialog may already occupy the browser's top layer.
        modal.showModal();
        const initialBtn = ((type === 'danger' || opts.focusCancel) && noBtn && window.getComputedStyle(noBtn).display !== 'none')
            ? noBtn
            : yesBtn;
        if (initialBtn) {
            initialBtn.focus();
        }

        let isDone = false;
        const cleanup = (result) => {
            if (isDone) return;
            isDone = true;
            modal.oncancel = null;
            modal.close();
            modal.style.display = 'none';
            document.removeEventListener('keydown', keyHandler, true);
            if (result && typeof opts.onConfirm === 'function') {
                opts.onConfirm();
            }
            if (openerEl?.isConnected) openerEl.focus();
            resolve(result);
        };

        const keyHandler = (e) => {
            if (e.key === 'Escape') {
                e.preventDefault();
                e.stopPropagation();
                e.stopImmediatePropagation();
                cleanup(false);
            } else if (e.key === 'Tab') {
                trapModalTabKey(e, modal);
            } else if (e.key === 'Enter') {
                if (document.activeElement === noBtn || document.activeElement === yesBtn) {
                    return;
                }
                if (type !== 'danger') {
                    e.preventDefault();
                    e.stopPropagation();
                    cleanup(true);
                }
            }
        };
        modal.oncancel = e => { e.preventDefault(); cleanup(false); };
        document.addEventListener('keydown', keyHandler, true);

        yesBtn.onclick = (e) => {
            e.stopPropagation();
            cleanup(true);
        };
        noBtn.onclick = (e) => {
            e.stopPropagation();
            cleanup(false);
        };
        modal.onclick = (e) => {
            if (e.target === modal) cleanup(false);
        };
    });
}

/**
 * Modern Custom Alert Modal (Promise-based)
 * @param {string|Object} options
 * @param {string} [customTitle]
 * @param {string} [customType]
 * @returns {Promise<void>}
 */
async function showAlertModal(options, customTitle, customType) {
    if (!document.getElementById('confirm-card-modal')) await ensureModalsLoaded();
    let opts = {};
    if (typeof options === 'string') {
        opts = {
            message: options,
            title: customTitle || 'Məlumat',
            type: customType || 'info'
        };
    } else if (typeof options === 'object' && options !== null) {
        opts = options;
    }

    const title = opts.title || 'Məlumat';
    const message = opts.message || opts.body || '';
    const subtitle = opts.subtitle || '';
    const buttonText = opts.buttonText || opts.okText || 'Tamam';
    const type = opts.type || 'info'; // 'info' | 'success' | 'warning' | 'error'
    const defaultIcon = type === 'success' ? '✅' : (type === 'error' ? '❌' : (type === 'warning' ? '⚠️' : 'ℹ️'));
    const icon = opts.icon || defaultIcon;

    return new Promise((resolve) => {
        const modal = document.getElementById('confirm-card-modal');
        if (!modal || isConfirmModalOpen()) {
            if (typeof showToast === 'function') showToast(message || title, type);
            resolve();
            return;
        }

        const iconEl = document.getElementById('confirm-card-icon');
        const iconWrap = document.getElementById('confirm-card-icon-wrap');
        const titleEl = document.getElementById('confirm-card-title');
        const subEl = document.getElementById('confirm-card-subtitle');
        const bodyEl = document.getElementById('confirm-card-body');
        const warnEl = document.getElementById('confirm-card-warning');
        const yesBtn = document.getElementById('confirm-card-yes');
        const noBtn = document.getElementById('confirm-card-no');

        if (iconEl) iconEl.textContent = icon;
        if (iconWrap) {
            if (type === 'success') {
                iconWrap.style.background = 'rgba(16,185,129,0.14)';
                iconWrap.style.borderColor = 'rgba(16,185,129,0.35)';
            } else if (type === 'error') {
                iconWrap.style.background = 'rgba(239,68,68,0.14)';
                iconWrap.style.borderColor = 'rgba(239,68,68,0.35)';
            } else {
                iconWrap.style.background = 'rgba(0,210,255,0.14)';
                iconWrap.style.borderColor = 'rgba(0,210,255,0.35)';
            }
        }

        if (titleEl) { if (window.mdI18n) window.mdI18n.bindText(titleEl, title); else titleEl.textContent = title; }
        if (subEl) {
            if (subtitle) {
                subEl.style.display = 'block';
                if (window.mdI18n) window.mdI18n.bindText(subEl, subtitle); else subEl.textContent = subtitle;
            } else {
                subEl.style.display = 'none';
            }
        }

        if (bodyEl) {
            bodyEl.removeAttribute('data-i18n');
            // Only legacy card templates use body. Messages may contain project or server input.
            bodyEl.style.whiteSpace = opts.body ? 'normal' : 'pre-line';
            if (opts.body && !opts.message) bodyEl.innerHTML = opts.body;
            else bodyEl.textContent = message;
            if (window.mdI18n && !String(message).includes('<')) window.mdI18n.bindText(bodyEl, message);
            bodyEl.style.display = message ? 'block' : 'none';
        }

        if (warnEl) warnEl.style.display = 'none';
        if (noBtn) noBtn.style.display = 'none';

        if (yesBtn) {
            if (window.mdI18n) window.mdI18n.bindText(yesBtn, buttonText); else yesBtn.textContent = buttonText;
            yesBtn.style.background = 'linear-gradient(135deg, #7c3aed, #00d2ff)';
            yesBtn.style.color = '#fff';
        }

        const openerEl = (document.activeElement && document.activeElement !== document.body)
            ? document.activeElement
            : null;
        modal.setAttribute('role', 'dialog');
        modal.setAttribute('aria-modal', 'true');
        modal.style.display = 'flex';
        modal.style.zIndex = '10000010';
        // A project link dialog may already occupy the browser's top layer.
        modal.showModal();
        if (yesBtn) {
            yesBtn.focus();
        }

        let isDone = false;
        const cleanup = () => {
            if (isDone) return;
            isDone = true;
            modal.oncancel = null;
            modal.close();
            modal.style.display = 'none';
            if (noBtn) noBtn.style.display = 'inline-block';
            document.removeEventListener('keydown', keyHandler, true);
            if (openerEl?.isConnected) openerEl.focus();
            resolve();
        };

        const keyHandler = (e) => {
            if (e.key === 'Escape') {
                e.preventDefault();
                e.stopPropagation();
                e.stopImmediatePropagation();
                cleanup();
            } else if (e.key === 'Tab') {
                trapModalTabKey(e, modal);
            } else if (e.key === 'Enter') {
                if (document.activeElement === yesBtn) return;
                e.preventDefault();
                e.stopPropagation();
                cleanup();
            }
        };
        modal.oncancel = e => { e.preventDefault(); cleanup(false); };
        document.addEventListener('keydown', keyHandler, true);

        yesBtn.onclick = (e) => {
            e.stopPropagation();
            cleanup();
        };
        modal.onclick = (e) => {
            if (e.target === modal) cleanup();
        };
    });
}

// Global Export
window.showConfirmModal = showConfirmModal;
window.showAlertModal = showAlertModal;
window.showConfirmCard = showConfirmModal;

// Brauzerin native alert() pəncərələrini tamamilə premium modal pəncərə ilə əvəzləyirik
try {
    window.alert = function(msg) {
        if (typeof showAlertModal === 'function') {
            return showAlertModal(String(msg));
        }
    };
} catch (e) {}

let modalsLoaded = false;
let modalsLoadingPromise = null;

async function ensureModalsLoaded() {
    if (modalsLoaded || document.getElementById('server-modal')) {
        modalsLoaded = true;
        return true;
    }
    if (modalsLoadingPromise) return modalsLoadingPromise;

    modalsLoadingPromise = (async () => {
        try {
            const resp = await fetch(`/modals/all_modals.html?v=${Date.now()}`);
            if (!resp.ok) throw new Error(`Status ${resp.status}`);
            const html = await resp.text();
            const container = document.getElementById('dynamic-modals-container');
            if (container) {
                container.innerHTML = html;
                modalsLoaded = true;
                if (window.mdI18n) {
                    window.mdI18n.apply(container);
                }
                if (window.lucide && typeof lucide.createIcons === 'function') {
                    lucide.createIcons();
                }
                return true;
            }
        } catch (e) {
            console.error('Modallar yüklənərkən xəta:', e);
        } finally {
            modalsLoadingPromise = null;
        }
        return false;
    })();

    return modalsLoadingPromise;
}

// Modal management
async function showModal(id) {
    if (!activeWindows[id] && document.activeElement && document.activeElement !== document.body) {
        modalOpenerMap[id] = document.activeElement;
    }
    if (!document.getElementById(id)) {
        await ensureModalsLoaded();
    }
    const backdrop = document.getElementById(id);
    if (!backdrop) return;
    backdrop.setAttribute('role', 'dialog');
    backdrop.setAttribute('aria-modal', 'true');

    const name = windowNames[id] || '💻 Pəncərə';
    initializeWindow(id, name);
    const card = backdrop.querySelector('.modal-card');
    if (card) {
        applySavedPosition(id, card);
        applySavedZoom(id, card);
        const curTop = parseInt(card.style.top, 10);
        if (isNaN(curTop) || curTop < 52) {
            card.style.top = '56px';
        }
        clampWindowToScreen(card);
        cleanDuplicateWindowCloseButtons(card);
        setTimeout(() => cleanDuplicateWindowCloseButtons(card), 80);
        setTimeout(() => cleanDuplicateWindowCloseButtons(card), 300);
    }

    backdrop.classList.add('active');
    backdrop.style.display = 'flex';

    activeWindows[id] = true;
    delete minimizedWindows[id];
    saveActiveWindowsState();

    if (id === 'activity-log-modal') {
        if (typeof startLiveActivityMonitor === 'function') {
            startLiveActivityMonitor();
        }
    }

    if (id === 'create-service-modal') {
        if (typeof loadWizServers === 'function') loadWizServers();
        if (typeof loadWizGithubRepos === 'function') loadWizGithubRepos();
    }

    if (id === 'postgres-modal') {
        if (typeof loadPgServers === 'function') loadPgServers();
        if (typeof fetchMyIpAddress === 'function') fetchMyIpAddress();
    }

    if (id === 'system-update-modal') {
        if (typeof initSystemUpdates === 'function') initSystemUpdates();
        if (typeof renderVersionCards === 'function') setTimeout(renderVersionCards, 300);
    }

    // Ümumi hook registry: window.modalOpenHooks['modal-id'] = async () => {...}
    if (window.modalOpenHooks && window.modalOpenHooks[id]) {
        try {
            await window.modalOpenHooks[id]();
        } catch (e) {
            console.warn(`modalOpenHook [${id}] xətası:`, e);
        }
    }

    bringToFront(id);
    updateTaskbar();

    if (card) {
        setTimeout(() => {
            if (!card.contains(document.activeElement)) {
                focusInitialModalElement(card);
            }
        }, 30);
    }

    if (id === 'plugins-modal' && typeof loadPlugins === 'function') await loadPlugins();
}

// Global modal close logic
function closeModal(id) {
    const backdrop = document.getElementById(id);
    if (!backdrop) return;

    backdrop.classList.remove('active');
    backdrop.style.display = 'none';

    const wasOpen = Boolean(activeWindows[id] || minimizedWindows[id]);
    delete activeWindows[id];
    delete minimizedWindows[id];
    if (wasOpen) {
        saveActiveWindowsState();
    }

    if (id === 'logs-modal') {
        stopLogPolling();
    }
    if (id === 'activity-log-modal') {
        if (typeof stopLiveActivityMonitor === 'function') {
            stopLiveActivityMonitor();
        }
    }

    if (id === 'create-service-modal') {
        if (typeof resetWizEnvVarsContainer === 'function') {
            resetWizEnvVarsContainer();
        }
    }

    // Əgər tab pəncərəsidirsə, uyğun chip-in aktivliyini sil
    if (id.startsWith('win-')) {
        const tabId = id.replace('win-', '');
        const chip = document.querySelector(`.topbar-nav-chip[data-topbar-tab="${tabId}"]`);
        if (chip) chip.classList.remove('active');

    }

    updateTaskbar();

    const opener = modalOpenerMap[id];
    delete modalOpenerMap[id];

    const remainingTopId = getTopActiveModalId();
    if (remainingTopId && !isConfirmModalOpen()) {
        const topCard = document.getElementById(remainingTopId)?.querySelector('.modal-card');
        if (topCard && !topCard.contains(document.activeElement)) {
            setTimeout(() => focusInitialModalElement(topCard), 10);
        }
    } else if (!isConfirmModalOpen() && opener && opener.isConnected && typeof opener.focus === 'function') {
        setTimeout(() => {
            if (opener.isConnected) opener.focus();
        }, 10);
    }
}


// ESC və Tab klaviatura idarəsi: yalnız ən üstdəki aktiv modalda işləyir
document.addEventListener('keydown', (e) => {
    if (isConfirmModalOpen()) {
        return;
    }

    if (e.key === 'Escape') {
        const topWindowId = getTopActiveModalId();
        if (topWindowId) {
            e.preventDefault();
            closeModal(topWindowId);
        }
        return;
    }

    if (e.key === 'Tab') {
        const topWindowId = getTopActiveModalId();
        if (topWindowId) {
            const topCard = document.getElementById(topWindowId)?.querySelector('.modal-card');
            if (topCard) {
                trapModalTabKey(e, topCard);
            }
        }
    }

    // Alt + R (və ya Ctrl + Alt + C): Aktiv pəncərəni dərhal mərkəzə bərpa et
    if ((e.altKey && (e.key === 'r' || e.key === 'R')) || (e.ctrlKey && e.altKey && (e.key === 'c' || e.key === 'C'))) {
        let topWindowId = null;
        let maxZ = -1;
        Object.keys(activeWindows).forEach(winId => {
            if (activeWindows[winId] && !minimizedWindows[winId]) {
                const backdrop = document.getElementById(winId);
                if (backdrop) {
                    const card = backdrop.querySelector('.modal-card');
                    if (card) {
                        const z = parseInt(card.style.zIndex) || 0;
                        if (z > maxZ) {
                            maxZ = z;
                            topWindowId = winId;
                        }
                    }
                }
            }
        });
        if (topWindowId) {
            e.preventDefault();
            centerWindow(topWindowId);
        }
    }
});

// ==========================================================================
// Universal Desktop Tab Window Launcher
// ==========================================================================
async function openDesktopWindow(tabId) {
    if (!tabId) return;
    if (tabId === 'autodeploy') tabId = 'background-services';
    if (tabId === 'activity-log-modal') {
        showModal('activity-log-modal');
        return;
    }
    if (tabId === 'plugins-modal') {
        showModal('plugins-modal');
        return;
    }

    const winId = 'win-' + tabId;

    // Əgər pəncərə artıq açıqdırsa
    if (activeWindows[winId]) {
        if (minimizedWindows[winId]) {
            restoreWindow(winId);
        }
        bringToFront(winId);
        const card = document.getElementById(winId)?.querySelector('.modal-card');
        if (card) {
            clampWindowToScreen(card);
            card.style.transition = 'box-shadow 0.25s ease';
            card.style.boxShadow = '0 0 35px rgba(0, 210, 255, 0.65)';
            setTimeout(() => {
                if (card) card.style.boxShadow = '';
            }, 500);
        }
        triggerTabSpecificLoader(tabId);
        return;
    }

    // Əgər tab hələ yüklənməyibsə, təmin et
    if (typeof ensureTabLoaded === 'function') {
        await ensureTabLoaded(tabId);
    }

    let backdrop = document.getElementById(winId);
    if (!backdrop) {
        const tabSection = document.getElementById(`tab-${tabId}`);
        if (!tabSection) {
            console.warn(`Tab bölməsi tapılmadı: tab-${tabId}`);
            return;
        }

        backdrop = document.createElement('div');
        backdrop.id = winId;
        backdrop.className = 'modal-backdrop desktop-tab-window';

        const card = document.createElement('div');
        card.className = 'modal-card desktop-tab-card';

        // Əvvəl saxlanmış ölçü və koordinatlar varsa, kart hələ ekrana düşməmiş təyin edirik (No flicker)
        const savedPosRaw = localStorage.getItem(`win_pos_${winId}`);
        let hasSavedDimensions = false;
        if (savedPosRaw) {
            try {
                const pos = JSON.parse(savedPosRaw);
                if (pos.width) { card.style.width = pos.width; hasSavedDimensions = true; }
                if (pos.height) { card.style.height = pos.height; hasSavedDimensions = true; }
                if (pos.top) card.style.top = pos.top;
                if (pos.left) card.style.left = pos.left;
            } catch (e) {}
        }

        if (!hasSavedDimensions) {
            // Geniş iş sahəsi ölçüləri
            let initialW = Math.min(Math.max(window.innerWidth * 0.82, 720), 1200);
            let initialH = Math.min(Math.max(window.innerHeight * 0.78, 520), 800);
            if (tabId === 'dashboard') {
                initialW = Math.min(Math.max(window.innerWidth * 0.70, 680), 920);
                initialH = Math.min(Math.max(window.innerHeight * 0.68, 480), 620);
            }
            card.style.width = `${initialW}px`;
            card.style.height = `${initialH}px`;
        }
        card.style.minWidth = '480px';
        card.style.minHeight = '360px';

        // Tab section-u card daxilinə köçürürük
        tabSection.style.display = 'flex';
        tabSection.style.flexDirection = 'column';
        tabSection.style.flex = '1';
        tabSection.style.height = '100%';
        tabSection.classList.add('active');

        card.appendChild(tabSection);
        backdrop.appendChild(card);
        document.body.appendChild(backdrop);
    } else {
        // Əgər pəncərə artıq mövcuddursa, amma tabSection əsas səhifəyə qaytarılmışdısa, yenidən pəncərəyə bağla
        const tabSection = document.getElementById(`tab-${tabId}`);
        const targetContainer = backdrop.querySelector('.win-body') || backdrop.querySelector('.modal-card');
        if (tabSection && targetContainer && tabSection.parentElement !== targetContainer) {
            tabSection.style.display = 'flex';
            tabSection.style.flexDirection = 'column';
            tabSection.style.flex = '1';
            tabSection.style.height = '100%';
            tabSection.classList.add('active');
            targetContainer.appendChild(tabSection);
        }
    }

    // Pəncərəni açırıq
    await showModal(winId);

    // Kaskad mövqe (əgər yaddaşda əvvəlki mövqe yoxdursa)
    const card = backdrop.querySelector('.modal-card');
    if (card && !localStorage.getItem(`win_pos_${winId}`)) {
        const count = Object.keys(activeWindows).length;
        const offsetIndex = count % 5;
        const topPos = 58 + (offsetIndex * 26);
        const cardW = card.offsetWidth || 800;
        const leftPos = Math.max(15, Math.floor((window.innerWidth - cardW) / 2) + ((offsetIndex - 2) * 30));
        card.style.top = `${topPos}px`;
        card.style.left = `${leftPos}px`;
        clampWindowToScreen(card);
    }

    // Tab-a uyğun məlumat yükləyicisini işə sal
    triggerTabSpecificLoader(tabId);
}

function triggerTabSpecificLoader(tabId) {
    if (tabId === 'background-services') {
        if (typeof switchBgSubTab === 'function') {
            const savedBgSub = sessionStorage.getItem('active_bg_subtab') || (typeof currentBgSubTab !== 'undefined' ? currentBgSubTab : 'autodeploy');
            switchBgSubTab(savedBgSub);
        }
    } else if (tabId === 'servers') {
        if (typeof loadServers === 'function') loadServers();
    } else if (tabId === 'applications') {
        if (typeof loadApplications === 'function') loadApplications();
    } else if (tabId === 'keys-tokens') {
        if (typeof initKeysTokens === 'function') initKeysTokens();
    } else if (tabId === 'dashboard') {
        if (typeof fetchServerStats === 'function') fetchServerStats();
    }

    if (window.lucide && typeof lucide.createIcons === 'function') {
        lucide.createIcons();
    }
}

window.openDesktopWindow = openDesktopWindow;

// Brauzer və ya monitor ölçüsü dəyişdikdə bütün aktiv pəncərələri avtomatik ekran hüdudlarına qaytar
window.addEventListener('resize', () => {
    Object.keys(activeWindows).forEach(winId => {
        if (activeWindows[winId] && !minimizedWindows[winId]) {
            const backdrop = document.getElementById(winId);
            if (backdrop) {
                const card = backdrop.querySelector('.modal-card');
                if (card) {
                    clampWindowToScreen(card);
                }
            }
        }
    });
});

// Header Hover Dropdown-dan birbaşa pəncərə və alt-taba keçid funksiyası
async function navigateDesktopSubTab(mainTabId, subTabId, actionFn) {
    if (!mainTabId) return;

    if (mainTabId.startsWith('modal:')) {
        const modalId = mainTabId.replace('modal:', '');
        showModal(modalId);
        if (typeof actionFn === 'function') {
            setTimeout(actionFn, 100);
        }
        return;
    }

    if (mainTabId === 'background-services' && subTabId) {
        try {
            sessionStorage.setItem('active_bg_subtab', subTabId);
        } catch (e) {}
    }

    await openDesktopWindow(mainTabId);

    const applySubTab = () => {
        if (mainTabId === 'background-services' && subTabId) {
            if (typeof switchBgSubTab === 'function') switchBgSubTab(subTabId);
        } else if (mainTabId === 'keys-tokens' && subTabId) {
            if (typeof switchCoolifySubTab === 'function') switchCoolifySubTab(subTabId);
        } else if (mainTabId === 'applications' && subTabId) {
            if (typeof switchAppTab === 'function') switchAppTab(subTabId);
        }

        if (typeof actionFn === 'function') {
            actionFn();
        }
    };

    applySubTab();
    setTimeout(applySubTab, 120);
    setTimeout(applySubTab, 350);
}
window.navigateDesktopSubTab = navigateDesktopSubTab;
