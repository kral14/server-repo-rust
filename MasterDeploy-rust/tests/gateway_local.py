import http.server,threading,sqlite3,subprocess,time,json,urllib.request,urllib.error,uuid,tempfile
from contextlib import closing
from pathlib import Path
import os,sys
replicas_only = '--replicas-only' in sys.argv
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
        if os.environ.get('PUPPETEER_PATH') and not replicas_only:
            subprocess.run(['node','tests/gateway_browser.cjs'],env=dict(env,INSTALL_ONLY="1",TEST_URL=base,TEST_PASSWORD=password),check=True,timeout=55)
        else:request('/api/plugins/mastergateway/install',method='POST')
        with closing(sqlite3.connect(db)) as conn:
            conn.execute("insert into servers(id,name,ip,ssh_user,ssh_key) values('local','local','127.0.0.1','demo','')")
            conn.execute("insert into servers(id,name,ip,ssh_user,ssh_key,host_key_status,host_key_public) values('remote','Replica','127.0.0.3','demo','','trusted','fixture')")
            for name,host,server in [('primary','127.0.0.1','local'),('backup','127.0.0.3','remote')]:
                srv=http.server.ThreadingHTTPServer((host,0),Handler)
                while srv.server_port in (2375,2376,51820) or 18000 <= srv.server_port <= 18999:
                    srv.server_close()
                    srv=http.server.ThreadingHTTPServer((host,0),Handler)
                srv.label=name.encode()
                servers.append(srv)
                threading.Thread(target=srv.serve_forever,daemon=True).start()
                conn.execute("insert into applications(id,name,repo_url,branch,port,server_id,status) values(?,?,'https://example.invalid/app.git','main',?,?,'running')",(name,name,srv.server_port,server))
            conn.execute("insert into applications(id,name,repo_url,branch,port,server_id,status) values('other','other','https://example.invalid/other.git','main',9100,'remote','running')")
            conn.commit()
            def candidates():
                return set(dict(json.load(request('/api/gateway/replicas/primary')))) - {'primary'}
            assert candidates() == {'backup'}
            for field, wrong in [('repo_url',''),('branch','dev'),('work_dir','/admin'),('target','worker'),('server_id','local'),('deploy_type','image')]:
                original = conn.execute(f"select {field} from applications where id='backup'").fetchone()[0]
                conn.execute(f"update applications set {field}=? where id='backup'",(wrong,))
                conn.commit()
                assert not candidates(),field
                conn.execute(f"update applications set {field}=? where id='backup'",(original,))
            conn.execute("update applications set deploy_type='image',registry_image='org/app:v1' where id in ('primary','backup')")
            conn.commit()
            assert candidates() == {'backup'}
            conn.execute("update applications set registry_image='org/app:v2' where id='backup'")
            conn.commit()
            assert not candidates()
            conn.execute("update applications set registry_image='',repo_url='' where id in ('primary','backup')")
            conn.commit()
            assert not candidates()
            conn.execute("update applications set deploy_type='git' where id in ('primary','backup')")
            conn.commit()
            assert not candidates()
            conn.execute("update applications set repo_url='https://example.invalid/app.git' where id in ('primary','backup')")
            conn.commit()
            assert candidates() == {'backup'}
        for path,payload in [
            ('/api/gateway',dict(app_id='primary',fallback='other',port=18881)),
            ('/api/gateway/public',dict(slug='example',primary_id='primary',backup_id='other',health='/'))
        ]:
            try:request(path,payload)
            except urllib.error.HTTPError as e:assert e.code==400 and 'nüsxə' in e.read().decode()
            else:raise AssertionError('unrelated backup accepted')
        assert set(dict(json.load(request('/api/gateway/public'))['projects'])) >= {'primary','backup','other'}
        assert request('/api/gateway/public',dict(slug='example',primary_id='primary',backup_id='backup',health='/')).status==202
        assert request('/api/gateway/public/example',method='DELETE').status==204
        assert request('/api/gateway',dict(app_id='other',fallback=None,port=18882)).status==201
        assert request('/api/gateway/18882',method='DELETE').status==204
        print('PASS Git and image replica selection, unrelated API rejection and optional backup')
        if os.environ.get('PUPPETEER_PATH'):
            subprocess.run(['node','tests/gateway_browser.cjs'],env=dict(env,TEST_URL=base,TEST_PASSWORD=password),check=True,timeout=55)
        assert request('/api/gateway',dict(app_id='primary',fallback='backup',port=18881)).status==201
        def read():return client.open('http://127.0.0.2:18881/check',timeout=6).read()
        assert read()==b'primary'
        servers[0].shutdown()
        servers[0].server_close()
        assert read()==b'backup'
        with closing(sqlite3.connect(db)) as conn:
            conn.execute("update applications set branch='unrelated' where id='backup'")
            conn.commit()
            try: read()
            except OSError: pass
            else: raise AssertionError('changed source still receives fallback traffic')
            conn.execute("update applications set branch='main' where id='backup'")
            conn.commit()
        proc.terminate()
        proc.wait()
        proc=start()
        assert read()==b'backup'
        if replicas_only:
            assert request('/api/gateway/18881',method='DELETE').status==204
            assert json.load(request('/api/gateway')) == []
            print('PASS primary, fallback, changed source refused, restart and removal')
            sys.exit(0)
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
