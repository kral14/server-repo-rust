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
failures = {}
errors = {}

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
    def __init__(self, ident, name, port, ip, user, host, key, signature):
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
        # Recheck container name and port over the same SSH connection.
        check = (f"while sudo -n docker port {name} {port}/tcp 2>/dev/null | "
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

def reconcile(db, wanted):
    errors.clear()
    resolved = {}
    active = set()
    allowed = 'SELECT primary_id FROM gateway_public UNION SELECT backup_id FROM gateway_public'
    if os.environ.get('MD_LOOPBACK_BRIDGE')=='1':
        allowed += ' UNION SELECT app_id FROM gateway_routes UNION SELECT fallback FROM gateway_routes'
    rows = db.execute(f"""SELECT a.id,a.name,a.port,s.ip,s.ssh_user,s.host_key_public,
                        COALESCE(k.private_key,s.ssh_key),a.env_vars
                        FROM applications a JOIN servers s ON s.id=a.server_id
                        LEFT JOIN ssh_keys k ON k.id=s.ssh_key_id
                        WHERE s.ip NOT IN ('local','127.0.0.1','localhost')
                        AND s.host_key_status='trusted' AND s.host_key_public IS NOT NULL
                        AND (s.ssh_key_id IS NULL OR k.id IS NOT NULL)
                        AND a.id IN ({allowed})""") if wanted else []
    for ident,name,port,ip,user,host,key,env in rows:
        if ident not in wanted or not target_ok(name,port): continue
        try:
            validate_host(ip,user,host,key)
            secret=secret_for(env)
            signature=hashlib.sha256(repr((name,port,ip,user,host,key,secret)).encode()).hexdigest()
            if ident in links and links[ident].signature != signature:
                links.pop(ident).close()
            active.add(ident)
            if time.monotonic()<failures.get(ident,0):
                errors[ident]='SSH bağlantısı yenidən yoxlanılacaq'
                continue
            if ident not in links:
                links[ident]=Tunnel(ident,name,port,ip,user,host,key,signature)
            tunnel=links[ident]
            if tunnel.poll():
                resolved[ident]=tunnel.address
            else:
                errors[ident]='SSH tuneli qurulur…'
        except (ValueError,AttributeError):
            errors[ident]='Server açarını, ünvanı və Gateway parametrini yoxlayın'
        except (OSError,subprocess.SubprocessError):
            if ident in links: links.pop(ident).close()
            failures[ident]=time.monotonic()+15
            errors[ident]='SSH və ya Docker portu əlçatan deyil. Yenidən yoxlanılacaq.'
    for ident in set(links)-active: links.pop(ident).close()
    for ident in list(failures):
        if ident not in active or failures[ident]<=time.monotonic(): failures.pop(ident)
    return resolved

class LocalSocketHTTP(http.client.HTTPConnection):
    def __init__(self,address):
        super().__init__('localhost',timeout=2)
        self.path=str(SOCKETS/Path(address).name)
    def connect(self):
        self.sock=socket.socket(socket.AF_UNIX,socket.SOCK_STREAM)
        self.sock.settimeout(self.timeout)
        self.sock.connect(self.path)
