"""Disposable offline integration test. Docker Desktop with DinD support required.
Never mounts a host directory or the host socket. Only generated test credentials.
"""
import collections, json, os, secrets, socket, sqlite3, subprocess, sys, tempfile, threading, time, uuid
from pathlib import Path

def docker(*args, data=None, timeout=90):
    return subprocess.run(['docker',*args],input=data,stdout=subprocess.PIPE,check=True,timeout=timeout).stdout.decode().strip()

def run():
    name='md-r7-'+secrets.token_hex(5)
    panel=name+'-panel'
    remote=name+'-target'
    nginx=name+'-nginx'
    image=os.environ.get('TEST_IMAGE','masterdeploy:round7-local')
    # Isolate Python's newer glibc from the panel's Debian runtime.
    with tempfile.TemporaryDirectory() as ctx:
        docker('build','--network=none','--build-arg','PANEL='+image,'-t','md-r7-runner:local','-f','-',ctx,
            data=b"""ARG PANEL=masterdeploy:round7-local
FROM python:3.12-slim AS py
FROM \x24PANEL
COPY --from=py /usr/local /opt/py
COPY --from=py /usr/lib/x86_64-linux-gnu /opt/lib
RUN /opt/lib/ld-linux-x86-64.so.2 --library-path /opt/py/lib:/opt/lib /opt/py/bin/python3 -c "import sqlite3,ssl"
""")
    docker('network','create','--internal',name)
    made=[]
    def launch(label,*args):
        made.append(docker('run','-d','--network',name,'--name',label,*args))
    def sh(container,cmd):
        return docker('exec',container,'sh','-ec',cmd)
    def ip(container):
        return docker('inspect','--format','{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}',container)
    try:
        launch(remote,'--privileged','-e','DOCKER_TLS_CERTDIR=','md-test-dind-ssh','dockerd','--host=unix:///var/run/docker.sock')
        launch(panel,'-v','/etc/letsencrypt','-e','MASTERDEPLOY_BOOTSTRAP_TOKEN='+secrets.token_hex(32),
               '-e','MD_PUBLIC_SUFFIX=projects.invalid','-e','MD_NGINX_GID=101','md-r7-runner:local')
        launch(nginx,'--volumes-from',panel,'nginx:alpine','sleep','1800')
        sh(panel,"ssh-keygen -q -t ed25519 -N '' -f /tmp/probe; mkdir -p /etc/letsencrypt/public-routes /etc/letsencrypt/tunnels /run/mdpublic; mkdir -p /data/mdpublic; ln -s /run/mdpublic /data/mdpublic/report; ln -s /etc/letsencrypt /data/mdhttps; touch /data/mdpublic/split-edge; echo projects.invalid > /data/mdpublic/cloudflare.zone; cp /data/mdpublic/cloudflare.zone /data/mdpublic/cloudflare.confirmed")
        pub=sh(panel,'cat /tmp/probe.pub')
        sh(remote,"mkdir -p /root/.ssh; chmod 700 /root/.ssh; echo '"+pub+"' > /root/.ssh/authorized_keys; chmod 600 /root/.ssh/authorized_keys; ssh-keygen -A; passwd -d root >/dev/null; /usr/sbin/sshd -o AllowTcpForwarding=local -o PermitOpen=127.0.0.1:* -o PasswordAuthentication=no -o PermitRootLogin=prohibit-password; printf '#!/bin/sh\\n[ \"$1\" != -n ] || shift\\nexec \"$@\"\\n' > /usr/bin/sudo; chmod +x /usr/bin/sudo; git config --system url.file:///repo.insteadOf https://example.invalid/test.git; mkdir /repo; cd /repo; git init -q -b main;git config user.email test@example.invalid; git config user.name test")
        host=sh(remote,"cut -d' ' -f1,2 /etc/ssh/ssh_host_ed25519_key.pub")
        # Branches are real Git commits and use only preloaded base images.
        sh(remote,"""cd /repo
printf 'FROM nginx:alpine\\nCOPY default.conf /etc/nginx/conf.d/default.conf\\n' > Dockerfile
for v in 1 2 3 4 5 6; do
  code=200; [ "$v" != 2 ] || code=500
  echo "server { listen 8080; location / { return $code 'V$v'; } }" > default.conf
  git add .;git commit -q -m "V$v"; git branch "v$v"
done
docker info >/dev/null""")
        with subprocess.Popen(['docker','image','save','nginx:alpine'],stdout=subprocess.PIPE) as save:
            subprocess.run(['docker','exec','-i',remote,'docker','load'],stdin=save.stdout,check=True,timeout=90)
            assert save.wait()==0
        docker('cp',str(Path(__file__).resolve()),panel+':/tmp/r7.py')
        docker('cp','deploy/public/include.conf',nginx+':/etc/nginx/conf.d/default.conf')
        sh(nginx,"sed -i 's/worker_processes *auto;/worker_processes 2;/' /etc/nginx/nginx.conf; nginx -t && nginx")
        # Local substitute for controller's docker-exec transport, no Docker socket.
        docker('exec','-d',nginx,'sh','-c',"""cd /etc/letsencrypt; while :; do
if [ -e reload ]; then
  (nginx -t && nginx -T 2>&1 | grep -q /etc/letsencrypt/public-routes/active.conf && nginx -s reload) >out 2>&1
  echo $? >rc; rm reload
fi; sleep 0.05; done""")
        subprocess.run(['docker','exec',panel,'/opt/lib/ld-linux-x86-64.so.2','--library-path','/opt/py/lib:/opt/lib',
            '/opt/py/bin/python3','-u','/tmp/r7.py',ip(remote),host,ip(nginx),ip(panel)],check=True,timeout=390)
        auth_errors = subprocess.run(['docker','logs',panel],stdout=subprocess.PIPE,stderr=subprocess.STDOUT,text=True,encoding='utf-8',errors='replace')
        for line in auth_errors.stdout.splitlines():
            if 'Gateway authorization' in line:print(line[-180:])
        remaining = sh(remote, "docker ps -a --filter 'name=probe' --format '{{.Names}} ({{.Status}})'")
        assert not remaining, f"test containers left behind: {remaining}"
        print('no test app containers remain')
    except Exception:
        if len(made)==3:
            logs=subprocess.run(['docker','logs',panel],stdout=subprocess.PIPE,stderr=subprocess.STDOUT,text=True,encoding='utf-8',errors='replace')
            for line in logs.stdout.splitlines():
                if 'Gateway authorization' in line:print(line[-180:])
        raise
    finally:
        for cid in reversed(made):
            subprocess.run(['docker','rm','-f','-v',cid],stdout=subprocess.DEVNULL)
        docker('network','rm',name)

def exercise(target,host,nginx,panel):
    import http.client
    sys.path.insert(0,'/opt/mdupdate/gateway-assets')
    import controller as c
    Path('/tmp/r7-known').write_text(target+' '+host+'\n')
    c.DB='file:/app/data/masterdeploy.db?mode=ro'
    c.discover_bridge_gateway=lambda:'172.18.0.1'
    c.discover_container_ip=lambda *_:nginx
    c.resolve_auth_upstream=lambda:'http://'+panel+':3000'
    c.metrics=lambda *_:{}
    c.edge_connected=lambda:True
    c.health_probes_enabled=lambda:False
    reload_failure = [False]
    def nginx_exec(*args,**kw):
        if args[-1]=='-T': return c.ACTIVE_CONF_PATH
        if args[-1]=='reload':
            if reload_failure[0]:
                reload_failure[0] = False
                raise RuntimeError('synthetic reload refusal')
            flag=Path('/etc/letsencrypt/reload')
            flag.touch()
            for _ in range(150):
                if not flag.exists(): break
                time.sleep(.04)
            assert not flag.exists() and flag.with_name('rc').read_text().strip()=='0',flag.with_name('out').read_text()
            time.sleep(.15)
        return ''
    c.run=nginx_exec
    cookie=''
    def api(path,payload=None,method='POST'):
        nonlocal cookie
        client=http.client.HTTPConnection('127.0.0.1',3000,timeout=20)
        client.request(method,'/api/'+path,json.dumps(payload or {}),{'Content-Type':'application/json','X-MD-CSRF':'1','Cookie':cookie,'Origin':'http://127.0.0.1:3000'})
        r=client.getresponse()
        if r.getheader('Set-Cookie'):cookie=r.getheader('Set-Cookie').split(';')[0]
        body=r.read().decode()
        assert r.status in (200,201,202),(r.status,body[:170])
        return r.status,json.loads(body)
    api('auth/setup',dict(username='admin',password='zQ3!'+secrets.token_hex(16),bootstrap_token=os.environ['MASTERDEPLOY_BOOTSTRAP_TOKEN']))
    db=sqlite3.connect('/app/data/masterdeploy.db',isolation_level=None)
    q=db.execute
    q("INSERT INTO servers(id,name,ip,ssh_user,ssh_key,host_key_public,host_key_status) VALUES('box','box',?,'root',?,?,'trusted')",(target,Path('/tmp/probe').read_text(),host))
    q("INSERT INTO applications(id,name,repo_url,branch,port,server_id,status,service_kind,container_port,build_mode,health_path,health_expected_status) VALUES('probe','probe','https://example.invalid/test.git','v1',18082,'box','stopped','web',8080,'dockerfile','/','2xx')")
    q("UPDATE plugins SET installed=1 WHERE id='mastergateway'")
    assert q("SELECT installed FROM plugins WHERE id='mastergateway'").fetchone()==(1,)
    def response():
        try:
            client=http.client.HTTPConnection('localhost',timeout=2)
            client.sock=socket.socket(socket.AF_UNIX)
            client.sock.settimeout(2)
            client.sock.connect('/etc/letsencrypt/public-routes/md-zone.sock')
            client.request('GET','/',headers={'Host':'probe.projects.invalid'})
            r=client.getresponse()
            return r.status,r.read(10).decode().strip()
        except Exception as e: return 0,str(e)[:50]
    def deploy(v):
        q("UPDATE applications SET branch=? WHERE id='probe'",('v'+str(v),))
        _,d=api('deploy/probe')
        for _ in range(380):
            if v>1:
                try:
                    c.sync()
                except RuntimeError as exc:
                    if str(exc)!='synthetic reload refusal': raise
                    assert response()==(200,'V3')
                    print('reload refusal: V3 retained')
                    c.sync()
            status,logs,done=q("SELECT status,logs,finished_at FROM deployments WHERE id=?",(d['id'],)).fetchone()
            if done:break
            time.sleep(.23)
        print('V',v,status,response() if v>1 else '', 'at',len(samples) if v>1 else 0)
        if not done or status!=('failed' if v in (2,5) else 'success'):
            print(logs[-1550:])
            raise AssertionError('deployment status')
    direct=http.client.HTTPConnection('127.0.0.1',3000,timeout=3)
    direct.request('GET','/_public_gate/'+str(uuid.uuid4()))
    assert direct.getresponse().status==403
    deploy(1)
    q("INSERT INTO gateway_public(slug,primary_id,health,revision) VALUES('probe.projects.invalid','probe','/',?)",(str(uuid.uuid4()),))
    for _ in range(35):
        c.sync()
        if response()==(200,'V1'):break
        time.sleep(.3)
    print("initial",response(),q("SELECT status,active_container_name,active_host_port,active_container_port FROM applications").fetchall())
    if response()!=(200,'V1'):
        print(c.remote.errors, c.remote.active_meta, Path('/run/mdpublic/status.json').read_text()[:570])
        print('socket',list(c.remote.SOCKETS.iterdir()))
        subprocess.run(['ssh','-oStrictHostKeyChecking=yes','-oUserKnownHostsFile=/tmp/r7-known','-i','/tmp/probe','root@'+target,'sudo -n docker port probe 8080/tcp; curl -sS 127.0.0.1:18082/'])
        print('through socket',[(k,c.probe(t.address,'/')) for k,t in c.remote.links.items()])
    assert response()==(200,'V1')
    samples=[]
    stop=threading.Event()
    def sample():
        while not stop.wait(.12):
            samples.append((time.monotonic(),response()))
            if samples[-1][1][0]!=200: print('bad status',len(samples),samples[-1][1])
    thread=threading.Thread(target=sample,daemon=True)
    thread.start()
    try:
        for v in (2,3,4,5):
            if v==4: reload_failure[0]=True
            if v==5:q("""CREATE TRIGGER refuse BEFORE UPDATE OF active_container_name ON applications
              WHEN NEW.id='probe' AND NEW.active_container_name IS NOT OLD.active_container_name
              BEGIN SELECT RAISE(ABORT,'synthetic final write failure'); END""")
            deploy(v)
            try:
                c.sync()
            except RuntimeError as exc:
                if str(exc)!='synthetic reload refusal': raise
                assert response()==(200,'V3')
                print('reload refusal: V3 retained')
                c.sync()
            if v==4: assert not reload_failure[0]
            expected={2:'V1',3:'V3',4:'V4',5:'V4'}[v]
            for _ in range(12):
                if response()==(200,expected):break
                time.sleep(.2)
                c.sync()
            assert response()==(200,expected),response()
            if v==5:
                q('DROP TRIGGER refuse')
                for _ in range(60):
                    c.sync()
                    if not q('SELECT 1 FROM gateway_cleanup').fetchone():break
                    time.sleep(.25)
                assert not q('SELECT 1 FROM gateway_cleanup').fetchone()
    finally:
        stop.set()
        thread.join()
        print('samples',len(samples),collections.Counter(r for _,r in samples),'max gap ms',round(1000*max((b[0]-a[0] for a,b in zip(samples,samples[1:])),default=0)))
    assert all(r[0]==200 and r[1] in ('V1','V3','V4') for _,r in samples)
    # Legacy V1 snapshot says the wrong internal port, so the old route is dead.
    # A fresh candidate must recover it without publishing before commit.
    q("UPDATE applications SET active_container_port=8082 WHERE id='probe'")
    c.remote._close_all_for('probe')
    c.sync()
    assert response()[0] == 503, response()
    deploy(6)
    for _ in range(35):
        c.sync()
        if response()==(200,'V6'):break
        time.sleep(.25)
    assert response()==(200,'V6'),response()
    assert q("SELECT active_container_port,app_ready,deploy_strategy FROM applications WHERE id='probe'").fetchone()==(8080,1,'candidate_promote')
    print('dead previous route recovered: 503 -> V6 HTTP 200')
    q("CREATE TRIGGER block_delete BEFORE DELETE ON applications BEGIN SELECT RAISE(ABORT,'final delete'); END")
    assert api('applications/probe',method='DELETE')[0]==202
    for _ in range(60):
        if q("SELECT status FROM applications WHERE id='probe'").fetchone()==('delete_failed',):break
        time.sleep(.2)
    assert q("SELECT status,delete_cleanup_done FROM applications WHERE id='probe'").fetchone()==('delete_failed',1)
    q('DROP TRIGGER block_delete')
    assert api('applications/probe',method='DELETE')[0]==200
    assert not q("SELECT 1 FROM applications WHERE id='probe'").fetchone()
    print('remote delete retry OK')
    q("INSERT INTO applications(id,name,repo_url,branch,port,server_id,status,service_kind,container_port,deploy_type,registry_image,registry_username) VALUES('private','private','','main',18084,'box','stopped','web',8080,'image','private.invalid/test:v1','fixture')")
    _,dep=api('deploy/private')
    for _ in range(100):
        status,logs,done=q("SELECT status,logs,finished_at FROM deployments WHERE id=?",(dep['id'],)).fetchone()
        if done:break
        time.sleep(.2)
    assert status=='failed' and 'tokeni göndərilmədi' in logs and 'private.invalid' in logs,logs[-300:]
    print('non-GHCR authenticated pull refused, reason present')

if __name__=='__main__':
    if len(sys.argv)==1:run()
    else:exercise(*sys.argv[1:])
