"""Narrowly scoped, authenticated host updater for MasterDeploy.

Listens on a Unix domain socket (default: /data/mdupdate/control/control.sock).
The web container NEVER receives /var/run/docker.sock or shell execution access.
Only fixed repository GHCR digest-verified upgrades with backup and auto-rollback
are permitted.
"""

import base64
import hmac
import ipaddress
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
SUFFIX_RE = re.compile(r"^[a-z0-9-]+(?:\.[a-z0-9-]+)+$")
ALLOWED_ACTIONS = {"status", "update", "wireguard_install", "wireguard_status", "gateway_status", "gateway_install", "gateway_funnel_login"}
ALLOWED_GATEWAY_MODES = {"funnel", "direct"}
TAILSCALE_AUTH_URL_RE = re.compile(r"^https://login\.tailscale\.com/[A-Za-z0-9_./?=&-]+$")
FIXED_NGINX_IMAGE = "nginx:stable-alpine"
FIXED_TAILSCALE_IMAGE = "tailscale/tailscale:stable"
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
GATEWAY_RUNNING = False


def get_gateway_status_path():
    return get_control_dir() / "gateway_status.json"


def load_gateway_status():
    path = get_gateway_status_path()
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
        if isinstance(data, dict):
            return data
    except (OSError, ValueError):
        pass
    return {
        "state": "not_installed",
        "step": "idle",
        "mode": None,
        "suffix": "",
        "message": "MasterGateway host komponentləri hələ quraşdırılmayıb.",
        "port_conflicts": [],
        "funnel_login_url": None,
        "checks": {},
        "updated_at": utc_now(),
    }


def save_gateway_status(status):
    status["updated_at"] = utc_now()
    atomic_write_json(get_gateway_status_path(), status, mode=0o644)
    return status


def detect_port_holders():
    """Return dict {80: holder_name, 443: holder_name} for non-mdhttps listeners."""
    conflicts = {}
    proc = run_cmd(["ss", "-tlnp"], timeout=8, check=False)
    if proc.returncode == 0 and proc.stdout:
        for port in (80, 443):
            for line in proc.stdout.splitlines():
                if not re.search(rf"(?::|\]){port}\s", line):
                    continue
                holder = "existing-service"
                m = re.search(r'\("([^"]+)"', line)
                if m:
                    holder = m.group(1)
                conflicts[port] = holder
                break
    # Exclude mdhttps if it already owns the port
    mdhttps_proc = run_cmd(["docker", "inspect", "--format", "{{json .NetworkSettings.Ports}}", "mdhttps"], timeout=8, check=False)
    if mdhttps_proc.returncode == 0 and mdhttps_proc.stdout.strip():
        try:
            ports_obj = json.loads(mdhttps_proc.stdout) or {}
            for p in (80, 443):
                if ports_obj.get(f"{p}/tcp"):
                    conflicts.pop(p, None)
        except ValueError:
            pass
    return conflicts


def read_mdpublic_suffix():
    env_path = Path(os.environ.get("MD_PUBLIC_ENV_PATH", "/etc/mdpublic.env"))
    try:
        for line in env_path.read_text(encoding="utf-8").splitlines():
            if line.startswith("MD_PUBLIC_SUFFIX="):
                val = line.split("=", 1)[1].strip().strip("\"'")
                if SUFFIX_RE.fullmatch(val):
                    return val
    except OSError:
        pass
    rep_path = Path("/data/mdpublic/report/status.json")
    try:
        data = json.loads(rep_path.read_text(encoding="utf-8"))
        val = str(data.get("suffix") or "").strip()
        if SUFFIX_RE.fullmatch(val):
            return val
    except (OSError, ValueError):
        pass
    return ""


def collect_gateway_status():
    saved = load_gateway_status()
    docker_ok = run_cmd(["docker", "info", "--format", "{{.ServerVersion}}"], timeout=8, check=False).returncode == 0
    md_vpn_ok = run_cmd(["docker", "network", "inspect", "md-vpn"], timeout=8, check=False).returncode == 0
    mdpublic_svc = run_cmd(["systemctl", "is-active", "mdpublic.service"], timeout=8, check=False).stdout.strip() == "active"
    mdhttps_state = run_cmd(["docker", "inspect", "--format", "{{.State.Status}}", "mdhttps"], timeout=8, check=False).stdout.strip()
    mdhttps_ok = mdhttps_state == "running"
    md_links_state = run_cmd(["docker", "inspect", "--format", "{{.State.Status}}", "md-links"], timeout=8, check=False).stdout.strip()
    md_links_ok = md_links_state == "running"
    report_ok = Path("/data/mdpublic/report/status.json").is_file()
    funnel_enabled = Path("/data/mdpublic/funnel.enabled").is_file()
    suffix = read_mdpublic_suffix()

    ts_logged_in = False
    if md_links_ok:
        ts_proc = run_cmd(["docker", "exec", "md-links", "tailscale", "status", "--json"], timeout=8, check=False)
        if ts_proc.returncode == 0:
            try:
                ts_logged_in = json.loads(ts_proc.stdout).get("BackendState") == "Running"
            except ValueError:
                ts_logged_in = False

    conflicts = detect_port_holders()
    conflict_ports = sorted(conflicts.keys())
    checks = {
        "docker": docker_ok,
        "host_helper": True,
        "md_vpn_network": md_vpn_ok,
        "mdpublic_service": mdpublic_svc,
        "mdhttps_container": mdhttps_ok,
        "md_links_container": md_links_ok,
        "report_status_json": report_ok,
        "port_80_free": 80 not in conflicts,
        "port_443_free": 443 not in conflicts,
        "tailscale_logged_in": ts_logged_in,
    }

    if GATEWAY_RUNNING:
        state = "installing"
        msg = saved.get("message") or "MasterGateway quraşdırılır..."
    elif saved.get("state") == "failed" and not (mdpublic_svc and mdhttps_ok):
        state = "failed"
        msg = saved.get("message") or "Quraşdırma uğursuz oldu."
    elif md_links_ok and funnel_enabled and not ts_logged_in:
        state = "provider_login_required"
        msg = "Tailscale Funnel girişi tələb olunur. Aşağıdakı düymə ilə giriş linkini yaradın."
    elif mdpublic_svc and mdhttps_ok and report_ok and (
        (funnel_enabled and ts_logged_in) or (not funnel_enabled and bool(suffix))
    ):
        state = "ready"
        msg = "MasterGateway ictimai HTTPS istifadəyə hazırdır."
    elif conflict_ports and not funnel_enabled:
        holders = ", ".join(f":{p} ({conflicts[p]})" for p in conflict_ports)
        state = "blocked"
        msg = f"Port konflikti: {holders}. Mövcud servis (məs. Caddy) qorunur — Tailscale Funnel rejimini seçin."
    else:
        state = "not_installed"
        msg = "MasterGateway host komponentləri hələ tam quraşdırılmayıb."

    return {
        "state": state,
        "runtime_state": state,
        "step": saved.get("step", "idle"),
        "mode": saved.get("mode") or ("funnel" if funnel_enabled else None),
        "suffix": suffix,
        "message": msg,
        "port_conflicts": conflict_ports,
        "port_conflict_details": conflicts,
        "funnel_login_url": saved.get("funnel_login_url") if not ts_logged_in else None,
        "checks": checks,
        "updated_at": utc_now(),
    }


def _install_mdpublic_unit():
    unit = """[Unit]
Description=MasterGateway HTTPS publisher
After=docker.service
Requires=docker.service

[Service]
Type=simple
EnvironmentFile=/etc/mdpublic.env
ExecStart=/usr/bin/python3 -B /data/mdpublic/controller.py
Restart=always
RestartSec=3

[Install]
WantedBy=multi-user.target
"""
    unit_path = Path("/etc/systemd/system/mdpublic.service")
    unit_path.write_text(unit, encoding="utf-8")
    os.chmod(unit_path, 0o644)


def _rollback_gateway_resources(created_containers, created_network):
    for name in reversed(created_containers):
        run_cmd(["docker", "rm", "-f", name], timeout=20, check=False)
    if created_network:
        run_cmd(["docker", "network", "rm", "md-vpn"], timeout=15, check=False)


def perform_gateway_install(mode, suffix):
    global GATEWAY_RUNNING
    created_containers = []
    created_network = False
    status = {
        "state": "installing",
        "step": "checking_deps",
        "mode": mode,
        "suffix": suffix or "",
        "message": "Asılılıqlar və port konfliktləri yoxlanılır...",
        "port_conflicts": [],
        "funnel_login_url": None,
        "checks": {},
    }
    save_gateway_status(status)

    try:
        if run_cmd(["docker", "info", "--format", "{{.ServerVersion}}"], timeout=8, check=False).returncode != 0:
            raise RuntimeError("Docker daemon əlçatmazdır.")

        conflicts = detect_port_holders()
        if mode == "direct" and conflicts:
            holders = ", ".join(f":{p} ({conflicts[p]})" for p in sorted(conflicts))
            status.update(
                state="blocked",
                step="blocked",
                port_conflicts=sorted(conflicts),
                message=f"Birbaşa HTTPS bloklandı — portlar artıq tutulub: {holders}. Mövcud Caddy/servis toxunulmadan saxlanıldı; Tailscale Funnel rejimini seçin.",
            )
            save_gateway_status(status)
            return

        status.update(step="creating_network", message="md-vpn Docker şəbəkəsi hazırlanır...")
        save_gateway_status(status)
        if run_cmd(["docker", "network", "inspect", "md-vpn"], timeout=10, check=False).returncode != 0:
            run_cmd(["docker", "network", "create", "md-vpn"], timeout=20)
            created_network = True

        status.update(step="configuring_mdpublic", message="mdpublic xidməti və qovluqlar hazırlanır...")
        save_gateway_status(status)
        for d in (
            Path("/data/mdpublic/report"),
            Path("/data/mdhttps/public-routes"),
            Path("/data/mdhttps/tunnels"),
            Path("/data/md-links"),
        ):
            d.mkdir(parents=True, exist_ok=True)

        assets_dir = Path(os.environ.get("MD_GATEWAY_ASSETS_DIR", "/data/mdupdate/gateway-assets"))
        for fname in ("controller.py", "funnel.py", "remote.py", "site.template"):
            src = assets_dir / fname
            dst = Path("/data/mdpublic") / fname
            if src.is_file():
                dst.write_text(src.read_text(encoding="utf-8"), encoding="utf-8")
                os.chmod(dst, 0o600)
            elif not dst.is_file():
                raise RuntimeError(f"Tələb olunan gateway faylı tapılmadı: {fname}")

        resolved_suffix = suffix or read_mdpublic_suffix() or "local.invalid"
        env_path = Path(os.environ.get("MD_PUBLIC_ENV_PATH", "/etc/mdpublic.env"))
        env_path.parent.mkdir(parents=True, exist_ok=True)
        env_path.write_text(f"MD_PUBLIC_SUFFIX={resolved_suffix}\n", encoding="utf-8")
        os.chmod(env_path, 0o600)
        status["suffix"] = resolved_suffix

        funnel_flag = Path("/data/mdpublic/funnel.enabled")
        if mode == "funnel":
            funnel_flag.write_text("", encoding="utf-8")
            os.chmod(funnel_flag, 0o600)
        elif funnel_flag.exists():
            funnel_flag.unlink()

        status.update(step="configuring_mdhttps", message="mdhttps (nginx) konteyneri hazırlanır...")
        save_gateway_status(status)
        if run_cmd(["docker", "inspect", "mdhttps"], timeout=10, check=False).returncode != 0:
            args = [
                "docker", "run", "-d",
                "--name", "mdhttps",
                "--restart", "unless-stopped",
                "--network", "md-vpn",
                "-v", "/data/mdhttps:/etc/letsencrypt",
            ]
            if mode == "direct":
                args.extend(["-p", "80:80", "-p", "443:443"])
            args.append(FIXED_NGINX_IMAGE)
            run_cmd(args, timeout=180)
            created_containers.append("mdhttps")

        if mode == "funnel":
            status.update(step="configuring_mdlinks", message="Tailscale Funnel (md-links) konteyneri hazırlanır...")
            save_gateway_status(status)
            if run_cmd(["docker", "inspect", "md-links"], timeout=10, check=False).returncode != 0:
                run_cmd(
                    [
                        "docker", "run", "-d",
                        "--name", "md-links",
                        "--restart", "unless-stopped",
                        "--network", "container:mdhttps",
                        "--cap-add", "NET_ADMIN",
                        "--device", "/dev/net/tun:/dev/net/tun",
                        "-v", "/data/md-links:/var/lib/tailscale",
                        "-e", "TS_STATE_DIR=/var/lib/tailscale",
                        FIXED_TAILSCALE_IMAGE,
                    ],
                    timeout=180,
                )
                created_containers.append("md-links")

        _install_mdpublic_unit()
        run_cmd(["systemctl", "daemon-reload"], timeout=20)
        run_cmd(["systemctl", "enable", "--now", "mdpublic.service"], timeout=20)

        status.update(step="verifying", message="MasterGateway statusu yoxlanılır...")
        save_gateway_status(status)
        final = collect_gateway_status()
        status.update(final)
        status["mode"] = mode
        if mode == "funnel" and not final["checks"].get("tailscale_logged_in"):
            status.update(
                state="provider_login_required",
                step="provider_login_required",
                message="Caddy/80/443 qorundu. İndi Tailscale girişini tamamlayın.",
            )
        save_gateway_status(status)
    except Exception as exc:
        _rollback_gateway_resources(created_containers, created_network)
        status.update(
            state="failed",
            step="failed",
            message=f"Quraşdırma uğursuz oldu (yeni resurslar geri alındı): {mask_text(exc)}",
        )
        save_gateway_status(status)
    finally:
        with STATE_LOCK:
            GATEWAY_RUNNING = False


def handle_gateway_funnel_login():
    if run_cmd(["docker", "inspect", "md-links"], timeout=8, check=False).returncode != 0:
        return 409, {"error": "md-links konteyneri mövcud deyil. Əvvəlcə Tailscale Funnel quraşdırılmasını başladın."}
    proc = run_cmd(
        ["docker", "exec", "md-links", "tailscale", "up", "--qr=false", "--accept-routes=false"],
        timeout=15,
        check=False,
    )
    combined = (proc.stdout or "") + "\n" + (proc.stderr or "")
    m = re.search(r"https://login\.tailscale\.com/[A-Za-z0-9_./?=&-]+", combined)
    auth_url = m.group(0) if m and TAILSCALE_AUTH_URL_RE.fullmatch(m.group(0)) else None
    saved = load_gateway_status()
    if auth_url:
        saved.update(
            state="provider_login_required",
            step="provider_login_required",
            funnel_login_url=auth_url,
            message="Aşağıdakı linklə Tailscale hesabınıza daxil olun, sonra statusu yeniləyin.",
        )
        save_gateway_status(saved)
        return 200, {"state": "provider_login_required", "auth_url": auth_url, "message": saved["message"]}
    st = collect_gateway_status()
    if st["checks"].get("tailscale_logged_in"):
        return 200, {"state": "ready", "auth_url": None, "message": "Tailscale artıq qoşuludur."}
    return 502, {"error": "Tailscale giriş linki alına bilmədi."}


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


WG_IMAGE = FIXED_IMAGE + "@sha256:1fb6224f1730d404d4f9e543d078c6fae6d224f662fe56c0de595a5e96ead34a"
WG_RUNNING = False
WG_ERROR = ""


def install_wireguard(endpoint):
    global WG_RUNNING, WG_ERROR
    step = "MasterDeploy konteynerini yoxlayın."
    try:
        info = json.loads(run_cmd(["docker", "inspect", FIXED_CONTAINER]).stdout)[0]
        if not any(m.get("Source")=="/data/mdwg/control" and m.get("Destination")=="/run/mdwg"
                   for m in info["Mounts"]):
            step = "Paneldə /run/mdwg qoşulmayıb. Host quraşdırmasını yeniləyin."
            raise RuntimeError()
        base = Path("/data/mdwg")
        for folder in ("control", "state"):
            (base/folder).mkdir(mode=0o700, parents=True, exist_ok=True)
        step = "md-vpn şəbəkəsi qurulmadı."
        if "md-vpn" not in info["NetworkSettings"]["Networks"]:
            if run_cmd(["docker","network","inspect","md-vpn"],check=False).returncode:
                run_cmd(["docker","network","create","md-vpn"])
            run_cmd(["docker","network","connect","md-vpn",FIXED_CONTAINER])
        prior = run_cmd(["docker","container","inspect","mdwg"],check=False)
        if prior.returncode:
            step = "GHCR-dən WireGuard paketi endirilmədi."
            run_cmd(["docker","pull",WG_IMAGE])
            step = "mdwg başlamadı. UDP 51820 portunu yoxlayın."
            run_cmd(["docker","run","-d","--name","mdwg","--restart","unless-stopped",
                     "--network","md-vpn","--cap-add","NET_ADMIN","--security-opt","no-new-privileges",
                     "-p","51820:51820/udp","-e","WG_ENDPOINT="+endpoint,
                     "-v","/data/mdwg/state:/state","-v","/data/mdwg/control:/run/mdwg",WG_IMAGE])
        else:
            step = "mdwg adı başqa konteynerə aiddir. Hostu yoxlayın."
            existing=json.loads(prior.stdout)[0]
            if existing["Config"]["Image"]!=WG_IMAGE:
                raise RuntimeError()
            step = "mdwg yenidən başlamadı."
            run_cmd(["docker","restart","mdwg"])
        step = "WireGuard xidməti cavab vermir. docker logs mdwg jurnalını yoxlayın."
        for _ in range(30):
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
                client.settimeout(15)
                try:
                    client.connect(str(base/"control/control.sock"))
                except OSError:
                    time.sleep(.5)
                    continue
                step = "WireGuard başlamadı. Linux kernel modulunu və NET_ADMIN icazəsini yoxlayın."
                client.sendall(b'{"op":"install"}\n')
                if not json.loads(client.makefile("rb").read(4096)).get("ok"):
                    raise RuntimeError()
                return
        raise RuntimeError()
    except Exception:
        WG_ERROR = step
    finally:
        with STATE_LOCK:
            WG_RUNNING = False


def handle_request(payload):
    global UPDATE_RUNNING, GATEWAY_RUNNING, WG_RUNNING, WG_ERROR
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

    if action == "wireguard_status":
        if set(payload) != {"action","auth"}:
            return 400, {"error":"Yanlış sorğu"}
        return 200, {"state":"installing" if WG_RUNNING else "failed" if WG_ERROR else "not_installed",
                     "message":WG_ERROR}
    if action == "wireguard_install":
        if set(payload) != {"action","auth","endpoint"} or not isinstance(payload["endpoint"],str):
            return 400, {"error":"IPv4 tələb olunur"}
        try:
            ip=ipaddress.IPv4Address(payload["endpoint"])
            if ip.is_unspecified or ip.is_multicast or ip.is_loopback or ip.is_reserved:
                raise ValueError()
        except ValueError:
            return 400, {"error":"IPv4 yanlışdır"}
        with STATE_LOCK:
            if UPDATE_RUNNING or GATEWAY_RUNNING or WG_RUNNING:
                return 409, {"error":"Əməliyyat davam edir"}
            WG_RUNNING=True
            WG_ERROR=""
        threading.Thread(target=install_wireguard,args=(str(ip),),daemon=True).start()
        return 202, {"state":"installing"}

    if action == "gateway_status":
        if not set(payload.keys()).issubset({"action", "auth"}):
            return 400, {"error": "İcazə verilməyən sorğu sahəsi."}
        return 200, collect_gateway_status()

    if action == "gateway_funnel_login":
        if not set(payload.keys()).issubset({"action", "auth"}):
            return 400, {"error": "İcazə verilməyən sorğu sahəsi."}
        return handle_gateway_funnel_login()

    if action == "gateway_install":
        if not set(payload.keys()).issubset({"action", "auth", "mode", "suffix"}):
            return 400, {"error": "İcazə verilməyən sorğu sahəsi."}
        mode = payload.get("mode", "funnel")
        if mode not in ALLOWED_GATEWAY_MODES:
            return 400, {"error": "Yolverilməz rejim (yalnız funnel və ya direct)."}
        suffix = payload.get("suffix")
        if suffix is not None and suffix != "":
            if not isinstance(suffix, str) or not SUFFIX_RE.fullmatch(suffix.strip()):
                return 400, {"error": "Yolverilməz suffix formatı."}
            suffix = suffix.strip().lower()
        else:
            suffix = None
        with STATE_LOCK:
            if GATEWAY_RUNNING or WG_RUNNING:
                return 409, {"error": "Artıq MasterGateway quraşdırması gedir.", "status": load_gateway_status()}
            GATEWAY_RUNNING = True
        threading.Thread(target=perform_gateway_install, args=(mode, suffix), daemon=True).start()
        return 202, {
            "accepted": True,
            "state": "installing",
            "step": "checking_deps",
            "mode": mode,
            "message": "MasterGateway quraşdırılması növbəyə alındı.",
        }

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
        if UPDATE_RUNNING or WG_RUNNING:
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
