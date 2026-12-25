import http.server,threading,sqlite3,subprocess,time,json,urllib.request,urllib.error,uuid,tempfile
from contextlib import closing
from pathlib import Path
import os
root=Path(os.environ.get('GATEWAY_PROJECT',Path(__file__).resolve().parents[1]))
binary=root/'target/debug'/('masterdeploy-rust.exe' if os.name=='nt' else 'masterdeploy-rust')
base='http://127.0.0.1:14683'
client=urllib.request.build_opener(urllib.request.ProxyHandler({}))
cookie=''
def request(path,payload=None,method=None):
    data=json.dumps(payload).encode() if payload else None
    req=urllib.request.Request(base+path,data,{'Content-Type':'application/json' if payload else 'text/plain','X-MD-CSRF':'1','Cookie':cookie},method=method)
    return client.open(req,timeout=8)
def start():
    proc=subprocess.Popen([binary],env=env,stdout=subprocess.DEVNULL)
    for _ in range(50):
        if proc.poll() is not None: raise RuntimeError('Startup failed')
        try:
            request('/api/auth/status').close()
            return proc
        except OSError:time.sleep(.1)
    proc.terminate()
    raise RuntimeError('Timeout')
class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        self.end_headers()
        self.wfile.write(self.server.label)
with tempfile.TemporaryDirectory() as tmp:
    db=str(Path(tmp)/'gateway.db')
    token=uuid.uuid4().hex
    env=dict(os.environ,PORT='14683',DATABASE_URL=db,MASTERDEPLOY_BOOTSTRAP_TOKEN=token,MASTERDEPLOY_DEV_REVISION=str(Path(tmp)/'rev'))
    proc=start()
    servers=[]
    try:
        try: request('/api/gateway')
        except urllib.error.HTTPError as e:assert e.code==401
        else:raise AssertionError('Auth missing')
        password='Test!1'+uuid.uuid4().hex
        cookie=request('/api/auth/setup',dict(username='admin',password=password,bootstrap_token=token)).headers['Set-Cookie'].split(';')[0]
        def blocked():
            try:request('/api/gateway')
            except urllib.error.HTTPError as e:assert e.code==403
            else:raise AssertionError('disabled gateway accessible')
        blocked()
        if os.environ.get('PUPPETEER_PATH'):
            subprocess.run(['node','tests/gateway_browser.cjs'],env=dict(env,INSTALL_ONLY="1",TEST_URL=base,TEST_PASSWORD=password),check=True,timeout=55)
        else:request('/api/plugins/mastergateway/install',method='POST')
        with closing(sqlite3.connect(db)) as conn:
            conn.execute("insert into servers(id,name,ip,ssh_user,ssh_key) values('local','local','127.0.0.1','demo','')")
            for name in ['primary','backup']:
                srv=http.server.ThreadingHTTPServer(('127.0.0.1',0),Handler)
                srv.label=name.encode()
                servers.append(srv)
                threading.Thread(target=srv.serve_forever,daemon=True).start()
                conn.execute("insert into applications(id,name,repo_url,branch,port,server_id,status) values(?,?,'','main',?,'local','running')",(name,name,srv.server_port))
            conn.commit()
        if os.environ.get('PUPPETEER_PATH'):
            subprocess.run(['node','tests/gateway_browser.cjs'],env=dict(env,TEST_URL=base,TEST_PASSWORD=password),check=True,timeout=55)
        assert request('/api/gateway',dict(app_id='primary',fallback='backup',port=18881)).status==201
        def read():return client.open('http://127.0.0.2:18881/check',timeout=6).read()
        assert read()==b'primary'
        servers[0].shutdown()
        servers[0].server_close()
        assert read()==b'backup'
        proc.terminate()
        proc.wait()
        proc=start()
        assert read()==b'backup'
        request('/api/plugins/mastergateway/uninstall',method='POST')
        blocked()
        try:read()
        except urllib.error.URLError:pass
        else:raise AssertionError('port remained open')
        proc.terminate()
        proc.wait()
        proc=start()
        blocked()
        request('/api/plugins/mastergateway/install',method='POST')
        assert read()==b'backup'
        assert request('/api/gateway/18881',method='DELETE').status==204
        assert json.load(request('/api/gateway'))==[]
        assert all(p['id']!='cloudflare' for p in json.load(request('/api/plugins')))
        print('PASS auth, primary, fallback, restart, remove, plugin filtering')
    finally:
        proc.terminate()
        proc.wait()
        for srv in servers:
            srv.shutdown()
            srv.server_close()
