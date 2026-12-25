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
TEMPLATE=(ROOT/'site.template').read_text()
SAMPLES={'@sample1':'172.29.152.11:8080','@sample2':'172.29.152.12:8080'}
EDGE=ROOT/'edge.json'
def edge_settings():
    if not EDGE.exists():return {}
    data=json.loads(EDGE.read_text())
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
    tmp.write_text(content)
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

def metrics():
    stats={}
    for line in run('docker','logs','--tail','1500','mdhttps').splitlines():
        parts=line.split()
        if len(parts)!=6 or parts[0]!='MDPUB':continue
        _,host,ts,status,size,elapsed=parts
        if not (status.isdigit() and size.isdigit()):continue
        item=stats.setdefault(host,dict(count=0,bytes=0,errors=0,log=[]))
        item['count']+=1
        item['bytes']+=int(size)
        if int(status)>=400:
            item['errors']+=1
            item['log']=[f'{ts} · HTTP {status} · {elapsed}s']+item['log'][:7]
    return stats

def apply(text):
    path=OUT/'active.conf'
    previous=path.read_text() if path.exists() else ''
    if text==previous:return
    atomic(path,text)
    try:
        run('docker','exec','mdhttps','nginx','-t')
        run('docker','exec','mdhttps','nginx','-s','reload')
    except Exception:
        atomic(path,previous)
        raise

def sync():
    with closing(sqlite3.connect(DB,uri=True,timeout=3)) as db:
        on=db.execute("SELECT installed FROM plugins WHERE id='mastergateway'").fetchone()==(1,)
        routes=db.execute('SELECT slug,primary_id,backup_id,health,revision FROM gateway_public ORDER BY slug').fetchall() if on else []
        wanted={i for row in routes for i in row[1:3] if i}
        apps=targets(db,wanted)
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
    stats=metrics() if routes else {}
    report={}
    configs=[]
    if ports:
        configs.append("""log_format md_funnel 'MDPUB $http_host $time_iso8601 $status $body_bytes_sent $request_time';""")
    with concurrent.futures.ThreadPoolExecutor(max_workers=6) as pool:
        checks=[]
        for slug,primary,secondary,health,revision in routes:
            if not validate(slug,health,revision):continue
            host=slug+'.'+SUFFIX
            a,b=apps.get(primary),apps.get(secondary)
            r=dict(active=False,pending=False,message='İşləyən konteyner və port tapılmadı',main='—',backup='—',count=0,bytes=0,errors=0,log=[])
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
            r['revision']=revision
            if edge:r['hostname']=edge
            r.update(stats.get(slug if path else edge or host,{}))
            if not a and not b:
                if primary in remote.errors:
                    r.update(message=remote.errors[primary],pending=True)
                continue
            if not a:
                # A retired or stopped primary must never receive write traffic on an old port.
                a='127.0.0.1:1'
            checks.append((r,pool.submit(probe,a,health,secrets.get(primary),host),
                           pool.submit(probe,b,health,secrets.get(secondary),host)))
            state='ready' if edge else certificate(host)
            if state=='ready':
                a=authorized_target(a,secrets.get(primary),revision,'p',configs)
                b=authorized_target(b,secrets.get(secondary),revision,'b',configs)
                if path:
                    configs.append(funnel.path_site(render(host,revision,a,b),shared,slug,revision,locations))
                elif port:
                    text=funnel.render(render(host,revision,a,b),port,edge)
                    configs.append(text.replace('access_log /dev/stdout md_public;', 'access_log /dev/stdout md_funnel;'))
                else:
                    configs.append(render(host,revision,a,b,edge))
                r.update(active=True,message='HTTPS aktivdir')
                if primary in remote.errors or secondary in remote.errors:
                    r.update(pending=True,message=remote.errors.get(primary) or remote.errors.get(secondary))
            elif state=='error':r['message']='Sertifikat alınmadı. 15 dəqiqə sonra təkrar yoxlanacaq.'
            else:r.update(pending=True,message='HTTPS sertifikatı hazırlanır…')
        for slug,edge in edges.items():
            if edge:
                configs.append('server { listen 443 ssl; server_name '+slug+'.'+SUFFIX+'; ssl_reject_handshake on; return 444; }')
        if shared:configs.insert(0,funnel.path_server(shared,locations))
        apply('\n'.join(configs))
        for r,a,b in checks:
            r.update(main=a.result(),backup=b.result())
            if r['active'] and not r['pending'] and (not r['main'].startswith(('2','3'))):
                r['message']='HTTPS aktivdir. Əsas xidmətin yoxlama cavabı: '+r['main']
    atomic(ROOT/'report/status.json',json.dumps(dict(time=int(time.time()),routes=report,suffix=SUFFIX,funnel={'available':list(ports),'shared':shared})))

if __name__=='__main__':
    for path in remote.SOCKETS.glob('*.sock'):
        if re.fullmatch('[a-f0-9]{28}',path.stem) and path.is_socket():path.unlink()
    while True:
        try:sync()
        except Exception as exc:print('sync failed:',type(exc).__name__,flush=True)
        time.sleep(5)
