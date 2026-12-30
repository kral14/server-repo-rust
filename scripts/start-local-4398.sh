#!/bin/bash
# Local Docker Desktop profile, called on Windows sign-in after Docker Desktop starts.
set -eu
exec 9>/run/masterdeploy-4398-start.lock
flock -n 9 || exit 0
# Record failures as well as successful launches, without logging user data.
umask 077
install -d -m 700 /var/log/masterdeploy-4398
log=/var/log/masterdeploy-4398/start.log
stage=docker
finish() {
    rc=$?
    trap - EXIT
    printf 'end=%s stage=%s exit=%s duration=%ss\n' "$(date -u +%FT%TZ)" "$stage" "$rc" "$SECONDS" >> "$log"
    exit "$rc"
}
trap finish EXIT
printf 'start=%s boot_id=%s\n' "$(date -u +%FT%TZ)" "$(cat /proc/sys/kernel/random/boot_id)" >> "$log"
for attempt in {1..60}; do
    if docker info >/dev/null 2>&1; then break; fi
    sleep 2
done
docker info >/dev/null 2>&1
stage=profile
[ "$(docker inspect -f '{{range .Mounts}}{{if eq .Destination "/app/data"}}{{.Source}}{{end}}{{end}}' masterdeploy)" = /data/md4398 ] || exit 1
test -s /data/md4398/masterdeploy.db
# The local profile is already provisioned. Never bootstrap a missing/empty database.
stage=database
python3 - <<'CHECK'
import sqlite3
db = sqlite3.connect("file:/data/md4398/masterdeploy.db?mode=ro", uri=True)
if not db.execute("select exists(select 1 from users)").fetchone()[0]:
    raise SystemExit("No configured local account")
CHECK
stage=helper
systemctl start mdupdate.service
systemctl is-active --quiet mdupdate.service
ensure_running() {
    for attempt in {1..12}; do
        case "$(docker inspect -f '{{.State.Status}}' "$1")" in
            running) return 0;;
            exited|created) docker start "$1" >/dev/null 2>&1 || true;;
            restarting) ;;
            *) return 1;;
        esac
        sleep 2
    done
    return 1
}
# Docker Desktop can restore a container before Ubuntu bind mounts exist.
# Inspect reports the configured path even when the container sees a different filesystem.
same_mounts() {
    local expected actual
    expected=$(stat -c '%d:%i' /data/md4398/masterdeploy.db /data/mdupdate/control /data/mdpublic/report /data/mdwg/control) || return 1
    actual=$(docker exec masterdeploy stat -c '%d:%i' /app/data/masterdeploy.db /run/mdupdate /run/mdpublic /run/mdwg 2>/dev/null) || return 1
    [ "$expected" = "$actual" ]
}
panel_ready() {
    curl -fsS --max-time 2 http://127.0.0.1:4398/api/auth/status |
        python3 -c 'import sys,json;sys.exit(0 if json.load(sys.stdin).get("setup_required") is False else 1)' 2>/dev/null
}
stage=panel
# Let Ubuntu initiate the first start. Docker still retries crashes after startup.
if [ "$(docker inspect -f '{{.HostConfig.RestartPolicy.Name}}:{{.HostConfig.RestartPolicy.MaximumRetryCount}}' masterdeploy)" != on-failure:5 ]; then
    docker update --restart=on-failure:5 masterdeploy >/dev/null
fi
ensure_running masterdeploy
stage=mounts
if ! same_mounts; then
    sleep 2
    if ! same_mounts; then
        echo 'action=reattach-local-mounts' >> "$log"
        docker restart -t 10 masterdeploy >/dev/null
        ensure_running masterdeploy
        if ! same_mounts; then
            docker stop -t 10 masterdeploy >/dev/null
            exit 1
        fi
    fi
fi
stage=panel-auth
for attempt in {1..45}; do
    if panel_ready 2>/dev/null; then break; fi
    sleep 1
done
panel_ready
same_mounts
test -S /data/mdupdate/control/control.sock
echo 'panel=provisioned mounts=verified' >> "$log"
gateway_installed=$(docker exec masterdeploy sqlite3 -readonly /app/data/masterdeploy.db "select installed from plugins where id='mastergateway'")
if [ -f /data/mdpublic/funnel.enabled ] && [ "$gateway_installed" = 1 ]; then
    stage=gateway
    test -f /data/mdpublic/include.conf
    ensure_running mdhttps
    ensure_running md-links
    systemctl start mdpublic.service
    systemctl is-active --quiet mdpublic.service
    stage=funnel
    # A valid config alone is insufficient: nginx can still be failing to bind.
    # Check two stable samples, without sending traffic to user applications.
    gateway_sample() {
        local ns peer
        ns=$(docker exec mdhttps sh -ec '
            test "$(cat /proc/1/comm)" = nginx
            grep -q "^tmpfs /tmp tmpfs " /proc/mounts
            for path in /tmp/md-path-*.sock /tmp/md-auth-*.sock; do
                test -S "$path" || continue
                grep -Fq " $path" /proc/net/unix || exit 1
            done
            readlink /proc/self/ns/net
        ') || return 1
        peer=$(docker exec md-links readlink /proc/self/ns/net) || return 1
        [ -n "$ns" ] && [ "$ns" = "$peer" ] || return 1
        docker exec md-links ip route show default | grep -q '^default ' || return 1
        docker exec md-links tailscale status --json | python3 -c 'import sys,json;s=json.load(sys.stdin);sys.exit(0 if s.get("BackendState")=="Running" and s.get("Self",{}).get("Online") else 1)' || return 1
        docker inspect -f '{{.State.Status}} {{.State.StartedAt}}' mdhttps md-links
    }
    previous=""
    for attempt in {1..30}; do
        if sample=$(gateway_sample 2>/dev/null) && [ "$(grep -c '^running ' <<< "$sample")" = 2 ]; then
            if [ "$previous" = "$sample" ]; then
                echo 'gateway=stable network=shared storage=tmpfs' >> "$log"
                stage=ready
                break
            fi
            previous="$sample"
        else
            previous=""
        fi
        sleep 3
    done
    test "$stage" = ready
fi
stage=ready
docker inspect -f '{{.Name}}={{.State.Status}}' masterdeploy mdhttps md-links >> "$log" 2>/dev/null || true
systemctl show mdupdate mdpublic -p Id -p ActiveState >> "$log"
echo 'MasterDeploy 4398 ready'
