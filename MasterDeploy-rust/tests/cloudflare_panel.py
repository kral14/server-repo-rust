"Offline integration check. No host files, credentials, or port bindings."
import subprocess
import sys
import uuid

script=r'''
set -eu
export PORT=3051
export MASTERDEPLOY_BOOTSTRAP_TOKEN=TOKEN_MARKER
base=http://127.0.0.1:3051/api
mkdir -p /run/mdpublic
report=/run/mdpublic/status.json
masterdeploy-rust >/tmp/service.log 2>&1 &
pid=$!
trap 'kill "$pid" 2>/dev/null || true' EXIT
curl -sf -o /dev/null --retry-connrefused --retry 8 --retry-delay 1 "$base/auth/status" || exit 1
post(){
    status=$(curl -sS -c /tmp/jar -b /tmp/jar -o /tmp/response -w '%{http_code}' -H 'X-MD-CSRF: 1' -H 'Content-Type: application/json' --data "$3" "$base/$2")
    case "$status" in
        $1) ;;
        *) echo "$2 expected $1 received $status"; exit 1;;
    esac
}
post '2??' auth/setup '{"username":"admin","password":"Test!3-SAMPLE_PASSWORD","bootstrap_token":"TOKEN_MARKER"}'
post '2??' plugins/mastergateway/install ''
db=/app/data/masterdeploy.db
sqlite3 "$db" <<'SQL'
INSERT INTO servers(id,name,ip,ssh_user,ssh_key) VALUES('local','local','127.0.0.1','demo','');
INSERT INTO applications(id,name,repo_url,branch,port,server_id,status) VALUES
('one','web-one','https://example.invalid/a','main',9081,'local','running'),
('two','web-two','https://example.invalid/b','main',9082,'local','running');
SQL
publish(){
    post "$1" gateway/public "{\"slug\":\"$2\",\"primary_id\":\"$3\",\"health\":\"/\"}"
}
change(){
    post "$1" "gateway/public/web-one.mdgate.win/manage" "{\"primary_id\":\"$2\",\"action\":\"$3\"}"
}
publish 503 web-one.mdgate.win one
echo '{"time":1,"cloudflare_zone":"mdgate.win","routes":{}}' >"$report"
publish 503 web-one.mdgate.win one
echo "{\"time\":$(date +%s),\"cloudflare_zone\":\"mdgate.win\",\"routes\":{}}" >"$report"
publish 503 web-one.example.org one
publish 400 admin.mdgate.win one
publish 202 web-one.mdgate.win one
publish 409 web-one.mdgate.win two
publish 202 web-two.mdgate.win two
change 404 two delete
change 204 one pause
publish 409 web-one.mdgate.win two
publish 202 web-one.mdgate.win one
change 204 one delete
test "$(sqlite3 "$db" 'SELECT slug FROM gateway_public')" = web-two.mdgate.win
test "$(sqlite3 "$db" 'SELECT count(*) FROM gateway_paused')" = 0
echo 'PASS real MasterDeploy API, stale/foreign zone, reserved names, ownership, pause/resume/delete, two projects'
'''.replace('TOKEN_MARKER',uuid.uuid4().hex).replace('SAMPLE_PASSWORD',uuid.uuid4().hex)

image=sys.argv[1] if len(sys.argv)>1 else 'masterdeploy:mdgate-local'
result=subprocess.run(['docker','run','--rm','--pull=never','--network','none','-i','--entrypoint','sh',image,'-s'],
                      input=script.encode(),timeout=55)
sys.exit(result.returncode)
