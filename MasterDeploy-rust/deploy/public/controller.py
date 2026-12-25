"""Reconcile authenticated publication requests. No shell calls or user-provided Nginx directives."""
import concurrent.futures, http.client, json, os, re, sqlite3, subprocess, time, uuid
from contextlib import closing
import remote, funnel
from pathlib import Path

ROOT=Path('/data/mdpublic')
CERT=Path('/data/mdhttps')
OUT=CERT/'public-routes'
SUFFIX=os.environ['MD_PUBLIC_SUFFIX']
if not re.fullmatch(r'[a-z0-9-]+(?:\.[a-z0-9-]+)+',SUFFIX):
    raise ValueError('Invalid suffix')
DB='file:/data/masterdeploy/masterdeploy.db?mode=ro'
TEMPLATE=(ROOT/'site.template' if (ROOT/'site.template').exists() else Path(__file__).with_name('site.template')).read_text(encoding='utf-8')
SAMPLES={'@sample1':'172.29.152.11:8080','@sample2':'172.29.152.12:8080'}
EDGE=ROOT/'edge.json'
def edge_settings():
    if not EDGE.exists():return {}
    data=json.loads(EDGE.read_text(encoding='utf-8'))
    if not isinstance(data,dict):raise ValueError('edge config')
    for slug,host in data.items():
        if not re.fullmatch('[a-z][a-z0-9-]{1,30}[a-z0-9]',slug):raise ValueError('edge slug')
        if slug!='stafftime' or not isinstance(host,str):raise ValueError('unconfigured edge')
        if host and (len(host)>200 or not re.fullmatch(r'[a-z0-9-]+(?:\.[a-z0-9-]+)+',host) or host.endswith('.'+SUFFIX)):
            raise ValueError('edge host')
    return data

worker=concurrent.futures.ThreadPoolExecutor(max_workers=1)
job=None
retry={}

def run(*args,timeout=12):
    return subprocess.run(args,capture_output=True,text=True,timeout=timeout,check=True).stdout

def validate(slug,health,revision):
    return (slug not in {'admin','www','demo','panel'} and
            re.fullmatch('[a-z][a-z0-9-]{1,30}[a-z0-9]',slug) and
            re.fullmatch(r'/[a-zA-Z0-9/_.-]{0,95}',health) and '..' not in health and '//' not in health
            and str(uuid.UUID(revision))==revision)

def atomic(path,content):
    tmp=path.with_suffix('.tmp')
    tmp.write_text(content,encoding='utf-8')
    tmp.replace(path)

def issue(host):
    run('docker','run','--rm','--name','md-public-issue','-p','80:80','-v','/data/mdhttps:/etc/letsencrypt',
        'certbot/certbot:latest','certonly','--non-interactive','--standalone','--agree-tos',
        '--register-unsafely-without-email','--keep-until-expiring','-d',host,timeout=210)

def certificate(host):
    global job
    if job and job[1].done():
        if job[1].exception():
            retry[job[0]]=time.time()+900
            print('ACME failed',job[0],flush=True)
        job=None
    if (CERT/'live'/host/'fullchain.pem').is_file() and (CERT/'live'/host/'privkey.pem').is_file():
        return 'ready'
    if retry.get(host,0)>time.time():
        return 'error'
    if not job:
        job=host,worker.submit(issue,host)
    return 'pending'

def probe(address,path,secret="",host="localhost"):
    if not address:return '—'
    if address=='127.0.0.1:1':return 'Əlçatmaz'
    if address.startswith('unix:'):
        client=remote.LocalSocketHTTP(address)
    else:
        ip,port=address.split(':')
        client=http.client.HTTPConnection(ip,int(port),timeout=1.5)
    try:
        client.request('GET',path,headers={'Host':host, 'X-Forwarded-Proto':'https',
                       **({'X-Gateway-Secret':secret} if secret else {})})
        return str(client.getresponse().status)
    except (OSError,http.client.HTTPException):
        return 'Əlçatmaz'
    finally:client.close()

def targets(db,wanted):
    result=SAMPLES.copy()
    # Only deployed Docker applications on this host, matching both name and published port.
    rows=db.execute("SELECT a.id,a.name,a.port FROM applications a JOIN servers s ON s.id=a.server_id WHERE s.ip IN ('local','localhost','127.0.0.1')")
    for ident,name,port in rows:
        if ident not in wanted or not remote.target_ok(name,port,local=True):continue
        try:
            bindings=run('docker','port',name,f'{port}/tcp').splitlines()
            if any(f'{host}:{port}' in bindings for host in ('0.0.0.0','172.18.0.1')):
                result[ident]=f'172.18.0.1:{port}'
        except subprocess.SubprocessError:pass
    result.update(remote.reconcile(db,wanted))
    return result

def render(host,rev,main,backup,edge=None):
    values={'ID':rev.replace('-',''),'HOST':host,'REV':rev,'PRIMARY':main,
            'BACKUP':f'server {backup} backup;' if backup else ''}
    text=TEMPLATE
    slug=host.split('.')[0]
    if edge is not None:
        # Docker bridge only. No host port mapping. Only the host-side relay
        # can submit requests to this virtual host.
        internal = """    listen 172.18.0.10:18902;
    allow 172.18.0.1;
    deny all;
"""
        start=text.index('    listen 443 ssl;')
        tail=text[text.index('    access_log '):]
        if edge:
            text=text[:start]+internal+f"""    server_name {edge};
    if ($host != {edge}) {{ return 421; }}
"""+tail
        else:
            text+='\nserver {\n'+internal+'    server_name @HOST@;\n'+tail
    for k,v in values.items():text=text.replace('@'+k+'@',v)
    return text

def authorized_target(address,secret,revision,role,configs):
    if not address or not secret or address=='127.0.0.1:1':return address
    # One isolated internal proxy per origin. No client-supplied secret can
    # override ours, and a GET failover must never send A's secret to B.
    token = revision.replace('-','')+role
    endpoint = 'unix:/tmp/md-auth-'+token+'.sock'
    configs.append(f"""upstream origin_{token} {{ server {address}; }}
server {{
    listen {endpoint};
    access_log off;
    location / {{
        proxy_set_header Host $host;
        proxy_set_header X-Gateway-Secret "{secret}";
        proxy_hide_header X-Gateway-Secret;
        proxy_set_header X-Forwarded-Proto https;
        proxy_http_version 1.1;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection $md_connection;
        proxy_connect_timeout 2s;
        proxy_next_upstream off;
        proxy_pass http://origin_{token};
    }}
}}""")
    return endpoint

STATE_PATH=ROOT/'report/state.json'
UNAVAILABLE_HTML="<!doctype html><html lang='az'><meta charset='utf-8'><title>Xidmət əlçatan deyil (503)</title><body style='font-family:sans-serif;background:#0f172a;color:#e2e8f0;padding:48px;text-align:center'><h1>503 · Xidmət müvəqqəti əlçatan deyil</h1><p>Bu ünvan üçün hazırda işləyən əsas və ya ehtiyat server tapılmadı. Bir az sonra yenidən cəhd edin.</p></body></html>"

def health_probes_enabled():
    return os.environ.get('MD_PUBLIC_ENABLE_HEALTH_PROBES','').strip().lower() in ('1','true','yes')

MDPUB2_RE=re.compile(r'^MDPUB2 (\S+) (\S+) (\d+) (\d+) (\S+) "([^"]*)" "([^"]*)"$')

def load_state():
    try:
        data=json.loads(STATE_PATH.read_text(encoding='utf-8'))
        if isinstance(data,dict):
            return {
                'last_ok_at': data.get('last_ok_at',{}) if isinstance(data.get('last_ok_at'),dict) else {},
                'manual': data.get('manual',{}) if isinstance(data.get('manual'),dict) else {},
                'processed_checks': data.get('processed_checks',{}) if isinstance(data.get('processed_checks'),dict) else {},
            }
    except (OSError,ValueError):
        pass
    return {'last_ok_at':{},'manual':{},'processed_checks':{}}

def save_state(state):
    STATE_PATH.parent.mkdir(parents=True,exist_ok=True)
    atomic(STATE_PATH,json.dumps(state,ensure_ascii=False))

def render_unavailable(host,rev,edge=None):
    text=f"""server {{
    listen 443 ssl;
    server_name {host};
    ssl_certificate /etc/letsencrypt/live/{host}/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/{host}/privkey.pem;
    ssl_protocols TLSv1.2 TLSv1.3;
    access_log /dev/stdout md_public_v2;
    add_header X-Content-Type-Options nosniff always;
    add_header Referrer-Policy strict-origin-when-cross-origin always;
    add_header Cache-Control "no-store" always;
    location / {{
        default_type "text/html; charset=utf-8";
        return 503 "{UNAVAILABLE_HTML}";
    }}
}}"""
    if edge is not None:
        internal="""    listen 172.18.0.10:18902;
    allow 172.18.0.1;
    deny all;
"""
        start=text.index('    listen 443 ssl;')
        tail=text[text.index('    access_log '):]
        if edge:
            text=text[:start]+internal+f"""    server_name {edge};
    if ($host != {edge}) {{ return 421; }}
"""+tail
    return text

def _norm_addr(addr):
    a=(addr or '').strip()
    if a.startswith('unix:'):
        return a[5:]
    return a

def _endpoint_sets(route_endpoints, key):
    info=(route_endpoints or {}).get(key)
    if not info:
        return set(), set()
    p_set={_norm_addr(x) for x in info[0] if x and x!='127.0.0.1:1'}
    b_set={_norm_addr(x) for x in info[1] if x and x!='127.0.0.1:1'}
    return p_set, b_set

def metrics(state=None, route_endpoints=None):
    stats={}
    for line in run('docker','logs','--tail','1500','mdhttps').splitlines():
        m2=MDPUB2_RE.match(line.strip())
        if m2:
            host,ts,status,size,elapsed,u_addr_raw,u_status_raw=m2.groups()
            u_addrs=[_norm_addr(x) for x in u_addr_raw.split(',') if x.strip() and x.strip()!='-']
            u_statuses=[x.strip() for x in u_status_raw.split(',') if x.strip() and x.strip()!='-']
            has_upstream=bool(u_addrs and u_statuses)
        else:
            parts=line.split()
            if len(parts)!=6 or parts[0]!='MDPUB':continue
            _,host,ts,status,size,elapsed=parts
            if not (status.isdigit() and size.isdigit()):continue
            u_addrs=[]
            u_statuses=[]
            has_upstream=False

        code=int(status)
        item=stats.setdefault(host,dict(
            count=0,bytes=0,errors=0,log=[],
            route_status=None,last_status=None,last_seen_at=None,last_ok_at=None,
            primary_status=None,backup_status=None,served_by='unknown',
        ))
        item['count']+=1
        item['bytes']+=int(size)
        item['route_status']=status
        item['last_status']=status
        item['last_seen_at']=ts
        if 200<=code<400:
            item['last_ok_at']=ts
        if code>=400:
            item['errors']+=1
            item['log']=[f'{ts} · HTTP {status} · {elapsed}s']+item['log'][:7]

        if has_upstream:
            p_set,b_set=_endpoint_sets(route_endpoints, host)
            served='none'
            attributed=False
            for addr,ustatus in zip(u_addrs,u_statuses):
                if addr in p_set:
                    item['primary_status']=ustatus
                    attributed=True
                    if ustatus.isdigit() and 200<=int(ustatus)<400:
                        served='primary'
                elif addr in b_set:
                    item['backup_status']=ustatus
                    attributed=True
                    if ustatus.isdigit() and 200<=int(ustatus)<400:
                        served='backup'
            item['served_by']=served if attributed else 'unknown'
        else:
            item['served_by']='unknown'
    if state is not None:
        for host,item in stats.items():
            if item['last_ok_at']:
                state['last_ok_at'][host]=item['last_ok_at']
            elif host in state['last_ok_at']:
                item['last_ok_at']=state['last_ok_at'][host]
    return stats

def apply(text):
    path=OUT/'active.conf'
    previous=path.read_text(encoding='utf-8') if path.exists() else ''
    if text==previous:return
    atomic(path,text)
    try:
        run('docker','exec','mdhttps','nginx','-t')
        run('docker','exec','mdhttps','nginx','-s','reload')
    except Exception:
        atomic(path,previous)
        raise

def read_check_requests(db):
    try:
        return dict(db.execute('SELECT slug, requested_at FROM gateway_public_checks').fetchall())
    except sqlite3.Error:
        return {}

def _route_metrics_key(slug, path, port, edge, host):
    if path or port:
        return slug
    return edge or host

def _build_traffic_message(r):
    rs=r.get('route_status') or r.get('last_status') or '—'
    served=r.get('served_by','unknown')
    if served=='backup' and rs.startswith(('2','3')):
        return f"HTTPS aktivdir (ehtiyat xidmət verdi: {rs}, əsas: {r['main']})"
    if served=='primary' and rs.startswith(('2','3')):
        return f"HTTPS aktivdir (əsas: {r['main']})"
    if rs.startswith(('2','3')):
        return f"HTTPS aktivdir (marşrut cavabı: {rs})"
    if served=='none' and r.get('main')!='—':
        return f"HTTPS aktivdir. Son marşrut cavabı: {rs} (əsas: {r['main']})"
    return f"HTTPS aktivdir. Son marşrut cavabı: {rs}"

def sync():
    state_data=load_state()
    with closing(sqlite3.connect(DB,uri=True,timeout=3)) as db:
        on=db.execute("SELECT installed FROM plugins WHERE id='mastergateway'").fetchone()==(1,)
        routes=db.execute('SELECT slug,primary_id,backup_id,health,revision FROM gateway_public ORDER BY slug').fetchall() if on else []
        wanted={i for row in routes for i in row[1:3] if i}
        apps=targets(db,wanted)
        check_requests=read_check_requests(db) if on else {}
        secrets={}
        if wanted:
            for ident,env in db.execute('SELECT id,env_vars FROM applications WHERE id IN (SELECT primary_id FROM gateway_public UNION SELECT backup_id FROM gateway_public)'):
                if ident not in apps:continue
                try:secrets[ident]=remote.secret_for(env)
                except ValueError:apps.pop(ident,None)
    edges=edge_settings()
    ports=funnel.available(run, on and (ROOT/'funnel.enabled').is_file())
    shared=ports.pop(8443,None)
    locations=[]
    route_endpoints={}
    for slug,primary,secondary,health,revision in routes:
        if not validate(slug,health,revision):continue
        host=slug+'.'+SUFFIX
        port=next((p for p in funnel.PORTS if slug==f'md-funnel-{p}'),None)
        path=slug.startswith('md-path-')
        edge=shared if path else ports.get(port) if port else edges.get(slug)
        key=_route_metrics_key(slug,path,port,edge,host)
        tok=revision.replace('-','')
        p_raw=apps.get(primary)
        b_raw=apps.get(secondary)
        p_list=[p_raw] if p_raw else []
        b_list=[b_raw] if b_raw else []
        if p_raw and secrets.get(primary):
            p_list.append(f'unix:/tmp/md-auth-{tok}p.sock')
        if b_raw and secrets.get(secondary):
            b_list.append(f'unix:/tmp/md-auth-{tok}b.sock')
        route_endpoints[key]=(p_list,b_list)

    stats=metrics(state_data, route_endpoints) if routes else {}
    periodic_enabled=health_probes_enabled()
    report={}
    configs=["""log_format md_public_v2 'MDPUB2 $server_name $time_iso8601 $status $body_bytes_sent $request_time "$upstream_addr" "$upstream_status"';"""]
    for fp in sorted(ports):
        configs.append(f"""log_format md_funnel_{fp} 'MDPUB2 md-funnel-{fp} $time_iso8601 $status $body_bytes_sent $request_time "$upstream_addr" "$upstream_status"';""")
    with concurrent.futures.ThreadPoolExecutor(max_workers=6) as pool:
        checks=[]
        for slug,primary,secondary,health,revision in routes:
            if not validate(slug,health,revision):continue
            host=slug+'.'+SUFFIX
            a,b=apps.get(primary),apps.get(secondary)
            r=dict(active=False,pending=False,message='İşləyən konteyner və port tapılmadı',main='—',backup='—',route_status=None,served_by='idle',count=0,bytes=0,errors=0,log=[],status_source='idle',last_ok_at=None,last_seen_at=None,checked_at=None,check_pending=False)
            report[slug]=r
            port=next((p for p in funnel.PORTS if slug==f'md-funnel-{p}'),None)
            if slug.startswith('md-funnel-') and port not in ports:
                r.update(message='Tailscale Funnel bağlıdır. IP ilə ehtiyat yayım edilməyəcək.')
                continue
            path=slug.startswith('md-path-')
            if path and (not shared or len(slug)<=8):
                r.update(message='Paylaşılan HTTPS girişi bağlıdır.')
                continue
            edge=shared if path else ports[port] if port else edges.get(slug)
            metrics_key=_route_metrics_key(slug,path,port,edge,host)
            r['revision']=revision
            if edge:r['hostname']=edge
            if metrics_key in stats:
                st=stats[metrics_key]
                r.update(
                    count=st['count'],bytes=st['bytes'],errors=st['errors'],log=st['log'],
                    route_status=st['route_status'],last_seen_at=st['last_seen_at'],
                    last_ok_at=st['last_ok_at'],served_by=st['served_by'],
                )
            elif metrics_key in state_data['last_ok_at']:
                r['last_ok_at']=state_data['last_ok_at'][metrics_key]

            req_at=check_requests.get(slug)
            prev_req=state_data['processed_checks'].get(slug,0)
            manual_due=isinstance(req_at,int) and req_at>prev_req
            r['check_pending']=bool(manual_due)

            if not a and not b:
                if primary in remote.errors:
                    r.update(message=remote.errors[primary],pending=True)
                state='ready' if edge else (certificate(host) if (CERT/'live'/host/'fullchain.pem').is_file() else 'none')
                if state=='ready':
                    unavail=render_unavailable(host,revision,edge)
                    if path:
                        configs.append(funnel.path_site(unavail,shared,slug,revision,locations))
                    elif port:
                        configs.append(funnel.render(unavail,port,edge))
                    else:
                        configs.append(unavail)
                if manual_due:
                    now_ts=time.strftime('%Y-%m-%dT%H:%M:%S+00:00',time.gmtime())
                    state_data['manual'][slug]=dict(main='Əlçatmaz',backup='—',checked_at=now_ts,revision=revision)
                    state_data['processed_checks'][slug]=req_at
                    r.update(main='Əlçatmaz',backup='—',checked_at=now_ts,status_source='manual',check_pending=False)
                continue
            if not a:
                # A retired or stopped primary must never receive write traffic on an old port.
                a='127.0.0.1:1'

            if manual_due or periodic_enabled:
                checks.append((slug,r,manual_due,req_at,revision,
                               pool.submit(probe,a,health,secrets.get(primary),host),
                               pool.submit(probe,b,health,secrets.get(secondary),host)))
            elif stats.get(metrics_key,{}).get('route_status'):
                st=stats[metrics_key]
                if st.get('primary_status'):
                    r['main']=st['primary_status']
                if st.get('backup_status'):
                    r['backup']=st['backup_status']
                r['status_source']='traffic'
            else:
                manual_prev=state_data['manual'].get(slug)
                if manual_prev and manual_prev.get('revision')==revision:
                    r.update(main=manual_prev.get('main','—'),backup=manual_prev.get('backup','—'),checked_at=manual_prev.get('checked_at'),status_source='manual')

            state='ready' if edge else certificate(host)
            if state=='ready':
                a=authorized_target(a,secrets.get(primary),revision,'p',configs)
                b=authorized_target(b,secrets.get(secondary),revision,'b',configs)
                if path:
                    configs.append(funnel.path_site(render(host,revision,a,b),shared,slug,revision,locations))
                elif port:
                    configs.append(funnel.render(render(host,revision,a,b),port,edge))
                else:
                    configs.append(render(host,revision,a,b,edge))
                r.update(active=True)
                if primary in remote.errors or secondary in remote.errors:
                    r.update(pending=True,message=remote.errors.get(primary) or remote.errors.get(secondary))
                elif r['status_source']=='traffic':
                    r['message']=_build_traffic_message(r)
                elif r['status_source']=='manual':
                    if r['main'].startswith(('2','3')):
                        r['message']='HTTPS aktivdir (əl ilə yoxlama: '+r['main']+')'
                    else:
                        r['message']='HTTPS aktivdir. Əl ilə yoxlama cavabı: '+r['main']
                else:
                    r['message']='HTTPS aktivdir (avtomatik yoxlama söndürülüb — son cavab gözlənilir)'
            elif state=='error':r['message']='Sertifikat alınmadı. 15 dəqiqə sonra təkrar yoxlanacaq.'
            else:r.update(pending=True,message='HTTPS sertifikatı hazırlanır…')
        for slug,edge in edges.items():
            if edge:
                configs.append('server { listen 443 ssl; server_name '+slug+'.'+SUFFIX+'; ssl_reject_handshake on; return 444; }')
        if shared:configs.insert(0,funnel.path_server(shared,locations))
        apply('\n'.join(configs))
        for slug,r,manual_due,req_at,revision,a_fut,b_fut in checks:
            main_res,backup_res=a_fut.result(),b_fut.result()
            now_ts=time.strftime('%Y-%m-%dT%H:%M:%S+00:00',time.gmtime())
            r.update(main=main_res,backup=backup_res,checked_at=now_ts)
            if manual_due:
                r['status_source']='manual'
                r['check_pending']=False
                state_data['manual'][slug]=dict(main=main_res,backup=backup_res,checked_at=now_ts,revision=revision)
                state_data['processed_checks'][slug]=req_at
            else:
                r['status_source']='probe'
            if r['active'] and not r['pending']:
                if not main_res.startswith(('2','3')):
                    r['message']='HTTPS aktivdir. Əsas xidmətin yoxlama cavabı: '+main_res
                elif manual_due:
                    r['message']='HTTPS aktivdir (əl ilə yoxlama: '+main_res+')'
                else:
                    r['message']='HTTPS aktivdir'
    save_state(state_data)
    atomic(ROOT/'report/status.json',json.dumps(dict(time=int(time.time()),routes=report,suffix=SUFFIX,funnel={'available':list(ports),'shared':shared},probes_enabled=periodic_enabled),ensure_ascii=False))

if __name__=='__main__':
    for path in remote.SOCKETS.glob('*.sock'):
        if re.fullmatch('[a-f0-9]{28}',path.stem) and path.is_socket():path.unlink()
    while True:
        try:sync()
        except Exception as exc:print('sync failed:',type(exc).__name__,flush=True)
        time.sleep(5)
