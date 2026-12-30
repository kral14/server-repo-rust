"""Run with python scripts/test-restart-4398.py. No Windows or live service restart."""
import base64
import concurrent.futures
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time
import uuid

ROOT = Path(__file__).resolve().parents[1]
PROOFS = ROOT / "proofs/startup-4398"
sys.path.insert(0, str(ROOT / "MasterDeploy-rust/deploy/public"))
sys.dont_write_bytecode = True
import funnel
import host_bridge

if not __debug__:
    raise RuntimeError("Tests need assertions enabled")


def docker(*args, timeout=25):
    return subprocess.run(["docker", *args], text=True, capture_output=True,
                          check=True, timeout=timeout).stdout.strip()


def live():
    # Read-only. A passing test must not have restarted or replaced any live service.
    return docker("inspect", "-f", "{{.Id}} {{.State.StartedAt}} {{.State.Status}}",
                  "masterdeploy", "mdhttps", "md-links").splitlines()


def provision(*args):
    cid = docker("create", "--pull=never", "--label", "md.test=restart-4398", *args)
    if not re.fullmatch("[0-9a-f]{64}", cid):
        raise RuntimeError("Unexpected test container ID")
    return cid


def wait_until(check, seconds=12):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        try:
            if check():
                return
        except subprocess.CalledProcessError:
            pass
        time.sleep(.3)
    raise AssertionError("Timeout: " + check.__name__)


def simulate(tmpfs):
    # Exercise the production route generator with a unique, disposable socket.
    revision = str(uuid.uuid4())
    host = "fixture.example.ts.net"
    routes = []
    server = funnel.path_site(
        'server {\n    listen 443 ssl;\n    access_log off;\n'
        '    location / { return 200 "' + revision + '"; }\n}',
        host + ":8443", "md-path-check", revision, routes)
    conf = ('map $http_upgrade $md_connection { default upgrade; \'\' close; }\n'
            + funnel.path_server(host + ":8443", routes) + "\n" + server)
    encoded = base64.b64encode(conf.encode()).decode()
    args = ["--tmpfs", "/tmp:rw,nosuid,nodev,noexec,mode=1777,size=16m"] if tmpfs else []
    # No host ports, volume mounts, SSH keys, Tailscale state or real apps.
    image = "nginx:stable-alpine"
    gateway = provision(*args, "--entrypoint", "sh", image, "-ec",
                        "echo " + encoded + " | base64 -d >/etc/nginx/conf.d/default.conf; "
                        "exec nginx -g 'daemon off;'")
    owned = [gateway]
    try:
        docker("start", gateway)
        peer = provision("--network", "container:" + gateway, "--entrypoint", "sleep",
                         image, "3600")
        owned.append(peer)
        docker("start", peer)
        ids = {"mdhttps": gateway, "md-links": peer}

        def isolated_run(tool, action, *args, timeout=25):
            # Restrict the real recovery routine to the two test IDs.
            assert tool == "docker"
            if action == "inspect":
                assert args == ("mdhttps", "md-links")
                return docker(action, gateway, peer, timeout=timeout)
            assert action in ("start", "restart", "exec")
            return docker(action, ids[args[0]], *args[1:], timeout=timeout)

        def serving():
            return docker("exec", peer, "wget", "-T", "2", "-qO-", "--header",
                          "Host: " + host, "http://127.0.0.1:19444/p/check/") == revision

        def same_network():
            return (docker("exec", peer, "readlink", "/proc/self/ns/net") ==
                    docker("exec", gateway, "readlink", "/proc/self/ns/net"))

        wait_until(serving)
        if not tmpfs:
            docker("kill", gateway)
            docker("start", gateway)
            wait_until(lambda: docker("inspect", "-f", "{{.State.Status}}", gateway) == "exited")
            failure = subprocess.run(["docker", "logs", gateway], text=True,
                                     capture_output=True, check=True, timeout=10)
            log = failure.stdout + failure.stderr
            assert "Address in use" in log and revision + ".sock" in log
            print("PASS old storage reproduced stale socket", flush=True)
            return
        elapsed = []
        for step in ("gateway", "peer", "both"):
            start = time.monotonic()
            if step in ("peer", "both"):
                docker("kill", peer)
            if step in ("gateway", "both"):
                docker("kill", gateway)
            # Simulate the next controller tick immediately, not its timer delay.
            host_bridge.next_check = 0
            host_bridge.recover(isolated_run)
            wait_until(same_network)
            wait_until(serving)
            time.sleep(1)
            assert serving()
            seconds = round(time.monotonic() - start, 2)
            elapsed.append({"stopped": step, "recovery_and_recheck_s": seconds})
            print("PASS", step, seconds, "s, same URL and response", flush=True)
        return elapsed
    finally:
        for cid in reversed(owned):
            docker("rm", "-f", cid)


def panel():
    env = dict(os.environ, MD_TEST_RESTART="1")
    subprocess.run(["node", "scripts/test-startup-4398.cjs"], cwd=ROOT,
                   check=True, env=env, timeout=210)


def main():
    before = live()
    assert len(before) == 3 and all(line.endswith(" running") for line in before)
    with concurrent.futures.ThreadPoolExecutor(1) as pool:
        browser = pool.submit(panel)
        simulate(False)
        checks = simulate(True)
        browser.result()
    assert live() == before
    result = {"utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
              "panel_browser": "PASS", "legacy_conflict_reproduced": True,
              "gateway_recovery": checks, "live_services_unchanged": True,
              "scope": "Isolated Docker, simulated network peer, immediate recovery tick. No OS reboot or live Funnel restart."}
    PROOFS.mkdir(exist_ok=True, parents=True)
    (PROOFS / "restart-result.json").write_text(json.dumps(result, indent=2), encoding="utf-8")
    print("PASS live service IDs and start times unchanged")


if __name__ == "__main__":
    main()
