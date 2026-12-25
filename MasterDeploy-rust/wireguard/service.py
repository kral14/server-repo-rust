"""MasterDeploy panel-only VPN. No routing to other networks."""
import base64, ipaddress, json, os, re, socketserver, subprocess, time
from pathlib import Path

os.umask(0o077)
root = Path('/state')
state = root/'state.json'
secret = root/'key'
sock = Path('/run/mdwg/control.sock')
prefix = '10.77.152.'
endpoint = str(ipaddress.IPv4Address(os.environ['WG_ENDPOINT']))
proxy = None
events = []

def log(msg):
    events.append(time.strftime('%H:%M:%S UTC ') + msg)
    del events[:-15]

def run(*args, data=None):
    return subprocess.run(args, input=data, capture_output=True, check=True, timeout=3).stdout

def save(obj):
    tmp = state.with_suffix('.tmp')
    tmp.write_text(json.dumps(obj))
    tmp.replace(state)

def stop():
    global proxy
    if proxy is not None:
        proxy.terminate()
        proxy.wait(timeout=3)
        proxy = None
    if Path('/sys/class/net/mdwg').exists():
        run('ip','link','del','mdwg')

def attach(peer):
    run('wg','set','mdwg','peer',peer['key'],'allowed-ips',peer['ip']+'/32')

def start(obj):
    global proxy
    stop()
    if not secret.exists():
        if obj['peers']:
            raise RuntimeError()
        secret.write_bytes(run('wg','genkey'))
    log('Server açarı hazırdır')
    try:
        run('ip','link','add','mdwg','type','wireguard')
        run('ip','address','add',prefix+'1/24','dev','mdwg')
        run('wg','set','mdwg','listen-port','51820','private-key',str(secret))
        for p in obj['peers']:
            attach(p)
        run('ip','link','set','mdwg','mtu','1380','up')
        log('mdwg aktivdir · UDP 51820')
        proxy = subprocess.Popen(['socat','TCP4-LISTEN:3000,bind='+prefix+'1,range='+prefix+'0/24,reuseaddr,fork','TCP4:masterdeploy:3000'])
        time.sleep(.15)
        if proxy.poll() is not None:
            raise RuntimeError()
        log('Panel yönləndirməsi aktivdir')
    except Exception:
        stop()
        raise

def handle(req):
    obj = json.loads(state.read_text()) if state.exists() else {'enabled':False,'peers':[]}
    peers = obj['peers']
    op = req['op']
    if op == 'install':
        if not obj['enabled'] or not proxy or proxy.poll() is not None:
            start(obj)
            obj['enabled'] = True
            save(obj)
        return {'ok':True}
    if op == 'stop':
        stop()
        obj['enabled'] = False
        save(obj)
        log('VPN dayandırıldı')
        return {'ok':True}
    if op == 'status':
        up = bool(obj['enabled'] and proxy and proxy.poll() is None)
        times = dict(line.split() for line in run('wg','show','mdwg','latest-handshakes').decode().splitlines()) if up else {}
        return {'enabled':up,'events':events,'endpoint':endpoint,'peers':[
            {'name':p['name'],'id':p['id'],'ip':p['ip'],'last':int(times.get(p['key'],0))} for p in peers]}
    if not obj['enabled']:
        raise ValueError()
    if op == 'add':
        name = req['name'].strip()
        if not re.fullmatch(r'[\w .-]{1,40}',name) or any(p['name'].casefold()==name.casefold() for p in peers):
            raise ValueError()
        ident = next(i for i in range(2,255) if all(p['id']!=i for p in peers))
        key = run('wg','genkey')
        pub = run('wg','pubkey',data=key).decode().strip()
        peer = {'name':name,'id':ident,'ip':prefix+str(ident),'key':pub}
        server = run('wg','show','mdwg','public-key').decode().strip()
        conf = f"""[Interface]
PrivateKey = {key.decode().strip()}
Address = {peer['ip']}/32
MTU = 1380

[Peer]
PublicKey = {server}
Endpoint = {endpoint}:51820
AllowedIPs = {prefix}1/32
PersistentKeepalive = 25
"""
        qr = base64.b64encode(run('qrencode','-o','-','-s','5',data=conf.encode())).decode()
        attach(peer)
        peers.append(peer)
        try:
            save(obj)
        except Exception:
            run('wg','set','mdwg','peer',pub,'remove')
            raise
        log('Cihaz əlavə edildi · '+peer['ip'])
        return {'conf':conf,'png':qr,'id':ident}
    if op == 'revoke':
        peer = next(p for p in peers if p['id']==req['id'])
        peers.remove(peer)
        save(obj)
        try:
            run('wg','set','mdwg','peer',peer['key'],'remove')
        except Exception:
            stop()
            raise
        log('Cihaz silindi · '+peer['ip'])
        return {'ok':True}
    raise ValueError()

class Handler(socketserver.StreamRequestHandler):
    def handle(self):
        self.connection.settimeout(5)
        try:
            result = handle(json.loads(self.rfile.readline(1024)))
        except Exception as error:
            log('Xəta · '+type(error).__name__)
            result = {'error':True}
        self.wfile.write(json.dumps(result).encode())

if __name__=='__main__':
    if state.exists():
        obj = json.loads(state.read_text())
        if obj['enabled']:
            start(obj)
    sock.unlink(missing_ok=True)
    with socketserver.UnixStreamServer(str(sock),Handler) as service:
        service.serve_forever()
