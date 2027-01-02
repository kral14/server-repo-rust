// MasterDeploy SSH • load terminal assets only on demand, from this panel.
(() => {
    const tools = [
        ['docker','Docker Engine','Konteynerləri qurur və işə salır','box'],
        ['git','Git','Repozitoriyaları yükləyir','git-branch'],
        ['curl','curl','HTTP və API sorğuları','globe'],
        ['unzip','Unzip','ZIP arxivlərini açır','archive'],
        ['htop','htop','Prosessor və yaddaş izləyicisi','activity'],
        ['jq','jq','JSON məlumatlarını emal edir','braces'],
        ['rsync','rsync','Faylları sinxronlaşdırır','folder-sync'],
        ['wget','Wget','Faylları internetdən yükləyir','download']
    ];
    let assets;
    function loadTerminal() {
        if (!assets) assets = Promise.all(['xterm.css','xterm.js','addon-fit.js'].map(file => new Promise((resolve,reject) => {
            const url = '/vendor/md-xterm/' + file;
            const css = file.endsWith('.css');
            const tag = document.createElement(css ? 'link' : 'script');
            if (css) { tag.rel='stylesheet'; tag.href=url; } else tag.src=url;
            tag.onload=resolve;
            tag.onerror=()=>reject(Error('Terminal faylları yüklənmədi.'));
            document.head.append(tag);
        }))).catch(e=>{ assets=null; throw e; });
        return assets;
    }
    const windows=new Map();
    window.openServerWorkspace = function(id, view) {
        const server=currentServersList.find(s=>s.id===id);
        if (!server || server.host_key_status==='local') return showToast('Siyahıdan uzaq SSH serveri seç.','warning');
        const key=id+'/'+view;
        if (windows.has(key)) return windows.get(key)();
        if (server.host_key_status!=='trusted') return openHostKeyModal(id);
        const shell=view==='console';
        const who=server.ssh_user+'@'+server.ip;
        const dialog=document.createElement('dialog');
        dialog.className='md-ssh';
        dialog.setAttribute('aria-label',(shell?'Terminal · ':'Alətlər · ')+who);
        dialog.innerHTML=`
            <header><i data-lucide="${shell?'terminal':'package-plus'}"></i>
              <div><strong></strong><small></small></div>
              <button type="button" data-min title="Yığ" aria-label="Yığ"><i data-lucide="minus"></i></button>
              <button type="button" data-size title="Ölçünü dəyiş" aria-label="Ölçünü dəyiş"><i data-lucide="maximize"></i></button>
              <button type="button" data-close title="Bağla" aria-label="Bağla"><i data-lucide="x"></i></button>
            </header>
            <section class="md-pick">
              <div class="md-pick-top"><b>Alətləri seç</b><button type="button" data-basic>Serveri hazırla</button></div>
              <div class="md-tools"></div>
              <p>Ubuntu / Debian · root və ya parolsuz sudo tələb olunur. Yalnız çatışmayan paketlər qurulur. Docker seçildikdə xidmət başladılır və layihə qovluğu hazırlanır.</p>
              <footer><span data-count></span><button type="button" class="md-primary" data-run disabled>Quraşdır</button></footer>
            </section>
            <section class="md-session" hidden>
              <div class="md-screen"></div>
              <footer><span role="status" aria-live="polite"></span>
                <button type="button" data-ctrl title="Əməliyyatı kəs">Ctrl+C</button>
                <button type="button" data-copy>Kopyala</button>
                <button type="button" data-back hidden></button>
              </footer>
            </section>`;
        const el=sel=>dialog.querySelector(sel);
        const status=el('[role=status]'), pick=el('.md-pick'), session=el('.md-session'), screen=el('.md-screen');
        const back=el('[data-back]'), close=el('[data-close]'), ctrl=el('[data-ctrl]');
        const title=el('header strong');
        title.textContent=shell?'SSH terminalı':'Server alətləri';
        el('header small').textContent=server.name+' · '+who;
        const dock=document.getElementById('md-ssh-dock') || document.createElement('div');
        dock.id='md-ssh-dock';
        if (!dock.isConnected) document.body.append(dock);
        const restore=document.createElement('button');
        restore.textContent=title.textContent+' · '+server.ip;
        restore.hidden=true;
        dock.append(restore);
        document.body.append(dialog);
        const grid=el('.md-tools');
        grid.innerHTML=tools.map(([value,name,hint,icon])=>`<label><input type="checkbox" value="${value}"><i data-lucide="${icon}"></i><span><b>${name}</b><small>${hint}</small></span></label>`).join('');
        window.lucide?.createIcons({root:dialog});
        const boxes=[...grid.querySelectorAll('input')];
        const chosen=()=>boxes.filter(b=>b.checked).map(b=>b.value);
        function count(){
            const n=chosen().length;
            el('[data-count]').textContent=n?n+' alət seçilib':'Siyahıdan seçim et';
            el('[data-run]').disabled=!n;
        }
        count();
        grid.onchange=count;
        el('[data-basic]').onclick=()=>{
            boxes.forEach(b=>b.checked=['docker','git','curl'].includes(b.value));
            count();
        };
        let socket,term,fit,observer,active=false,disposed=false,timer;
        function focus(){
            restore.hidden=true;
            if (!dialog.open) dialog.showModal();
            requestAnimationFrame(()=>{if(dialog.open){fit?.fit();term?.focus();}});
        }
        windows.set(key,focus);
        restore.onclick=focus;
        function minimize(){
            dialog.close();
            restore.hidden=false;
        }
        el('[data-min]').onclick=minimize;
        el('[data-size]').onclick=()=>{ dialog.classList.toggle('md-wide'); term?.focus(); };
        function disposeTerminal(){
            clearTimeout(timer);
            observer?.disconnect();
            socket?.close();
            socket=null;
            term?.dispose();
            term=fit=null;
            screen.replaceChildren();
        }
        close.onclick=()=>{
            if(active && !shell) return minimize();
            disposed=true;
            disposeTerminal();
            windows.delete(key);
            dialog.close();
            restore.remove();
            dialog.remove();
        };
        dialog.oncancel=e=>{e.preventDefault();if(!active) close.click();};
        dialog.addEventListener('keydown',e=>e.stopPropagation());
        el('[data-copy]').onclick=async()=>{
            if(!term) return;
            const buf=term.buffer.active;
            const text=term.getSelection() || Array.from({length:buf.length},(_,i)=>buf.getLine(i)?.translateToString(true)).join('\n').trimEnd();
            try{await navigator.clipboard.writeText(text);el('[data-copy]').textContent='Kopyalandı';}
            catch{el('[data-copy]').textContent='Kopyalanmadı';}
            setTimeout(()=>el('[data-copy]').textContent='Kopyala',1400);
        };
        function state(text,kind){
            status.textContent=text;
            status.dataset.state=restore.dataset.state=kind;
        }
        function finish(text,ok){
            if(!active || disposed) return;
            active=false;
            clearTimeout(timer);
            state(text,ok?'ok':'error');
            if(term) term.options.disableStdin=true;
            close.disabled=false;
            close.title='Bağla';
            ctrl.hidden=true;
            back.hidden=false;
            back.textContent=shell?'Yenidən qoşul':'Alətlərə qayıt';
            if(!ok) term?.writeln('\r\n\x1b[31m'+text+'\x1b[0m');
        }
        async function start(){
            if(active || disposed) return;
            const items=shell?[]:chosen();
            if(!shell && !items.length) return;
            active=true;
            title.textContent=shell?'SSH terminalı':'Quraşdırma · '+items.join(', ');
            pick.hidden=true;
            session.hidden=false;
            dialog.classList.add('md-live');
            back.hidden=true;
            close.disabled=!shell;
            close.title=shell?'Bağla':'Quraşdırma gedir. Pəncərəni yığa bilərsən.';
            ctrl.hidden=!shell;
            state('SSH bağlantısı qurulur…','busy');
            try{
                await loadTerminal();
                if(disposed) return;
                term=new Terminal({fontFamily:'Consolas, "Courier New", monospace',fontSize:14, lineHeight:1.22,
                    theme:{background:'#090f19',foreground:'#cbd9e9',cursor:'#66dcfa',selectionBackground:'#244669'},
                    allowProposedApi:false,allowTransparency:false,disableStdin:true,cursorBlink:shell,
                    scrollback:3500,convertEol:!shell,screenReaderMode:false});
                fit=new FitAddon.FitAddon();
                term.loadAddon(fit);
                term.open(screen);
                fit.fit();
                observer=new ResizeObserver(()=>{if(dialog.open && screen.clientWidth)fit?.fit();});
                observer.observe(screen);
                const url=new URL('/api/servers/'+encodeURIComponent(id)+'/terminal',location.href);
                url.protocol=location.protocol==='https:'?'wss:':'ws:';
                const ws=socket=new WebSocket(url,'md-ssh-v1');
                ws.binaryType='arraybuffer';
                const usable=()=>active && ws===socket && ws.readyState===WebSocket.OPEN;
                const encoder=new TextEncoder();
                const input=data=>{
                    if(!usable() || !shell || term.options.disableStdin) return;
                    const bytes=encoder.encode(data);
                    for(let i=0;i<bytes.length;i+=16384) ws.send(bytes.subarray(i,i+16384));
                };
                ctrl.onclick=()=>{input('\x03');term?.focus();};
                term.onData(input);
                term.onResize(size=>{if(usable() && shell) ws.send(JSON.stringify(size));});
                timer=setTimeout(()=>{if(ws===socket && active){finish('SSH bağlantısı üçün vaxt bitdi.',false);ws.close();}},25000);
                ws.onopen=()=>{
                    if(!usable()) return;
                    ws.send(JSON.stringify({mode:shell?'shell':'install',tools:items,ip:server.ip,user:server.ssh_user,cols:term.cols,rows:term.rows}));
                };
                ws.onmessage=e=>{
                    if(ws!==socket || !active || disposed) return;
                    clearTimeout(timer);
                    if(typeof e.data==='string'){
                        const info=JSON.parse(e.data);
                        if(info.error) finish(info.error,false);
                        else if(info.exit===0) finish(shell?'Sessiya bitdi':'Quraşdırma tamamlandı',true);
                        else finish(info.exit===255?'SSH bağlantısı alınmadı. Jurnalı yoxla.':'Əməliyyat uğursuz oldu · kod '+info.exit,false);
                        return;
                    }
                    if(term.options.disableStdin && shell){
                        term.options.disableStdin=false;
                        state('Qoşuldu · SSH','ok');
                        term.focus();
                    }else if(!shell) state('Quraşdırma gedir…','busy');
                    term.write(new Uint8Array(e.data));
                };
                ws.onclose=()=>{
                    if(ws===socket && active)finish(shell?'Bağlantı kəsildi. HTTPS və panel girişini yoxla.':'Bağlantı kəsildi. Quraşdırmanın nəticəsi təsdiqlənmədi.',false);
                };
            }catch(e){finish(e.message,false);}
        }
        back.onclick=()=>{
            disposeTerminal();
            if(shell) return start();
            title.textContent='Server alətləri';
            pick.hidden=false;
            session.hidden=true;
            dialog.classList.remove('md-live');
        };
        el('[data-run]').onclick=start;
        focus();
        if(shell) start();
    };
})();
