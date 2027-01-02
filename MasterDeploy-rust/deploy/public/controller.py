"""Reconcile authenticated publication requests. No shell calls or user-provided Nginx directives."""
import hashlib
import concurrent.futures, http.client, ipaddress, json, os, re, sqlite3, subprocess, time, uuid
from contextlib import closing
import remote, funnel
from pathlib import Path

# Computed once at process start. A stale process must not attest to replacement files.
def _loaded_bundle():
    names = ('controller.py','funnel.py','host_bridge.py','include.conf','remote.py','site.template')
    try:
        return hashlib.sha256(b''.join(
            name.encode()+b'\0'+hashlib.sha256(Path(__file__).with_name(name).read_bytes()).digest()
            for name in names
        )).hexdigest()
    except OSError:
        return None

LOADED_BUNDLE = _loaded_bundle()
ROOT=Path('/data/mdpublic')
CERT=Path('/data/mdhttps')
OUT=CERT/'public-routes'
SUFFIX=os.environ.get('MD_PUBLIC_SUFFIX','').strip()
if not re.fullmatch(r'[a-z0-9-]+(?:\.[a-z0-9-]+)+',SUFFIX):
    raise ValueError('Invalid suffix')
DB='file:/data/masterdeploy/masterdeploy.db?mode=ro'
def _load_template():
    try:
        cand = ROOT/'site.template'
        if cand.exists():
            return cand.read_text(encoding='utf-8')
    except OSError:
        pass
    return Path(__file__).with_name('site.template').read_text(encoding='utf-8')

TEMPLATE=_load_template()
EDGE=ROOT/'edge.json'
VPN_NETWORK=os.environ.get('MD_VPN_NETWORK','md-vpn').strip() or 'md-vpn'
CONTROL_CONTAINER=os.environ.get('MD_CONTROL_CONTAINER','masterdeploy').strip() or 'masterdeploy'
NGINX_CONTAINER=os.environ.get('MD_NGINX_CONTAINER','mdhttps').strip() or 'mdhttps'
ACTIVE_CONF_PATH='/etc/letsencrypt/public-routes/active.conf'
RESERVED_SLUGS={'admin','www','demo','panel'}

def _valid_ipv4(val):
    try:
        ip=ipaddress.IPv4Address(str(val).strip())
        if ip.is_unspecified or ip.is_multicast:
            return ''
        return str(ip)
    except ValueError:
        return ''

def _valid_hostport(val):
    raw=str(val or '').strip()
    if ':' not in raw:
        return ''
    host,port=raw.rsplit(':',1)
    if not port.isdigit() or not (1<=int(port)<=65535):
        return ''
    if not _valid_ipv4(host):
        return ''
    return f'{host}:{int(port)}'

def load_samples():
    result={}
    p=os.environ.get('MD_DEMO_PRIMARY','').strip()
    b=os.environ.get('MD_DEMO_BACKUP','').strip()
    if _valid_hostport(p):result['@sample1']=_valid_hostport(p)
    if _valid_hostport(b):result['@sample2']=_valid_hostport(b)
    return result

def edge_settings():
    if not EDGE.exists():return {}
    data=json.loads(EDGE.read_text(encoding='utf-8'))
    if not isinstance(data,dict):raise ValueError('edge config')
    for slug,host in data.items():
        if slug in RESERVED_SLUGS or not re.fullmatch('[a-z][a-z0-9-]{1,30}[a-z0-9]',slug):raise ValueError('edge slug')
        if not isinstance(host,str):raise ValueError('unconfigured edge')
        if host and (len(host)>200 or not re.fullmatch(r'[a-z0-9-]+(?:\.[a-z0-9-]+)+',host) or host.endswith('.'+SUFFIX)):
            raise ValueError('edge host')
    return data

worker=concurrent.futures.ThreadPoolExecutor(max_workers=1)
job=None
retry={}

def run(*args,timeout=12):
    return subprocess.run(args,capture_output=True,text=True,timeout=timeout,check=True).stdout

# Separate socket for the host's TLS proxy. No new public Docker ports.
CF_LISTEN = '    listen unix:/etc/letsencrypt/public-routes/md-zone.sock'
CF_DEFAULT = 'server {\n' + CF_LISTEN + ' default_server;\n    server_name _;\n    return 421;\n}'

def cloudflare_zone():
    marker = ROOT / 'cloudflare.zone'
    if not marker.is_file():
        return ''
    zone = marker.read_text(encoding='utf-8').strip()
    if len(zone) > 190 or not re.fullmatch(r'(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z]{2,63}', zone):
        return ''
    return zone

def zone_site(text, host):
    # Keep the normal auth_request, passive stats and failure handling.
    start = text.index('    listen 443 ssl;')
    tail = text[text.index('    access_log '):]
    return (text[:start] + CF_LISTEN + f';\n    server_name {host};\n'
            '    set_real_ip_from unix:;\n    real_ip_header X-Real-IP;\n'
            f'    if ($host != {host}) {{ return 421; }}\n' + tail)

def validate(slug,health,revision,zone=''):
    if '.' in slug:
        slug, domain = slug.split('.',1)
        if not zone or domain != zone or slug.startswith('md-'):
            return False
    return (slug not in RESERVED_SLUGS and
            re.fullmatch('[a-z][a-z0-9-]{1,30}[a-z0-9]',slug) and
            re.fullmatch(r'/[a-zA-Z0-9/_.-]{0,95}',health) and '..' not in health and '//' not in health
            and str(uuid.UUID(revision))==revision)

def atomic(path,content):
    tmp=path.with_suffix('.tmp')
    tmp.write_text(content,encoding='utf-8')
    tmp.replace(path)

def issue(host):
    if (ROOT/'funnel.enabled').is_file():
        raise RuntimeError('Funnel rejimində standalone certbot :80 portunu tutmur')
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

def discover_bridge_gateway():
    override=_valid_ipv4(os.environ.get('MD_BRIDGE_GATEWAY',''))
    if override:return override
    try:
        out=run('docker','network','inspect',VPN_NETWORK,'--format','{{json .IPAM.Config}}',timeout=5)
        cfg=json.loads(out) or []
        for entry in cfg:
            gw=_valid_ipv4((entry or {}).get('Gateway',''))
            if gw:return gw
    except (subprocess.SubprocessError,ValueError,OSError):
        pass
    return ''

def discover_container_ip(name):
    try:
        out=run('docker','inspect',name,'--format','{{json .NetworkSettings.Networks}}',timeout=5)
        nets=json.loads(out) or {}
        if not isinstance(nets,dict):return ''
        if VPN_NETWORK in nets:
            ip=_valid_ipv4((nets[VPN_NETWORK] or {}).get('IPAddress',''))
            if ip:return ip
        for net_cfg in nets.values():
            ip=_valid_ipv4((net_cfg or {}).get('IPAddress',''))
            if ip:return ip
    except (subprocess.SubprocessError,ValueError,OSError):
        pass
    return ''

def resolve_auth_upstream():
    raw=os.environ.get('MD_CONTROL_URL','').strip().rstrip('/')
    if raw:
        m=re.fullmatch(r'http://([a-zA-Z0-9.-]+):(\d{1,5})',raw)
        if m and 1<=int(m.group(2))<=65535:
            return raw
        raise ValueError('Invalid MD_CONTROL_URL')
    port_raw=os.environ.get('MD_CONTROL_PORT','3000').strip()
    port=int(port_raw) if port_raw.isdigit() and 1<=int(port_raw)<=65535 else 3000
    ip=discover_container_ip(CONTROL_CONTAINER)
    if ip:
        return f'http://{ip}:{port}'
    gw=discover_bridge_gateway()
    if gw:
        return f'http://{gw}:{port}'
    raise RuntimeError('MasterDeploy control upstream IP could not be discovered')

def resolve_nginx_ip():
    override=_valid_ipv4(os.environ.get('MD_NGINX_IP',''))
    if override:return override
    return discover_container_ip(NGINX_CONTAINER)

def private_docker_target(name, port, gateway, container_port=None):
    # Only publish the named application's declared Docker binding. The host
    # firewall can (and should) reject hairpin requests to the bridge address.
    cport = container_port if isinstance(container_port, int) and 1 <= container_port <= 65535 else port
    if not remote.target_ok(name,port,local=True) or name in (CONTROL_CONTAINER,NGINX_CONTAINER):
        return ''
    try:
        fmt = '{{json .NetworkSettings}}'
        net = json.loads(run('docker','inspect','--type','container','--format',fmt,name,timeout=5))
        ip = _valid_ipv4((net['Networks'].get(VPN_NETWORK) or {}).get('IPAddress'))
        bindings = net['Ports'].get(str(cport)+'/tcp') or []
        if (ip and ip != gateway and ipaddress.IPv4Address(ip).is_private
                and any(b.get("HostPort")==str(port) and b.get("HostIp") in
                        ('127.0.0.1','0.0.0.0',gateway) for b in bindings)):
            return f'{ip}:{cport}'
    except (subprocess.SubprocessError, OSError, KeyError, ValueError, AttributeError, TypeError):
        pass
    return ''

_LOCAL_TARGET_META = {}

def targets(db,wanted):
    _LOCAL_TARGET_META.clear()
    result=load_samples()
    bridge_gw=discover_bridge_gateway()
    allowed_hosts={'0.0.0.0'}
    if bridge_gw:allowed_hosts.add(bridge_gw)
    cols={r[1] for r in db.execute('PRAGMA table_info(applications)').fetchall()}
    name_expr="COALESCE(NULLIF(a.active_container_name, ''), a.name)" if 'active_container_name' in cols else 'a.name'
    port_expr='COALESCE(a.active_host_port, a.port)' if 'active_host_port' in cols else 'a.port'
    if 'active_container_port' in cols and 'container_port' in cols:
        cport_expr='COALESCE(a.active_container_port, a.container_port, a.port)'
    elif 'container_port' in cols:
        cport_expr='COALESCE(a.container_port, a.port)'
    else:
        cport_expr='a.port'
    status_clause="AND COALESCE(a.status, '') NOT IN ('stopped', 'deleting', 'delete_failed')" if 'status' in cols else ''
    has_pending_cols = {'pending_container_name', 'pending_host_port'}.issubset(cols)
    if has_pending_cols:
        pcport_expr = 'COALESCE(a.pending_container_port, a.container_port, a.port)' if 'pending_container_port' in cols and 'container_port' in cols else 'a.port'
        pending_select = f", a.pending_container_name, a.pending_host_port, {pcport_expr}"
    else:
        pending_select = ', NULL, NULL, NULL'
    pending_select += ", a.pending_deploy_id" if "pending_deploy_id" in cols else ", NULL"
    # Only deployed Docker applications on this host, matching active serving version snapshot (or staged pending candidate).
    rows=db.execute(f"SELECT a.id,{name_expr},{port_expr},{cport_expr}{pending_select} FROM applications a JOIN servers s ON s.id=a.server_id WHERE s.ip IN ('local','localhost','127.0.0.1') {status_clause}")
    for ident,name,port,cport,p_name,p_port,p_cport,deploy in rows:
        if ident not in wanted: continue
        for n,hp,cp,attempt in ((name,port,cport,None),(p_name if deploy else None,p_port,p_cport,deploy)):
            if not n or not remote.target_ok(n,hp,local=True):
                continue
            cp = cp if isinstance(cp,int) and 1 <= cp <= 65535 else hp
            address = None
            if (ROOT/'split-edge').is_file():
                address = private_docker_target(n,hp,bridge_gw,container_port=cp)
            else:
                try:
                    bindings=run('docker','port',n,f'{cp}/tcp').splitlines()
                    if bridge_gw and any(f'{host}:{hp}' in bindings for host in allowed_hosts):
                        address=f'{bridge_gw}:{hp}'
                except subprocess.SubprocessError: pass
            if address:
                meta = dict(container_name=n,host_port=hp,container_port=cp,deploy_id=attempt)
                if attempt and ident in _LOCAL_TARGET_META:
                    meta['fallback'] = (result[ident], _LOCAL_TARGET_META[ident])
                result[ident] = address
                _LOCAL_TARGET_META[ident] = meta
    result.update(remote.reconcile(db,wanted))
    return result

def _internal_edge_listen():
    nginx_ip=resolve_nginx_ip()
    bridge_gw=discover_bridge_gateway()
    if not nginx_ip or not bridge_gw:
        raise RuntimeError('Dynamic nginx/bridge IP required for internal edge listener')
    return f"""    listen {nginx_ip}:18902;
    allow {bridge_gw};
    deny all;
"""

def render(host,rev,main,backup,edge=None,auth_upstream=None):
    upstream=auth_upstream or resolve_auth_upstream()
    values={'ID':rev.replace('-',''),'HOST':host,'REV':rev,'PRIMARY':main,
            'BACKUP':f'server {backup} backup;' if backup else '',
            'AUTH_UPSTREAM':upstream}
    text=TEMPLATE
    if edge is not None:
        # Docker bridge only. No host port mapping. Only the host-side relay
        # can submit requests to this virtual host.
        internal = _internal_edge_listen()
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
        internal=_internal_edge_listen()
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

_LOG_PATH_CACHE = {'path': '', 'checked_at': 0.0, 'run_id': None}
_METRICS_CACHE = {'key': None, 'stats': {}}
_FUNNEL_CACHE = {'enabled': None, 'checked_at': 0.0, 'ports': {}, 'fn_id': None, 'run_id': None}


def _read_nginx_log_lines():
    """Read tail lines directly from Docker json-file log when available (zero subprocess spawn on idle)."""
    now = time.monotonic()
    log_path = _LOG_PATH_CACHE['path']
    if _LOG_PATH_CACHE['run_id'] != id(run) or not log_path or (now - _LOG_PATH_CACHE['checked_at']) > 60.0:
        _LOG_PATH_CACHE['checked_at'] = now
        _LOG_PATH_CACHE['run_id'] = id(run)
        try:
            candidate = run('docker', 'inspect', '--format', '{{.LogPath}}', NGINX_CONTAINER).strip()
            if candidate and os.path.isfile(candidate):
                log_path = candidate
                _LOG_PATH_CACHE['path'] = candidate
            else:
                log_path = ''
                _LOG_PATH_CACHE['path'] = ''
        except Exception:
            log_path = ''
            _LOG_PATH_CACHE['path'] = ''

    if log_path:
        try:
            st = os.stat(log_path)
            return ('file', (log_path, st.st_ino, st.st_size, st.st_mtime_ns)), None
        except OSError:
            _LOG_PATH_CACHE['path'] = ''
            _LOG_PATH_CACHE['checked_at'] = 0.0

    return None, run('docker', 'logs', '--tail', '1500', NGINX_CONTAINER).splitlines()


def _tail_docker_json_log(log_path, max_bytes=524288, max_lines=1500):
    with open(log_path, 'rb') as fh:
        fh.seek(0, os.SEEK_END)
        size = fh.tell()
        start = max(0, size - max_bytes)
        fh.seek(start)
        chunk = fh.read()
    if start > 0:
        nl = chunk.find(b'\n')
        if nl != -1:
            chunk = chunk[nl + 1:]
    out = []
    for raw in chunk.splitlines()[-max_lines:]:
        try:
            entry = json.loads(raw)
            msg = entry.get('log', '')
            if msg:
                out.append(msg.rstrip('\r\n'))
        except ValueError:
            continue
    return out


def metrics(state=None, route_endpoints=None):
    routes_sig = tuple(sorted((k, tuple(v[0]), tuple(v[1])) for k, v in (route_endpoints or {}).items()))
    file_sig, fallback_lines = _read_nginx_log_lines()
    if file_sig is not None:
        cache_key = (file_sig, routes_sig)
        if _METRICS_CACHE['key'] == cache_key:
            return _METRICS_CACHE['stats']
        log_path = file_sig[1][0]
        try:
            lines = _tail_docker_json_log(log_path)
        except OSError:
            _LOG_PATH_CACHE['path'] = ''
            lines = run('docker', 'logs', '--tail', '1500', NGINX_CONTAINER).splitlines()
    else:
        cache_key = None
        lines = fallback_lines

    stats={}
    for line in lines:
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
    if file_sig is not None and cache_key is not None:
        _METRICS_CACHE['key'] = cache_key
        _METRICS_CACHE['stats'] = stats
    return stats

def apply(text):
    OUT.mkdir(parents=True,exist_ok=True)
    path=OUT/'active.conf'
    previous=path.read_text(encoding='utf-8') if path.exists() else ''
    if text==previous:return
    atomic(path,text)
    try:
        run('docker','exec',NGINX_CONTAINER,'nginx','-t')
        dumped=run('docker','exec',NGINX_CONTAINER,'nginx','-T',timeout=15)
        if ACTIVE_CONF_PATH not in dumped:
            raise RuntimeError(f'nginx configuration does not load {ACTIVE_CONF_PATH}')
        run('docker','exec',NGINX_CONTAINER,'nginx','-s','reload')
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

def read_routes(db, local=False):
    # Validate all saved pairs in one query. Older panels have no replica view.
    source = ('SELECT port,app_id,fallback FROM gateway_routes' if local else
              'SELECT slug,primary_id,backup_id,health,revision FROM gateway_public ORDER BY slug')
    if not db.execute("SELECT 1 FROM sqlite_master WHERE type='view' AND name='gateway_replicas'").fetchone():
        return db.execute(source).fetchall()
    columns = 'key,main,spare' + ('' if local else ',health,revision')
    tail = '' if local else ',health,revision'
    return db.execute(f'''
        WITH saved({columns}) AS ({source})
        SELECT key,main,CASE
            WHEN spare IS NULL THEN NULL
            WHEN (main,spare) IN (('@sample1','@sample2'),('@sample2','@sample1')) THEN spare
            WHEN EXISTS(SELECT 1 FROM gateway_replicas WHERE primary_id=main AND backup_id=spare) THEN spare
        END{tail}
        FROM saved ORDER BY key
    ''').fetchall()


def edge_connected():
    # Inspect the restricted SSH session locally. Do not poll project URLs.
    try:
        return bool(run("pgrep","-u","mdrelay","-x","sshd|sshd-session",timeout=2).strip())
    except (OSError, subprocess.SubprocessError):
        return False

# Only probe staged targets, once per attempt, route and destination.
_attempt_checks = {}

def verify_staged(db, apps, routes, secrets):
    cols = {r[1] for r in db.execute('PRAGMA table_info(applications)')}
    prepared = {}
    if not {'pending_health_path','pending_health_expected'} <= cols:
        return prepared
    seen = set()
    for ident,attempt,path,expected in db.execute("SELECT id,pending_deploy_id,pending_health_path,pending_health_expected FROM applications WHERE pending_deploy_id IS NOT NULL"):
        metadata = remote.active_meta if ident in remote.active_meta else _LOCAL_TARGET_META
        meta = metadata.get(ident)
        if not meta or meta.get('deploy_id') != attempt or ident not in apps:
            continue
        codes = {}
        for slug,primary,secondary,_,revision in routes:
            if ident not in (primary,secondary): continue
            key = (ident,attempt,slug,revision,apps[ident],path)
            seen.add(key)
            if key not in _attempt_checks:
                host = slug if '.' in slug else slug+'.'+SUFFIX
                if path and re.fullmatch(r'/[a-zA-Z0-9/_.?=&-]*',path) and re.fullmatch(r'[a-zA-Z0-9.-]+',host):
                    _attempt_checks[key] = probe(apps[ident],path,secrets.get(ident),host)
                else:
                    _attempt_checks[key] = ''
            code = _attempt_checks[key]
            codes[slug] = int(code) if code.isdecimal() else 0
        meta['http'] = codes
        def accepted(code):
            if not 100 <= code < 500: return False
            if expected == '2xx': return 200 <= code < 300
            if re.fullmatch(r'[1-4][0-9]{2}-[1-4][0-9]{2}', expected or ''):
                lo,hi = map(int,expected.split('-'))
                return lo <= code <= hi
            return str(code) in (expected or '').split(',')
        # Preflight is private. Public traffic stays on V1 until active_* is committed.
        if 'fallback' in meta:
            apps[ident],metadata[ident] = meta['fallback']
        else:
            apps.pop(ident,None)
            metadata.pop(ident,None)
        if codes and all(map(accepted,codes.values())):
            prepared[ident] = meta
            tunnel = remote.pending_links.get(ident)
            if tunnel and tunnel.signature == meta.get('signature'):
                tunnel.http_ready = True
        else:
            remote.errors[ident] = 'Yeni versiya HTTP yoxlamasından keçmədi.'
    for key in set(_attempt_checks)-seen:
        _attempt_checks.pop(key)
    return prepared

def record_prepared(route, role, ident, candidate, slug):
    route.setdefault('prepared', {})[role] = dict(
        app_id=ident, deploy_id=candidate['deploy_id'],
        container_name=candidate['container_name'], host_port=candidate['host_port'],
        container_port=candidate['container_port'], http=candidate['http'].get(slug))


def check_new_forward(ident, address, secret, host, health):
    # MD_BOUND checks Docker port mapping only. sshd may still deny forwarding.
    # Verify an actual response once per new socket, never on every sync.
    tunnel = remote.links.get(ident)
    if not tunnel or tunnel.address != address or not hasattr(tunnel, 'proc'):
        return True
    if getattr(tunnel, 'http_ready', False):
        return True
    status = probe(address,health,secret,host)
    if status.isdecimal():
        tunnel.http_ready = True
        return True
    remote.errors[ident] = 'Docker portu təyin edilib, amma SSH tunelindən HTTP cavabı alınmadı. Port yönləndirmə icazəsini və tətbiqi yoxlayın.'
    return False

def sync():
    split = (ROOT/'split-edge').is_file()
    state_data=load_state()
    with closing(sqlite3.connect(DB,uri=True,timeout=3)) as db:
        db.execute("BEGIN")
        retiring = [row[0] for row in db.execute("SELECT deploy_id FROM gateway_cleanup")] if db.execute(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name='gateway_cleanup'").fetchone() else []
        on=db.execute("SELECT installed FROM plugins WHERE id='mastergateway'").fetchone()==(1,)
        routes = read_routes(db) if on else []
        if split:
            # Never request ACME, direct listeners or legacy routes on this host.
            expected = cloudflare_zone()
            routes = [row for row in routes if expected and row[0].partition('.')[2] == expected]
        wanted={i for row in routes for i in row[1:3] if i}
        local_ports = None
        if os.environ.get('MD_LOOPBACK_BRIDGE') == '1':
            import host_bridge
            local_routes = read_routes(db, local=True) if on else []
            wanted.update(i for row in local_routes for i in row[1:] if i)
        apps=targets(db,wanted)
        if os.environ.get('MD_LOOPBACK_BRIDGE') == '1':
            local_ports = host_bridge.reconcile(local_routes, apps, remote.SOCKETS)
        check_requests=read_check_requests(db) if on else {}
        secrets={}
        if wanted:
            for ident,env in db.execute('SELECT id,env_vars FROM applications WHERE id IN (SELECT primary_id FROM gateway_public UNION SELECT backup_id FROM gateway_public)'):
                if ident not in apps:continue
                try:secrets[ident]=remote.secret_for(env)
                except ValueError:apps.pop(ident,None)
        candidates = verify_staged(db, apps, routes, secrets)
        for slug, primary, secondary, health, _ in routes:
            if not re.fullmatch(r'[a-zA-Z0-9.-]+',slug) or not re.fullmatch(r'/[a-zA-Z0-9/_.-]{0,95}',health):
                continue
            host = slug if '.' in slug else slug+'.'+SUFFIX
            for ident in (primary,secondary):
                if ident in apps and not check_new_forward(ident,apps[ident],secrets.get(ident),host,health):
                    apps.pop(ident)
    edges=edge_settings()
    prepared = cloudflare_zone() if on else ''
    confirmation = ROOT / 'cloudflare.confirmed'
    zone = prepared if (prepared and confirmation.is_file() and
                        confirmation.read_text(encoding='utf-8').strip()==prepared) else ''
    funnel_enabled = on and not split and (ROOT/'funnel.enabled').is_file()
    if funnel_enabled and os.environ.get('MD_GATEWAY_AUTOREPAIR') == '1':
        import host_bridge
        host_bridge.recover(run)
    now_mono = time.monotonic()
    if (
        _FUNNEL_CACHE['enabled'] == funnel_enabled
        and _FUNNEL_CACHE['fn_id'] == id(funnel.available)
        and _FUNNEL_CACHE['run_id'] == id(run)
        and (now_mono - _FUNNEL_CACHE['checked_at']) < (30.0 if _FUNNEL_CACHE['ports'] else 5.0)
    ):
        ports = dict(_FUNNEL_CACHE['ports'])
    else:
        fresh_ports = funnel.available(run, funnel_enabled)
        _FUNNEL_CACHE.update(
            enabled=funnel_enabled,
            checked_at=now_mono,
            ports=dict(fresh_ports),
            fn_id=id(funnel.available),
            run_id=id(run),
        )
        ports = dict(fresh_ports)
    shared=ports.pop(8443,None)
    # An explicitly published full-site slot can serve an existing landing link.
    full_sites = {(a,b):ports[p] for slug,a,b,h,rev in routes for p in (443,10000)
                  if slug == f'md-funnel-{p}' and p in ports and validate(slug,h,rev)}
    locations=[]
    route_endpoints={}
    for slug,primary,secondary,health,revision in routes:
        if not validate(slug,health,revision,zone):continue
        host=slug if '.' in slug else slug+'.'+SUFFIX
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
    if prepared:
        configs.append(CF_DEFAULT)
    for fp in sorted(ports):
        configs.append(f"""log_format md_funnel_{fp} 'MDPUB2 md-funnel-{fp} $time_iso8601 $status $body_bytes_sent $request_time "$upstream_addr" "$upstream_status"';""")
    with concurrent.futures.ThreadPoolExecutor(max_workers=6) as pool:
        checks=[]
        auth_upstream=None
        for slug,primary,secondary,health,revision in routes:
            if not validate(slug,health,revision,zone):continue
            host=slug if '.' in slug else slug+'.'+SUFFIX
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
            if '.' in slug:
                r['hostname'] = host
            elif edge:r['hostname']=edge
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
                # Recovery from a dead V1. Only attest the private HTTP probe. Public
                # nginx continues returning 503 until the panel commits the new snapshot.
                if split and '.' in slug and not secondary and primary in candidates:
                    record_prepared(r, 'active', primary, candidates[primary], slug)
                    r['recovery_prepared'] = True
                if primary in remote.errors:
                    r.update(message=remote.errors[primary],pending=True)
                state='ready' if edge or '.' in slug else (certificate(host) if (CERT/'live'/host/'fullchain.pem').is_file() else 'none')
                if state=='ready':
                    if '.' in slug:
                        configs.append(zone_site(render_unavailable(host,revision), host))
                    elif path:
                        configs.append(funnel.path_site(render_unavailable(host,revision),shared,slug,revision,locations))
                    elif port:
                        configs.append(funnel.render(render_unavailable(host,revision),port,edge))
                    else:
                        configs.append(render_unavailable(host,revision,edge))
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

            state='ready' if edge or '.' in slug else certificate(host)
            if state=='ready':
                if auth_upstream is None:
                    auth_upstream=resolve_auth_upstream()
                a=authorized_target(a,secrets.get(primary),revision,'p',configs)
                b=authorized_target(b,secrets.get(secondary),revision,'b',configs)
                if '.' in slug:
                    site = zone_site(render(host,revision,a,b,auth_upstream=auth_upstream), host)
                    if split:
                        # A paused or reassigned slug must not serve an old cached asset.
                        site = site.replace('    recursive_error_pages on;', '    recursive_error_pages on;\n'
                            '    proxy_hide_header Cache-Control;\n    proxy_hide_header CDN-Cache-Control;\n'
                            '    proxy_hide_header Cloudflare-CDN-Cache-Control;\n'
                            '    add_header Cache-Control "private, no-store" always;')
                    configs.append(site)
                elif path:
                    configs.append(funnel.path_site(render(host,revision,a,b,auth_upstream=auth_upstream),shared,slug,revision,locations))
                    if (primary,secondary) in full_sites:
                        locations.append(funnel.landing_redirect(shared, slug, full_sites[primary,secondary]))
                elif port:
                    configs.append(funnel.render(render(host,revision,a,b,auth_upstream=auth_upstream),port,edge))
                else:
                    configs.append(render(host,revision,a,b,edge,auth_upstream=auth_upstream))
                r.update(active=True)
                for role,ident in (('active',primary),('backup',secondary)):
                    if ident in candidates:
                        record_prepared(r, role, ident, candidates[ident], slug)
                p_meta = remote.active_meta.get(primary) or _LOCAL_TARGET_META.get(primary)
                if p_meta and primary in apps:
                    r['active_app_id'] = primary
                    r['active_deploy_id'] = p_meta.get('deploy_id')
                    r['active_http'] = p_meta.get('http',{}).get(slug)
                    r['active_container_name'] = p_meta.get('container_name')
                    r['active_host_port'] = p_meta.get('host_port')
                    r['active_container_port'] = p_meta.get('container_port')
                if secondary:
                    b_meta = remote.active_meta.get(secondary) or _LOCAL_TARGET_META.get(secondary)
                    if b_meta and secondary in apps:
                        r['backup_app_id'] = secondary
                        r['backup_deploy_id'] = b_meta.get('deploy_id')
                        r['backup_http'] = b_meta.get('http',{}).get(slug)
                        r['backup_container_name'] = b_meta.get('container_name')
                        r['backup_host_port'] = b_meta.get('host_port')
                        r['backup_container_port'] = b_meta.get('container_port')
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
        try:
            apply('\n'.join(configs))
        except Exception:
            remote.rollback_handover()
            raise
        else:
            remote.commit_handover()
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
    if split and not edge_connected():
        zone = ''
        for item in report.values():
            item.pop('recovery_prepared', None)
            item.pop('prepared', None)
            item.update(active=False,pending=True,message='Gateway bağlantısı bərpa olunur…')
    peer=discover_container_ip(NGINX_CONTAINER)
    atomic(ROOT/'report/nginx-peer', f'{int(time.time())} {peer}')
    atomic(ROOT/'report/status.json',json.dumps(dict(time=int(time.time()),gateway_bundle=LOADED_BUNDLE,cleanup=retiring,routes=report,local_ports=local_ports,cloudflare_zone=zone,cloudflare_prepared=prepared,suffix=SUFFIX,funnel={'available':sorted(ports),'shared':shared},probes_enabled=periodic_enabled),ensure_ascii=False))

if __name__=='__main__':
    for path in remote.SOCKETS.glob('*.sock'):
        if re.fullmatch('[a-f0-9]{28}',path.stem) and path.is_socket():path.unlink()
    while True:
        try:sync()
        except Exception as exc:print('sync failed:',type(exc).__name__,flush=True)
        time.sleep(5)
