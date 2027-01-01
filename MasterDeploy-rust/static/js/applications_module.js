let applicationsSeq = 0;
// Load applications from Rust API
async function loadApplications({manual=false}={}) {
    const request = ++applicationsSeq;
    if (!manual && typeof renderWizardDraft === 'function') renderWizardDraft();
    try {
        const jsonList = async path => {
            const response = await fetch(path);
            if (!response.ok) throw Error('HTTP ' + response.status);
            const rows = await response.json();
            if (!Array.isArray(rows)) throw Error('Invalid list');
            return rows;
        };
        const [apps, servers] = await Promise.all([
            jsonList('/api/applications'), jsonList('/api/servers')
        ]);
        if (request !== applicationsSeq) return;
        globalApps = apps;

        const serverObjects = Object.create(null);
        servers.forEach(s => {
            serverObjects[s.id] = s;
        });

        const appsList = document.getElementById('apps-list');
        const statApps = document.getElementById('stat-apps-count');
        if (statApps) setProjectText(statApps, globalApps.length);

        if (apps.length === 0) {
            if (appsList && !appsList.querySelector(':scope > .no-data')) appsList.innerHTML = `<div class="no-data"><span data-i18n="list.2">Hələ heç bir layihə əlavə edilməyib.</span></div>`;
            if(appsList)projectExplorer(appsList);
            return;
        }

        // Group apps by server_id
        const groupedApps = Object.create(null);
        apps.forEach(app => {
            const sid = app.server_id || 'unknown';
            if (!serverObjects[sid]) return;
            if (!groupedApps[sid]) {
                groupedApps[sid] = [];
            }
            groupedApps[sid].push(app);
        });

        if(appsList) reconcileProjects(appsList,groupedApps,serverObjects);

        // Immediately update stats UI with cache if populated
        if(appsList)projectExplorer(appsList);
        updateStatsUI(servers);

        if (document.body.classList.contains('debug-mode')) {
            updateDebugDimensions();
        }
    } catch (e) {
        if (e && e.name === 'AbortError') return;
        if (manual) throw e;
        console.error("Failed to load applications", e);
    }
}

function reconcileProjects(list, groups, servers) {
    const previous = new Map([...list.querySelectorAll('.server-group')].map(el=>[el.dataset.serverId,el]));
    const rows = new Map([...list.querySelectorAll('.list-item')].map(el=>[el.dataset.projectId,el]));
    const wanted = new Set(Object.values(groups).flat().map(a=>a.id));
    for(const [id,row] of rows) if(!wanted.has(id)) row.remove();
    list.querySelector(':scope > .no-data')?.remove();
    let lastGroup=null;
    function place(parent, node, after) {
        const next=after ? after.nextElementSibling : parent.firstElementChild;
        if(next===node) return;
        if(parent.moveBefore && node.isConnected) parent.moveBefore(node,next);
        else parent.insertBefore(node,next);
    }
    for (const [sid,apps] of Object.entries(groups)) {
        const srv=servers[sid];
        if(!srv) continue;
        const group=previous.get(sid)||makeServerGroup(sid);
        previous.delete(sid);
        place(list,group,lastGroup);
        lastGroup=group;
        const heading=group.querySelector('h3');
        setProjectText(heading.querySelector('span'),srv.name);
        setProjectText(heading.querySelector('.ip'),'('+srv.ip+')');
        const body=group.querySelector('.server-apps-list');
        let last=body.querySelector('.apps-table-header');
        for(const app of apps){
            const row=rows.get(app.id)||makeProjectRow(app.id);
            place(body,row,last);
            last=row;
            patchProjectRow(row,app,srv.ip);
        }
    }
    for(const group of previous.values()) group.remove();
}
function setProjectText(el,value){
    if(el.textContent!==String(value)) el.textContent=value;
}
function patchProjectRow(row,app,ip){
    const {name,port,status,branch,repo_url,runtime_status,runtime_error}=app;
    const prev=row._projectView||{};
    if(prev.name!==name){
        setProjectText(row.querySelector('.app-mark'),String(name).replace(/[^\p{L}\p{N}]/gu,'').slice(0,2).toUpperCase()||'◇');
        setProjectText(row.querySelector('.col-app strong'),name);
        row.querySelector('.col-app > div').title=name;
        row.querySelector('.app-load-badge').dataset.appName=name;
    }
    if(!row._projectView || prev.branch!==branch || prev.repo_url!==repo_url){
        row.querySelector('.col-app > div:last-child').title=repo_url||'';
        const repo=(repo_url||'').replace('https://github.com/','').replace('https://','');
        setProjectText(row.querySelector('.col-app > div:last-child span'),(repo?repo+' ':'')+'('+(branch||'main')+')');
    }
    if(prev.port!==port) setProjectText(row.querySelector('.col-port strong'),port);
    if(prev.ip!==ip || prev.port!==port || prev.status!==status){
        const link=row._localLink;
        const host=ip==='local'||ip==='127.0.0.1'?'localhost':ip;
        const url='http://'+host+':'+port;
        if(link.getAttribute('href')!==url) link.setAttribute('href',url);
        if(status==='success'||status==='running'){
            if(!link.parentNode) row.querySelector('.col-links').append(link);
        } else link.remove();
    }
    if(!row._projectView || prev.status!==status){
        const colors={running:'#00e676',success:'#00e676',failed:'#ff1744',deploying:'#38bdf8',building:'#00d2ff',queued:'#f59e0b',cancelled:'#ff9800'};
        const color=colors[status]||'#9aa0a6';
        row.dataset.state=status;
        const [dot,label]=row.querySelectorAll('.col-status span');
        dot.style.background=color;
        dot.style.boxShadow='0 0 6px '+color;
        label.style.color=color;
        label.dataset.i18n='state.'+status;
        setProjectText(label,window.mdI18n?.t(label.dataset.i18n)||String(status).toUpperCase());
    }
    if(prev.runtime_status!==runtime_status || prev.runtime_error!==runtime_error){
        const badge=row.querySelector('.col-status > div');
        const offline=runtime_status==='unreachable';
        badge.title=offline?runtime_error||'Server əlçatmazdır':'';
        badge.lastElementChild.hidden=!offline;
    }
    row._projectView={name,port,status,branch,repo_url,runtime_status,runtime_error,ip};
}

function makeServerGroup(sid){
    const template=document.createElement('template');
    template.innerHTML=`<div class="server-group" data-server-id="">
                <div class="server-group-header">
                    <h3 style="display: flex; align-items: center;">
                        <i data-lucide="server" style="width: 18px; height: 18px; color: #38bdf8; margin-right: 8px; flex-shrink: 0;"></i>
                        <span></span> <span class="ip" style="margin-left: 6px;">()</span>
                    </h3>
                    <div class="server-group-header-info">
                        <span class="server-stats-badge" id="srv-stats-cpu-">
                            CPU: <strong>--</strong>
                        </span>
                        <span class="server-stats-badge" id="srv-stats-ram-">
                            RAM: <strong>-- / -- MB</strong>
                        </span>
                        <div class="server-header-actions">
                            <span class="server-action-link" style="display: inline-flex; align-items: center; gap: 4px;">
                                <i data-lucide="settings" style="width: 13px; height: 13px;"></i><span data-i18n="ui.22">Sazlamalar</span></span>
                        </div>
                    </div>
                </div>
                <div class="server-apps-list">
                    <div class="apps-table-header">
                        <div><span data-i18n="ui.23">Tətbiq və Git</span></div>
                        <div>Port</div>
                        <div><span data-i18n="ui.24">Resurslar (CPU/RAM)</span></div>
                        <div><span data-i18n="ui.25">Keçidlər</span></div>
                        <div style="text-align: right; padding-right: 0.5rem;">Status</div>
                    </div>
</div></div>`;
    const group=template.content.firstElementChild;
    group.dataset.serverId=sid;
    group.querySelector('.server-action-link').onclick=()=>goToServerSettings(sid);
    group.querySelectorAll('.server-stats-badge').forEach(b=>b.id+=sid);
    window.lucide?.createIcons({root:group});
    return group;
}
function makeProjectRow(id){
    const template=document.createElement('template');
    template.innerHTML=`<div class="list-item" tabindex="0" data-state="" style="cursor: pointer; transition: all 0.2s ease; position: relative;">
                    <div class="app-grid-row">

                        <!-- Sütun 1: Tətbiq və Git Repo -->
                        <div class="col-app">
                            <div style="display: flex; align-items: center; gap: 7px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap;" title="">
                                <span class="app-mark" aria-hidden="true"></span>
                                <strong style="font-size: 0.92rem; color: #f8fafc; overflow: hidden; text-overflow: ellipsis;"></strong>
                            </div>
                            <div style="font-size: 0.72rem; color: #94a3b8; font-family: monospace; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; display: flex; align-items: center; gap: 4px;" title="">
                                <i data-lucide="git-branch" style="width: 11px; height: 11px; color: #818cf8; flex-shrink: 0;"></i>
                                <span>()</span>
                            </div>
                        </div>

                        <!-- Sütun 2: Port -->
                        <div class="col-port">
                            <span style="font-size: 0.76rem; color: #94a3b8; display: inline-flex; align-items: center; gap: 5px; background: rgba(56, 189, 248, 0.06); border: 1px solid rgba(56, 189, 248, 0.15); padding: 0.22rem 0.5rem; border-radius: 6px; white-space: nowrap;">
                                <i data-lucide="network" style="width: 12px; height: 12px; color: #38bdf8;"></i>
                                Port: <strong style="color: #38bdf8;"></strong>
                            </span>
                        </div>

                        <!-- Sütun 3: CPU və RAM Resurs Göstəricisi -->
                        <div class="col-stats">
                            <span class="app-load-badge" data-app-name="" id="app-load-">
                    <span class="metric-chip cpu-chip"><span class="metric-tag">CPU</span><strong class="metric-num">0%</strong></span>
                    <span class="metric-chip ram-chip"><span class="metric-tag">RAM</span><strong class="metric-num">0 MB</strong></span>
                </span>

                        </div>

                        <!-- Sütun 4: Keçidlər və Linklər -->
                        <div class="col-links" id="app-links-">
                            <button type="button" class="btn btn-secondary md-project-link" style="font-size:.76rem;padding:5px 9px">Link yarat / aç</button>

                                <a href="" target="_blank" style="font-size: 0.72rem; color: var(--accent-color); text-decoration: none; padding: 0.25rem 0.55rem; background: rgba(0, 210, 255, 0.08); border: 1px solid rgba(0, 210, 255, 0.22); border-radius: 5px; display: inline-flex; align-items: center; gap: 0.35rem; transition: 0.2s;" aria-label="Lokal keçid" title="Lokal keçid" rel="noopener noreferrer">
                                    <i data-lucide="external-link" style="width: 11px; height: 11px;"></i> Lokal Keçid
                                </a>

                        </div>

                        <!-- Sütun 5: Status -->
                        <div class="col-status">
                            <div style="display:inline-flex; align-items:center; gap:0.4rem; background: rgba(255,255,255,0.04); border: 1px solid rgba(255,255,255,0.06); padding: 0.28rem 0.65rem; border-radius: 6px; font-size: 0.74rem; font-weight: 600;" title="">
                                <span style="width:7px; height:7px; border-radius:50%;  display:inline-block; "></span>
                                <span data-i18n="state."></span>
                                <span hidden style="color:#f59e0b" title="Server əlçatmazdır">⚠</span>
                            </div>
                        </div>

                    </div>
                </div>
`;
    const row=template.content.firstElementChild;
    row.dataset.projectId=id;
    row.onclick=()=>openAppDetails(id);
    row.querySelector('.app-load-badge').id+=id;
    row.querySelector('.col-links').id+=id;
    row.querySelector('.md-project-link').onclick=e=>{e.stopPropagation();showProjectLinks(id);};
    row._localLink=row.querySelector('.col-links a');
    row._localLink.onclick=e=>e.stopPropagation();
    window.lucide?.createIcons({root:row});
    return row;
}

let activeSourceMode = 'manual';
let gitHubRepos = [];

function toggleRepoSource(mode) {
    activeSourceMode = mode;
    const manualBtn = document.getElementById('src-manual-btn');
    const githubBtn = document.getElementById('src-github-btn');
    const manualInputs = document.getElementById('git-manual-inputs');
    const githubInputs = document.getElementById('git-github-inputs');

    if (mode === 'manual') {
        manualBtn.classList.add('active');
        githubBtn.classList.remove('active');
        manualInputs.style.display = 'block';
        githubInputs.style.display = 'none';
        document.getElementById('app-repo').required = true;
        document.getElementById('app-branch').required = true;
    } else {
        manualBtn.classList.remove('active');
        githubBtn.classList.add('active');
        manualInputs.style.display = 'none';
        githubInputs.style.display = 'block';
        document.getElementById('app-repo').required = false;
        document.getElementById('app-branch').required = false;

        const token = githubToken;
        if (token && gitHubRepos.length === 0) {
            loadGithubRepos();
        }
    }
}

// Handle application creation
async function handleCreateApp(event) {
    if (event) {
        event.preventDefault();
        event.stopPropagation();
    }

    const modal = document.getElementById('app-modal');
    if (modal && (modal.style.display === 'none' || modal.classList.contains('minimized'))) {
        return;
    }

    const nameEl = document.getElementById('app-name');
    const name = nameEl ? nameEl.value.trim() : '';
    if (!name) {
        showToast('Zəhmət olmasa Layihə Adını (Service Name) daxil edin.', 'warning');
        if (nameEl) nameEl.focus();
        return;
    }

    const deployType = document.getElementById('app-deploy-type').value;
    const registryImage = document.getElementById('app-registry-image').value.trim();
    let repoUrl = "";
    let branch = "";

    if (deployType === 'git') {
        if (activeSourceMode === 'manual') {
            repoUrl = document.getElementById('app-repo').value.trim();
            branch = document.getElementById('app-branch').value.trim();
        } else {
            const repoSelect = document.getElementById('app-repo-select');
            const selectedRepoName = repoSelect.value; // e.g. "owner/repo"
            if (!selectedRepoName) {
                alert("Lütfən bir repozitoriya seçin!");
                return;
            }

            branch = document.getElementById('app-branch-select').value;
            repoUrl = `https://github.com/${selectedRepoName}.git`;
        }

        if (!branch) {
            branch = 'main';
        }

        if (!repoUrl) {
            alert("⚠️ Zəhmət olmasa Git Repo URL daxil edin və ya siyahıdan seçin!");
            return;
        }
    }

    const keys = document.querySelectorAll('.env-key');
    const values = document.querySelectorAll('.env-value');
    let envVarsList = [];
    for (let i = 0; i < keys.length; i++) {
        const k = keys[i].value.trim();
        const v = values[i].value.trim();
        if (k) {
            envVarsList.push(`${k}=${v}`);
        }
    }
    const envVarsString = envVarsList.join('\n');

    const server_id = document.getElementById('app-server').value;
    if (!server_id) {
        alert("Əvvəlcə 'Serverlər' bölməsindən server əlavə etməlisiniz!");
        return;
    }

    const memoryLimit = document.getElementById('app-memory').value.trim();
    const cpuLimit = document.getElementById('app-cpu').value.trim();

    const autoDeployEnabled = document.getElementById('app-autodeploy-enabled')?.checked ? 1 : 0;
    const autoDeployInterval = parseInt(document.getElementById('app-autodeploy-interval')?.value) || 15;
    const autoDeployTimeout = parseInt(document.getElementById('app-autodeploy-timeout')?.value) || 10;

    const payload = {
        name: document.getElementById('app-name').value.trim(),
        repo_url: repoUrl,
        branch: branch,
        port: parseInt(document.getElementById('app-port').value),
        server_id: server_id,
        env_vars: envVarsString,
        memory_limit: memoryLimit || null,
        cpu_limit: cpuLimit ? parseFloat(cpuLimit) : null,
        deploy_type: deployType,
        registry_image: registryImage || null,
        auto_deploy_enabled: autoDeployEnabled,
        auto_deploy_interval: autoDeployInterval,
        auto_deploy_timeout: autoDeployTimeout,
    };

    try {
        const res = await fetch('/api/applications', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(payload)
        });
        if (res.ok) {
            closeModal('app-modal');
            document.getElementById('app-form').reset();
            resetEnvVarsContainer();
            toggleRepoSource('manual');
            addActivityLog(`Layihə yaradıldı: ${payload.name}`, 'app');
            loadApplications();
        } else {
            const errText = await res.text();
            addActivityLog(`Layihə yaratma uğursuz: ${payload.name}`, 'error');
            showInfoCard('❌ Xəta', 'Layihə yaranılmadı', errText);
        }
    } catch (e) {
        addActivityLog(`Layihə yaratma xətası`, 'error');
        console.error("Failed to create application", e);
    }
}

let currentActiveDeploymentId = null;
let logInterval = null;
let lastUpdateTime = null;
let lastSeenLog = '';
let updateBadgeTimer = null;

// Delete Application
async function deleteApp(appId, appName) {
    const safeName = appName || 'Adsız Layihə';
    showConfirmCard({
        icon: '🗑️',
        title: 'Tətbiq Silinsin?',
        subtitle: safeName,
        body: `<strong>DİQQƏT:</strong> Bu əməliyyat həm verilənlər bazasından, həm də serverdən (Docker konteyner, kodlar) tətbiqi tamamilə siləcək.`,
        warning: '⚠️ Bu əməliyyat geri alına bilməz!',
        confirmText: '🗑️ Sil',
        confirmStyle: 'background: #ff1744; color: white;',
        onConfirm: async () => {
            showModal('delete-terminal-modal');

            const termBody = document.getElementById('delete-terminal-body');
            termBody.innerHTML = '';

            const addLog = (text, color = '#888') => {
                const div = document.createElement('div');
                div.style.color = color;
                div.textContent = text;
                termBody.appendChild(div);
                termBody.scrollTop = termBody.scrollHeight;

                if (!deletionLogsCache[safeName]) {
                    deletionLogsCache[safeName] = [];
                }
                deletionLogsCache[safeName].push(text);
            };

            addLog(`[SİSTEM] Layihə silinməsi başladıldı: ${safeName}...`);

            try {
                addLog('[SİSTEM] Server tərəfində təmizləmə aparılır...', '#ff9800');

                // API DELETE sorğusunu başladırıq
                const res = await fetch(`/api/applications/${appId}`, { method: 'DELETE' });

                if (!res.ok) throw new Error(await res.text());
                if (res.status === 202) {
                    addLog('Sorğu qəbul edildi. Uzaq serverdən təsdiq gözlənilir…', '#ff9800');
                    const until = Date.now() + 120000;
                    while (true) {
                        await new Promise(resolve => setTimeout(resolve, 1200));
                        const result = await fetch('/api/applications/' + encodeURIComponent(appId), { cache: 'no-store' });
                        if (result.status === 404 && (await result.text()).trim() === 'Application not found') break;
                        if (!result.ok) throw new Error('Silmə nəticəsi alınmadı. HTTP ' + result.status);
                        const app = await result.json();
                        if (app.status === 'delete_failed') throw new Error(app.runtime_error || 'Silmə alınmadı.');
                        if (app.status !== 'deleting' || Date.now() >= until) {
                            throw new Error('Silmə təsdiqlənmədi. Layihənin statusunu yeniləyin.');
                        }
                    }
                }
                addLog('✅ Layihə uğurla silindi!', '#00e676');
                addActivityLog('Tətbiq silindi: ' + safeName, 'delete');
            } catch (e) {
                addLog('❌ ' + e.message, '#ff7484');
                addActivityLog('Tətbiq silmə xətası: ' + safeName, 'error');
                const retry = document.createElement('button');
                retry.textContent = 'Silməni təkrarla';
                retry.onclick = () => deleteApp(appId, safeName);
                termBody.appendChild(retry);
            } finally {
                const closeBtn = document.createElement('button');
                closeBtn.textContent = 'Bağla';
                closeBtn.onclick = () => closeModal('delete-terminal-modal');
                termBody.appendChild(closeBtn);
                document.getElementById('applications-list')?.removeAttribute('data-render-hash');
                await loadApplications();
            }
        }
    });
}


// Keep filters outside the polled grid so typing and focus survive updates.
function projectExplorer(list) {
    let bar=document.getElementById('project-tools');
    if(!bar){
        bar=document.createElement('div');
        bar.id='project-tools';
        bar.innerHTML='<div class="project-filters"></div><label><i data-lucide="search"></i><input type="search" autocomplete="off"></label>';
        list.before(bar);
        const empty=document.createElement('p');
        empty.id='project-empty';
        empty.setAttribute('role','status');
        list.after(empty);
        const labels={
            az:['Hamısı','İşləyir','Prosesdə','Xətalı','Layihə, server və ya port axtar','Uyğun layihə tapılmadı','Filtri təmizlə'],
            en:['All','Running','In progress','Failed','Search projects, servers or ports','No matching projects','Clear filters'],
            tr:['Tümü','Çalışıyor','İşlemde','Hatalı','Proje, sunucu veya port ara','Proje bulunamadı','Filtreleri temizle'],
            ru:['Все','Работают','В процессе','Ошибки','Проект, сервер или порт','Нет совпадений','Сбросить фильтры']
        };
        const input=bar.querySelector('input');
        let selected=0;
        const filters=['', 'running success', 'building deploying queued', 'failed'];
        const buttons=filters.map((_,i)=>{
            const btn=document.createElement('button');
            btn.type='button';
            btn.append(document.createElement('span'),document.createElement('b'));
            btn.onclick=()=>{selected=i;bar.update();};
            bar.firstChild.append(btn);
            return btn;
        });
        const reset=document.createElement('button');
        reset.type='button';
        reset.onclick=()=>{selected=0;input.value='';bar.update();input.focus();};
        bar.update=()=>{
            const t=labels[document.documentElement.lang?.slice(0,2)]||labels.az;
            input.placeholder=t[4];input.setAttribute('aria-label',t[4]);
            const q=input.value.trim().toLowerCase();
            const counts=[0,0,0,0];
            let visible=0;
            for(const group of list.querySelectorAll('.server-group')){
                const server=group.querySelector('h3').textContent;
                let count=0;
                for(const row of group.querySelectorAll('.list-item')){
                    const state=row.dataset.state;
                    const match=filters.map((f,i)=>!i||f.split(' ').includes(state));
                    match.forEach((ok,i)=>{if(ok)counts[i]++;});
                    const hide=!match[selected]||!(server+' '+row.querySelector('.col-app').textContent+' '+row.querySelector('.col-port').textContent).toLowerCase().includes(q);
                    if(row.hidden!==hide)row.hidden=hide;
                    if(!row.hidden)count++;
                }
                if(group.hidden!==!count)group.hidden=!count;visible+=count;
            }
            buttons.forEach((btn,i)=>{
                setProjectText(btn.firstChild,t[i]);setProjectText(btn.lastChild,counts[i]);
                btn.setAttribute('aria-pressed',String(i===selected));
            });
            bar.hidden=!counts[0];
            empty.hidden=!!visible||bar.hidden;
            setProjectText(reset,t[6]);if(empty.firstChild?.textContent!==t[5])empty.replaceChildren(t[5],reset);
        };
        input.oninput=bar.update;
        new MutationObserver(()=>{if(bar.isConnected)bar.update();}).observe(document.documentElement,{attributes:true,attributeFilter:['lang']});
        list.addEventListener('keydown',e=>{
            if(e.target.matches('.list-item')&&(e.key==='Enter'||e.key===' ')){
                e.preventDefault();e.target.click();
            }
        });
        window.lucide?.createIcons({root:bar});
    }
    bar.update();
}
