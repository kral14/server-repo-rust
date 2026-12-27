"""Run with python -B deploy/public/test_shared_paths.py and Docker."""
import subprocess, uuid, pathlib, funnel
def test_paths():
    template=pathlib.Path(__file__).with_name('site.template').read_text(encoding='utf-8')
    host='test.example.ts.net:8443'
    sites=[]
    locations=[]
    for i in range(100):
        rev=str(uuid.uuid4())
        text=template.replace('@REV@',rev).replace('@ID@',rev.replace('-','')).replace('@PRIMARY@',f'127.0.0.1:{20000+i}').replace('@BACKUP@','').replace('@AUTH_UPSTREAM@','http://127.0.0.1:19999')
        sites.append(funnel.path_site(text,host,'md-path-app'+str(i),rev,locations))
        sites.append('server { listen 127.0.0.1:'+str(20000+i)+'; location / { add_header Set-Cookie "test=1"; return 200 "'+str(i)+'-$request_uri-$http_x_forwarded_prefix-$http_cookie"; } }')
    cfg="""map $http_upgrade $md_connection { default upgrade; '' close; }
limit_req_zone $binary_remote_addr zone=md_public_rate:1m rate=10000r/s;
server { listen 127.0.0.1:19999; return 204; }
"""+funnel.path_server(host,locations)+'\n'+'\n'.join(sites)
    script="""set -eu
cat >/etc/nginx/conf.d/default.conf <<'CONF'
"""+cfg+"""
CONF
nginx
for i in $(seq 0 99); do
  v=$(wget -qO- --header='Cookie: secret=1' --header='Host: test.example.ts.net:8443' "http://127.0.0.1:19444/p/app$i/api?a=2")
  test "$v" = "$i-/api?a=2-/p/app$i-" || exit 1
done
echo PASS100
"""
    subprocess.run(['docker','run','--rm','--network','none','-i','nginx:stable-alpine','sh'],input=script.encode(),check=True,stdout=subprocess.PIPE)
if __name__=='__main__':
    test_paths()
    print('100 paths passed')
