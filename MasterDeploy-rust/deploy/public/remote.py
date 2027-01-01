"""On-demand pinned SSH forwards. Only loopback Docker bindings are forwarded."""
import hashlib
import http.client
import ipaddress
import os
from pathlib import Path
import re
import socket
import subprocess
import tempfile
import time

SOCKETS = Path('/data/mdhttps/tunnels')
NGINX_SOCKETS = '/etc/letsencrypt/tunnels'
_CACHED_NGINX_GID = None

def resolve_nginx_gid():
    global _CACHED_NGINX_GID
    raw_env = os.environ.get('MD_NGINX_GID', '').strip()
    if raw_env.isdigit() and int(raw_env) > 0:
        return int(raw_env)
    if _CACHED_NGINX_GID is not None:
        return _CACHED_NGINX_GID
    try:
        out = subprocess.run(
            ['docker', 'exec', 'mdhttps', 'id', '-g', 'nginx'],
            capture_output=True, text=True, timeout=4, check=True,
        ).stdout.strip()
        if out.isdigit() and int(out) > 0:
            _CACHED_NGINX_GID = int(out)
            return _CACHED_NGINX_GID
    except (subprocess.SubprocessError, OSError):
        pass
    return 101
links = {}
pending_links = {}
retiring_links = []
failures = {}
errors = {}
active_meta = {}

def target_ok(name, port, local=False):
    return (isinstance(port, int) and 1024 <= port <= 65535
            and port not in (2375, 2376, 51820) and not (local and port == 3000)
            and re.fullmatch(r'[a-zA-Z0-9][a-zA-Z0-9_.-]{0,100}', name)
            and name not in ('masterdeploy','mdwg','mdhttps','portainer')
            and not name.startswith('md-demo-'))

def validate_host(ip, user, host, key):
    addr = ipaddress.ip_address(ip)
    if (addr.is_loopback or addr.is_unspecified or addr.is_multicast or addr.is_link_local
            or addr.is_reserved or getattr(addr, 'ipv4_mapped', None)
            or '%' in ip or not re.fullmatch(r'[a-z_][a-z0-9_-]{0,31}', user)):
        raise ValueError('host')
    if not re.fullmatch(r'(?:ssh-ed25519|ssh-rsa|ecdsa-sha2-nistp(?:256|384|521)) [A-Za-z0-9+/=]+',host.strip()):
        raise ValueError('host key')
    if not key.strip().startswith('-----BEGIN ') or 'PRIVATE KEY-----' not in key:
        raise ValueError('identity')

def secret_for(env):
    values = [line.partition('=')[2].strip() for line in (env or '').splitlines()
              if line.startswith('GATEWAY_SECRET=')]
    if not values:
        return ''
    if len(values)!=1 or not re.fullmatch(r'[A-Za-z0-9_+=.@:/-]{8,512}', values[0]):
        raise ValueError('invalid gateway header')
    return values[0]

class Tunnel:
    def __init__(self, ident, name, port, ip, user, host, key, signature, container_port=None):
        self.signature = signature
        self.token = hashlib.sha256((ident+signature).encode()).hexdigest()[:28]
        self.path = SOCKETS / (self.token+'.sock')
        self.address = 'unix:'+NGINX_SOCKETS+'/'+self.path.name
        self.started = time.monotonic()
        self.ready = False
        self.tmp = tempfile.TemporaryDirectory(prefix='md-ssh-')
        identity = Path(self.tmp.name)/'id'
        pins = Path(self.tmp.name)/'hosts'
        identity.touch(mode=0o600)
        identity.write_text(key.strip()+'\n')
        pins.write_text(ip+' '+host.strip()+'\n')
        cport = container_port if isinstance(container_port, int) and 1 <= container_port <= 65535 else port
        # Check the container's INTERNAL port maps to HOST `port`; SSH tunnel still forwards 127.0.0.1:<host_port>.
        check = (f"while sudo -n docker port {name} {cport}/tcp 2>/dev/null | "
                 f"grep -Exq '(0[.]0[.]0[.]0|127[.]0[.]0[.]1):{port}'; "
                 "do echo MD_BOUND; sleep 15; done; exit 1")
        cmd = ['ssh','-F','/dev/null','-T','-n','-i',str(identity),
               '-oBatchMode=yes','-oIdentitiesOnly=yes','-oStrictHostKeyChecking=yes',
               '-oGlobalKnownHostsFile=/dev/null','-oUserKnownHostsFile='+str(pins),
               '-oConnectTimeout=7','-oServerAliveInterval=10','-oServerAliveCountMax=2',
               '-oExitOnForwardFailure=yes','-oStreamLocalBindUnlink=yes',
               '-oStreamLocalBindMask=0117','-L',f'{self.path}:127.0.0.1:{port}',
               '-l',user,ip,check]
        self.proc=subprocess.Popen(cmd,stdout=subprocess.PIPE,stderr=subprocess.DEVNULL)
        os.set_blocking(self.proc.stdout.fileno(),False)

    def poll(self):
        if self.proc.poll() is not None:
            raise OSError('SSH ended')
        if b'MD_BOUND\n' in (self.proc.stdout.read(4096) or b''):
            self.last = time.monotonic()
            if not self.ready:
                os.chown(self.path,0,resolve_nginx_gid())
                self.path.chmod(0o660)
                self.tmp.cleanup()
                self.ready = True
        if time.monotonic()-getattr(self,'last',self.started) > (45 if self.ready else 18):
            raise OSError('SSH timeout')
        return self.ready

    def close(self):
        self.proc.terminate()
        try: self.proc.wait(timeout=1)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.wait()
        self.proc.stdout.close()
        self.path.unlink(missing_ok=True)
        self.tmp.cleanup()

def commit_handover():
    """Close superseded tunnels only AFTER Nginx config test & reload succeed."""
    while retiring_links:
        _, old_tunnel, _ = retiring_links.pop(0)
        try:
            old_tunnel.close()
        except Exception:
            pass

def rollback_handover():
    """Restore previous healthy tunnel if Nginx apply/reload failed."""
    while retiring_links:
        ident, old_tunnel, prev_meta = retiring_links.pop()
        if prev_meta is None:
            if ident in pending_links:
                pending_links.pop(ident).close()
            pending_links[ident] = old_tunnel
            continue
        if ident in links and links[ident] is not old_tunnel:
            pending_links[ident] = links[ident]
        links[ident] = old_tunnel
        if prev_meta is not None:
            active_meta[ident] = prev_meta

def _close_all_for(ident):
    if ident in links:
        try:
            links.pop(ident).close()
        except Exception:
            pass
    if ident in pending_links:
        try:
            pending_links.pop(ident).close()
        except Exception:
            pass
    active_meta.pop(ident, None)

def reconcile(db, wanted):
    # No explicit apply result means the previous reload was not confirmed.
    rollback_handover()
    errors.clear()
    active_meta.clear()
    resolved = {}
    active = set()
    now_mono = time.monotonic()
    allowed = 'SELECT primary_id FROM gateway_public UNION SELECT backup_id FROM gateway_public'
    if os.environ.get('MD_LOOPBACK_BRIDGE')=='1':
        allowed += ' UNION SELECT app_id FROM gateway_routes UNION SELECT fallback FROM gateway_routes'
    cols = {r[1] for r in db.execute('PRAGMA table_info(applications)').fetchall()} if wanted else set()
    name_expr = 'COALESCE(NULLIF(a.active_container_name, \'\'), a.name)' if 'active_container_name' in cols else 'a.name'
    port_expr = 'COALESCE(a.active_host_port, a.port)' if 'active_host_port' in cols else 'a.port'
    if 'active_container_port' in cols and 'container_port' in cols:
        cport_expr = 'COALESCE(a.active_container_port, a.container_port, a.port)'
    elif 'container_port' in cols:
        cport_expr = 'COALESCE(a.container_port, a.port)'
    else:
        cport_expr = 'a.port'
    status_clause = "AND COALESCE(a.status, '') NOT IN ('stopped', 'deleting', 'delete_failed')" if 'status' in cols else ''
    has_pending_cols = {'pending_container_name', 'pending_host_port'}.issubset(cols)
    if has_pending_cols:
        pcport_expr = 'COALESCE(a.pending_container_port, a.container_port, a.port)' if 'pending_container_port' in cols and 'container_port' in cols else 'a.port'
        pending_select = f", a.pending_container_name, a.pending_host_port, {pcport_expr}"
    else:
        pending_select = ', NULL, NULL, NULL'
    pending_select += ", a.pending_deploy_id" if "pending_deploy_id" in cols else ", NULL"
    rows = db.execute(f"""SELECT a.id,{name_expr},{port_expr},{cport_expr},s.ip,s.ssh_user,s.host_key_public,
                        COALESCE(k.private_key,s.ssh_key),a.env_vars{pending_select}
                        FROM applications a JOIN servers s ON s.id=a.server_id
                        LEFT JOIN ssh_keys k ON k.id=s.ssh_key_id
                        WHERE s.ip NOT IN ('local','127.0.0.1','localhost')
                        AND s.host_key_status='trusted' AND s.host_key_public IS NOT NULL
                        AND (s.ssh_key_id IS NULL OR k.id IS NOT NULL)
                        {status_clause}
                        AND a.id IN ({allowed})""") if wanted else []
    for ident,name,port,cport,ip,user,host,key,env,p_name,p_port,p_cport,deploy in rows:
        if ident not in wanted or not target_ok(name,port): continue
        eff_cport = cport if isinstance(cport, int) and 1 <= cport <= 65535 else port
        try:
            validate_host(ip,user,host,key)
            secret=secret_for(env)
        except (ValueError,AttributeError):
            _close_all_for(ident)
            errors[ident]='Server açarını, ünvanı və Gateway parametrini yoxlayın'
            continue
        active.add(ident)

        origin = hashlib.sha256(repr((ip,user,host,key,secret)).encode()).hexdigest()
        if any(getattr(slot.get(ident),'source_id',origin) != origin for slot in (links,pending_links)):
            _close_all_for(ident)

        def details(n, hp, cp, attempt=None):
            cp = cp if isinstance(cp,int) and 1 <= cp <= 65535 else hp
            sig = hashlib.sha256(repr((n,hp,cp,ip,user,host,key,secret)).encode()).hexdigest()
            return dict(container_name=n,host_port=hp,container_port=cp,signature=sig,deploy_id=attempt)

        def connect(slot, target):
            sig = target['signature']
            if failures.get((ident,sig),0) > now_mono:
                return False
            try:
                if ident not in slot:
                    slot[ident] = Tunnel(ident,target['container_name'],target['host_port'],
                        ip,user,host,key,sig,container_port=target['container_port'])
                    slot[ident].source_id = origin
                    slot[ident].metadata = target
                return slot[ident].poll()
            except (OSError,subprocess.SubprocessError):
                if ident in slot:
                    slot.pop(ident).close()
                failures[ident,sig] = now_mono + 15
                return False

        confirmed = details(name,port,eff_cport)
        staged = details(p_name,p_port,p_cport,deploy) if (
            p_name and deploy and target_ok(p_name,p_port) and (name,port) != (p_name,p_port)
        ) else None
        cur = links.get(ident)
        cand = pending_links.get(ident)
        # Reuse the prepared socket on commit, but re-check its liveness before
        # moving the confirmed connection into the retirement list.
        if not cur and cand and cand.signature == confirmed['signature']:
            links[ident] = cur = pending_links.pop(ident)
            cur.metadata = confirmed
        changed = cur is not None and cur.signature != confirmed['signature']
        base = cur.metadata if changed else confirmed
        if connect(links,base):
            resolved[ident] = links[ident].address
            active_meta[ident] = base
        else:
            errors[ident] = 'SSH tuneli qurulur…'
        target = confirmed if changed else staged
        cand = pending_links.get(ident)
        if cand and (not target or cand.signature != target['signature']):
            # A rollback also needs an nginx reload before retiring the rejected socket.
            retiring_links.append((ident,pending_links.pop(ident),None))
        if target:
            if not connect(pending_links,target):
                errors[ident] = 'Yeni SSH tuneli gözlənilir…'
                continue
            errors.pop(ident,None)
            if staged and ident in resolved:
                target['fallback'] = (resolved[ident], active_meta[ident])
            resolved[ident] = pending_links[ident].address
            active_meta[ident] = target
            # A staged route is provisional. Only the active_* change above releases V1.
            if changed:
                if ident in links:
                    retiring_links.append((ident,links.pop(ident),base))
                links[ident] = pending_links.pop(ident)
                links[ident].metadata = confirmed
    for ident in (set(links) | set(pending_links)) - active:
        _close_all_for(ident)
    for key in list(failures):
        key_ident = key[0] if isinstance(key, tuple) else key
        if key_ident not in active or failures[key] <= now_mono:
            failures.pop(key, None)
    return resolved

class LocalSocketHTTP(http.client.HTTPConnection):
    def __init__(self,address):
        super().__init__('localhost',timeout=2)
        self.path=str(SOCKETS/Path(address).name)
    def connect(self):
        self.sock=socket.socket(socket.AF_UNIX,socket.SOCK_STREAM)
        self.sock.settimeout(self.timeout)
        self.sock.connect(self.path)
