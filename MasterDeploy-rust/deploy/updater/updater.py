"""Narrowly scoped, authenticated host updater for MasterDeploy.

Listens on a Unix domain socket (default: /data/mdupdate/control/control.sock).
The web container NEVER receives /var/run/docker.sock or shell execution access.
Only fixed repository GHCR digest-verified upgrades with backup and auto-rollback
are permitted.
"""

import base64
import hmac
import json
import os
import re
import shutil
import socket
import socketserver
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request
from pathlib import Path

FIXED_REPO = "kral14/server-repo-rust"
FIXED_IMAGE = f"ghcr.io/{FIXED_REPO}"
FIXED_CONTAINER = "masterdeploy"
LOCKED_DATA_MOUNT = "/data/masterdeploy:/app/data"
MANIFEST_ACCEPT = (
    "application/vnd.oci.image.index.v1+json, "
    "application/vnd.oci.image.manifest.v1+json, "
    "application/vnd.docker.distribution.manifest.list.v2+json, "
    "application/vnd.docker.distribution.manifest.v2+json"
)
VERSION_RE = re.compile(r"^v\d+\.\d+\.\d+$")
DIGEST_RE = re.compile(r"^sha256:[0-9a-f]{64}$")
ALLOWED_ACTIONS = {"status", "update"}
CORE_TABLES = (
    "users",
    "servers",
    "applications",
    "deployments",
    "settings",
    "ssh_keys",
    "mfa",
    "mfa_backup",
    "gateway_public",
    "plugins",
)

STATE_LOCK = threading.Lock()
UPDATE_RUNNING = False


def utc_now():
    return time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())


def get_control_dir():
    return Path(os.environ.get("MD_UPDATE_CONTROL_DIR", "/data/mdupdate/control"))


def get_status_path():
    return get_control_dir() / "status.json"


def get_socket_path():
    return get_control_dir() / "control.sock"


def get_secret():
    return os.environ.get("MD_UPDATE_SECRET", "").strip()


def mask_text(text):
    out = str(text or "")
    sec = get_secret()
    if sec:
        out = out.replace(sec, "***")
    out = re.sub(r"gh[pousr]_[A-Za-z0-9_]+", "***", out)
    out = re.sub(r"github_pat_[A-Za-z0-9_]+", "***", out)
    out = re.sub(r"(Bearer |Basic )[^\s\"']+", r"\1***", out)
    return out[:400]


def atomic_write_json(path, data, mode=0o644):
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(".tmp")
    tmp.write_text(json.dumps(data, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    os.chmod(tmp, mode)
    tmp.replace(path)


def load_status():
    path = get_status_path()
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
        if isinstance(data, dict):
            return data
    except (OSError, ValueError):
        pass
    return {
        "state": "idle",
        "step": "idle",
        "target_version": None,
        "digest": None,
        "previous_image": None,
        "rollback_container": None,
        "backup_path": None,
        "message": "Yeniləmə gözlənilmir.",
        "started_at": None,
        "finished_at": None,
        "updated_at": utc_now(),
    }


def save_status(status):
    status["updated_at"] = utc_now()
    atomic_write_json(get_status_path(), status, mode=0o644)
    return status


def run_cmd(args, timeout=180, check=True):
    proc = subprocess.run(
        args,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=timeout,
        shell=False,
    )
    if check and proc.returncode != 0:
        err = mask_text((proc.stderr or proc.stdout or "").strip())
        raise RuntimeError(f"{args[0]} failed (exit {proc.returncode}): {err}")
    return proc


def resolve_ghcr_digest(version, expected_digest=None):
    if not VERSION_RE.fullmatch(version):
        raise ValueError("Yolverilməz versiya formatı (yalnız vX.Y.Z).")
    if expected_digest is not None:
        if not isinstance(expected_digest, str) or not DIGEST_RE.fullmatch(expected_digest):
            raise ValueError("Yolverilməz digest formatı (yalnız sha256:...).")

    token_url = f"https://ghcr.io/token?scope=repository:{FIXED_REPO}:pull"
    req_tok = urllib.request.Request(token_url, headers={"User-Agent": "DeployMaster-Updater"})
    with urllib.request.urlopen(req_tok, timeout=15) as resp:
        token = json.loads(resp.read().decode("utf-8")).get("token", "")
    if not token:
        raise RuntimeError("GHCR pull token alına bilmədi.")

    manifest_url = f"https://ghcr.io/v2/{FIXED_REPO}/manifests/{version}"
    req_man = urllib.request.Request(
        manifest_url,
        headers={
            "User-Agent": "DeployMaster-Updater",
            "Authorization": f"Bearer {token}",
            "Accept": MANIFEST_ACCEPT,
        },
        method="HEAD",
    )
    try:
        with urllib.request.urlopen(req_man, timeout=15) as resp:
            digest = (resp.headers.get("Docker-Content-Digest") or "").strip().lower()
    except urllib.error.HTTPError as exc:
        if exc.code == 404:
            raise RuntimeError(f"'{version}' imici GHCR reyestrində tapılmadı (HTTP 404).")
        raise RuntimeError(f"GHCR manifest yoxlaması xətası: HTTP {exc.code}.")

    if not DIGEST_RE.fullmatch(digest):
        raise RuntimeError("GHCR etibarlı Docker-Content-Digest qaytarmadı.")
    if expected_digest and digest != expected_digest:
        raise RuntimeError("GHCR digest tələb olunan digest ilə uyğun gəlmir.")
    return digest


def build_docker_create_args(info, env_file_path, image_ref):
    """Build deterministic docker create args preserving full container config.

    Strictly enforces locked /data/masterdeploy:/app/data mount and forbids
    mounting /var/run/docker.sock or adding privileged/cap_add flags.
    """
    host_cfg = info.get("HostConfig") or {}
    mounts = info.get("Mounts") or []
    net_map = (info.get("NetworkSettings") or {}).get("Networks") or {}

    if not net_map:
        raise RuntimeError("Mövcud konteynerin şəbəkə konfiqurasiyası tapılmadı.")

    has_locked_data = False
    mount_args = []
    for m in mounts:
        if m.get("Type") != "bind":
            raise RuntimeError(f"Dəstəklənməyən mount növü: {m.get('Type')}")
        src = (m.get("Source") or "").strip()
        dst = (m.get("Destination") or "").strip()
        if not src or not dst:
            raise RuntimeError("Boş mount yolu aşkarlandı.")
        if "docker.sock" in src or "docker.sock" in dst:
            raise RuntimeError("Təhlükəsizlik bloku: docker.sock mount edilə bilməz.")
        rw = bool(m.get("RW", True))
        if src == "/data/masterdeploy" and dst == "/app/data":
            if not rw:
                raise RuntimeError("/data/masterdeploy:/app/data mount read-write olmalıdır.")
            has_locked_data = True
            mount_args.extend(["-v", LOCKED_DATA_MOUNT])
        else:
            spec = f"{src}:{dst}" if rw else f"{src}:{dst}:ro"
            mount_args.extend(["-v", spec])

    if not has_locked_data:
        raise RuntimeError(f"Təhlükəsizlik bloku: {LOCKED_DATA_MOUNT} mount-u tapılmadı.")

    port_args = []
    port_bindings = host_cfg.get("PortBindings") or {}
    for container_port, bindings in sorted(port_bindings.items()):
        cport = container_port.split("/")[0]
        for b in bindings or []:
            host_ip = (b.get("HostIp") or "").strip()
            host_port = (b.get("HostPort") or "").strip()
            if not host_port:
                continue
            if host_ip:
                port_args.extend(["-p", f"{host_ip}:{host_port}:{cport}"])
            else:
                port_args.extend(["-p", f"{host_port}:{cport}"])

    restart_name = ((host_cfg.get("RestartPolicy") or {}).get("Name") or "unless-stopped").strip()
    if restart_name not in ("no", "always", "unless-stopped", "on-failure"):
        restart_name = "unless-stopped"

    # Prefer md-vpn as primary network when present so static IP is assigned first.
    net_names = sorted(net_map.keys(), key=lambda n: (0 if n == "md-vpn" else 1, n))
    primary_net = net_names[0]
    primary_cfg = net_map[primary_net] or {}
    primary_ip = ((primary_cfg.get("IPAMConfig") or {}).get("IPv4Address") or "").strip()

    args = [
        "docker",
        "create",
        "--name",
        FIXED_CONTAINER,
        "--restart",
        restart_name,
        "--network",
        primary_net,
    ]
    if primary_ip:
        args.extend(["--ip", primary_ip])
    args.extend(port_args)
    args.extend(mount_args)
    args.extend(["--env-file", str(env_file_path), image_ref])

    extra_networks = []
    for net in net_names[1:]:
        nc = net_map[net] or {}
        nip = ((nc.get("IPAMConfig") or {}).get("IPv4Address") or "").strip()
        extra_networks.append((net, nip))

    return args, extra_networks


def pick_health_url(info):
    port_bindings = (info.get("HostConfig") or {}).get("PortBindings") or {}
    bindings = port_bindings.get("3000/tcp") or []
    if bindings:
        host_port = (bindings[0].get("HostPort") or "3000").strip()
        return f"http://127.0.0.1:{host_port}"
    return "http://127.0.0.1:3000"


def read_db_counts(container=FIXED_CONTAINER):
    expr = " || ' ' || ".join(
        [f"'{t}=' || (SELECT count(*) FROM {t})" for t in CORE_TABLES]
    )
    proc = run_cmd(
        ["docker", "exec", container, "sqlite3", "-readonly", "/app/data/masterdeploy.db", f"SELECT {expr};"],
        timeout=20,
    )
    return proc.stdout.strip()


def http_status(url, timeout=3):
    try:
        with urllib.request.urlopen(urllib.request.Request(url), timeout=timeout) as resp:
            return resp.status
    except urllib.error.HTTPError as exc:
        return exc.code
    except Exception:
        return 0


def validate_rolled_out(base_url, expected_ver, pre_counts, expected_mounts_count):
    ready = False
    for _ in range(30):
        root_code = http_status(f"{base_url}/")
        mfa_code = http_status(f"{base_url}/_mfa_ready")
        api_code = http_status(f"{base_url}/api/version")
        if root_code == 200 and mfa_code == 204 and api_code in (200, 401):
            ready = True
            break
        time.sleep(1)
    if not ready:
        raise RuntimeError(f"Sağlamlıq yoxlaması uğursuz oldu (root/mfa/api).")

    time.sleep(1)
    raw = run_cmd(["docker", "inspect", FIXED_CONTAINER], timeout=15).stdout
    info = json.loads(raw)[0]
    state = info.get("State") or {}
    if state.get("Status") != "running":
        raise RuntimeError("Yeni konteyner running vəziyyətində deyil.")
    if int(info.get("RestartCount") or 0) != 0:
        raise RuntimeError("Yeni konteyner restart dövrünə düşüb.")

    mounts = info.get("Mounts") or []
    if any("docker.sock" in (m.get("Source", "") + m.get("Destination", "")) for m in mounts):
        raise RuntimeError("Təhlükəsizlik xətası: docker.sock mount aşkarlandı.")
    if len(mounts) != expected_mounts_count:
        raise RuntimeError("Mount sayı əvvəlki konfiqurasiya ilə uyğun gəlmir.")

    ver_num = expected_ver.lstrip("v")
    ver_proc = run_cmd(
        ["docker", "exec", FIXED_CONTAINER, "grep", "-aoE", re.escape(ver_num), "/usr/local/bin/masterdeploy-rust"],
        timeout=15,
        check=False,
    )
    if ver_num not in ver_proc.stdout:
        raise RuntimeError(f"Yeni binar versiyası '{ver_num}' təsdiqlənmədi.")

    integrity = run_cmd(
        ["docker", "exec", FIXED_CONTAINER, "sqlite3", "-readonly", "/app/data/masterdeploy.db", "PRAGMA integrity_check;"],
        timeout=20,
    ).stdout.strip()
    if integrity != "ok":
        raise RuntimeError(f"DB integrity xətası: {integrity}")

    post_counts = read_db_counts(FIXED_CONTAINER)
    if post_counts != pre_counts:
        raise RuntimeError("DB cədvəl sətir sayları yeniləmədən əvvəlki ilə uyğun deyil.")


def pick_rollback_name(version):
    base = f"{FIXED_CONTAINER}-before-{version}"
    proc = run_cmd(["docker", "inspect", base], check=False, timeout=10)
    if proc.returncode != 0:
        return base
    return f"{base}-{int(time.time())}"


def perform_update(version, expected_digest=None):
    global UPDATE_RUNNING
    started = utc_now()
    status = {
        "state": "running",
        "step": "resolving",
        "target_version": version,
        "digest": expected_digest,
        "previous_image": None,
        "rollback_container": None,
        "backup_path": None,
        "message": f"{version} GHCR digest yoxlanılır...",
        "started_at": started,
        "finished_at": None,
    }
    save_status(status)

    env_file = None
    ssh_dir = None
    renamed = False
    rollback_name = None

    try:
        digest = resolve_ghcr_digest(version, expected_digest)
        image_ref = f"{FIXED_IMAGE}@{digest}"
        status.update(digest=digest, step="inspecting", message="Mövcud konteyner konfiqi oxunur...")
        save_status(status)

        raw = run_cmd(["docker", "inspect", FIXED_CONTAINER], timeout=15).stdout
        info = json.loads(raw)[0]
        status["previous_image"] = (info.get("Config") or {}).get("Image")
        expected_mounts_count = len(info.get("Mounts") or [])
        base_url = pick_health_url(info)

        # Validate config BEFORE stopping anything
        fd, env_name = tempfile.mkstemp(prefix="md_upd_env_")
        os.close(fd)
        env_file = Path(env_name)
        os.chmod(env_file, 0o600)
        env_lines = (info.get("Config") or {}).get("Env") or []
        env_file.write_text("\n".join(env_lines) + "\n", encoding="utf-8")

        create_args, extra_networks = build_docker_create_args(info, env_file, image_ref)

        status.update(step="pulling", message=f"{version} imici endirilir...")
        save_status(status)
        run_cmd(["docker", "pull", image_ref], timeout=300)

        pulled_raw = run_cmd(["docker", "inspect", image_ref], timeout=15).stdout
        pulled_info = json.loads(pulled_raw)[0]
        repo_digests = pulled_info.get("RepoDigests") or []
        if not any(d.endswith(digest) for d in repo_digests):
            raise RuntimeError("Endirilmiş imicin digest-i gözlənilənlə uyğun gəlmir.")
        arch = f"{pulled_info.get('Os')}/{pulled_info.get('Architecture')}"
        if arch != "linux/amd64":
            raise RuntimeError(f"Uyğunsuz arxitektura: {arch}")

        status.update(step="backing_up", message="SQLite backup yaradılır və yoxlanılır...")
        save_status(status)
        backup_file = f"before-{version}.db"
        backup_container_path = f"/app/data/{backup_file}"
        backup_host_path = f"/data/masterdeploy/{backup_file}"
        run_cmd(["docker", "exec", FIXED_CONTAINER, "rm", "-f", backup_container_path], timeout=15)
        run_cmd(
            ["docker", "exec", FIXED_CONTAINER, "sqlite3", "/app/data/masterdeploy.db", f".backup '{backup_container_path}'"],
            timeout=60,
        )
        b_check = run_cmd(
            ["docker", "exec", FIXED_CONTAINER, "sqlite3", "-readonly", backup_container_path, "PRAGMA integrity_check;"],
            timeout=20,
        ).stdout.strip()
        if b_check != "ok":
            raise RuntimeError(f"Backup integrity yoxlaması uğursuz: {b_check}")
        status["backup_path"] = backup_host_path

        pre_counts = read_db_counts(FIXED_CONTAINER)

        ssh_dir = Path(tempfile.mkdtemp(prefix="md_upd_ssh_"))
        os.chmod(ssh_dir, 0o700)
        run_cmd(["docker", "cp", f"{FIXED_CONTAINER}:/root/.ssh", str(ssh_dir / "ssh_copy")], timeout=20, check=False)

        rollback_name = pick_rollback_name(version)
        status.update(rollback_container=rollback_name, step="replacing", message=f"{version} konteyneri yaradılır...")
        save_status(status)

        run_cmd(["docker", "stop", "--time", "15", FIXED_CONTAINER], timeout=30)
        run_cmd(["docker", "rename", FIXED_CONTAINER, rollback_name], timeout=15)
        renamed = True

        run_cmd(create_args, timeout=30)
        for net_name, net_ip in extra_networks:
            c_args = ["docker", "network", "connect"]
            if net_ip:
                c_args.extend(["--ip", net_ip])
            c_args.extend([net_name, FIXED_CONTAINER])
            run_cmd(c_args, timeout=20)

        ssh_copy = ssh_dir / "ssh_copy"
        if ssh_copy.is_dir():
            run_cmd(["docker", "cp", f"{ssh_copy}/.", f"{FIXED_CONTAINER}:/root/.ssh/"], timeout=20)

        run_cmd(["docker", "start", FIXED_CONTAINER], timeout=30)

        status.update(step="validating", message="Yeni konteyner və DB yoxlanılır...")
        save_status(status)
        validate_rolled_out(base_url, version, pre_counts, expected_mounts_count)

        status.update(
            state="succeeded",
            step="done",
            message=f"{version} uğurla quraşdırıldı.",
            finished_at=utc_now(),
        )
        save_status(status)
    except Exception as exc:
        err_msg = mask_text(exc)
        if renamed and rollback_name:
            try:
                run_cmd(["docker", "rm", "-f", FIXED_CONTAINER], timeout=20, check=False)
                run_cmd(["docker", "rename", rollback_name, FIXED_CONTAINER], timeout=15)
                run_cmd(["docker", "start", FIXED_CONTAINER], timeout=30)
                status.update(
                    state="rolled_back",
                    step="rolled_back",
                    message=f"Yeniləmə uğursuz oldu və əvvəlki versiyaya qaytarıldı: {err_msg}",
                    finished_at=utc_now(),
                )
            except Exception as rb_exc:
                status.update(
                    state="failed",
                    step="rollback_failed",
                    message=f"Yeniləmə və rollback xətası: {err_msg} | {mask_text(rb_exc)}",
                    finished_at=utc_now(),
                )
        else:
            status.update(
                state="failed",
                step="failed",
                message=f"Yeniləmə başladıla bilmədi: {err_msg}",
                finished_at=utc_now(),
            )
        save_status(status)
    finally:
        if env_file and env_file.exists():
            try:
                env_file.unlink()
            except OSError:
                pass
        if ssh_dir and ssh_dir.exists():
            shutil.rmtree(ssh_dir, ignore_errors=True)
        with STATE_LOCK:
            UPDATE_RUNNING = False


def handle_request(payload):
    global UPDATE_RUNNING
    if not isinstance(payload, dict):
        return 400, {"error": "Yanlış JSON sorğusu."}

    secret = get_secret()
    if not secret:
        return 503, {"error": "Host updater sekret konfiqurasiyası əksikdir."}

    provided = payload.get("auth")
    if not isinstance(provided, str) or not hmac.compare_digest(provided, secret):
        return 401, {"error": "İcazə verilmədi."}

    action = payload.get("action")
    if action not in ALLOWED_ACTIONS:
        return 400, {"error": "Yolverilməz əməliyyat."}

    allowed_keys = {"action", "auth"} if action == "status" else {"action", "auth", "version", "digest"}
    if not set(payload.keys()).issubset(allowed_keys):
        return 400, {"error": "İcazə verilməyən sorğu sahəsi."}

    if action == "status":
        return 200, load_status()

    version = payload.get("version")
    if not isinstance(version, str) or not VERSION_RE.fullmatch(version):
        return 400, {"error": "Yolverilməz versiya formatı (yalnız vX.Y.Z)."}

    digest = payload.get("digest")
    if digest is not None and (not isinstance(digest, str) or not DIGEST_RE.fullmatch(digest)):
        return 400, {"error": "Yolverilməz digest formatı (yalnız sha256:...)."}

    with STATE_LOCK:
        if UPDATE_RUNNING:
            return 409, {"error": "Artıq aktiv yeniləmə prosesi gedir.", "status": load_status()}
        UPDATE_RUNNING = True

    t = threading.Thread(target=perform_update, args=(version, digest), daemon=True)
    t.start()
    return 202, {
        "accepted": True,
        "state": "running",
        "step": "queued",
        "target_version": version,
        "message": f"{version} yenilənməsi növbəyə alındı.",
    }


class UpdaterHandler(socketserver.StreamRequestHandler):
    def handle(self):
        raw = self.rfile.readline(8192)
        if not raw:
            return
        try:
            payload = json.loads(raw.decode("utf-8"))
        except Exception:
            code, body = 400, {"error": "JSON parse xətası."}
        else:
            code, body = handle_request(payload)
        resp = json.dumps({"http_status": code, "body": body}, ensure_ascii=False) + "\n"
        self.wfile.write(resp.encode("utf-8"))
        self.wfile.flush()


if hasattr(socketserver, "UnixStreamServer"):
    class UnixUpdaterServer(socketserver.ThreadingMixIn, socketserver.UnixStreamServer):
        daemon_threads = True
else:
    UnixUpdaterServer = None


def serve():
    if not get_secret():
        print("[ERROR] MD_UPDATE_SECRET env var must be set.", file=sys.stderr)
        sys.exit(1)
    control_dir = get_control_dir()
    control_dir.mkdir(parents=True, exist_ok=True)
    os.chmod(control_dir, 0o711)
    sock_path = get_socket_path()
    if sock_path.exists():
        sock_path.unlink()
    if not get_status_path().exists():
        save_status(load_status())
    server = UnixUpdaterServer(str(sock_path), UpdaterHandler)
    os.chmod(sock_path, 0o600)
    print(f"[INFO] mdupdate listening on {sock_path}", flush=True)
    try:
        server.serve_forever()
    finally:
        server.server_close()
        if sock_path.exists():
            sock_path.unlink()


if __name__ == "__main__":
    serve()
