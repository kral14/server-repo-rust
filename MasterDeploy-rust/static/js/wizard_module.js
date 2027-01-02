// Koyeb-style Wizard Variables
let wizSelectedSource = '';
let wizSelectedRepo = null; // { full_name, private, clone_url }
let wizSelectedBuildOption = 'buildpack';

const draftKey = 'md.create.v1';
const draftFields = ['app-name','app-repo','app-port','app-branch','app-memory','app-cpu',
    'deploy-type','registry-image','bp-work-dir','df-work-dir','df-path','df-target'];
const wizField = id => document.getElementById('wiz-' + id);
let pendingWizardServer = '';
let wizardPortEdited = false;
let wizardActive = false;
function getWizardDraft() {
    try {
        const d = JSON.parse(sessionStorage.getItem(draftKey));
        if (d?.fields && Date.now()-d.time < 86400000) return d;
    } catch {}
    return null;
}
function renderWizardDraft() {
    const header = document.querySelector('#tab-applications .tab-header-btn');
    if (!header) return;
    let button = document.getElementById('resume-wizard');
    const draft = getWizardDraft();
    if (!draft) { button?.remove(); return; }
    if (!button) {
        button = document.createElement('button');
        button.className = 'btn btn-secondary';
        button.id = 'resume-wizard';
        button.onclick = () => showCreateServiceTab();
        header.append(button);
    }
    button.textContent = 'Qaralama · ' + (draft.fields['app-name'] || 'Davam et').slice(0,32);
}
function clearWizardDraft() {
    wizardActive = false;
    try { sessionStorage.removeItem(draftKey); } catch {}
    renderWizardDraft();
}
function saveWizardDraft() {
    if (!wizardActive) return;
    const fields = {};
    for (const id of draftFields) {
        const value = wizField(id)?.value || '';
        if (['app-repo','registry-image'].includes(id) &&
            (/[?#]/.test(value) || (value.includes('@') && !/^git@[\w.-]+:/.test(value)))) continue;
        fields[id] = value;
    }
    const env = Array.from(document.querySelectorAll('#wiz-env-vars-container .wiz-env-key'))
        .map(el=>el.value.trim()).filter(k=>/^[A-Za-z_][A-Za-z0-9_]*$/.test(k));
    const draft = {fields, env, time:Date.now(), build:wizSelectedBuildOption,
        server:pendingWizardServer || wizField('app-server')?.value || '',
        step:Number(document.querySelector('#create-service-modal .wizard-step.active')?.id.slice(-1)) || 1};
    try {
        sessionStorage.setItem(draftKey, JSON.stringify(draft));
        renderWizardDraft();
    } catch {
        const notice = document.getElementById('draft-status');
        if (notice) notice.textContent = 'Brauzer qaralamanı saxlaya bilmədi.';
    }
}
function setupWizardDraft() {
    const modal = document.getElementById('create-service-modal');
    const body = modal.querySelector('.modal-body');
    if (!document.getElementById('draft-status')) {
        const bar = document.createElement('div');
        bar.className = 'uc-draft-bar';
        bar.innerHTML = '<span id="draft-status"></span><button type="button" class="btn btn-secondary">Sıfırla</button>';
        bar.querySelector('button').onclick = async () => {
            if (!await showConfirmModal({ title: 'Qaralamanı sıfırla', message: 'Qaralama və daxil edilmiş məlumatlar silinsin?', confirmText: 'Sıfırla', type: 'danger' })) return;
            clearWizardDraft();
            showCreateServiceTab();
        };
        body.prepend(bar);
        const update = e => {
            if (bar.contains(e.target)) return;
            if (e.target.id === 'wiz-app-port') wizardPortEdited = true;
            if (e.target.id === 'wiz-app-server') pendingWizardServer = '';
            saveWizardDraft();
        };
        modal.addEventListener('input',update);
        modal.addEventListener('change',update);
        modal.addEventListener('click', e=>{
            if (e.target.closest('.uc-env-copy-btn')) return;
            if (e.target.closest('.source-card,.wiz-env-var-row,.wizard-step button,.build-card')) update(e);
        },true);
    }
    const d = getWizardDraft();
    document.getElementById('draft-status').textContent = (d ? 'Qaralama bərpa edildi. ' : 'Bu vərəqdə avtomatik saxlanır. ') +
        'ENV dəyərləri, əmrlər, məxfi linklər və yüksək səlahiyyət seçimi saxlanmır.';
    for (const id of ['bp-build-command','bp-run-command','df-entrypoint','df-command','bp-work-dir','df-work-dir','df-path','df-target']) {
        if (wizField(id)) wizField(id).value = '';
    }
    for (const id of ['bp-privileged','df-privileged']) if (wizField(id)) wizField(id).checked=false;
    wizField('deploy-type').value='git';
    pendingWizardServer = d?.server || '';
    wizardPortEdited = !!d;
    wizField('app-server').innerHTML = '';
    if (d) {
        for (const id of draftFields) if (wizField(id) && typeof d.fields[id]==='string') wizField(id).value=d.fields[id];
        if (Array.isArray(d.env) && d.env.length) {
            wizField('env-vars-container').replaceChildren();
            for (const key of d.env) {
                addWizEnvVarRow();
                const row = wizField('env-vars-container').lastElementChild;
                row.querySelector('.wiz-env-key').value=key;
                row.querySelector('.wiz-env-value').placeholder='Dəyəri yenidən daxil edin';
                row.querySelector('.wiz-env-value').dataset.restored='1';
            }
        }
        wizSelectedSource = wizField('deploy-type').value==='image' ? 'docker' : 'github';
    }
    selectBuildOption(d?.build === 'dockerfile' ? 'dockerfile' : (d?.build === 'buildpack' ? 'buildpack' : 'auto'));
    toggleDeployTypeFields('wiz');
    wizField('branch-group').style.display = 'block';
    initWizardSettingsV2();
    // Birbaşa kompakt Sazlamalar ekranını aç (üst GitHub / Docker tabları ilə)
    syncWizardSourceTabs(wizField('deploy-type')?.value === 'image' ? 'image' : 'git');
    goToStep(4);
    if (wizSelectedSource === 'docker') openWizardPanel('source');
    wizardActive = true;
}

function syncWizardSourceTabs(deployType) {
    const isImg = deployType === 'image';
    wizSelectedSource = isImg ? 'docker' : 'github';
    const sel = wizField('deploy-type');
    if (sel && sel.value !== deployType) sel.value = deployType;
    if (typeof toggleDeployTypeFields === 'function') toggleDeployTypeFields('wiz');
    document.querySelectorAll('.uw-source-tab').forEach((btn) => {
        const on = btn.dataset.uwSource === deployType;
        btn.classList.toggle('active', on);
        btn.setAttribute('aria-selected', String(on));
    });
}

function openWizardPanel(key) {
    document.querySelector('#wizard-config-form .uw-nav [data-uw-tab="' + key + '"]')?.click();
}

function initWizardSettingsV2() {
    const form = document.getElementById('wizard-config-form');
    if (!form) return;
    if (form.dataset.uwSv2 === '1') {
        const collapsed = localStorage.getItem('md.sv_nav_collapsed') === '1';
        form.querySelector('.uw-sv2')?.classList.toggle('is-nav-collapsed', collapsed);
        form.querySelector('.uw-nav button[data-uw-tab="general"]')?.click();
        syncWizardSourceTabs(wizField('deploy-type')?.value === 'image' ? 'image' : 'git');
        return;
    }
    const sections = [...form.querySelectorAll(':scope > .accordion-section')];
    if (sections.length < 4) return;
    form.dataset.uwSv2 = '1';

    // Üst GitHub / Docker tab zolağı (step-1 seçimi əvəzinə birbaşa buradan keçid!)
    const topBar = form.querySelector('.wizard-actions-top');
    if (topBar) {
        const oldBack = topBar.querySelector('button:first-child');
        if (oldBack) oldBack.remove();
        const tabs = document.createElement('div');
        tabs.className = 'uw-source-tabs';
        tabs.setAttribute('role', 'tablist');
        tabs.setAttribute('aria-label', 'Layihə mənbə növü');
        const gitBtn = document.createElement('button');
        gitBtn.type = 'button';
        gitBtn.className = 'uw-source-tab active';
        gitBtn.setAttribute('role', 'tab');
        gitBtn.dataset.uwSource = 'git';
        gitBtn.innerHTML = '<svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><line x1="6" y1="3" x2="6" y2="15"/><circle cx="18" cy="6" r="3"/><circle cx="6" cy="18" r="3"/><path d="M18 9a9 9 0 0 1-9 9"/></svg><span>GitHub</span>';
        gitBtn.onclick = () => {
            syncWizardSourceTabs('git');
            openWizardPanel('source');
            saveWizardDraft();
        };
        const imgBtn = document.createElement('button');
        imgBtn.type = 'button';
        imgBtn.className = 'uw-source-tab';
        imgBtn.setAttribute('role', 'tab');
        imgBtn.dataset.uwSource = 'image';
        imgBtn.innerHTML = '<svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M21 8a2 2 0 0 0-1-1.73l-7-4a2 2 0 0 0-2 0l-7 4A2 2 0 0 0 3 8v8a2 2 0 0 0 1 1.73l7 4a2 2 0 0 0 2 0l7-4A2 2 0 0 0 21 16Z"/><path d="m3.3 7 8.7 5 8.7-5"/><path d="M12 22V12"/></svg><span>Docker</span>';
        imgBtn.onclick = () => {
            syncWizardSourceTabs('image');
            openWizardPanel('source');
            saveWizardDraft();
        };
        tabs.append(gitBtn, imgBtn);
        topBar.prepend(tabs);
    }

    // Mənbə select dəyişəndə də üst tablarla sinxron qalsın
    wizField('deploy-type')?.addEventListener('change', (e) => {
        syncWizardSourceTabs(e.target.value === 'image' ? 'image' : 'git');
        if (wizSelectedSource === 'github') loadWizGithubRepos();
    });

    const layout = document.createElement('div');
    layout.className = 'uw-sv2';
    const nav = document.createElement('nav');
    nav.className = 'uw-nav';
    const content = document.createElement('div');
    content.className = 'uw-content';

    const toggleBtn = document.createElement('button');
    toggleBtn.type = 'button';
    toggleBtn.className = 'uw-nav-toggle';
    const applyCollapse = (collapsed) => {
        layout.classList.toggle('is-nav-collapsed', collapsed);
        toggleBtn.setAttribute('aria-expanded', String(!collapsed));
        toggleBtn.title = collapsed ? 'Menyunu aç' : 'Menyunu yığ';
        toggleBtn.setAttribute('aria-label', toggleBtn.title);
        toggleBtn.innerHTML = collapsed
            ? '<svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="3" width="18" height="18" rx="2"/><line x1="9" y1="3" x2="9" y2="21"/><polyline points="13 9 16 12 13 15"/></svg>'
            : '<svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="3" width="18" height="18" rx="2"/><line x1="9" y1="3" x2="9" y2="21"/><polyline points="15 9 12 12 15 15"/></svg><span>Yığ</span>';
    };
    toggleBtn.onclick = () => {
        const next = !layout.classList.contains('is-nav-collapsed');
        try { localStorage.setItem('md.sv_nav_collapsed', next ? '1' : '0'); } catch (_) {}
        applyCollapse(next);
    };
    nav.append(toggleBtn);
    nav.addEventListener('dblclick', (e) => { if (e.target === nav) toggleBtn.click(); });

    const meta = [
        { key: 'general', label: 'Ümumi', icon: '<svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="3" width="7" height="9" rx="1"/><rect x="14" y="3" width="7" height="5" rx="1"/><rect x="14" y="12" width="7" height="9" rx="1"/><rect x="3" y="16" width="7" height="5" rx="1"/></svg>' },
        { key: 'source', label: 'Mənbə', icon: '<svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><line x1="6" y1="3" x2="6" y2="15"/><circle cx="18" cy="6" r="3"/><circle cx="6" cy="18" r="3"/><path d="M18 9a9 9 0 0 1-9 9"/></svg>' },
        { key: 'env', label: 'ENV', icon: '<svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><circle cx="7.5" cy="15.5" r="4.5"/><path d="m21 2-9.6 9.6"/><path d="m15.5 7.5 3 3L22 7l-3-3"/></svg>' },
        { key: 'resources', label: 'Resurslar', icon: '<svg viewBox="0 0 24 24" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="4" y="4" width="16" height="16" rx="2"/><rect x="9" y="9" width="6" height="6"/><path d="M9 1v3M15 1v3M9 20v3M15 20v3M20 9h3M20 14h3M1 9h3M1 14h3"/></svg>' },
    ];

    const activate = (idx) => {
        sections.forEach((sec, j) => {
            const on = j === idx;
            sec.classList.toggle('uw-active', on);
            sec.style.setProperty('display', on ? 'block' : 'none', 'important');
            const inner = sec.querySelector('.accordion-content');
            if (inner) inner.style.setProperty('display', on ? 'flex' : 'none', 'important');
            const btn = nav.querySelectorAll('button[data-uw-tab]')[j];
            if (btn) btn.setAttribute('aria-pressed', String(on));
        });
        if (idx === 1 && wizSelectedSource === 'github' && typeof loadWizGithubRepos === 'function') {
            loadWizGithubRepos();
        }
    };

    sections.forEach((sec, idx) => {
        const info = meta[idx] || { key: 'tab-' + idx, label: 'Bölmə ' + (idx + 1), icon: '' };
        sec.classList.add('uw-panel');
        const body = sec.querySelector('.accordion-content') || sec;
        const h4 = document.createElement('h4');
        h4.className = 'uw-panel-title';
        h4.textContent = info.label;
        body.prepend(h4);

        const btn = document.createElement('button');
        btn.type = 'button';
        btn.dataset.uwTab = info.key;
        btn.title = info.label;
        btn.setAttribute('aria-label', info.label);
        btn.innerHTML = info.icon + '<span></span>';
        btn.querySelector('span').textContent = info.label;
        btn.onclick = () => activate(idx);
        nav.append(btn);
        content.append(sec);
    });

    layout.append(nav, content);
    form.append(layout);
    applyCollapse(localStorage.getItem('md.sv_nav_collapsed') === '1');
    activate(0);
    syncWizardSourceTabs(wizField('deploy-type')?.value === 'image' ? 'image' : 'git');
}
async function showCreateServiceTab() {
    if (!document.getElementById('create-service-modal')) await ensureModalsLoaded();
    wizardActive = false;
    wizSelectedSource = '';
    wizSelectedRepo = null;
    wizSelectedBuildOption = 'buildpack';

    // Select default buildpack card active class
    document.getElementById('buildpack-card').classList.add('active');
    document.getElementById('dockerfile-card').classList.remove('active');

    // Reset inputs
    const manualRepo = document.getElementById('manual-public-repo');
    if (manualRepo) manualRepo.value = '';
    const repoSearch = document.getElementById('repo-search');
    if (repoSearch) repoSearch.value = '';
    const wizAppName = document.getElementById('wiz-app-name');
    if (wizAppName) wizAppName.value = '';
    const wizAppRepo = document.getElementById('wiz-app-repo');
    if (wizAppRepo) wizAppRepo.value = '';
    const wizRegImg = document.getElementById('wiz-registry-image');
    if (wizRegImg) wizRegImg.value = '';

    const wizBranch = document.getElementById('wiz-app-branch');
    if (wizBranch) wizBranch.value = 'main';
    const wizPort = document.getElementById('wiz-app-port');
    if (wizPort) wizPort.value = '8080';
    const wizBuildCmd = document.getElementById('wiz-build-cmd');
    if (wizBuildCmd) wizBuildCmd.value = '';
    const wizRunCmd = document.getElementById('wiz-run-cmd');
    if (wizRunCmd) wizRunCmd.value = '';
    const wizDfPath = document.getElementById('wiz-dockerfile-path');
    if (wizDfPath) wizDfPath.value = '';
    const wizEntry = document.getElementById('wiz-entrypoint');
    if (wizEntry) wizEntry.value = '';
    const wizCmd = document.getElementById('wiz-command');
    if (wizCmd) wizCmd.value = '';
    const wizTarget = document.getElementById('wiz-target');
    if (wizTarget) wizTarget.value = '';
    const wizWorkDir = document.getElementById('wiz-work-dir');
    if (wizWorkDir) wizWorkDir.value = '';
    const memInput = document.getElementById('wiz-app-memory');
    if (memInput) memInput.value = '';
    const cpuInput = document.getElementById('wiz-app-cpu');
    if (cpuInput) cpuInput.value = '';

    // CRITICAL: Reset dynamic ENV variables container so previous apps do not leak env vars
    if (typeof resetWizEnvVarsContainer === 'function') {
        resetWizEnvVarsContainer();
    }


    setupWizardDraft();
    showModal('create-service-modal');
}

function goToStep(step) {
    // Hide all steps
    document.querySelectorAll('.wizard-step').forEach(el => el.classList.remove('active'));

    // Show current step
    const targetStep = document.getElementById(`wizard-step-${step}`);
    if (targetStep) {
        targetStep.classList.add('active');
    }

    // Toggle buildpack vs dockerfile config visibility when going to step 3
    if (step === 3) {
        selectBuildOption(wizSelectedBuildOption || 'buildpack');
    }

    // When going to step 4, ensure servers and GitHub repos are loaded
    if (step === 4) {
        loadWizServers();
        if (wizSelectedSource === 'github') loadWizGithubRepos();
    }

    if (step >= 3) saveWizardDraft();
    if (document.body.classList.contains('debug-mode')) {
        setTimeout(updateDebugDimensions, 100);
    }
}

function selectSource(source) {
    wizSelectedSource = source;
    wizField('deploy-type').value = source === 'docker' ? 'image' : 'git';
    toggleDeployTypeFields('wiz');
    if (source === 'github') {
        goToStep(2);
        loadGithubRepos(); // Auto-load repos using token
    } else {
        // Docker selected - skip to step 4 config with Docker adjustments
        wizSelectedRepo = { full_name: 'docker-image', private: false, isDocker: true };
        document.getElementById('wiz-app-name').value = 'my-docker-service';
        document.getElementById('wiz-branch-group').style.display = 'none'; // Docker doesn't need branches

        // Adjust the service label to ask for docker image instead of github URL
        const parent = document.getElementById('wiz-app-name').parentElement;
        // We will just pre-fill wiz-app-name and add another field for Docker Image if needed.
        // For simplicity, we can let user enter name and then we will customize configuration.
        // Let's go to Step 4 directly.
        resetWizEnvVarsContainer();
        syncWizardSourceTabs('image');
        goToStep(4);
        openWizardPanel('source');
    }
}

function selectBuildOption(option) {
    wizSelectedBuildOption = option;
    saveWizardDraft();
    const bpCard = document.getElementById('buildpack-card');
    const dfCard = document.getElementById('dockerfile-card');
    const bpContainer = document.getElementById('wiz-bp-container');
    const dfContainer = document.getElementById('wiz-df-container');

    if (option === 'buildpack') {
        bpCard.classList.add('active');
        dfCard.classList.remove('active');
        bpContainer.style.display = 'block';
        dfContainer.style.display = 'none';
    } else {
        bpCard.classList.remove('active');
        dfCard.classList.add('active');
        bpContainer.style.display = 'none';
        dfContainer.style.display = 'block';
    }
}

// Collapsible Panel Toggler helper
function toggleCollapsible(id, header) {
    const el = document.getElementById(id);
    const arrow = header.querySelector('.arrow-icon');
    if (el.style.display === 'none' || el.style.display === '') {
        el.style.display = 'block';
        arrow.style.transform = 'rotate(90deg)';
        header.style.borderBottomLeftRadius = '0px';
        header.style.borderBottomRightRadius = '0px';
    } else {
        el.style.display = 'none';
        arrow.style.transform = 'rotate(0deg)';
        header.style.borderBottomLeftRadius = '12px';
        header.style.borderBottomRightRadius = '12px';
    }
}

// Render dynamic repo list
function renderReposList(repos) {
    const reposList = document.getElementById('github-repos-list');
    if (repos.length === 0) {
        reposList.innerHTML = '<div class="no-data">Heç bir repozitoriya tapılmadı</div>';
        return;
    }

    reposList.innerHTML = repos.map(repo => {
        const isPrivate = repo.private;
        const badgeClass = isPrivate ? 'badge-private' : 'badge-public';
        const badgeText = isPrivate ? 'Private' : 'Public';
        return `
            <div class="repo-list-item" onclick="selectRepo('${repo.full_name}', ${isPrivate})">
                <span style="font-weight: 500; font-family: monospace;">🐱 ${repo.full_name}</span>
                <span class="${badgeClass}">${badgeText}</span>
            </div>
        `;
    }).join('');
}

function filterRepos() {
    const searchVal = document.getElementById('repo-search').value.toLowerCase().trim();
    if (!searchVal) {
        renderReposList(gitHubRepos);
        return;
    }
    const filtered = gitHubRepos.filter(r => r.full_name.toLowerCase().includes(searchVal));
    renderReposList(filtered);
}

// Import public repo manually
function importManualRepo() {
    const url = document.getElementById('manual-public-repo').value.trim();
    if (!url) {
        alert("Lütfən public repository URL-i daxil edin!");
        return;
    }
    if (!url.startsWith('http')) {
        alert("Düzgün bir URL daxil edin (məs. https://github.com/owner/repo)!");
        return;
    }

    wizField('app-repo').value = url;
    // Parse owner/repo name
    let name = url.replace('https://github.com/', '').replace('.git', '');
    wizSelectedRepo = { full_name: name, private: false, manualUrl: url };

    document.getElementById('wiz-app-name').value = name.split('/').pop() || 'public-app';
    document.getElementById('wiz-branch-group').style.display = 'block';

    // Populate default branch select option
    document.getElementById('wiz-app-branch').innerHTML = '<option value="main">main</option><option value="master">master</option>';

    resetWizEnvVarsContainer();
    loadWizServers();
    goToStep(3);
}

async function selectRepo(repoFullName, isPrivate) {
    wizSelectedRepo = { full_name: repoFullName, private: isPrivate };

    wizField('app-repo').value = 'https://github.com/' + repoFullName + '.git';
    // Pre-fill app name
    const appName = repoFullName.split('/').pop();
    document.getElementById('wiz-app-name').value = appName;
    document.getElementById('wiz-branch-group').style.display = 'block';

    // Load branches from GitHub API
    const branchSelect = document.getElementById('wiz-app-branch');
    branchSelect.innerHTML = '<option value="">Budaqlar yüklənir...</option>';

    const token = githubToken;

    try {
        const res = await fetch(`https://api.github.com/repos/${repoFullName}/branches`, {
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
            branchSelect.innerHTML = '<option value="main">main</option><option value="master">master</option>';
        }
    } catch (e) {
        console.error(e);
        branchSelect.innerHTML = '<option value="main">main</option>';
    }

    resetWizEnvVarsContainer();
    loadWizServers();
    goToStep(3);
}

async function loadWizServers() {
    try {
        const res = await fetch('/api/servers');
        const servers = await res.json();
        const serverSelect = document.getElementById('wiz-app-server');
        const appServerSelect = document.getElementById('app-server');

        if (servers.length === 0) {
            if (serverSelect) serverSelect.innerHTML = `<option value="">Öncə server əlavə edin</option>`;
            if (appServerSelect) appServerSelect.innerHTML = `<option value="">Öncə server əlavə edin</option>`;
            return;
        }

        const optionsHtml = servers.map(s => `<option value="${s.id}">${s.name} (${s.ip})</option>`).join('');
        if (serverSelect) {
            const selected = pendingWizardServer || serverSelect.value;
            serverSelect.innerHTML = optionsHtml;
            if (selected) serverSelect.value = selected;
            if (serverSelect.value) pendingWizardServer = '';
            updateServerStatsAdvisor('wiz-app-server', 'wiz-server-advisor', 'wiz-app-memory', 'wiz-app-cpu');
            checkServerPortAvailability(serverSelect.value);

            serverSelect.onchange = () => {
                updateServerStatsAdvisor('wiz-app-server', 'wiz-server-advisor', 'wiz-app-memory', 'wiz-app-cpu');
                checkServerPortAvailability(serverSelect.value);
            };

            const portInput = document.getElementById('wiz-app-port');
            if (portInput) {
                portInput.oninput = validateWizPort;
            }
        }
        if (appServerSelect) appServerSelect.innerHTML = optionsHtml;
    } catch (e) {
        console.error("loadWizServers error:", e);
    }
}

let wizOccupiedPorts = [];

async function checkServerPortAvailability(serverId) {
    if (!serverId) return;
    const portInput = document.getElementById('wiz-app-port');
    
    try {
        const res = await fetch(`/api/servers/${serverId}/used-ports`);
        if (!res.ok) return;
        const data = await res.json();
        wizOccupiedPorts = data.ports || [];
        
        // Auto-suggest free port if current is generic 8080 or occupied
        const currentPort = parseInt(portInput?.value) || 8080;
        const isOccupied = wizOccupiedPorts.some(p => p.port === currentPort);
        
        if (!wizardPortEdited && portInput && (currentPort === 8080 || isOccupied)) {
            if (data.suggested_port) {
                portInput.value = data.suggested_port;
            }
        }
        validateWizPort();
    } catch (e) {
        console.error("checkServerPortAvailability error:", e);
    }
}

function validateWizPort() {
    const portInput = document.getElementById('wiz-app-port');
    let warningEl = document.getElementById('wiz-port-conflict-msg');
    const submitBtn = document.getElementById('btn-wiz-submit-deploy');
    if (!portInput) return;
    
    if (!warningEl) {
        warningEl = document.createElement('div');
        warningEl.id = 'wiz-port-conflict-msg';
        warningEl.style.cssText = 'font-size: 0.8rem; margin-top: 5px; transition: all 0.2s;';
        portInput.parentNode.appendChild(warningEl);
    }
    
    const portVal = parseInt(portInput.value);
    if (!portVal) {
        warningEl.innerHTML = '';
        if (submitBtn) submitBtn.disabled = false;
        return;
    }
    
    const conflict = wizOccupiedPorts.find(p => p.port === portVal);
    if (conflict) {
        warningEl.innerHTML = `<span style="color: #ff5252; font-weight: 500;">❌ XƏBƏRDARLIQ: ${portVal} portu bu serverdə artıq '<b>${conflict.name}</b>' konteyneri tərəfindən tutulub!</span>`;
        if (submitBtn) {
            submitBtn.disabled = true;
            submitBtn.title = 'Port toqquşması var. Boş bir port seçin.';
        }
    } else {
        warningEl.innerHTML = `<span style="color: #22c55e; font-size: 11px; display: inline-flex; align-items: center; gap: 4px; white-space: nowrap;"><span style="width:6px;height:6px;border-radius:50%;background:#22c55e;display:inline-block;"></span>Port ${portVal} boşdur</span>`;
        if (submitBtn) {
            submitBtn.disabled = false;
            submitBtn.title = '';
        }
    }
}


let githubRequest = 0;
const ghBase = '/api/settings/github-profiles';
async function ghRequest(path, options = {}) {
    const response = await fetch(ghBase + path, {cache:'no-store', ...options});
    if (!response.ok) {
        const msg = await response.text();
        throw Error(msg.startsWith('<') ? 'GitHub sorğusu alınmadı' : msg.slice(0,160));
    }
    return response.json();
}
async function loadWizGithubRepos(forceRefresh = false, preferred = '') {
    const list = document.getElementById('wiz-repo-select');
    if (!list) return;
    let profiles = document.getElementById('wiz-gh-profile');
    if (!profiles) {
        list.parentElement.insertAdjacentHTML('beforebegin', `
          <div style="display:grid;gap:6px">
            <label for="wiz-gh-profile">GitHub profili</label>
            <div style="display:flex;gap:6px;flex-wrap:wrap">
              <select id="wiz-gh-profile" style="min-width:0;flex:1;background:var(--bg-dark);color:inherit;padding:6px;border:1px solid var(--card-border);border-radius:6px"></select>
              <button class="btn btn-secondary btn-xs" type="button" id="wiz-gh-new">+ Profil</button>
              <button class="btn btn-secondary btn-xs" type="button" id="wiz-gh-remove" hidden>Sil</button>
            </div>
            <div id="wiz-gh-fields" hidden>
              <input aria-label="Profil adı" placeholder="Profil adı (istəyə bağlı)" maxlength="50">
              <input aria-label="GitHub tokeni" type="password" autocomplete="new-password" placeholder="GitHub tokeni">
              <button type="button" class="btn btn-primary btn-xs">Yoxla və əlavə et</button>
              <div role="alert"></div>
            </div>
            <small role="status" id="wiz-gh-note"></small>
          </div>`);
        profiles = document.getElementById('wiz-gh-profile');
        const fields = document.getElementById('wiz-gh-fields');
        const [label,token] = fields.querySelectorAll('input');
        const reset = id => {
            document.getElementById('wiz-app-repo').value = '';
            document.getElementById('wiz-app-branch').value = 'main';
            wizSelectedRepo = null;
            loadWizGithubRepos(true,id);
        };
        profiles.onchange = () => reset(profiles.value);
        document.getElementById('wiz-gh-new').onclick = () => {
            fields.hidden = !fields.hidden;
            token.value = '';
            fields.querySelector('[role=alert]').textContent = '';
            if (!fields.hidden) label.focus();
        };
        fields.querySelector('button').onclick = async function(){
            const msg = fields.querySelector('[role=alert]');
            if (!window.isSecureContext) { msg.textContent='HTTPS və ya lokal paneldən istifadə edin.'; return; }
            this.disabled = true;
            msg.textContent = 'GitHub yoxlanır…';
            try {
                const body = JSON.stringify({label:label.value,token:token.value});
                token.value = '';
                const p = await ghRequest('',{method:'POST',headers:{'Content-Type':'application/json'},body});
                fields.hidden = true;
                label.value = '';
                reset(p.id);
            } catch(e) { msg.textContent=e.message; }
            finally { this.disabled = false; }
        };
        document.getElementById('wiz-gh-remove').onclick = async function(){
            const profileId = profiles.value;
            if (!await showConfirmModal({ title: 'GitHub profilini sil', message: 'Seçilmiş GitHub profili silinsin?', confirmText: 'Sil', type: 'danger' }) || profiles.value !== profileId) return;
            try {
                await ghRequest('/'+encodeURIComponent(profiles.value),{method:'DELETE'});
                profiles.value = '';
                reset('default');
            } catch(e){ document.getElementById('wiz-gh-note').textContent=e.message; }
        };
    }
    const seq = ++githubRequest;
    const note = document.getElementById('wiz-gh-note');
    const remove = document.getElementById('wiz-gh-remove');
    const wanted = preferred || profiles.value || 'default';
    note.classList.add('md-loading');
    note.textContent = 'Profillər yüklənir…';
    list.replaceChildren(new Option('Yüklənir…',''));
    list.disabled = true;
    remove.hidden = true;
    try {
        const rows = await ghRequest('');
        if (seq !== githubRequest) return;
        rows.sort((a,b)=>Number(b.id==='default')-Number(a.id==='default'));
        profiles.replaceChildren(...rows.map(p=>new Option(p.label+' · '+p.mask,p.id)));
        if (rows.some(p=>p.id===wanted)) profiles.value = wanted;
        if (!rows.length) {
            profiles.add(new Option('Profil yoxdur',''));
            note.textContent='Profil əlavə edin və ya açıq repo URL-i yazın.';
            list.replaceChildren(new Option('Əl ilə URL daxil edin',''));
            return;
        }
        const id = profiles.value;
        remove.hidden = id==='default';
        const url = document.getElementById('wiz-app-repo').value.trim().replace(/\.git$/,'');
        const first = new Option('Repo seçin','');
        list.replaceChildren(first);
        const seen = new Set();
        for (let page=1;;page++) {
            note.textContent='Repolar yüklənir… '+seen.size;
            const items = await ghRequest('/'+encodeURIComponent(id)+'/repos?page='+page);
            if (seq !== githubRequest) return;
            for (const repo of items) {
                if (seen.has(repo.full_name)) continue;
                seen.add(repo.full_name);
                const base='https://github.com/'+repo.full_name;
                const opt=new Option((repo.private?'🔒 ':'')+repo.full_name,base+'.git');
                opt.dataset.name=repo.full_name.split('/')[1];
                opt.dataset.branch=repo.default_branch||'main';
                list.add(opt);
                if (url===base && !list.value) opt.selected=true;
            }
            list.disabled=!seen.size;
            if (items.length<100) break;
        }
        first.textContent=seen.size?'Repo seçin ('+seen.size+')':'Repo tapılmadı';
        note.textContent=seen.size?'':'Tokenin Repository access icazəsini yoxlayın.';
    } catch(e) {
        if (seq!==githubRequest) return;
        note.textContent=e.message;
        if (list.disabled) list.replaceChildren(new Option('URL-i əl ilə daxil edin',''));
    } finally {
        if(seq===githubRequest) note.classList.remove('md-loading');
    }
}

function handleWizRepoSelectChange(selectEl) {
    const url = selectEl.value;
    if (!url) return;

    const opt = selectEl.options[selectEl.selectedIndex];
    const repoName = opt.getAttribute('data-name') || '';
    const defaultBranch = opt.getAttribute('data-branch') || 'main';

    const repoUrlInput = document.getElementById('wiz-app-repo');
    if (repoUrlInput) repoUrlInput.value = url;

    const branchInput = document.getElementById('wiz-app-branch');
    if (branchInput) branchInput.value = defaultBranch;

    const nameInput = document.getElementById('wiz-app-name');
    if (nameInput && (!nameInput.value || nameInput.value === 'my-docker-service' || nameInput.value === 'my-web-app')) {
        nameInput.value = repoName;
    }
}

window.loadWizGithubRepos = loadWizGithubRepos;
window.handleWizRepoSelectChange = handleWizRepoSelectChange;

function goBackFromConfig() {
    if (wizSelectedSource === 'docker') {
        goToStep(1);
    } else {
        goToStep(3);
    }
}

// Wizard ENV Builder helper functions
function addWizEnvVarRow(key = '', val = '') {
    const container = document.getElementById('wiz-env-vars-container');
    if (!container) return;
    const row = document.createElement('div');
    row.className = 'wiz-env-var-row';

    const keyInput = document.createElement('input');
    keyInput.type = 'text';
    keyInput.className = 'wiz-env-key';
    keyInput.placeholder = 'Açar (Key)';
    keyInput.value = key;
    keyInput.spellcheck = false;

    const valInput = document.createElement('input');
    valInput.type = 'password';
    valInput.className = 'wiz-env-value';
    valInput.placeholder = 'Dəyər (Value)';
    valInput.autocomplete = 'new-password';
    valInput.value = val;

    const eyeSvg = '<svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M2 12s3-7 10-7 10 7 10 7-3 7-10 7-10-7-10-7Z"/><circle cx="12" cy="12" r="3"/></svg>';
    const eyeOffSvg = '<svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M9.88 9.88a3 3 0 1 0 4.24 4.24"/><path d="M10.73 5.08A10.43 10.43 0 0 1 12 5c7 0 10 7 10 7a13.16 13.16 0 0 1-1.67 2.68"/><path d="M6.61 6.61A13.526 13.526 0 0 0 2 12s3 7 10 7a9.74 9.74 0 0 0 5.39-1.61"/><line x1="2" y1="2" x2="22" y2="22"/></svg>';
    const copySvg = '<svg viewBox="0 0 24 24" width="12.5" height="12.5" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="9" y="9" width="13" height="13" rx="2"/><path d="M5 15H4a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2h9a2 2 0 0 1 2 2v1"/></svg>';
    const checkSvg = '<svg viewBox="0 0 24 24" width="12.5" height="12.5" fill="none" stroke="currentColor" stroke-width="2.1" stroke-linecap="round" stroke-linejoin="round"><polyline points="20 6 9 17 4 12"/></svg>';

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

    const eyeBtn = document.createElement('button');
    eyeBtn.type = 'button';
    eyeBtn.className = 'uc-env-icon-btn';
    eyeBtn.title = 'Göstər / gizlət';
    eyeBtn.setAttribute('aria-label', 'ENV · Göstər / gizlət');
    eyeBtn.innerHTML = eyeSvg;
    eyeBtn.onclick = () => {
        const show = valInput.type === 'password';
        valInput.type = show ? 'text' : 'password';
        eyeBtn.innerHTML = show ? eyeOffSvg : eyeSvg;
        eyeBtn.setAttribute('aria-pressed', String(show));
    };

    const delBtn = document.createElement('button');
    delBtn.type = 'button';
    delBtn.className = 'uc-env-icon-btn is-del';
    delBtn.title = 'Sil';
    delBtn.setAttribute('aria-label', 'ENV sətirini sil');
    delBtn.innerHTML = '<svg viewBox="0 0 24 24" width="13" height="13" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><line x1="18" y1="6" x2="6" y2="18"/><line x1="6" y1="6" x2="18" y2="18"/></svg>';
    delBtn.onclick = () => { row.remove(); saveWizardDraft(); };

    row.append(keyWrap, valWrap, eyeBtn, delBtn);
    container.appendChild(row);
}

function resetWizEnvVarsContainer() {
    const container = document.getElementById('wiz-env-vars-container');
    if (container) {
        container.innerHTML = '';
        addWizEnvVarRow(); // Add one default empty row
    }
}

function syncWizBuildMode(mode) {
    const m = mode === 'buildpack' || mode === 'dockerfile' ? mode : 'auto';
    wizSelectedBuildOption = m;
    if (typeof saveWizardDraft === 'function') saveWizardDraft();
}

function renderBuildPlanSummary(cardEl, plan) {
    if (!cardEl || !plan) return;
    cardEl.style.display = 'block';
    const esc = s => String(s ?? '').replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
    const conflictHtml = plan.legacy_conflict
        ? `<div style="color:#fbbf24;font-weight:600;margin-bottom:4px;">⚠ Ziddiyyət: köhnə Buildpack seçimi kök Dockerfile ilə toqquşur (Tövsiyə: ${esc(plan.recommended_mode || 'dockerfile')}).</div>`
        : '';
    const shaHtml = plan.commit_sha ? ` • Commit: <code>${esc(String(plan.commit_sha).slice(0, 7))}</code>` : '';
    const reasonsHtml = (plan.reasons || []).map(r => `<div>• ${esc(r)}</div>`).join('');
    const warnsHtml = (plan.warnings || []).map(w => `<div style="color:#fcd34d;">⚠ ${esc(w)}</div>`).join('');
    cardEl.innerHTML = `${conflictHtml}<div><strong>Plan:</strong> ${esc(plan.resolved_mode)} / ${esc(plan.project_kind)} (${esc(plan.service_kind)})${shaHtml}</div><div><strong>Kontekst:</strong> <code>${esc(plan.build_context || '.')}</code> • <strong>Health:</strong> <code>${esc(plan.health_path || '/')}</code> (${esc(plan.health_expected_status || '2xx')})</div>${reasonsHtml}${warnsHtml}`;
}

// Fill only an empty field in the current draft. An explicit PORT overrides
// Dockerfile metadata and a user-selected container port is never overwritten.
function applyDockerPlanHints(card,plan,prefix) {
    if (!card || plan.resolved_mode!=='dockerfile' || plan.service_kind!=='web' || plan.missing_fields?.length) return;
    const field=document.getElementById(prefix+'-container-port');
    const health=document.getElementById(prefix+'-health-path');
    const note=document.createElement('div');
    card.append(note);
    const wiz=prefix==='wiz';
    const rows=document.querySelectorAll(wiz?'#wiz-env-vars-container .wiz-env-var-row':'#settings-env-vars-container .env-var-row-settings');
    const portRow=[...rows].find(row=>row.querySelector(wiz?'.wiz-env-key':'.env-key')?.value.trim()==='PORT');
    const configured=portRow?.querySelector(wiz?'.wiz-env-value':'.env-value')?.value.trim();
    const conflict=plan.port_env_hint && plan.expose_hint && plan.port_env_hint!==plan.expose_hint;
    const port=portRow ? Number(configured) : conflict ? null : plan.port_env_hint || plan.expose_hint;
    function put(el,value){
        el.value=value;
        el.dispatchEvent(new Event('input',{bubbles:true}));
    }
    if (field && !field.value && Number.isInteger(port) && port>0 && port<=65535) {
        put(field,port);
        note.textContent='Konteyner portu avtomatik dolduruldu. ';
    }
    note.textContent+='Host '+plan.host_port+' → Konteyner '+(field?.value||plan.host_port);
    if (portRow && Number(field?.value || plan.host_port)!==port) {
        note.textContent+=' · ENV bölməsində PORT dəyərini konteyner portu ilə uyğunlaşdırın.';
    }
    if (health && plan.health_path && plan.health_path!=='/' && health.value!==plan.health_path) {
        const use=document.createElement('button');
        use.type='button';
        use.className='btn';
        use.textContent='Yoxlama yolunu tətbiq et · '+plan.health_path;
        use.onclick=()=>{put(health,plan.health_path);use.remove();};
        card.append(use);
    }
}

async function runWizardBuildPlanAnalysis() {
    const card = document.getElementById('wiz-plan-card');
    if (card) { card.style.display = 'block'; card.textContent = 'Plan analiz edilir...'; }
    const deployType = document.getElementById('wiz-deploy-type')?.value || 'git';
    const hostPort = parseInt(document.getElementById('wiz-app-port')?.value) || 8080;
    const cPortVal = document.getElementById('wiz-container-port')?.value?.trim();
    const payload = {
        deploy_type: deployType,
        repo_url: deployType === 'git' ? (document.getElementById('wiz-app-repo')?.value?.trim() || null) : null,
        branch: document.getElementById('wiz-app-branch')?.value?.trim() || 'main',
        registry_image: deployType === 'image' ? (document.getElementById('wiz-registry-image')?.value?.trim() || null) : null,
        build_mode: deployType === 'git' ? (document.getElementById('wiz-build-mode')?.value || 'auto') : 'image',
        build_context: document.getElementById('wiz-build-context')?.value?.trim() || '.',
        host_port: hostPort,
        container_port: cPortVal ? parseInt(cPortVal) || null : null,
        health_path: document.getElementById('wiz-health-path')?.value?.trim().replace(/^\/$/,'') || null,
        health_expected_status: document.getElementById('wiz-health-expected')?.value?.trim() || '2xx',
        service_kind: document.getElementById('wiz-service-kind')?.value || 'web',
        github_profile: document.getElementById('wiz-gh-profile')?.value || null,
    };
    const state=()=>['wiz-deploy-type','wiz-app-repo','wiz-app-branch','wiz-build-mode','wiz-build-context','wiz-app-port','wiz-container-port','wiz-health-path','wiz-service-kind','wiz-gh-profile'].map(id=>document.getElementById(id)?.value);
    const snapshot=JSON.stringify(state());
    try {
        const res = await fetch('/api/applications/analyze', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(payload),
        });
        if (!res.ok) {
            const msg = await res.text();
            if (card) card.textContent = `Analiz xətası: ${msg}`;
            return;
        }
        const plan=await res.json();
        if (snapshot!==JSON.stringify(state())) {
            if(card) card.textContent='Ayarlar dəyişdi. Planı yenidən analiz edin.';
            return;
        }
        renderBuildPlanSummary(card, plan);
        applyDockerPlanHints(card,plan,'wiz');
    } catch (e) {
        if (card) card.textContent = `Analiz xətası: ${e.message}`;
    }
}

// Final Deploy Trigger from Wizard
async function handleWizardDeploy(event) {
    if (event) {
        event.preventDefault();
        event.stopPropagation();
    }

    const modal = document.getElementById('create-service-modal');
    if (modal && (modal.style.display === 'none' || modal.classList.contains('minimized'))) {
        return;
    }

    try {
        if (typeof saveWizardDraft === 'function') saveWizardDraft();
        const appNameInput = document.getElementById('wiz-app-name');
        const appPortInput = document.getElementById('wiz-app-port');
        const appServerSelect = document.getElementById('wiz-app-server');
        const deployTypeSelect = document.getElementById('wiz-deploy-type');
        const registryImageInput = document.getElementById('wiz-registry-image');
        const appRepoInput = document.getElementById('wiz-app-repo');
        const appBranchInput = document.getElementById('wiz-app-branch');

        const appName = appNameInput ? appNameInput.value.trim() : '';
        if (!appName) {
            showToast('Zəhmət olmasa Service Name (Tətbiq adı) daxil edin.', 'warning');
            openWizardPanel('general');
            if (appNameInput) appNameInput.focus();
            return;
        }

        const portVal = appPortInput ? parseInt(appPortInput.value) : 0;
        if (!portVal || isNaN(portVal) || portVal <= 0) {
            showToast('Zəhmət olmasa düzgün Daxili Port nömrəsi daxil edin.', 'warning');
            openWizardPanel('general');
            if (appPortInput) appPortInput.focus();
            return;
        }

        const serverId = appServerSelect ? appServerSelect.value : '';
        if (!serverId) {
            openWizardPanel('general');
            showToast('Zəhmət olmasa Hədəf Serveri seçin.', 'warning');
            return;
        }

        const deployType = deployTypeSelect ? deployTypeSelect.value : 'git';
        const registryImage = registryImageInput ? registryImageInput.value.trim() : '';
        const repoUrlVal = appRepoInput ? appRepoInput.value.trim() : '';
        const branchVal = appBranchInput ? appBranchInput.value.trim() : 'main';

        let repoUrl = "";
        let branch = branchVal || "";

        if (deployType === 'git') {
            const repoSelect = document.getElementById('wiz-repo-select');
            if (repoUrlVal) {
                repoUrl = repoUrlVal;
            } else if (repoSelect && repoSelect.value) {
                repoUrl = repoSelect.value;
                if (!branch && repoSelect.selectedOptions?.[0]?.getAttribute('data-branch')) {
                    branch = repoSelect.selectedOptions[0].getAttribute('data-branch');
                }
            } else if (typeof wizSelectedRepo !== 'undefined' && wizSelectedRepo && wizSelectedRepo.manualUrl) {
                repoUrl = wizSelectedRepo.manualUrl;
            } else if (typeof wizSelectedRepo !== 'undefined' && wizSelectedRepo && wizSelectedRepo.full_name && !wizSelectedRepo.isDocker) {
                repoUrl = `https://github.com/${wizSelectedRepo.full_name}.git`;
            }

            if (!branch) {
                branch = "main";
            }

            if (!repoUrl) {
                openWizardPanel('source');
                await showAlertModal("⚠️ Zəhmət olmasa 'Mənbə və Yayım Tipi' bölməsindən Git Repo URL daxil edin.");
                if (appRepoInput) appRepoInput.focus();
                return;
            }
        } else {
            if (!registryImage) {
                openWizardPanel('source');
                await showAlertModal("⚠️ Zəhmət olmasa 'Mənbə və Yayım Tipi' bölməsindən Docker Registry İmic Linkini daxil edin.");
                if (registryImageInput) registryImageInput.focus();
                return;
            }
            repoUrl = ""; // Tagged images belong only in registry_image.
            branch = "latest";
        }

        // Build ENV vars string
        const keys = document.querySelectorAll('.wiz-env-key');
        const values = document.querySelectorAll('.wiz-env-value');
        let envVarsList = [];
        for (let i = 0; i < keys.length; i++) {
            const k = keys[i].value.trim();
            const v = values[i].value.trim();
            if (k) {
                if (values[i].dataset?.restored && !v) {
                    openWizardPanel('env');
                    await showAlertModal('Bərpa olunan ENV dəyərini daxil edin və ya həmin sətri silin.');
                    values[i].focus();
                    return;
                }
                envVarsList.push(`${k}=${v}`);
            }
        }
        const envVarsString = envVarsList.join('\n');

        const buildPackType = (typeof wizSelectedBuildOption !== 'undefined' && wizSelectedBuildOption) ? wizSelectedBuildOption : 'auto';
        let buildCommand = null;
        let runCommand = null;
        let dockerfilePath = null;
        let entrypoint = null;
        let command = null;
        let target = null;
        let workDir = null;
        let privileged = 0;

        const bpBuildCmd = document.getElementById('wiz-bp-build-command');
        const bpRunCmd = document.getElementById('wiz-bp-run-command');
        const bpWorkDir = document.getElementById('wiz-bp-work-dir');
        const bpPriv = document.getElementById('wiz-bp-privileged');

        const dfPath = document.getElementById('wiz-df-path');
        const dfEntry = document.getElementById('wiz-df-entrypoint');
        const dfCmd = document.getElementById('wiz-df-command');
        const dfTarget = document.getElementById('wiz-df-target');
        const dfWorkDir = document.getElementById('wiz-df-work-dir');
        const dfPriv = document.getElementById('wiz-df-privileged');

        if (deployType === 'git' && buildPackType === 'buildpack') {
            buildCommand = bpBuildCmd ? bpBuildCmd.value.trim() || null : null;
            runCommand = bpRunCmd ? bpRunCmd.value.trim() || null : null;
            workDir = bpWorkDir ? bpWorkDir.value.trim() || null : null;
            privileged = bpPriv && bpPriv.checked ? 1 : 0;
        } else if (deployType === 'git' && (buildPackType === 'dockerfile' || buildPackType === 'auto')) {
            dockerfilePath = dfPath ? dfPath.value.trim() || null : null;
            entrypoint = dfEntry ? dfEntry.value.trim() || null : null;
            command = dfCmd ? dfCmd.value.trim() || null : null;
            target = dfTarget ? dfTarget.value.trim() || null : null;
            workDir = dfWorkDir ? dfWorkDir.value.trim() || null : null;
            privileged = dfPriv && dfPriv.checked ? 1 : 0;
        }

        const buildModeSelect = document.getElementById('wiz-build-mode');
        if (deployType === 'git' && buildModeSelect && buildModeSelect.value) {
            buildPackType = buildModeSelect.value;
        }
        const cPortInput = document.getElementById('wiz-container-port');
        const ctxInput = document.getElementById('wiz-build-context');
        const healthInput = document.getElementById('wiz-health-path');
        const healthExpectedInput = document.getElementById('wiz-health-expected');
        const kindInput = document.getElementById('wiz-service-kind');
        const hostPortVal = appPortInput ? parseInt(appPortInput.value) || 8080 : 8080;
        const containerPortVal = cPortInput && cPortInput.value.trim() ? parseInt(cPortInput.value) || hostPortVal : null;

        const memInput = document.getElementById('wiz-app-memory');
        const cpuInput = document.getElementById('wiz-app-cpu');
        const memoryLimit = memInput ? memInput.value.trim() : '';
        const cpuLimit = cpuInput ? cpuInput.value.trim() : '';

        const payload = {
            name: appName,
            repo_url: repoUrl,
            branch: branch || 'main',
            port: hostPortVal,
            container_port: containerPortVal,
            build_context: deployType === 'git' && ctxInput ? ctxInput.value.trim() || null : null,
            health_path: healthInput ? healthInput.value.trim() || null : null,
            health_expected_status: healthExpectedInput ? healthExpectedInput.value.trim() || null : null,
            service_kind: kindInput ? kindInput.value || 'web' : 'web',
            server_id: serverId,
            env_vars: envVarsString,
            build_mode: deployType === 'git' ? buildPackType : 'image',
            build_pack_type: deployType === 'git' ? buildPackType : 'image',
            build_command: buildCommand,
            run_command: runCommand,
            dockerfile_path: dockerfilePath,
            entrypoint: entrypoint,
            command: command,
            target: target,
            work_dir: workDir,
            privileged: privileged,
            memory_limit: memoryLimit || null,
            cpu_limit: cpuLimit ? parseFloat(cpuLimit) : null,
            github_profile: deployType === 'git' ? document.getElementById('wiz-gh-profile')?.value || null : null,
            deploy_type: deployType,
            registry_image: deployType === 'image' ? registryImage : null,
        };

        const submitBtn = document.getElementById('btn-wiz-submit-deploy');
        if (submitBtn) {
            submitBtn.disabled = true;
            submitBtn.innerHTML = 'Yaradılır...';
        }

        const res = await fetch('/api/applications', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(payload)
        });

        if (res.ok) {
            const app = await res.json();
            if (app?.id) clearWizardDraft();
            addActivityLog(`Yeni tətbiq yaradıldı (Wizard): '${payload.name}' (Port: ${payload.port})`, 'app');


            closeModal('create-service-modal');
            await loadApplications();
            if (submitBtn) {
                submitBtn.disabled = false;
                submitBtn.innerHTML = 'Qur və Yayına Al (Deploy)';
            }
            // Trigger deployment immediately!
            if (app && app.id) {
                await openAppDetails(app.id);
                if (currentAppDetailsId === app.id) deployApp(app.id);
            }
        } else {
            const errText = await res.text();
            addActivityLog(`Tətbiq yaradılarkən xəta (Wizard): '${payload.name}' - ${errText}`, 'error');
            if (submitBtn) {
                submitBtn.disabled = false;
                submitBtn.innerHTML = 'Qur və Yayına Al (Deploy)';
            }
            alert("Xəta baş verdi: " + errText);
        }
    } catch (e) {
        console.error("Wizard deploy failed", e);
        addActivityLog(`Tətbiq yaratma xətası (Wizard): ${e.message}`, 'error');
        const submitBtn = document.getElementById('btn-wiz-submit-deploy');
        if (submitBtn) {
            submitBtn.disabled = false;
            submitBtn.innerHTML = 'Qur və Yayına Al (Deploy)';
        }
        alert("Gözlənilməz xəta baş verdi: " + (e.message || e));
    }
}
