if (typeof document !== 'undefined' && document.head && !document.querySelector('link[rel="icon"]')) {
    const icon = document.createElement('link');
    icon.rel = 'icon';
    icon.href = '/favicon.png';
    document.head.append(icon);
}
// DeployMaster Authentication & Query Cache Module (Frontend)

(function () {
    const originalFetch = window.fetch.bind(window);

    // =======================================================================
    // Məhdud TTL Keş, In-Flight Coalescing, Invalidation və Sessiya Epoxası
    // =======================================================================
    const MAX_CACHE_ENTRIES = 64;
    const CACHE_RULES = [
        { prefix: '/api/servers', exactOnly: true, ttlMs: 5000 },
        { prefix: '/api/applications', exactOnly: true, ttlMs: 5000 },
        { prefix: '/api/plugins', exactOnly: true, ttlMs: 10000 },
        { prefix: '/api/activity-logs', exactOnly: false, ttlMs: 5000 },
    ];

    let sessionEpoch = 1;
    let cacheRevision = 0;
    const responseCache = new Map(); // cacheKey -> { bodyText, status, statusText, headersEntries, expiresAt, epoch }
    const inFlightRequests = new Map(); // cacheKey -> Promise<{ bodyText, status, statusText, headersEntries, ok, epoch }>

    function getHeaderValue(headers, name) {
        if (!headers) return null;
        const lower = name.toLowerCase();
        if (headers instanceof Headers) {
            return headers.get(name);
        }
        for (const k of Object.keys(headers)) {
            if (k.toLowerCase() === lower) return headers[k];
        }
        return null;
    }

    function matchCacheRule(pathname) {
        for (const rule of CACHE_RULES) {
            if (rule.exactOnly) {
                if (pathname.split('?')[0] === rule.prefix) return rule;
            } else if (pathname === rule.prefix || pathname.startsWith(rule.prefix + '?')) {
                return rule;
            }
        }
        return null;
    }

    function normalizeApiPath(resource) {
        if (typeof resource !== 'string') return null;
        try {
            const u = new URL(resource, window.location.origin);
            return u.origin === window.location.origin ? u.pathname + u.search : null;
        } catch (_) {
            return resource;
        }
    }

    function pruneCacheIfNeeded(now) {
        for (const [k, v] of responseCache.entries()) {
            if (v.expiresAt <= now || v.epoch !== sessionEpoch) {
                responseCache.delete(k);
            }
        }
        while (responseCache.size >= MAX_CACHE_ENTRIES) {
            const oldestKey = responseCache.keys().next().value;
            if (oldestKey === undefined) break;
            responseCache.delete(oldestKey);
        }
    }

    function buildClonedResponse(payload) {
        return new Response([204, 205, 304].includes(payload.status) ? null : payload.bodyText, {
            status: payload.status,
            statusText: payload.statusText,
            headers: new Headers(payload.headersEntries),
        });
    }

    function invalidateByPrefix(prefixes) {
        cacheRevision += 1;
        for (const k of Array.from(responseCache.keys())) {
            if (prefixes.some((p) => k === p || k.startsWith(p + '?'))) {
                responseCache.delete(k);
            }
        }
        for (const k of Array.from(inFlightRequests.keys())) {
            if (prefixes.some((p) => k === p || k.startsWith(p + '?'))) {
                inFlightRequests.delete(k);
            }
        }
    }

    function invalidateForMutation(pathname) {
        if (pathname.startsWith('/api/servers')) {
            invalidateByPrefix(['/api/servers', '/api/applications', '/api/activity-logs']);
        } else if (pathname.startsWith('/api/applications') || pathname.startsWith('/api/deploy')) {
            invalidateByPrefix(['/api/applications', '/api/activity-logs']);
        } else if (pathname.startsWith('/api/plugins')) {
            invalidateByPrefix(['/api/plugins', '/api/applications', '/api/activity-logs']);
        } else if (pathname.startsWith('/api/activity-logs')) {
            invalidateByPrefix(['/api/activity-logs']);
        } else if (pathname.startsWith('/api/')) {
            cacheRevision += 1;
            responseCache.clear();
            inFlightRequests.clear();
        }
    }

    function clearCacheAndAdvanceEpoch() {
        if (typeof clearWizardDraft === 'function') clearWizardDraft();
        sessionEpoch += 1;
        responseCache.clear();
        inFlightRequests.clear();
    }

    window.mdApiCache = {
        clear: clearCacheAndAdvanceEpoch,
        invalidateAll: () => {
            cacheRevision += 1;
            responseCache.clear();
            inFlightRequests.clear();
        },
        invalidate: invalidateByPrefix,
        size: () => responseCache.size,
        inFlightSize: () => inFlightRequests.size,
        epoch: () => sessionEpoch,
    };

    // Intercept native fetch to handle CSRF, 401 Auth redirects, TTL cache & coalescing
    window.fetch = async function (resource, options = {}) {
        options.headers = options.headers || {};

        let isHeadersInstance = options.headers instanceof Headers;
        let method = (options.method || 'GET').toUpperCase();

        if (typeof resource === 'string' && resource.startsWith('/api/')) {
            if (isHeadersInstance) {
                if (!options.headers.has('X-MD-CSRF')) options.headers.set('X-MD-CSRF', '1');
            } else {
                if (!options.headers['X-MD-CSRF']) options.headers['X-MD-CSRF'] = '1';
            }
        }

        const apiPath = normalizeApiPath(resource);
        const isApi = typeof apiPath === 'string' && apiPath.startsWith('/api/');
        const pathname = isApi ? apiPath.split('?')[0] : '';

        // Mutasiya sorğularında əlaqəli keş dərhal sıfırlanır (həm əvvəl, həm sonra)
        if (isApi && method !== 'GET' && method !== 'HEAD') {
            invalidateForMutation(pathname);
            const mutResp = await originalFetch(resource, options);
            if (mutResp.ok) {
                invalidateForMutation(pathname);
            }
            return mutResp;
        }

        const cacheRule = isApi && method === 'GET' && !options.signal && !getHeaderValue(options.headers, 'Authorization') && options.credentials !== 'omit' ? matchCacheRule(apiPath) : null;
        const bypassCache =
            options.cache === 'reload' ||
            options.cache === 'no-store' ||
            getHeaderValue(options.headers, 'X-MD-Bypass-Cache') === '1' ||
            (isApi && (apiPath.includes('force=1') || apiPath.includes('refresh=1')));

        if (cacheRule) {
            const reqEpoch = sessionEpoch;
            if (bypassCache) invalidateByPrefix([pathname]);
            const reqRevision = cacheRevision;
            const now = Date.now();

            if (!bypassCache) {
                const cached = responseCache.get(apiPath);
                if (cached && cached.epoch === reqEpoch && cached.expiresAt > now) {
                    return buildClonedResponse(cached);
                }
                const existingFlight = inFlightRequests.get(apiPath);
                if (existingFlight) {
                    const payload = await existingFlight;
                    if (payload.epoch !== sessionEpoch) {
                        return new Response(JSON.stringify({ error: 'session_changed' }), {
                            status: 401,
                            headers: { 'Content-Type': 'application/json' },
                        });
                    }
                    if (payload.revision !== cacheRevision) throw new DOMException('Request invalidated', 'AbortError');
                    return buildClonedResponse(payload);
                }
            } else {
                responseCache.delete(apiPath);
            }

            const flightPromise = (async () => {
                const res = await originalFetch(resource, options);
                const bodyText = await res.text();
                const headersEntries = [];
                res.headers.forEach((v, k) => headersEntries.push([k, v]));
                const payload = {
                    bodyText,
                    status: res.status,
                    statusText: res.statusText,
                    headersEntries,
                    ok: res.ok,
                    epoch: reqEpoch,
                    revision: reqRevision,
                };

                // Yalnız uğurlu cavablar və eyni aktiv sessiya epoxası keşlənir!
                if (res.ok && reqEpoch === sessionEpoch && reqRevision === cacheRevision) {
                    const writeNow = Date.now();
                    pruneCacheIfNeeded(writeNow);
                    responseCache.set(apiPath, {
                        ...payload,
                        expiresAt: writeNow + cacheRule.ttlMs,
                    });
                }

                if (res.status === 401 && reqEpoch === sessionEpoch && !apiPath.startsWith('/api/auth/')) {
                    clearCacheAndAdvanceEpoch();
                    let isSetup = false;
                    try {
                        const errJson = JSON.parse(bodyText);
                        if (errJson.error === 'setup_required' || errJson.setup_required) {
                            isSetup = true;
                        }
                    } catch (_) {}
                    if (isSetup || document.getElementById('setup-token')) {
                        showAuthModal('setup');
                    } else {
                        showAuthModal('login');
                    }
                }
                return payload;
            })();

            if (!bypassCache) {
                inFlightRequests.set(apiPath, flightPromise);
            }
            try {
                const payload = await flightPromise;
                // Köhnə sessiyanın gecikmiş cavabı yeni sessiyaya yazılmamalıdır
                if (payload.epoch !== sessionEpoch) {
                    return new Response(JSON.stringify({ error: 'session_changed' }), {
                        status: 401,
                        headers: { 'Content-Type': 'application/json' },
                    });
                }
                if (payload.revision !== cacheRevision) throw new DOMException('Request invalidated', 'AbortError');
                return buildClonedResponse(payload);
            } finally {
                if (inFlightRequests.get(apiPath) === flightPromise) {
                    inFlightRequests.delete(apiPath);
                }
            }
        }

        const response = await originalFetch(resource, options);

        if (response.status === 401 && typeof resource === 'string' && resource.startsWith('/api/') && !resource.startsWith('/api/auth/')) {
            clearCacheAndAdvanceEpoch();
            const clone = response.clone();
            let isSetup = false;
            try {
                const errJson = await clone.json();
                if (errJson.error === 'setup_required' || errJson.setup_required) {
                    isSetup = true;
                }
            } catch (_) {}

            if (isSetup || document.getElementById('setup-token')) {
                showAuthModal('setup');
            } else {
                showAuthModal('login');
            }
        }

        return response;
    };

    window.checkSystemAuthStatus = async function () {
        try {
            const res = await originalFetch('/api/auth/status');
            if (res.ok) {
                const data = await res.json();
                if (data.setup_required || data.needs_setup) {
                    window._mdAuthenticated = false;
                    clearCacheAndAdvanceEpoch();
                    showAuthModal('setup');
                    return false;
                } else if (!data.authenticated) {
                    window._mdAuthenticated = false;
                    clearCacheAndAdvanceEpoch();
                    showAuthModal('login');
                    return false;
                } else {
                    window._mdAuthenticated = true;
                    hideAuthModal();
                    renderUserBadge(data.username);
                    return true;
                }
            }
        } catch (e) {
            console.error('Auth status check error:', e);
        }
        window._mdAuthenticated = false;
        return false;
    };

    function renderUserBadge(username) {
        let badgeContainer = document.getElementById('auth-topbar-user-badge');
        if (!badgeContainer) {
            const topbarActions = document.querySelector('.topbar-actions') || document.querySelector('.topbar-right');
            if (topbarActions) {
                badgeContainer = document.createElement('div');
                badgeContainer.id = 'auth-topbar-user-badge';
                badgeContainer.style.display = 'flex';
                badgeContainer.style.alignItems = 'center';
                badgeContainer.style.gap = '0.5rem';
                badgeContainer.style.marginLeft = '0.5rem';
                topbarActions.appendChild(badgeContainer);
            }
        }

        if (badgeContainer) {
            const logoutLabel = window.mdI18n ? window.mdI18n.t('auth.logout') : 'Çıxış';
            const logoutTitle = window.mdI18n ? window.mdI18n.t('auth.logoutTitle') : 'Sistemdən çıxış';
            badgeContainer.innerHTML = `
                <div style="display:flex;align-items:center;gap:0.4rem;padding:0.25rem 0.6rem;background:rgba(255,255,255,0.05);border:1px solid rgba(255,255,255,0.1);border-radius:6px;font-size:0.75rem;">
                    <span style="color:#00d2ff;">👤</span>
                    <span id="auth-current-username" style="font-weight:600;color:#f1f5f9;">${username || 'admin'}</span>
                    <button id="auth-logout-btn" onclick="handleLogout()" data-i18n="auth.logout" data-i18n-title="auth.logoutTitle" data-i18n-aria-label="auth.logoutTitle" title="${logoutTitle}" aria-label="${logoutTitle}" style="background:transparent;border:none;color:#ff4d4d;cursor:pointer;padding:0 2px;margin-left:4px;font-size:0.75rem;font-weight:600;">${logoutLabel}</button>
                </div>
            `;
        }
    }

    window.handleLogout = async function () {
        clearCacheAndAdvanceEpoch();
        try {
            await window.fetch('/api/auth/logout', { method: 'POST' });
            clearViewSession();
            window.location.reload();
        } catch (e) {
            console.error('Logout error:', e);
        }
    };

    function authLangSelectHtml() {
        const cur = window.mdI18n ? window.mdI18n.getLanguage() : 'az';
        const aria = window.mdI18n ? window.mdI18n.t('nav.langSelect') : 'Dil seçimi';
        return `<select id="auth-lang-select" data-i18n-aria-label="nav.langSelect" aria-label="${aria}" onchange="if(window.mdI18n) window.mdI18n.setLanguage(this.value)" style="position:absolute;top:14px;right:14px;background:rgba(255,255,255,0.08);color:#e2e8f0;border:1px solid rgba(255,255,255,0.16);border-radius:6px;padding:3px 6px;font-size:0.72rem;font-weight:600;cursor:pointer;">
            <option value="az" ${cur === 'az' ? 'selected' : ''} style="background:#0f172a;">AZ</option>
            <option value="en" ${cur === 'en' ? 'selected' : ''} style="background:#0f172a;">EN</option>
            <option value="tr" ${cur === 'tr' ? 'selected' : ''} style="background:#0f172a;">TR</option>
            <option value="ru" ${cur === 'ru' ? 'selected' : ''} style="background:#0f172a;">RU</option>
        </select>`;
    }

    function clearViewSession(){
        window._mdAuthenticated=false;
        window.dispatchEvent(new Event('md:session-end'));
        for(const key of ['active_tab','active_app_id','active_app_subtab','active_bg_subtab','active_keys_subtab',
            'desktop_windows_state','md.create.v1','md.project.view'])sessionStorage.removeItem(key);
        if(history.state?.mdView)history.replaceState({...history.state,mdView:null},'');
    }

    function showAuthModal(type) {
        clearViewSession();
        const authPage = document.getElementById('md-auth-page');
        if (document.getElementById('md-dashboard-page')) {
            window.location.replace('/');
            return;
        }
        let overlay = document.getElementById('md-auth-overlay');
        if (!overlay) {
            overlay = document.createElement('div');
            overlay.id = 'md-auth-overlay';
            overlay.style.position = 'fixed';
            overlay.style.top = '0';
            overlay.style.left = '0';
            overlay.style.width = '100vw';
            overlay.style.height = '100vh';
            overlay.style.background = 'rgba(10, 15, 29, 0.92)';
            overlay.style.backdropFilter = 'blur(10px)';
            overlay.style.zIndex = '99999';
            overlay.style.display = 'flex';
            overlay.style.alignItems = 'center';
            overlay.style.justifyContent = 'center';
            overlay.style.overflowY = 'auto';
            overlay.style.padding = '1rem';
            if (authPage) {
                overlay.style.position = 'static';
                overlay.style.width = '100%';
                overlay.style.height = 'auto';
                overlay.style.minHeight = '100dvh';
                overlay.style.boxSizing = 'border-box';
            }
            (authPage || document.body).appendChild(overlay);
        }

        overlay.style.display = 'flex';
        const tr = (k, fb) => (window.mdI18n ? window.mdI18n.t(k) : fb);

        if (type === 'setup') {
            overlay.innerHTML = `
                <div style="position: relative; width: 400px; max-width: 90vw; background: #111827; border: 1px solid rgba(0, 210, 255, 0.25); border-radius: 12px; padding: 2rem; box-shadow: 0 20px 40px rgba(0,0,0,0.6); color: #f8fafc; font-family: system-ui, -apple-system, sans-serif;">
                    ${authLangSelectHtml()}
                    <div style="text-align: center; margin-bottom: 1.5rem;">
                        <div style="font-size: 2.2rem; margin-bottom: 0.5rem;">🚀</div>
                        <h3 data-i18n="auth.setup.title" style="margin: 0; font-size: 1.25rem; font-weight: 700; color: #fff;">${tr('auth.setup.title', 'DeployMaster Quraşdırma')}</h3>
                        <p data-i18n="auth.setup.desc" style="margin: 0.4rem 0 0; font-size: 0.8rem; color: #94a3b8;">${tr('auth.setup.desc', 'İlkin inzibatçı hesabını quraşdırmaq üçün server konsolundan aldığınız birdəfəlik bootstrap tokenini daxil edin.')}</p>
                    </div>
                    <form id="md-setup-form" onsubmit="submitSetup(event)">
                        <div style="margin-bottom: 1rem;">
                            <label data-i18n="auth.setup.tokenLabel" style="display: block; font-size: 0.75rem; font-weight: 600; color: #cbd5e1; margin-bottom: 0.35rem;">${tr('auth.setup.tokenLabel', 'Bootstrap Token (Server konsolundan)')}</label>
                            <input id="setup-token" type="text" required placeholder="md_boot_..." style="width: 100%; padding: 0.6rem 0.75rem; background: rgba(0,0,0,0.4); border: 1px solid rgba(0, 210, 255, 0.4); border-radius: 6px; color: #00d2ff; font-family: monospace; font-size: 0.85rem;" />
                        </div>
                        <div style="margin-bottom: 1rem;">
                            <label data-i18n="auth.setup.userLabel" style="display: block; font-size: 0.75rem; font-weight: 600; color: #cbd5e1; margin-bottom: 0.35rem;">${tr('auth.setup.userLabel', 'İnzibatçı İstifadəçi Adı')}</label>
                            <input id="setup-username" type="text" value="admin" required style="width: 100%; padding: 0.6rem 0.75rem; background: rgba(0,0,0,0.4); border: 1px solid rgba(255,255,255,0.15); border-radius: 6px; color: #fff; font-size: 0.85rem;" />
                        </div>
                        <div style="margin-bottom: 1.25rem;">
                            <label data-i18n="auth.setup.passLabel" style="display: block; font-size: 0.75rem; font-weight: 600; color: #cbd5e1; margin-bottom: 0.35rem;">${tr('auth.setup.passLabel', 'Təhlükəsiz Parol')}</label>
                            <input id="setup-password" type="password" required placeholder="••••••••" style="width: 100%; padding: 0.6rem 0.75rem; background: rgba(0,0,0,0.4); border: 1px solid rgba(255,255,255,0.15); border-radius: 6px; color: #fff; font-size: 0.85rem;" />
                        </div>
                        <div id="setup-error-msg" style="display:none; color: #ff4d4d; font-size: 0.78rem; margin-bottom: 0.85rem; text-align: center;"></div>
                        <button type="submit" id="setup-btn" data-i18n="auth.setup.submit" style="width: 100%; padding: 0.65rem; background: #00d2ff; color: #000; border: none; border-radius: 6px; font-weight: 700; font-size: 0.88rem; cursor: pointer; transition: opacity 0.2s;">
                            ${tr('auth.setup.submit', 'Quraşdır və Daxil Ol')}
                        </button>
                    </form>
                </div>
            `;
        } else {
            overlay.innerHTML = `
                <div style="position: relative; width: 380px; max-width: 90vw; background: #111827; border: 1px solid rgba(255, 255, 255, 0.15); border-radius: 12px; padding: 2rem; box-shadow: 0 20px 40px rgba(0,0,0,0.6); color: #f8fafc; font-family: system-ui, -apple-system, sans-serif;">
                    ${authLangSelectHtml()}
                    <div style="text-align: center; margin-bottom: 1.5rem;">
                        <div style="font-size: 2.2rem; margin-bottom: 0.5rem;">🔐</div>
                        <h3 data-i18n="auth.login.title" style="margin: 0; font-size: 1.25rem; font-weight: 700; color: #fff;">${tr('auth.login.title', 'DeployMaster Giriş')}</h3>
                        <p data-i18n="auth.login.desc" style="margin: 0.4rem 0 0; font-size: 0.8rem; color: #94a3b8;">${tr('auth.login.desc', 'Davam etmək üçün hesabınıza daxil olun.')}</p>
                    </div>
                    <form id="md-login-form" onsubmit="submitLogin(event)">
                        <div style="margin-bottom: 1rem;">
                            <label data-i18n="auth.login.userLabel" style="display: block; font-size: 0.75rem; font-weight: 600; color: #cbd5e1; margin-bottom: 0.35rem;">${tr('auth.login.userLabel', 'İstifadəçi Adı')}</label>
                            <input id="login-username" type="text" value="admin" required style="width: 100%; padding: 0.6rem 0.75rem; background: rgba(0,0,0,0.4); border: 1px solid rgba(255,255,255,0.15); border-radius: 6px; color: #fff; font-size: 0.85rem;" />
                        </div>
                        <div style="margin-bottom: 1.25rem;">
                            <label for="login-password" data-i18n="auth.login.passLabel" style="display: block; font-size: 0.75rem; font-weight: 600; color: #cbd5e1; margin-bottom: 0.35rem;">${tr('auth.login.passLabel', 'Parol')}</label>
                            <div style="display:flex;align-items:stretch;gap:6px">
                                <input id="login-password" type="password" autocomplete="current-password" required placeholder="••••••••" style="flex:1; min-width:0; padding: 0.6rem 0.75rem; background: rgba(0,0,0,0.4); border: 1px solid rgba(255,255,255,0.15); border-radius: 6px; color: #fff; font-size: 0.85rem;" />
                                <button id="login-visibility" type="button" aria-controls="login-password" aria-pressed="false" style="background:#1e293b;color:#a5ddff;border:1px solid #43536c;border-radius:6px;padding:0 10px;cursor:pointer;min-height:40px">Göstər</button>
                            </div>
                        </div>
                        <p id="mfa-step" role="status" hidden style="color:#6ee7b7;margin:0 0 14px">Parol qəbul edildi. Authenticator tətbiqindəki 6 rəqəmli kodu daxil et.</p>
                        <label id="login-code-row" hidden>2FA və ya bərpa kodu<input id="login-code" type="text" maxlength="32" autocomplete="one-time-code" style="width:100%;padding:10px;margin:6px 0 12px"></label>
                        <div id="login-error-msg" style="display:none; color: #ff4d4d; font-size: 0.78rem; margin-bottom: 0.85rem; text-align: center;"></div>
                        <button type="submit" id="login-btn" data-i18n="auth.login.submit" style="width: 100%; padding: 0.65rem; background: #00d2ff; color: #000; border: none; border-radius: 6px; font-weight: 700; font-size: 0.88rem; cursor: pointer; transition: opacity 0.2s;">
                            ${tr('auth.login.submit', 'Daxil Ol')}
                        </button>
                    <button type="button" id="login-back" hidden style="background:transparent;color:#93c5fd;border:0;padding:12px;cursor:pointer;width:100%">← Parola qayıt</button>
                    </form>
                </div>
            `;
        }

        const toggle = document.getElementById('login-visibility');
        if (toggle) {
            const field = document.getElementById('login-password');
            const setVisible = visible => {
                const labels = {az:['Göstər','Gizlət'],en:['Show','Hide'],tr:['Göster','Gizle'],ru:['Показать','Скрыть']};
                field.type = visible ? 'text' : 'password';
                toggle.textContent = (labels[document.documentElement.lang] || labels.az)[Number(visible)];
                toggle.setAttribute('aria-pressed', String(visible));
            };
            const back = document.getElementById('login-back');
            back.onclick = () => {
                document.getElementById('login-code').value = '';
                field.value = '';
                window.location.reload();
            };
            setVisible(false);
            toggle.onclick = () => setVisible(field.type === 'password');
            field.form.addEventListener('submit', () => setVisible(false), true);
            document.addEventListener('visibilitychange', function hidePassword() {
                if (!toggle.isConnected) document.removeEventListener('visibilitychange', hidePassword);
                else if (document.hidden) setVisible(false);
            });
        }

        setTimeout(() => {
            const firstField = type === 'setup'
                ? document.getElementById('setup-token')
                : document.getElementById('login-password');
            if (firstField) firstField.focus();
        }, 30);
    }

    function hideAuthModal() {
        const overlay = document.getElementById('md-auth-overlay');
        if (overlay) overlay.style.display = 'none';
    }

    window.submitSetup = async function (e) {
        e.preventDefault();
        const t = document.getElementById('setup-token').value.trim();
        const u = document.getElementById('setup-username').value.trim();
        const p = document.getElementById('setup-password').value;
        const err = document.getElementById('setup-error-msg');
        const btn = document.getElementById('setup-btn');

        const tr = (k, fb) => (window.mdI18n ? window.mdI18n.t(k) : fb);
        btn.disabled = true;
        btn.innerText = tr('auth.setup.submitting', 'Quraşdırılır...');
        err.style.display = 'none';

        try {
            const res = await originalFetch('/api/auth/setup', {
                method: 'POST',
                headers: { 
                    'Content-Type': 'application/json',
                    'X-MD-CSRF': '1'
                },
                body: JSON.stringify({ username: u, password: p, bootstrap_token: t }),
            });
            if (res.ok) {
                hideAuthModal();
                window.location.reload();
            } else {
                const data = await res.json().catch(() => ({}));
                err.innerText = window.mdI18n ? window.mdI18n.translateError(data.error, res.status) : (data.error || tr('auth.setupFailed', 'Quraşdırma uğursuz oldu.'));
                err.style.display = 'block';
                btn.disabled = false;
                btn.innerText = tr('auth.setup.submit', 'Quraşdır və Daxil Ol');
            }
        } catch (e) {
            err.innerText = tr('auth.networkError', 'Şəbəkə xətası.');
            err.style.display = 'block';
            btn.disabled = false;
            btn.innerText = tr('auth.setup.submit', 'Quraşdır və Daxil Ol');
        }
    };

    window.submitLogin = async function (e) {
        e.preventDefault();
        const u = document.getElementById('login-username').value.trim();
        const p = document.getElementById('login-password').value;
        const err = document.getElementById('login-error-msg');
        const btn = document.getElementById('login-btn');

        const tr = (k, fb) => (window.mdI18n ? window.mdI18n.t(k) : fb);
        btn.disabled = true;
        btn.innerText = tr('auth.login.submitting', 'Yoxlanılır...');
        err.style.display = 'none';

        try {
            const res = await originalFetch('/api/auth/login', {
                method: 'POST',
                headers: { 
                    'Content-Type': 'application/json',
                    'X-MD-CSRF': '1'
                },
                body: JSON.stringify({ username: u, password: p, code: document.getElementById("login-code").value.trim() }),
            });
            if (res.ok) {
                hideAuthModal();
                window.location.reload();
            } else {
                const data = await res.json().catch(() => ({}));
                const code = document.getElementById('login-code');
                if (data.mfa) {
                    const retry = !!code.value.trim();
                    document.getElementById('login-username').parentElement.hidden = true;
                    document.getElementById('login-password').parentElement.parentElement.hidden = true;
                    document.getElementById('login-code-row').hidden = false;
                    document.getElementById('mfa-step').hidden = false;
                    document.getElementById('login-back').hidden = false;
                    code.required = true;
                    code.value = '';
                    code.focus();
                    btn.disabled = false;
                    btn.removeAttribute('data-i18n');
                    btn.textContent = 'Kodu təsdiqlə';
                    if (retry) {
                        err.textContent = 'Kod yanlışdır, vaxtı bitib və ya artıq istifadə olunub. Yeni kod daxil et.';
                        err.style.display = 'block';
                    }
                    return;
                }
                err.innerText = window.mdI18n ? window.mdI18n.translateError(data.error, res.status) : (data.error || tr('auth.loginFailed', 'İstifadəçi adı və ya parol yanlışdır.'));
                err.style.display = 'block';
                btn.disabled = false;
                btn.innerText = tr('auth.login.submit', 'Daxil Ol');
            }
        } catch (e) {
            err.innerText = tr('auth.networkError', 'Şəbəkə xətası.');
            err.style.display = 'block';
            btn.disabled = false;
            btn.innerText = tr('auth.login.submit', 'Daxil Ol');
        }
    };

    // DOMContentLoaded zamanı status yoxlanışı (app.js tərəfindən də await edilir)
    if (document.readyState === 'loading') {
        // app.js DOMContentLoaded handler-i checkSystemAuthStatus() çağırır
    } else {
        window.checkSystemAuthStatus();
    }
})();
