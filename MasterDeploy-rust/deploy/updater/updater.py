"""Narrowly scoped, authenticated host updater for MasterDeploy.

Listens on a Unix domain socket (default: /data/mdupdate/control/control.sock).
The web container NEVER receives /var/run/docker.sock or shell execution access.
Only fixed repository GHCR digest-verified upgrades with backup and auto-rollback
are permitted.
"""

import base64
import hmac
import hashlib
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
UPDATER_VERSION = "2.2.0"
VERSION_RE = re.compile(r"^v\d+\.\d+\.\d+$")
DIGEST_RE = re.compile(r"^sha256:[0-9a-f]{64}$")
SUFFIX_RE = re.compile(r"^[a-z0-9-]+(?:\.[a-z0-9-]+)+$")
ALLOWED_ACTIONS = {
    "status",
    "update",
    "wireguard_install",
    "wireguard_status",
    "gateway_status",
    "gateway_install",
    "gateway_repair",
    "gateway_uninstall",
    "gateway_funnel_login",
    "gateway_funnel_setup",
}
CAPABILITIES = sorted(ALLOWED_ACTIONS)
ALLOWED_GATEWAY_MODES = {"funnel", "direct"}
TAILSCALE_AUTH_URL_RE = re.compile(r"^https://login\.tailscale\.com/[A-Za-z0-9_./?=&-]+$")
FUNNEL_PORTS = {443: 19443, 8443: 19444, 10000: 19445}
REQUIRED_GATEWAY_ASSETS = ("controller.py", "funnel.py", "remote.py", "host_bridge.py", "site.template", "include.conf")
ACTIVE_CONF_IN_CONTAINER = "/etc/letsencrypt/public-routes/active.conf"
INCLUDE_CONF_IN_CONTAINER = "/etc/nginx/conf.d/mdpublic.conf"
FIXED_NGINX_IMAGE = "nginx:stable-alpine"
FIXED_TAILSCALE_IMAGE = "tailscale/tailscale:stable"
REPORT_MAX_AGE_SECS = 90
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


def _split_edge():
    return Path("/data/mdpublic/split-edge").is_file()


def _is_funnel_enabled():
    try:
        return Path("/data/mdpublic/funnel.enabled").is_file()
    except OSError:
        return False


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
    if status.get("state") in ("installing", "uninstalling") and status.get("message"):
        events = status.setdefault("events", [])
        if not events or events[-1] != status["message"]:
            events.append(status["message"])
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


def _valid_ipv4(val):
    try:
        ip = ipaddress.IPv4Address(str(val).strip())
        if ip.is_unspecified or ip.is_multicast:
            return ""
        return str(ip)
    except ValueError:
        return ""


def _discover_network_gateway(net_name="md-vpn"):
    proc = run_cmd(["docker", "network", "inspect", net_name, "--format", "{{json .IPAM.Config}}"], timeout=8, check=False)
    if proc.returncode == 0 and proc.stdout.strip():
        try:
            for item in (json.loads(proc.stdout) or []):
                gw = _valid_ipv4((item or {}).get("Gateway", ""))
                if gw:
                    return gw
        except ValueError:
            pass
    return ""


def _discover_container_ip(container, net_name="md-vpn"):
    proc = run_cmd(["docker", "inspect", container, "--format", "{{json .NetworkSettings.Networks}}"], timeout=8, check=False)
    if proc.returncode == 0 and proc.stdout.strip():
        try:
            nets = json.loads(proc.stdout) or {}
            if not isinstance(nets, dict):
                return ""
            if net_name in nets:
                ip = _valid_ipv4((nets[net_name] or {}).get("IPAddress", ""))
                if ip:
                    return ip
            for cfg in nets.values():
                ip = _valid_ipv4((cfg or {}).get("IPAddress", ""))
                if ip:
                    return ip
        except ValueError:
            pass
    return ""


def _read_tailscale_status():
    try:
        proc = run_cmd(["docker", "exec", "md-links", "tailscale", "status", "--json"], timeout=8, check=False)
    except subprocess.TimeoutExpired:
        # A cold daemon can still be starting. Never mark it ready on timeout.
        return {}
    if proc.returncode != 0 or not proc.stdout.strip():
        return {}
    try:
        data = json.loads(proc.stdout)
        return data if isinstance(data, dict) else {}
    except ValueError:
        return {}


def _tailscale_dns_name(ts_status):
    dns = str((ts_status.get("Self") or {}).get("DNSName") or "").rstrip(".").lower()
    if ts_status.get("BackendState") != "Running":
        return ""
    if not re.fullmatch(r"[a-z0-9-]+\.[a-z0-9-]+\.ts\.net", dns):
        return ""
    return dns


def _read_active_funnel_slots(dns_name):
    if not dns_name:
        return []
    proc = run_cmd(["docker", "exec", "md-links", "tailscale", "funnel", "status", "--json"], timeout=8, check=False)
    if proc.returncode != 0 or not proc.stdout.strip():
        return []
    try:
        cfg = json.loads(proc.stdout) or {}
    except ValueError:
        return []
    active = []
    for port, backend in sorted(FUNNEL_PORTS.items()):
        key = f"{dns_name}:{port}"
        proxy = (((cfg.get("Web") or {}).get(key) or {}).get("Handlers") or {}).get("/", {}).get("Proxy", "")
        if (cfg.get("AllowFunnel") or {}).get(key) is True and proxy.rstrip("/") == f"http://127.0.0.1:{backend}":
            active.append(port)
    return active


def _extract_tailscale_url(text):
    m = re.search(r"https://login\.tailscale\.com/[A-Za-z0-9_./?=&-]+", text or "")
    if m and TAILSCALE_AUTH_URL_RE.fullmatch(m.group(0)):
        return m.group(0)
    return None


def configure_tailscale_funnel():
    """Configure Tailscale Funnel backends (never binds host :80/:443)."""
    if run_cmd(["docker", "inspect", "--format", "{{.State.Status}}", "md-links"], timeout=8, check=False).stdout.strip() != "running":
        return {"ok": False, "slots": [], "enable_url": None, "message": "md-links konteyneri işləmir."}
    ts_status = _read_tailscale_status()
    dns = _tailscale_dns_name(ts_status)
    if not dns:
        auth_url = ts_status.get("AuthURL")
        safe_url = auth_url if isinstance(auth_url, str) and TAILSCALE_AUTH_URL_RE.fullmatch(auth_url) else None
        return {"ok": False, "slots": [], "enable_url": safe_url, "message": "Tailscale hesabı hələ aktiv deyil."}

    existing_slots = set(_read_active_funnel_slots(dns))
    enable_url = None
    last_err = ""
    for port, backend in sorted(FUNNEL_PORTS.items()):
        if port in existing_slots:
            continue
        proc = run_cmd(
            ["docker", "exec", "md-links", "tailscale", "funnel", "--bg", f"--https={port}", f"http://127.0.0.1:{backend}"],
            timeout=15,
            check=False,
        )
        if proc.returncode != 0:
            combined = (proc.stdout or "") + "\n" + (proc.stderr or "")
            url = _extract_tailscale_url(combined)
            if url:
                enable_url = url
                break
            last_err = mask_text(combined.strip())
    verified_slots = _read_active_funnel_slots(dns)
    if verified_slots:
        return {"ok": True, "slots": verified_slots, "dns": dns, "enable_url": None, "message": f"Tailscale Funnel aktivdir (portlar: {', '.join(map(str, verified_slots))})."}
    if enable_url:
        return {"ok": False, "slots": [], "dns": dns, "enable_url": enable_url, "message": "Tailscale tailnet ayarlarında Funnel icazəsini aktivləşdirin."}
    return {"ok": False, "slots": [], "dns": dns, "enable_url": None, "message": last_err or "Tailscale Funnel konfiqurasiya edilə bilmədi."}


def _check_nginx_config_loaded():
    insp = run_cmd(["docker", "inspect", "mdhttps"], timeout=8, check=False)
    if insp.returncode != 0 or not insp.stdout.strip():
        return False, False
    has_include_mount = False
    try:
        info = json.loads(insp.stdout)[0]
        mounts = info.get("Mounts") or []
        has_cert_mount = any(m.get("Destination") == "/etc/letsencrypt" for m in mounts)
        has_include_mount = any(
            m.get("Destination") in (INCLUDE_CONF_IN_CONTAINER, "/etc/nginx/conf.d/default.conf")
            for m in mounts
        )
        if not (has_cert_mount and has_include_mount):
            return False, False
    except (ValueError, IndexError, KeyError):
        return False, False
    t_proc = run_cmd(["docker", "exec", "mdhttps", "nginx", "-t"], timeout=10, check=False)
    if t_proc.returncode != 0:
        return True, False
    dump_proc = run_cmd(["docker", "exec", "mdhttps", "nginx", "-T"], timeout=12, check=False)
    if dump_proc.returncode != 0:
        return True, False
    return True, (ACTIVE_CONF_IN_CONTAINER in (dump_proc.stdout or ""))


def _check_report_fresh():
    rep_path = Path("/data/mdpublic/report/status.json")
    try:
        data = json.loads(rep_path.read_text(encoding="utf-8"))
        ts = data.get("time")
        fresh = isinstance(ts, (int, float)) and abs(time.time() - float(ts)) < REPORT_MAX_AGE_SECS
        return True, fresh, data
    except (OSError, ValueError):
        return False, False, {}


def _check_masterdeploy_gateway_wiring(mdhttps_ip):
    insp = run_cmd(["docker", "inspect", FIXED_CONTAINER], timeout=8, check=False)
    if insp.returncode != 0 or not insp.stdout.strip():
        return False, False
    try:
        info = json.loads(insp.stdout)[0]
        mounts = info.get("Mounts") or []
        has_report_mount = any(m.get("Destination") == "/run/mdpublic" for m in mounts)
        env_list = (info.get("Config") or {}).get("Env") or []
        trusted_val = ""
        for item in env_list:
            if item.startswith("MASTERDEPLOY_TRUSTED_PROXIES="):
                trusted_val = item.split("=", 1)[1]
                break
        trusted_ips = {x.strip() for x in trusted_val.split(",") if x.strip()}
        proxy_ok = bool(mdhttps_ip) and (mdhttps_ip in trusted_ips)
        if not proxy_ok and mdhttps_ip and "MD_GATEWAY_PEER_FILE=1" in env_list and has_report_mount:
            try:
                ts, peer = Path("/data/mdpublic/report/nginx-peer").read_text().split(" ", 1)
                proxy_ok = peer == mdhttps_ip and 0 <= time.time() - int(ts) < REPORT_MAX_AGE_SECS
            except (OSError, ValueError):
                pass
        return has_report_mount, proxy_ok
    except (ValueError, IndexError, KeyError):
        return False, False


def _detect_mdhttps_has_host_ports():
    mdhttps_proc = run_cmd(["docker", "inspect", "--format", "{{json .NetworkSettings.Ports}}", "mdhttps"], timeout=8, check=False)
    if mdhttps_proc.returncode == 0 and mdhttps_proc.stdout.strip():
        try:
            ports_obj = json.loads(mdhttps_proc.stdout) or {}
            return {p for p in (80, 443) if ports_obj.get(f"{p}/tcp")}
        except ValueError:
            pass
    return set()


def _prepare_gateway_traversal(root):
    # Workers can traverse these two directories, never list their contents.
    result = run_cmd(["docker", "exec", "mdhttps", "id", "-g", "nginx"], timeout=10)
    gid = int(result.stdout.strip())
    if not 0 < gid < 4294967295:
        raise RuntimeError("Invalid nginx worker group")
    for directory in (root, root / "tunnels"):
        fd = os.open(directory, os.O_DIRECTORY | os.O_NOFOLLOW | os.O_RDONLY)
        try:
            if os.fstat(fd).st_uid != 0:
                raise RuntimeError("Gateway directory must be owned by root")
            os.fchown(fd, -1, gid)
            os.fchmod(fd, 0o710)
        finally:
            os.close(fd)


def _write_mdpublic_env(resolved_suffix):
    env_path = Path(os.environ.get("MD_PUBLIC_ENV_PATH", "/etc/mdpublic.env"))
    env_path.parent.mkdir(parents=True, exist_ok=True)
    lines = [
        f"MD_PUBLIC_SUFFIX={resolved_suffix}",
        "MD_VPN_NETWORK=md-vpn",
        "MD_LOOPBACK_BRIDGE=1",
        "MD_GATEWAY_AUTOREPAIR=1",
    ]
    gw = _discover_network_gateway("md-vpn")
    if gw:
        lines.append(f"MD_BRIDGE_GATEWAY={gw}")
    mdhttps_ip = _discover_container_ip("mdhttps", "md-vpn")
    if mdhttps_ip:
        lines.append(f"MD_NGINX_IP={mdhttps_ip}")
    md_ip = _discover_container_ip(FIXED_CONTAINER, "md-vpn")
    if md_ip:
        lines.append(f"MD_CONTROL_URL=http://{md_ip}:3000")
    # Preserve optional demo sample endpoints dynamically (zero hardcoded IPs)
    demo_env = {}
    insp = run_cmd(["docker", "inspect", FIXED_CONTAINER], timeout=8, check=False)
    if insp.returncode == 0 and insp.stdout.strip():
        try:
            for item in (json.loads(insp.stdout)[0].get("Config") or {}).get("Env") or []:
                if item.startswith(("MD_DEMO_PRIMARY=", "MD_DEMO_BACKUP=", "MD_DEMO_HOST=")):
                    k, v = item.split("=", 1)
                    if v.strip():
                        demo_env[k] = v.strip()
        except (ValueError, IndexError, KeyError):
            pass
    if "MD_DEMO_PRIMARY" not in demo_env:
        p_ip = _discover_container_ip("md-demo-11", "md-demo")
        if p_ip:
            demo_env["MD_DEMO_PRIMARY"] = f"{p_ip}:8080"
    if "MD_DEMO_BACKUP" not in demo_env:
        b_ip = _discover_container_ip("md-demo-12", "md-demo")
        if b_ip:
            demo_env["MD_DEMO_BACKUP"] = f"{b_ip}:8080"
    for k in ("MD_DEMO_PRIMARY", "MD_DEMO_BACKUP", "MD_DEMO_HOST"):
        if k in demo_env:
            lines.append(f"{k}={demo_env[k]}")
    env_path.write_text("\n".join(lines) + "\n", encoding="utf-8")
    os.chmod(env_path, 0o600)


def collect_gateway_status():
    saved = load_gateway_status()
    docker_ok = run_cmd(["docker", "info", "--format", "{{.ServerVersion}}"], timeout=25, check=False).returncode == 0
    md_vpn_ok = run_cmd(["docker", "network", "inspect", "md-vpn"], timeout=25, check=False).returncode == 0
    mdpublic_svc = run_cmd(["systemctl", "is-active", "mdpublic.service"], timeout=25, check=False).stdout.strip() == "active"
    mdhttps_state = run_cmd(["docker", "inspect", "--format", "{{.State.Status}}", "mdhttps"], timeout=25, check=False).stdout.strip()
    mdhttps_ok = mdhttps_state == "running"
    nginx_mounts_ok, nginx_config_loaded = _check_nginx_config_loaded() if mdhttps_ok else (False, False)
    md_links_state = run_cmd(["docker", "inspect", "--format", "{{.State.Status}}", "md-links"], timeout=25, check=False).stdout.strip()
    md_links_ok = md_links_state == "running"
    report_ok, report_fresh, _report_data = _check_report_fresh()
    funnel_enabled = _is_funnel_enabled()
    suffix = read_mdpublic_suffix()
    mdhttps_ip = _discover_container_ip("mdhttps", "md-vpn") if mdhttps_ok else ""
    report_mount_ok, trusted_proxy_ok = _check_masterdeploy_gateway_wiring(mdhttps_ip)

    zone = _report_data.get("cloudflare_zone") if report_ok and report_fresh else None
    split = _split_edge()
    transport = "md-edge.socket" if split else "caddy"
    cloud = bool(zone and Path("/data/mdhttps/public-routes/md-zone.sock").is_socket()
                 and run_cmd(["systemctl","is-active",transport], timeout=8, check=False).stdout.strip()=="active")
    ts_status = {}
    ts_logged_in = False
    funnel_slots = []
    if md_links_ok and not cloud and not split:
        ts_status = _read_tailscale_status()
        if not ts_status:
            raise RuntimeError("Tailscale status unavailable")
        dns = _tailscale_dns_name(ts_status)
        ts_logged_in = bool(dns)
        if ts_logged_in:
            funnel_slots = _read_active_funnel_slots(dns)
    funnel_active = bool(funnel_slots)

    conflicts = detect_port_holders()
    conflict_ports = sorted(conflicts.keys())
    checks = {
        "docker": docker_ok,
        "host_helper": True,
        "md_vpn_network": md_vpn_ok,
        "mdpublic_service": mdpublic_svc,
        "mdhttps_container": mdhttps_ok,
        "nginx_mounts": nginx_mounts_ok,
        "nginx_config_loaded": nginx_config_loaded,
        "md_links_container": md_links_ok,
        "report_status_json": report_ok,
        "report_fresh": report_fresh,
        "masterdeploy_report_mount": report_mount_ok,
        "trusted_proxy": trusted_proxy_ok,
        "port_80_free": 80 not in conflicts,
        "port_443_free": 443 not in conflicts,
        "tailscale_logged_in": ts_logged_in,
        "funnel_active": funnel_active,
        "cloudflare_origin": cloud,
        "split_edge": split,
    }

    if GATEWAY_RUNNING and saved.get("state") == "uninstalling":
        state = "uninstalling"
        msg = saved.get("message") or "MasterGateway silinir..."
    elif GATEWAY_RUNNING:
        state = "installing"
        msg = saved.get("message") or "MasterGateway quraşdırılır..."
    elif saved.get("state") == "failed" and (saved.get("step") == "uninstall_failed" or not (mdpublic_svc and mdhttps_ok and nginx_config_loaded)):
        state = "failed"
        msg = saved.get("message") or "Quraşdırma uğursuz oldu."
    elif cloud and mdpublic_svc and mdhttps_ok and nginx_config_loaded and trusted_proxy_ok and report_mount_ok:
        state = "ready"
        msg = f"Cloudflare · *.{zone} üçün Gateway hazırdır. Domeni layihədən yayımlayın."
    elif split:
        state = "failed"
        msg = "Ayrı Gateway bağlantısını, tuneli və daxili marşrut xidmətini yoxlayın."
    elif not cloud and md_links_ok and funnel_enabled and not ts_logged_in:
        state = "provider_login_required"
        msg = "Tailscale Funnel girişi tələb olunur. Aşağıdakı düymə ilə giriş linkini yaradın."
    elif not cloud and md_links_ok and funnel_enabled and ts_logged_in and not funnel_active:
        state = "funnel_setup_required"
        msg = (saved.get("message") if saved.get("step") in ("funnel_setup_required", "funnel_error") else None) or "Tailscale qoşuludur, lakin Funnel hələ aktivləşdirilməyib. 'Funnel-i aktivləşdir' düyməsini sıxın."
    elif mdpublic_svc and mdhttps_ok and nginx_config_loaded and report_ok and report_fresh and not (trusted_proxy_ok and report_mount_ok):
        state = "failed"
        msg = "Gateway ilə panel arasında etibarlı əlaqə təsdiqlənmədi. Paneli və host helper-i yeniləyin."
    elif mdpublic_svc and mdhttps_ok and nginx_config_loaded and report_ok and report_fresh and (
        (funnel_enabled and ts_logged_in and funnel_active)
        or (not funnel_enabled and bool(suffix) and not conflict_ports)
    ):
        state = "ready"
        msg = "MasterGateway ictimai HTTPS istifadəyə hazırdır."
    elif (saved.get("step") == "uninstalled" and saved.get("state") == "not_installed"
          and docker_ok and not (mdpublic_svc or mdhttps_ok or md_links_ok)):
        # Occupied ports restrict future direct installs, not completed removals.
        state = "not_installed"
        msg = saved.get("message") or "MasterGateway silindi."
    elif conflict_ports and not funnel_enabled:
        holders = ", ".join(f":{p} ({conflicts[p]})" for p in conflict_ports)
        state = "blocked"
        msg = f"Port konflikti: {holders}. Mövcud servis (məs. Caddy) qorunur — Tailscale Funnel rejimini seçin."
    elif mdhttps_ok and not nginx_config_loaded:
        state = "failed"
        msg = "mdhttps (nginx) konfiqurasiyası public-routes/active.conf faylını yükləmir. Yenidən quraşdırma tələb olunur."
    else:
        state = "not_installed"
        msg = "MasterGateway host komponentləri hələ tam quraşdırılmayıb."

    return {
        "state": state,
        "runtime_state": state,
        "updater_version": UPDATER_VERSION,
        "capabilities": CAPABILITIES,
        "events": saved.get("events", []),
        "step": saved.get("step", "idle"),
        "mode": saved.get("mode") or ("funnel" if funnel_enabled else None),
        "suffix": suffix,
        "funnel_slots": funnel_slots,
        "message": msg,
        "port_conflicts": conflict_ports,
        "port_conflict_details": conflicts,
        "funnel_login_url": (ts_status.get("AuthURL") or None) if md_links_ok and not cloud and not ts_logged_in else None,
        "funnel_enable_url": saved.get("funnel_enable_url") if (ts_logged_in and not funnel_active) else None,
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
WorkingDirectory=/data/mdpublic
EnvironmentFile=/etc/mdpublic.env
ExecStart=/usr/bin/python3 -B /data/mdpublic/controller.py
Restart=always
RestartSec=5
UMask=0077
NoNewPrivileges=true
ProtectHome=true
PrivateTmp=true
ProtectSystem=strict
ReadWritePaths=/data/mdpublic/report /data/mdhttps/public-routes /data/mdhttps/tunnels

[Install]
WantedBy=multi-user.target
"""
    unit_path = Path("/etc/systemd/system/mdpublic.service")
    unit_path.write_text(unit, encoding="utf-8")
    os.chmod(unit_path, 0o644)


def _snapshot_files(paths):
    snap = {}
    for p in paths:
        if p.is_file():
            snap[p] = (True, p.read_bytes())
        else:
            snap[p] = (False, None)
    return snap


def _restore_files(snap):
    for p, (existed, data) in snap.items():
        try:
            if existed:
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_bytes(data)
            elif p.exists():
                p.unlink()
        except OSError:
            pass


def _rollback_gateway_resources(created_containers, created_network, file_snap=None, restored_containers=None, stop_mdpublic=False):
    if stop_mdpublic:
        run_cmd(["systemctl", "disable", "--now", "mdpublic.service"], timeout=15, check=False)
    for name in reversed(created_containers):
        run_cmd(["docker", "rm", "-f", name], timeout=20, check=False)
    for orig_name, backup_name in reversed(restored_containers or []):
        run_cmd(["docker", "rm", "-f", orig_name], timeout=20, check=False)
        run_cmd(["docker", "rename", backup_name, orig_name], timeout=15, check=False)
        run_cmd(["docker", "start", orig_name], timeout=20, check=False)
    if file_snap:
        _restore_files(file_snap)
    if created_network:
        run_cmd(["docker", "network", "rm", "md-vpn"], timeout=15, check=False)


def _build_mdhttps_run_args(mode):
    args = [
        "docker", "run", "-d",
        "--name", "mdhttps",
        "--restart", "unless-stopped",
        "--network", "md-vpn",
        "--tmpfs", "/tmp:rw,nosuid,nodev,noexec,mode=1777,size=16m",
        "-v", "/data/mdhttps:/etc/letsencrypt",
        "-v", f"/data/mdpublic/include.conf:{INCLUDE_CONF_IN_CONTAINER}:ro",
    ]
    if mode == "direct":
        # The standalone ACME client temporarily owns TCP 80.
        args.extend(["-p", "443:443"])
    args.append(FIXED_NGINX_IMAGE)
    return args


def _cleanup_old_backup_containers(restored_containers):
    for _orig, backup_name in restored_containers:
        run_cmd(["docker", "rm", "-f", backup_name], timeout=20, check=False)


def perform_gateway_uninstall():
    """Stop and remove only MasterGateway-owned host services/containers.

    Never touches Caddy, system Nginx, user apps, /data/masterdeploy, or
    /data/mdhttps certificates. Leaves md-vpn intact if other containers use it.
    """
    global GATEWAY_RUNNING
    status = {
        "state": "uninstalling",
        "runtime_state": "uninstalling",
        "step": "stopping_services",
        "mode": None,
        "suffix": read_mdpublic_suffix(),
        "message": "MasterGateway host komponentləri dayandırılır...",
        "port_conflicts": [],
        "funnel_login_url": None,
        "funnel_enable_url": None,
        "checks": {},
    }
    save_gateway_status(status)
    try:
        run_cmd(["systemctl", "disable", "--now", "mdpublic.service"], timeout=20, check=False)
        for name in ("md-links", "mdhttps"):
            status.update(step="removing_" + name, message=name + " konteyneri yoxlanılır və varsa silinir…")
            save_gateway_status(status)
            if run_cmd(["docker", "inspect", name], timeout=8, check=False).returncode == 0:
                run_cmd(["docker", "rm", "-f", name], timeout=25, check=False)

        funnel_flag = Path("/data/mdpublic/funnel.enabled")
        if funnel_flag.exists():
            try:
                funnel_flag.unlink()
            except OSError:
                pass

        # Remove md-vpn only if no containers remain attached
        net_proc = run_cmd(["docker", "network", "inspect", "md-vpn", "--format", "{{json .Containers}}"], timeout=8, check=False)
        if net_proc.returncode == 0 and net_proc.stdout.strip():
            try:
                attached = json.loads(net_proc.stdout) or {}
                if not attached:
                    run_cmd(["docker", "network", "rm", "md-vpn"], timeout=15, check=False)
            except ValueError:
                pass

        final = collect_gateway_status()
        if any(final["checks"].get(k) for k in ("mdpublic_service","mdhttps_container","md_links_container")):
            raise RuntimeError("Gateway services are still active")
        final.update(
            state="not_installed",
            runtime_state="not_installed",
            step="uninstalled",
            mode=None,
            funnel_login_url=None,
            funnel_enable_url=None,
            message="MasterGateway host komponentləri silindi. Sertifikatlar (/data/mdhttps) və mövcud servislər (Caddy/80/443) qorundu.",
        )
        save_gateway_status(final)
    except Exception as exc:
        status.update(
            state="failed",
            runtime_state="failed",
            step="uninstall_failed",
            message=f"Silmə əməliyyatı uğursuz oldu: {mask_text(exc)}",
        )
        save_gateway_status(status)
    finally:
        with STATE_LOCK:
            GATEWAY_RUNNING = False


def perform_gateway_install(mode, suffix):
    global GATEWAY_RUNNING
    created_containers = []
    restored_containers = []
    created_network = False
    mdpublic_was_active = False
    mdpublic_started = False
    file_snap = {}
    status = {
        "state": "installing",
        "step": "checking_deps",
        "mode": mode,
        "suffix": suffix or "",
        "message": "Asılılıqlar və port konfliktləri yoxlanılır...",
        "port_conflicts": [],
        "funnel_login_url": None,
        "funnel_enable_url": None,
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

        mdpublic_was_active = run_cmd(["systemctl", "is-active", "mdpublic.service"], timeout=8, check=False).stdout.strip() == "active"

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

        env_path = Path(os.environ.get("MD_PUBLIC_ENV_PATH", "/etc/mdpublic.env"))
        funnel_flag = Path("/data/mdpublic/funnel.enabled")
        active_conf = Path("/data/mdhttps/public-routes/active.conf")
        unit_path = Path("/etc/systemd/system/mdpublic.service")
        snap_targets = [Path("/data/mdpublic") / f for f in REQUIRED_GATEWAY_ASSETS] + [
            env_path, funnel_flag, active_conf, unit_path,
        ]
        file_snap = _snapshot_files(snap_targets)

        assets_dir = Path(os.environ.get("MD_GATEWAY_ASSETS_DIR", "/data/mdupdate/gateway-assets"))
        for fname in REQUIRED_GATEWAY_ASSETS:
            src = assets_dir / fname
            dst = Path("/data/mdpublic") / fname
            if src.is_file():
                dst.write_text(src.read_text(encoding="utf-8"), encoding="utf-8")
                os.chmod(dst, 0o600 if fname != "include.conf" else 0o644)
            elif not dst.is_file():
                raise RuntimeError(f"Tələb olunan gateway faylı tapılmadı: {fname}")

        if not active_conf.exists():
            active_conf.write_text("", encoding="utf-8")
            os.chmod(active_conf, 0o600)

        resolved_suffix = suffix or read_mdpublic_suffix() or "local.invalid"
        status["suffix"] = resolved_suffix

        if mode == "funnel":
            funnel_flag.write_text("", encoding="utf-8")
            os.chmod(funnel_flag, 0o600)
        elif funnel_flag.exists():
            funnel_flag.unlink()

        status.update(step="configuring_mdhttps", message="mdhttps (nginx) konteyneri hazırlanır...")
        save_gateway_status(status)
        mdhttps_exists = run_cmd(["docker", "inspect", "mdhttps"], timeout=10, check=False).returncode == 0
        mdhttps_recreated = False
        if not mdhttps_exists:
            run_cmd(_build_mdhttps_run_args(mode), timeout=180)
            created_containers.append("mdhttps")
        else:
            mounts_ok, cfg_ok = _check_nginx_config_loaded()
            host_ports = _detect_mdhttps_has_host_ports()
            wrong_port_mode = host_ports != ({443} if mode == "direct" else set())
            if not mounts_ok or not cfg_ok or wrong_port_mode:
                backup_name = f"mdhttps-before-{int(time.time())}"
                run_cmd(["docker", "stop", "--time", "10", "mdhttps"], timeout=25, check=False)
                run_cmd(["docker", "rename", "mdhttps", backup_name], timeout=15)
                restored_containers.append(("mdhttps", backup_name))
                run_cmd(_build_mdhttps_run_args(mode), timeout=180)
                created_containers.append("mdhttps")
                mdhttps_recreated = True

        if mode == "funnel":
            status.update(step="configuring_mdlinks", message="Tailscale Funnel (md-links) konteyneri hazırlanır...")
            save_gateway_status(status)
            md_links_exists = run_cmd(["docker", "inspect", "md-links"], timeout=10, check=False).returncode == 0
            if md_links_exists and mdhttps_recreated:
                backup_links = f"md-links-before-{int(time.time())}"
                run_cmd(["docker", "stop", "--time", "10", "md-links"], timeout=25, check=False)
                run_cmd(["docker", "rename", "md-links", backup_links], timeout=15)
                restored_containers.append(("md-links", backup_links))
                md_links_exists = False
            if not md_links_exists:
                run_cmd(
                    [
                        "docker", "run", "-d",
                        "--name", "md-links",
                        "--restart", "unless-stopped",
                        "--network", "container:mdhttps",
                        "-v", "/data/md-links:/var/lib/tailscale",
                        "--entrypoint", "/usr/local/bin/tailscaled",
                        FIXED_TAILSCALE_IMAGE,
                        "--tun=userspace-networking", "--statedir=/var/lib/tailscale",
                        "--state=/var/lib/tailscale/tailscaled.state",
                        "--socket=/var/run/tailscale/tailscaled.sock",
                    ],
                    timeout=180,
                )
                created_containers.append("md-links")

        _prepare_gateway_traversal(Path("/data/mdhttps"))
        _write_mdpublic_env(resolved_suffix)

        _install_mdpublic_unit()
        run_cmd(["systemctl", "daemon-reload"], timeout=20)
        run_cmd(["systemctl", "enable", "--now", "mdpublic.service"], timeout=20)
        mdpublic_started = True
        if mdpublic_was_active:
            run_cmd(["systemctl", "restart", "mdpublic.service"], timeout=20, check=False)

        status.update(step="verifying", message="MasterGateway statusu yoxlanılır...")
        save_gateway_status(status)

        funnel_setup_res = None
        if mode == "funnel":
            ts_status = _read_tailscale_status()
            if _tailscale_dns_name(ts_status):
                funnel_setup_res = configure_tailscale_funnel()

        final = collect_gateway_status()
        status.update(final)
        status["mode"] = mode
        if mode == "funnel" and not final["checks"].get("tailscale_logged_in"):
            status.update(
                state="provider_login_required",
                runtime_state="provider_login_required",
                step="provider_login_required",
                message="Caddy/80/443 qorundu. İndi Tailscale girişini tamamlayın.",
            )
        elif mode == "funnel" and final["checks"].get("tailscale_logged_in") and not final["checks"].get("funnel_active"):
            status.update(
                state="funnel_setup_required",
                runtime_state="funnel_setup_required",
                step="funnel_setup_required",
                funnel_enable_url=(funnel_setup_res or {}).get("enable_url"),
                message=(funnel_setup_res or {}).get("message") or "Tailscale qoşuludur, lakin Funnel aktiv deyil.",
            )
        save_gateway_status(status)
        _cleanup_old_backup_containers(restored_containers)
    except Exception as exc:
        _rollback_gateway_resources(
            created_containers,
            created_network,
            file_snap=file_snap,
            restored_containers=restored_containers,
            stop_mdpublic=(mdpublic_started and not mdpublic_was_active),
        )
        status.update(
            state="failed",
            runtime_state="failed",
            step="failed",
            message=f"Quraşdırma uğursuz oldu (əvvəlki vəziyyət bərpa edildi): {mask_text(exc)}",
        )
        save_gateway_status(status)
    finally:
        with STATE_LOCK:
            GATEWAY_RUNNING = False


def activate_gateway_funnel():
    global GATEWAY_RUNNING
    saved = load_gateway_status()
    try:
        result = configure_tailscale_funnel()
        state = "ready" if result["ok"] else "funnel_setup_required"
        saved.update(state=state, runtime_state=state, step=state, funnel_login_url=None,
                     funnel_enable_url=result.get("enable_url"), message=result["message"])
    except Exception as exc:
        saved.update(state="failed", runtime_state="failed", step="funnel_error",
                     message="Funnel aktivləşmə xətası: " + type(exc).__name__)
    finally:
        try:
            save_gateway_status(saved)
        finally:
            with STATE_LOCK:
                GATEWAY_RUNNING = False


def handle_gateway_funnel_setup():
    global GATEWAY_RUNNING
    with STATE_LOCK:
        if GATEWAY_RUNNING or UPDATE_RUNNING or WG_RUNNING:
            return 409, {"error":"Başqa əməliyyat davam edir."}
        saved = load_gateway_status()
        saved.update(state="installing", runtime_state="installing", step="funnel_setup",
                     message="Funnel aktivləşdirilir…", events=[])
        save_gateway_status(saved)
        GATEWAY_RUNNING = True
    threading.Thread(target=activate_gateway_funnel, daemon=True).start()
    return 202, {"state":"installing", "message":saved["message"]}


def handle_gateway_funnel_login():
    if run_cmd(["docker", "inspect", "md-links"], timeout=8, check=False).returncode != 0:
        return 409, {"error": "md-links konteyneri mövcud deyil. Əvvəlcə Tailscale Funnel quraşdırılmasını başladın."}
    ts_status = _read_tailscale_status()
    if _tailscale_dns_name(ts_status):
        return 200, {"state": "funnel_setup_required", "message": "Giriş təsdiqləndi. Funnel statusu yoxlanılır."}

    existing_url = ts_status.get("AuthURL")
    auth_url = existing_url if isinstance(existing_url, str) and TAILSCALE_AUTH_URL_RE.fullmatch(existing_url) else None
    if not auth_url:
        proc = run_cmd(
            ["docker", "exec", "md-links", "tailscale", "up", "--timeout=4s", "--qr=false", "--accept-routes=false"],
            timeout=12,
            check=False,
        )
        combined = (proc.stdout or "") + "\n" + (proc.stderr or "")
        auth_url = _extract_tailscale_url(combined)

    saved = load_gateway_status()
    if auth_url:
        saved.update(
            state="provider_login_required",
            step="provider_login_required",
            funnel_login_url=auth_url,
            message="Aşağıdakı linklə Tailscale hesabınıza daxil olun, sonra 'Funnel-i aktivləşdir' və ya 'Yenilə' sıxın.",
        )
        save_gateway_status(saved)
        return 200, {"state": "provider_login_required", "auth_url": auth_url, "message": saved["message"]}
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


# Percentages reflect completed milestones, not a timer or a byte estimate.
UPDATE_STEPS = {
    "resolving": 3, "inspecting": 8, "pulling": 15, "verifying_image": 43,
    "compatibility": 48, "backing_up": 53, "checking_backup": 59,
    "replacing": 65, "snapshot": 70, "creating": 75, "starting": 81,
    "validating": 87, "checking_db": 94, "gateway_sync": 96, "gateway_check": 98, "done": 100,
}


def save_status(status):
    status["updated_at"] = utc_now()
    if status.get("operation_id"):
        step = status["step"]
        status["progress"] = UPDATE_STEPS.get(step, status.get("progress", 0))
        status["message"] = mask_text(status.get("message"))
        events = status.setdefault("events", [])
        if not events or events[-1]["step"] != step:
            events.append(dict(at=status["updated_at"], step=step, state=status["state"],
                               progress=status["progress"], message=status["message"]))
            del events[:-48]
    atomic_write_json(get_status_path(), status, mode=0o644)
    return status


def update_step(status, step, message):
    status.update(step=step, message=message)
    save_status(status)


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


DB_FILE = Path("/data/masterdeploy/masterdeploy.db")
RECOVERY_ROOT = Path("/data/mdupdate/recovery")


def frozen_snapshot():
    """Called after the old container has stopped. Keep the snapshot outside its bind mount."""
    from contextlib import closing
    if not DB_FILE.is_file() or DB_FILE.is_symlink():
        raise RuntimeError("Missing or invalid masterdeploy.db")
    RECOVERY_ROOT.mkdir(mode=0o700, parents=True, exist_ok=True)
    path = Path(tempfile.mkdtemp(prefix="update-", dir=RECOVERY_ROOT)) / "before.db"
    with closing(sqlite3.connect(DB_FILE.as_uri() + "?mode=ro", uri=True)) as db, closing(sqlite3.connect(path)) as copy:
        db.backup(copy)
        if copy.execute("PRAGMA integrity_check").fetchall() != [("ok",)]:
            raise RuntimeError("Invalid rollback snapshot")
    return path


def restore_snapshot(snapshot):
    """Only run after candidate removal. Preserve its files, including WAL, for recovery."""
    from contextlib import closing
    snapshot = Path(snapshot).resolve(strict=True)
    if snapshot.parent.parent != RECOVERY_ROOT.resolve() or snapshot.name != "before.db":
        raise RuntimeError("Invalid rollback path")
    with closing(sqlite3.connect(snapshot.as_uri()+"?mode=ro", uri=True)) as copy:
        if copy.execute("PRAGMA integrity_check").fetchall() != [("ok",)]:
            raise RuntimeError("Invalid rollback snapshot")
    archive = Path(tempfile.mkdtemp(prefix="rejected-", dir=snapshot.parent))
    fd, tmp = tempfile.mkstemp(dir=DB_FILE.parent)
    try:
        with os.fdopen(fd,"wb") as dest, snapshot.open("rb") as src:
            shutil.copyfileobj(src, dest)
            dest.flush()
            os.fsync(dest.fileno())
        files = [Path(str(DB_FILE)+s) for s in ("", "-wal", "-shm", "-journal")]
        for file in files:
            if file.is_symlink():
                raise RuntimeError("Unexpected SQLite symlink")
            if file.exists():
                shutil.copy2(file, archive / file.name)
        for file in files[1:]:
            file.unlink(missing_ok=True)
        os.replace(tmp, DB_FILE)
    finally:
        Path(tmp).unlink(missing_ok=True)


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


def expected_mfa_code(path):
    from contextlib import closing
    with closing(sqlite3.connect(Path(path).as_uri()+"?mode=ro", uri=True)) as db:
        tables = {r[0] for r in db.execute("SELECT name FROM sqlite_master WHERE type='table'")}
        if not {"users", "mfa"}.issubset(tables):
            return 403
        ready = db.execute("SELECT EXISTS(SELECT 1 FROM users) AND NOT EXISTS(SELECT 1 FROM users u WHERE NOT EXISTS(SELECT 1 FROM mfa m WHERE m.uid=u.id))").fetchone()[0]
        return 204 if ready else 403


def validate_rolled_out(base_url, expected_ver, pre_counts, expected_mounts_count, mfa_expected=204, *, status=None):
    ready = False
    for _ in range(30):
        root_code = http_status(f"{base_url}/")
        mfa_code = http_status(f"{base_url}/_mfa_ready")
        api_code = http_status(f"{base_url}/api/version")
        if root_code == 200 and mfa_code == mfa_expected and api_code in (200, 401) and http_status(f"{base_url}/api/auth/status") == 200:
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

    if status is not None:
        update_step(status, "checking_db", "Panel cavab verdi. Baza və cədvəllərdəki qeyd sayları yoxlanılır.")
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


UPDATER_PROTOCOL_LABEL = "io.masterdeploy.host-updater"
LEGACY_UPDATE_ERROR = ("Bu versiya təhlükəsiz host yeniləyicisini dəstəkləmir. "
                       "Cari panel saxlanıldı. Uyğun versiya seçin.")

def check_update_protocol(image_ref, metadata):
    labels = (metadata.get("Config") or {}).get("Labels") or {}
    protocol = labels.get(UPDATER_PROTOCOL_LABEL)
    if protocol is not None:
        if protocol != "1":
            raise RuntimeError("Host yeniləmə protokolu uyğun deyil. Cari panel saxlanıldı.")
        return
    # Older releases have no label. Inspect their binary without starting it.
    cid = run_cmd(["docker", "create", "--network", "none", image_ref], timeout=30).stdout.strip()
    if not re.fullmatch(r"[0-9a-f]{64}", cid):
        raise RuntimeError("Versiya uyğunluğu yoxlanmadı.")
    try:
        with tempfile.TemporaryDirectory(prefix="md_protocol_") as tmp:
            binary = Path(tmp) / "panel"
            run_cmd(["docker", "cp", cid + ":/usr/local/bin/masterdeploy-rust", str(binary)], timeout=30)
            if binary.is_symlink() or not binary.is_file() or binary.stat().st_size > 128 * 1024**2:
                raise RuntimeError("Panel faylı yoxlanmadı.")
            with binary.open("rb") as stream:
                marker = b"/run/mdupdate/control.sock"
                tail = b""
                for chunk in iter(lambda: stream.read(262144), b""):
                    if marker in tail + chunk:
                        return
                    tail = chunk[-len(marker):]
            raise RuntimeError(LEGACY_UPDATE_ERROR)
    finally:
        run_cmd(["docker", "rm", "-v", cid], timeout=30)


# Only read packaged code from a never-started, digest-pinned image. The web
# container and its writable mounts are not trusted sources of host programs.
BUNDLE_LABEL = "io.masterdeploy.gateway-bundle"
PUBLIC_DIR = Path("/data/mdpublic")
ASSET_CACHE = Path("/data/mdupdate/gateway-assets")
BUNDLE_LIMIT = 1024 * 1024


def _bundle_id(files):
    return hashlib.sha256(b''.join(
        name.encode() + b'\0' + hashlib.sha256(files[name]).digest()
        for name in sorted(REQUIRED_GATEWAY_ASSETS)
    )).hexdigest()


def _read_bundle(image_ref):
    if not re.fullmatch(re.escape(FIXED_IMAGE) + r"@sha256:[0-9a-f]{64}", image_ref):
        raise RuntimeError("Gateway üçün təsdiqlənmiş MasterDeploy imici lazımdır.")
    cid = run_cmd(["docker", "create", "--network", "none", image_ref], timeout=30).stdout.strip()
    if not re.fullmatch("[a-f0-9]{64}", cid):
        raise RuntimeError("Gateway paketi üçün müvəqqəti konteyner yaradılmadı.")
    try:
        files = {}
        with tempfile.TemporaryDirectory(prefix="md-bundle-") as tmp:
            for name in REQUIRED_GATEWAY_ASSETS:
                dst = Path(tmp) / name
                run_cmd(["docker", "cp", cid + ":/opt/mdupdate/gateway-assets/" + name, str(dst)], timeout=15)
                if dst.is_symlink() or not dst.is_file() or not 0 < dst.stat().st_size <= BUNDLE_LIMIT:
                    raise RuntimeError(f"Gateway paketi natamamdır ({name}).")
                data = dst.read_bytes()
                data.decode("utf-8")
                if name.endswith(".py"):
                    compile(data, name, "exec")
                files[name] = data
        return files
    finally:
        run_cmd(["docker", "rm", "-v", cid], timeout=20)


def _replace_asset(path, data, mode):
    if path.parent.is_symlink() or path.is_symlink():
        raise RuntimeError("Gateway faylında simvolik keçid qəbul edilmir.")
    if data is None:
        path.unlink(missing_ok=True)
        return
    fd, tmp = tempfile.mkstemp(dir=path.parent, prefix=".md-")
    try:
        with os.fdopen(fd, "wb") as out:
            out.write(data)
            out.flush()
            os.fsync(out.fileno())
        os.chmod(tmp, mode)
        os.replace(tmp, path)
    finally:
        Path(tmp).unlink(missing_ok=True)


def _gateway_active():
    result = run_cmd(["systemctl", "is-active", "mdpublic.service"], timeout=10, check=False)
    if result.stdout.strip() in ("inactive", "failed", "unknown"):
        return False
    if result.stdout.strip() != "active" or result.returncode != 0:
        raise RuntimeError("Gateway xidmətinin vəziyyəti müəyyən edilmədi.")
    return True


def _report():
    try:
        report = json.loads((PUBLIC_DIR / "report/status.json").read_text(encoding="utf-8"))
        if isinstance(report.get("routes"), dict) and abs(time.time()-float(report["time"])) <= 90:
            return report
    except (OSError, ValueError, KeyError, TypeError, AttributeError):
        pass
    return {}


def _route_healthy(route):
    return (isinstance(route, dict) and route.get("active") is True
            and not route.get("pending") and not str(route.get("route_status")).startswith("5"))


def _wait_gateway(bundle_id, after_ns, protected, *, modern=True):
    path = PUBLIC_DIR / "report/status.json"
    for _ in range(45):
        report = _report()
        if (report and path.is_file() and path.stat().st_mtime_ns > after_ns
                and (not modern or (report.get("gateway_bundle") == bundle_id and "cleanup" in report))
                and all(_route_healthy(report["routes"].get(slug)) for slug in protected)
                and _gateway_active()):
            return
        time.sleep(1)
    raise RuntimeError("Gateway yeni xidmət hesabatını və əvvəlki aktiv marşrutları təsdiqləmədi.")


class GatewayBundle:
    def __init__(self, image_ref, metadata):
        self.before = {}
        self.changed = []
        self.live = False
        self.digest = None
        self.protected = set()
        self.previous = {}
        label = ((metadata.get("Config") or {}).get("Labels") or {}).get(BUNDLE_LABEL)
        if label is None:  # Legacy rollback image. Do not downgrade host code implicitly.
            return
        if label != "1":
            raise RuntimeError("Gateway paketinin protokolu uyğun deyil.")
        self.files = _read_bundle(image_ref)
        self.digest = _bundle_id(self.files)
        if b'gateway_bundle' not in self.files["controller.py"] or b'verify_staged' not in self.files["controller.py"]:
            raise RuntimeError("Gateway paketində keçid təsdiqi yoxdur.")
        self.live = _gateway_active()
        if not self.live:
            enabled = (PUBLIC_DIR / "controller.py").is_file() and run_cmd(
                ["systemctl", "is-enabled", "mdpublic.service"], check=False, timeout=10
            ).stdout.strip() == "enabled"
            if enabled or (PUBLIC_DIR / "split-edge").exists():
                raise RuntimeError("Gateway bağlantısının idarəedici xidməti işləmir.")
        if self.live:
            self.previous = _report()
            self.protected = {slug for slug,r in self.previous.get("routes",{}).items()
                              if _route_healthy(r)}
        for folder in ([ASSET_CACHE, PUBLIC_DIR] if self.live else [ASSET_CACHE]):
            if folder.is_symlink() or not folder.is_dir() or folder.stat().st_mode & 0o022 or folder.stat().st_uid != 0:
                raise RuntimeError(f"Gateway qovluğu etibarlı deyil ({folder}).")
            for name in REQUIRED_GATEWAY_ASSETS:
                path = folder / name
                if path.is_symlink() or (path.exists() and (not path.is_file() or path.stat().st_size > BUNDLE_LIMIT)):
                    raise RuntimeError(f"Gateway faylı təhlükəsiz deyil ({name}).")
                self.before[path] = (path.read_bytes(), path.stat().st_mode & 0o777) if path.exists() else (None, 0)

        if self.live:
            # Docker bind-mounts this individual file. Replacing it cannot update a live mount.
            old = self.before[PUBLIC_DIR / "include.conf"][0]
            if not old or old.splitlines() != self.files["include.conf"].splitlines():
                raise RuntimeError("Gateway Nginx konfiqurasiyası dəyişib. Əvvəlcə Gateway quraşdırmasını yeniləyin.")

    def apply(self, status=None):
        if not self.digest:
            return
        if status is not None:
            update_step(status, "gateway_sync", "MasterGateway paketi panel versiyasına uyğunlaşdırılır.")
        for path, (old, _) in self.before.items():
            data = self.files[path.name]
            if old != data:
                _replace_asset(path, data, 0o644 if path.name == "include.conf" else 0o600)
                self.changed.append(path)
        if not self.live:
            return  # Do not install/start a disabled plugin or change the network topology.
        self.restarted = (any(p.parent == PUBLIC_DIR for p in self.changed)
                          or _report().get("gateway_bundle") != self.digest)
        after = time.time_ns()
        if self.restarted:
            run_cmd(["systemctl", "restart", "mdpublic.service"], timeout=30)
        if status is not None:
            update_step(status, "gateway_check", "Gateway xidmətinin hesabatı və aktiv marşrutlar yoxlanılır.")
        _wait_gateway(self.digest, after, self.protected)

    def rollback(self):
        for path in reversed(self.changed):
            _replace_asset(path, *self.before[path])
        if getattr(self, "restarted", False):
            after = time.time_ns()
            run_cmd(["systemctl", "restart", "mdpublic.service"], timeout=30)
            old = self.previous.get("gateway_bundle")
            _wait_gateway(old, after, self.protected, modern=bool(old))


def repair_current_gateway():
    # Local maintenance only. Never take a path, digest, command or URL from the UI.
    info = json.loads(run_cmd(["docker", "inspect", FIXED_CONTAINER], timeout=15).stdout)[0]
    ref = info["Config"]["Image"]
    if not re.fullmatch(re.escape(FIXED_IMAGE) + r"@sha256:[0-9a-f]{64}", ref):
        raise RuntimeError("Panel imici sabit digest ilə işə salınmalıdır.")
    meta = json.loads(run_cmd(["docker", "image", "inspect", ref], timeout=15).stdout)[0]
    if ref not in meta.get("RepoDigests", []) or meta["Id"] != info["Image"]:
        raise RuntimeError("Panel imicinin mənşəyi təsdiqlənmədi.")
    bundle = GatewayBundle(ref, meta)
    if not bundle.digest:
        raise RuntimeError("Əvvəlcə paneli Gateway paketli versiyaya yeniləyin.")
    try:
        bundle.apply()
    except Exception:
        bundle.rollback()
        raise
    return bundle.digest


def _lock_gateway_update():
    import fcntl
    lock = open("/data/mdupdate/.bundle.lock", "a")
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        lock.close()
        raise RuntimeError("Başqa yeniləmə və ya Gateway bərpası gedir.")
    return lock


def perform_update(version, expected_digest=None, *, preloaded=False):
    # preloaded is reserved for the local root CLI. The panel always resolves GHCR.
    if preloaded and (not VERSION_RE.fullmatch(version) or not DIGEST_RE.fullmatch(expected_digest or "")):
        raise ValueError("Yerli yeniləmə üçün dəqiq versiya və imic digest-i lazımdır.")
    global UPDATE_RUNNING
    started = utc_now()
    status = {
        "operation_id": os.urandom(16).hex(),
        "state": "running",
        "step": "resolving",
        "target_version": version,
        "digest": expected_digest,
        "previous_image": None,
        "rollback_container": None,
        "backup_path": None,
        "message": f"{version} yerli imic yoxlanılır..." if preloaded else f"{version} GHCR digest yoxlanılır...",
        "started_at": started,
        "finished_at": None,
    }
    save_status(status)

    env_file = None
    ssh_dir = None
    renamed = False
    snapshot = None
    candidate_started = False
    mfa_expected = 204
    stopping = False
    rollback_name = None
    bundle = None
    bundle_lock = None

    try:
        digest = expected_digest if preloaded else resolve_ghcr_digest(version, expected_digest)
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

        if not preloaded:
            status.update(step="pulling", message=f"{version} imici endirilir...")
            save_status(status)
            run_cmd(["docker", "pull", image_ref], timeout=300)

        update_step(status, "verifying_image", "Yüklənmiş imicin bütövlüyü və platforması yoxlanılır.")
        pulled_raw = run_cmd(["docker", "inspect", image_ref], timeout=15).stdout
        pulled_info = json.loads(pulled_raw)[0]
        repo_digests = pulled_info.get("RepoDigests") or []
        if image_ref not in repo_digests:
            raise RuntimeError("Endirilmiş imicin digest-i gözlənilənlə uyğun gəlmir.")
        arch = f"{pulled_info.get('Os')}/{pulled_info.get('Architecture')}"
        if arch != "linux/amd64":
            raise RuntimeError(f"Uyğunsuz arxitektura: {arch}")

        status.update(step="compatibility", message="Panelin host yeniləyicisi ilə uyğunluğu yoxlanılır…")
        save_status(status)
        check_update_protocol(image_ref, pulled_info)
        if ((pulled_info.get("Config") or {}).get("Labels") or {}).get(BUNDLE_LABEL) is not None:
            bundle_lock = _lock_gateway_update()
            bundle = GatewayBundle(image_ref, pulled_info)
        elif tuple(map(int, version[1:].split("."))) >= (1, 0, 204):
            raise RuntimeError("Bu panel imicində tələb olunan Gateway paketi yoxdur.")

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
        update_step(status, "checking_backup", "Ehtiyat nüsxəsinin bütövlüyü yoxlanılır.")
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
        status.update(rollback_container=rollback_name, step="replacing", message="Əvvəlki panel dayandırılır. Bağlantı müvəqqəti kəsilə bilər.")
        save_status(status)

        stopping = True
        run_cmd(["docker", "stop", "--time", "15", FIXED_CONTAINER], timeout=30)
        run_cmd(["docker", "rename", FIXED_CONTAINER, rollback_name], timeout=15)
        renamed = True
        update_step(status, "snapshot", "Bərpa üçün bazanın son nüsxəsi saxlanılır.")
        snapshot = frozen_snapshot()
        mfa_expected = expected_mfa_code(snapshot)
        status["recovery_snapshot"] = str(snapshot)
        update_step(status, "creating", f"{version} konteyneri yaradılır.")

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

        update_step(status, "starting", "Yeni panel başladılır.")
        candidate_started = True
        run_cmd(["docker", "start", FIXED_CONTAINER], timeout=30)

        status.update(step="validating", message="Yeni konteyner və DB yoxlanılır...")
        save_status(status)
        validate_rolled_out(base_url, version, pre_counts, expected_mounts_count, mfa_expected, status=status)
        if bundle is not None:
            bundle.apply(status)
            status["gateway_bundle"] = bundle.digest
            status["gateway_state"] = "verified" if bundle.live else "cached"

        status.update(
            state="succeeded",
            step="done",
            message=f"{version} uğurla quraşdırıldı.",
            finished_at=utc_now(),
        )
        save_status(status)
    except Exception as exc:
        err_msg = mask_text(exc)
        bundle_error = ""
        if bundle is not None:
            try:
                bundle.rollback()
            except Exception as undo:
                bundle_error = mask_text(undo)
        if stopping and rollback_name:
            # A journal write failure must never prevent restoration.
            try:
                update_step(status, "rolling_back", f"Əvvəlki versiya bərpa olunur. Səbəb — {err_msg}")
            except OSError:
                pass
            try:
                if renamed:
                    if snapshot is not None:
                        run_cmd(["docker", "rm", "-f", FIXED_CONTAINER], timeout=30, check=candidate_started)
                        if candidate_started:
                            restore_snapshot(snapshot)
                            status["database_restored"] = True
                    run_cmd(["docker", "rename", rollback_name, FIXED_CONTAINER], timeout=15)
                elif info.get("Id"):
                    # A rename can finish even if the client timed out. Recover only our original.
                    old_name = run_cmd(["docker", "inspect", "--format", "{{.Name}}", info["Id"]], timeout=15).stdout.strip().lstrip("/")
                    if old_name == rollback_name:
                        run_cmd(["docker", "rename", info["Id"], FIXED_CONTAINER], timeout=15)
                    elif old_name != FIXED_CONTAINER:
                        raise RuntimeError("Original container name changed unexpectedly")
                run_cmd(["docker", "start", FIXED_CONTAINER], timeout=30)
                rb_ok = False
                for _ in range(15):
                    if http_status(f"{base_url}/") == 200 and http_status(f"{base_url}/_mfa_ready") == mfa_expected:
                        rb_ok = True
                        break
                    time.sleep(1)
                if rb_ok:
                    status.update(
                        state="rolled_back",
                        step="rolled_back",
                        message=f"Yeniləmə uğursuz oldu və əvvəlki versiya təsdiqləndi/bərpa edildi: {err_msg}",
                        finished_at=utc_now(),
                    )
                else:
                    status.update(
                        state="failed",
                        step="rollback_unhealthy",
                        message=f"Yeniləmə uğursuz oldu; rollback konteyneri başladı, lakin sağlamlıq yoxlamasından keçmədi: {err_msg}",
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
        if bundle_error:
            status.update(state="failed", step="rollback_failed",
                          message="Gateway bərpası təsdiqlənmədi. " + bundle_error + " / " + status["message"])
        save_status(status)
    finally:
        if bundle_lock:
            bundle_lock.close()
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


_probe_lock = threading.Lock()
_probe = None

def gateway_status_response():
    # Share one Docker probe across callers and stay within the panel's 10s deadline.
    from concurrent.futures import Future, TimeoutError
    global _probe
    saved = load_gateway_status()
    if GATEWAY_RUNNING and saved.get("state") in ("installing", "uninstalling"):
        return dict(saved, capabilities=CAPABILITIES, runtime_state=saved["state"])
    def run(future):
        try:
            value = collect_gateway_status()
            future.completed = time.monotonic()
            future.set_result(value)
        except Exception as exc:
            future.set_exception(exc)
    revision = saved.get("updated_at") if get_gateway_status_path().exists() else None
    with _probe_lock:
        if _probe is None or _probe[0] != revision or time.monotonic() - getattr(_probe[1], "completed", float("inf")) > 4:
            future = Future()
            _probe = (revision, future)
            threading.Thread(target=run, args=(future,), daemon=True).start()
        else:
            future = _probe[1]
    try:
        result = future.result(timeout=5)
    except TimeoutError:
        return dict(state="checking", runtime_state="checking", capabilities=CAPABILITIES,
                    message="Host xidmətləri yoxlanılır…", events=saved.get("events", []))
    except Exception as exc:
        result = dict(state="probe_failed", runtime_state="probe_failed", capabilities=CAPABILITIES,
                      message="Host statusu alınmadı · " + type(exc).__name__, events=saved.get("events", []))
    with _probe_lock:
        if _probe and _probe[1] is future:
            _probe = None
    return result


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
        return 200, gateway_status_response()

    if action in {"gateway_install","gateway_funnel_login","gateway_funnel_setup","gateway_repair","gateway_uninstall"} and _split_edge():
        # Local provisioning would replace a private router with an Internet listener.
        return 409, {"error": "Ayrı Gateway serveri istifadə olunur. Linkləri layihədən idarə edin."}

    if action == "gateway_funnel_login":
        if not set(payload.keys()).issubset({"action", "auth"}):
            return 400, {"error": "İcazə verilməyən sorğu sahəsi."}
        return handle_gateway_funnel_login()

    if action == "gateway_funnel_setup":
        if not set(payload.keys()).issubset({"action", "auth"}):
            return 400, {"error": "İcazə verilməyən sorğu sahəsi."}
        return handle_gateway_funnel_setup()

    if action == "gateway_repair":
        if not set(payload.keys()).issubset({"action", "auth", "mode", "suffix"}):
            return 400, {"error": "İcazə verilməyən sorğu sahəsi."}
        saved = load_gateway_status()
        funnel_flag = _is_funnel_enabled()
        mode = payload.get("mode") or saved.get("mode") or ("funnel" if funnel_flag else "direct")
        if mode not in ALLOWED_GATEWAY_MODES:
            return 400, {"error": "Yolverilməz rejim (yalnız funnel və ya direct)."}
        suffix = payload.get("suffix") or read_mdpublic_suffix() or None
        if suffix is not None:
            if not isinstance(suffix, str) or not SUFFIX_RE.fullmatch(suffix.strip()):
                return 400, {"error": "Yolverilməz suffix formatı."}
            suffix = suffix.strip().lower()
        with STATE_LOCK:
            if UPDATE_RUNNING or GATEWAY_RUNNING or WG_RUNNING:
                return 409, {"error": "Artıq başqa host əməliyyatı gedir.", "status": load_gateway_status()}
            GATEWAY_RUNNING = True
        threading.Thread(target=perform_gateway_install, args=(mode, suffix), daemon=True).start()
        return 202, {
            "accepted": True,
            "state": "installing",
            "step": "checking_deps",
            "mode": mode,
            "message": "MasterGateway təmir/yeniləmə əməliyyatı növbəyə alındı.",
        }

    if action == "gateway_uninstall":
        if not set(payload.keys()).issubset({"action", "auth"}):
            return 400, {"error": "İcazə verilməyən sorğu sahəsi."}
        with STATE_LOCK:
            if UPDATE_RUNNING or GATEWAY_RUNNING or WG_RUNNING:
                return 409, {"error": "Artıq başqa host əməliyyatı gedir.", "status": load_gateway_status()}
            GATEWAY_RUNNING = True
        threading.Thread(target=perform_gateway_uninstall, daemon=True).start()
        return 202, {
            "accepted": True,
            "state": "uninstalling",
            "step": "stopping_services",
            "message": "MasterGateway host komponentlərinin silinməsi növbəyə alındı.",
        }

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
            if UPDATE_RUNNING or GATEWAY_RUNNING or WG_RUNNING:
                return 409, {"error": "Artıq başqa host əməliyyatı gedir.", "status": load_gateway_status()}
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
        st = load_status()
        st["updater_version"] = UPDATER_VERSION
        st["gateway_auto_sync"] = True
        st["capabilities"] = CAPABILITIES
        return 200, st

    version = payload.get("version")
    if not isinstance(version, str) or not VERSION_RE.fullmatch(version):
        return 400, {"error": "Yolverilməz versiya formatı (yalnız vX.Y.Z)."}

    digest = payload.get("digest")
    if digest is not None and (not isinstance(digest, str) or not DIGEST_RE.fullmatch(digest)):
        return 400, {"error": "Yolverilməz digest formatı (yalnız sha256:...)."}

    if version in ("v1.0.187", "v1.0.188"):
        return 409, {"error": LEGACY_UPDATE_ERROR}
    with STATE_LOCK:
        if UPDATE_RUNNING or GATEWAY_RUNNING or WG_RUNNING:
            return 409, {"error": "Artıq aktiv yeniləmə və ya host əməliyyatı gedir.", "status": load_status()}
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
            try:
                code, body = handle_request(payload)
            except Exception as exc:
                print("Updater request failed:", type(exc).__name__, flush=True)
                code, body = 503, {"error": "Host əməliyyatı zamanı xəta: " + type(exc).__name__}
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
    if len(sys.argv) == 4 and sys.argv[1] == "install-preloaded":
        if os.geteuid() != 0 or load_status().get("state") == "running":
            sys.exit("Local root access and an idle updater are required.")
        perform_update(sys.argv[2], sys.argv[3], preloaded=True)
        sys.exit(0 if load_status()["state"] == "succeeded" else 1)
    elif sys.argv[1:] == ["sync-gateway"]:
        with _lock_gateway_update():
            print(repair_current_gateway())
    elif sys.argv[1:] == ["expected-mfa"]:
        print(expected_mfa_code(DB_FILE) if DB_FILE.exists() else 403)
    elif sys.argv[1:] == ["snapshot"]:
        print(frozen_snapshot())
    elif len(sys.argv) == 3 and sys.argv[1] == "restore":
        restore_snapshot(sys.argv[2])
    else:
        serve()
