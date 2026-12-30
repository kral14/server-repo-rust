#!/bin/bash
set -euo pipefail

# Make sure script is run as root
if [ "${EUID:-$(id -u)}" -ne 0 ]; then
  echo "Zəhmət olmasa, skripti 'root' kimi və ya 'sudo' ilə icra edin (sudo bash install.sh)"
  exit 1
fi

NON_INTERACTIVE=0
LOCAL_ONLY=0
SKIP_PULL=0
GHCR_TOKEN=""
INSTALL_PATH="/opt/masterdeploy"
WANT_SWAP=-1
SWAP_SIZE="1"
BIND_ADDR=""
for arg in "$@"; do
  case "$arg" in
    --non-interactive|--migrate) NON_INTERACTIVE=1 ;;
    --local) LOCAL_ONLY=1 ;;
    --ghcr-stdin) IFS= read -r GHCR_TOKEN; [[ -n "$GHCR_TOKEN" ]] || exit 1 ;;
    --skip-pull) SKIP_PULL=1 ;;
    --loaded-image) SKIP_PULL=2 ;;
    --path=*) INSTALL_PATH="${arg#--path=}" ;;
    --bind=*) BIND_ADDR="${arg#--bind=}" ;;
    --swap=*)
      val="${arg#--swap=}"
      if [ "$val" = "0" ]; then
        WANT_SWAP=0
      else
        WANT_SWAP=1
        SWAP_SIZE="$val"
      fi
      ;;
  esac
done

ui_msg() {
  if [ "$NON_INTERACTIVE" -eq 0 ] && command -v whiptail >/dev/null 2>&1; then
    whiptail --title "$1" --msgbox "$2" 10 64
  else
    echo "[$1] $2"
  fi
}

# 0. Base host dependencies (safe for empty VMs and repeat runs)
MISSING_PKGS=""
for bin_pkg in "curl:curl" "python3:python3" "ss:iproute2" "sqlite3:sqlite3" "git:git"; do
  bin="${bin_pkg%%:*}"
  pkg="${bin_pkg##*:}"
  if ! command -v "$bin" >/dev/null 2>&1; then
    MISSING_PKGS="$MISSING_PKGS $pkg"
  fi
done
if [ "$NON_INTERACTIVE" -eq 0 ] && ! command -v whiptail >/dev/null 2>&1; then
  MISSING_PKGS="$MISSING_PKGS whiptail"
fi
if [ -n "$MISSING_PKGS" ]; then
  echo "[SETUP] Zəruri host paketləri quraşdırılır:$MISSING_PKGS"
  apt-get update -qq
  # shellcheck disable=SC2086
  DEBIAN_FRONTEND=noninteractive apt-get install -y -qq $MISSING_PKGS
fi

ui_msg "MasterDeploy Installer" "MasterDeploy quraşdırma və miqrasiya sistemi.\nMövcud /data/masterdeploy məlumatları qorunacaq."

# 1. Path
if [ "$NON_INTERACTIVE" -eq 0 ]; then
  SELECTED_PATH=$(whiptail --title "Quraşdırma Qovluğu" --inputbox "MasterDeploy kodları hansı qovluğa yerləşdirilsin?" 10 60 "$INSTALL_PATH" 3>&1 1>&2 2>&3 || true)
  if [ -z "$SELECTED_PATH" ]; then
    echo "Quraşdırma ləğv edildi."
    exit 1
  fi
  INSTALL_PATH="$SELECTED_PATH"
fi

# 2. Optional / auto Swap on low-RAM VMs (idempotent)
if [ "$NON_INTERACTIVE" -eq 0 ] && [ "$WANT_SWAP" -eq -1 ] && [ ! -f /swapfile ]; then
  if whiptail --title "Virtual RAM (Swap)" --yesno "1 GB RAM VM-lərdə donmaların qarşısını almaq üçün Swap əlavə edilsinmi?" 10 60; then
    WANT_SWAP=1
    SWAP_SIZE=$(whiptail --title "Swap Həcmi" --inputbox "Neçə GB Swap əlavə edilsin? (məs: 2)" 10 60 "2" 3>&1 1>&2 2>&3 || echo "2")
  else
    WANT_SWAP=0
  fi
fi
if [ "$NON_INTERACTIVE" -eq 1 ] && [ "$WANT_SWAP" -eq -1 ] && [ ! -f /swapfile ]; then
  MEM_MB=$(awk '/MemTotal:/ {print int($2/1024)}' /proc/meminfo 2>/dev/null || echo 0)
  SWAP_MB=$(awk '/SwapTotal:/ {print int($2/1024)}' /proc/meminfo 2>/dev/null || echo 0)
  if [ "$MEM_MB" -gt 0 ] && [ "$MEM_MB" -le 1536 ] && [ "$SWAP_MB" -eq 0 ]; then
    echo "[SETUP] Aşağı RAM aşkarlandı (${MEM_MB}MB, Swap=0MB) — avtomatik 1G Swap yaradılır..."
    WANT_SWAP=1
    SWAP_SIZE="1"
  else
    WANT_SWAP=0
  fi
fi
if [ "$WANT_SWAP" -eq 1 ] && [ ! -f /swapfile ] && [[ "$SWAP_SIZE" =~ ^[0-9]+$ ]] && [ "$SWAP_SIZE" -ge 1 ]; then
  echo "[SETUP] ${SWAP_SIZE}G Swap yaradılır..."
  fallocate -l "${SWAP_SIZE}G" /swapfile || dd if=/dev/zero of=/swapfile bs=1M count=$((SWAP_SIZE * 1024))
  chmod 600 /swapfile
  mkswap /swapfile
  swapon /swapfile
  grep -q '^/swapfile ' /etc/fstab || echo '/swapfile none swap sw 0 0' >> /etc/fstab
  sysctl -w vm.swappiness=10 >/dev/null || true
  grep -q '^vm.swappiness=' /etc/sysctl.conf || echo 'vm.swappiness=10' >> /etc/sysctl.conf
fi

# 3. Docker (install if missing)
if ! command -v docker >/dev/null 2>&1; then
  if [ "$NON_INTERACTIVE" -eq 0 ]; then
    if ! whiptail --title "Docker Quraşdırılması" --yesno "Sistemdə Docker tapılmadı. Avtomatik qurulsunmu?" 10 60; then
      echo "Docker olmadan MasterDeploy işləyə bilməz."
      exit 1
    fi
  fi
  echo "[SETUP] Docker quraşdırılır..."
  tmp_docker=$(mktemp)
  trap 'rm -f "$tmp_docker"' EXIT
  curl -fsSL https://get.docker.com -o "$tmp_docker"
  sh "$tmp_docker"
  rm -f "$tmp_docker"
  systemctl enable --now docker
fi

# Restore an installed but stopped local engine without restarting healthy workloads.
if ! docker info >/dev/null 2>&1; then
  echo "[SETUP] Docker xidməti başladılır..."
  systemctl enable --now docker
fi
# Verify Docker daemon is reachable
if ! docker info --format '{{.ServerVersion}}' >/dev/null 2>&1; then
  echo "[ERROR] Docker daemon cavab vermir. 'systemctl status docker' yoxlayın."
  exit 1
fi

# 4. Clone / safe fast-forward update (never destroys local state; supports offline staged dir)
if [ "$LOCAL_ONLY" -eq 1 ] || { [ ! -d "$INSTALL_PATH/.git" ] && [ -f "$INSTALL_PATH/MasterDeploy-rust/deploy/updater/updater.py" ]; }; then
  echo "[SETUP] Lokal/staging qovluğu istifadə olunur: $INSTALL_PATH"
elif [ -d "$INSTALL_PATH/.git" ]; then
  echo "[SETUP] Mövcud qovluq təhlükəsiz yenilənir: $INSTALL_PATH"
  git -C "$INSTALL_PATH" fetch origin main
  if git -C "$INSTALL_PATH" status --porcelain | grep -q .; then
    echo "[WARN] Lokal dəyişikliklər aşkarlandı; mövcud fayllar toxunulmadan saxlanıldı."
  else
    git -C "$INSTALL_PATH" merge --ff-only origin/main || echo "[WARN] Fast-forward alınmadı; mövcud checkout istifadə olunur."
  fi
else
  echo "[SETUP] MasterDeploy klonlanır..."
  git clone --depth 1 https://github.com/kral14/server-repo-rust.git "$INSTALL_PATH"
fi

ASSETS_SRC="$INSTALL_PATH/MasterDeploy-rust/deploy/public"
UPDATER_SRC="$INSTALL_PATH/MasterDeploy-rust/deploy/updater"

# Verify all required host assets exist BEFORE touching running services
REQUIRED_ASSETS=(controller.py funnel.py remote.py host_bridge.py site.template include.conf)
for f in "${REQUIRED_ASSETS[@]}"; do
  if [ ! -f "$ASSETS_SRC/$f" ]; then
    echo "[ERROR] Tələb olunan host gateway faylı tapılmadı: $ASSETS_SRC/$f"
    exit 1
  fi
done
if [ ! -f "$UPDATER_SRC/updater.py" ] || [ ! -f "$UPDATER_SRC/mdupdate.service" ]; then
  echo "[ERROR] Tələb olunan host updater faylları tapılmadı: $UPDATER_SRC"
  exit 1
fi

# 5. Prepare persistent directories & safe pre-migration SQLite backup
mkdir -p /data/masterdeploy /data/mdupdate/control /data/mdupdate/gateway-assets /data/mdpublic/report /data/mdwg/control
chmod 711 /data/mdupdate/control
chmod 700 /data/masterdeploy /data/mdupdate/gateway-assets /data/mdwg/control

if [ -f /data/masterdeploy/masterdeploy.db ]; then
  BACKUP_NAME="/data/masterdeploy/before-install-$(date -u +%Y%m%dT%H%M%SZ).db"
  echo "[SETUP] Mövcud baza ehtiyat nüsxəsi yaradılır: $BACKUP_NAME"
  sqlite3 /data/masterdeploy/masterdeploy.db ".backup '$BACKUP_NAME'"
  if [ "$(sqlite3 -readonly "$BACKUP_NAME" 'PRAGMA integrity_check;' 2>/dev/null || echo fail)" != "ok" ]; then
    echo "[ERROR] Ehtiyat nüsxə bütövlüyü təsdiqlənmədi! Quraşdırma dayandırıldı."
    exit 1
  fi
fi

# 6. Install / upgrade host updater & ALL gateway assets (including include.conf)
echo "[SETUP] Host helper (mdupdate.service) və gateway faylları hazırlanır..."
install -m 700 "$UPDATER_SRC/updater.py" /data/mdupdate/updater.py
install -m 644 "$UPDATER_SRC/mdupdate.service" /etc/systemd/system/mdupdate.service
for f in "${REQUIRED_ASSETS[@]}"; do
  if [ "$f" = "include.conf" ]; then
    install -m 644 "$ASSETS_SRC/$f" "/data/mdupdate/gateway-assets/$f"
  else
    install -m 600 "$ASSETS_SRC/$f" "/data/mdupdate/gateway-assets/$f"
  fi
done

if [ ! -f /etc/mdupdate.env ]; then
  MD_SECRET=$(python3 -c 'import secrets; print(secrets.token_hex(32))')
  umask 077
  printf 'MD_UPDATE_SECRET=%s\n' "$MD_SECRET" > /etc/mdupdate.env
  unset MD_SECRET
  chmod 600 /etc/mdupdate.env
fi

systemctl daemon-reload
systemctl enable mdupdate.service
systemctl restart mdupdate.service

# Wait for control socket readiness
HELPER_READY=0
for _ in $(seq 1 20); do
  if [ -S /data/mdupdate/control/control.sock ] && systemctl is-active --quiet mdupdate.service; then
    HELPER_READY=1
    break
  fi
  sleep 0.5
done
if [ "$HELPER_READY" -ne 1 ]; then
  echo "[ERROR] mdupdate.service socket hazır olmadı (/data/mdupdate/control/control.sock)."
  systemctl status mdupdate.service --no-pager || true
  exit 1
fi

# 6b. Auto-wire optional demo endpoints (md-demo-11 / md-demo-12 or container env) for mdpublic.service
if systemctl list-unit-files mdpublic.service >/dev/null 2>&1; then
  DEMO_CONF_DIR="/etc/systemd/system/mdpublic.service.d"
  DEMO_CONF_FILE="${DEMO_CONF_DIR}/demo.conf"
  DEMO_PRIMARY=""
  DEMO_BACKUP=""
  if docker inspect masterdeploy >/dev/null 2>&1; then
    DEMO_PRIMARY=$(docker inspect masterdeploy --format '{{range .Config.Env}}{{println .}}{{end}}' 2>/dev/null | sed -n 's/^MD_DEMO_PRIMARY=//p' | head -n 1 || true)
    DEMO_BACKUP=$(docker inspect masterdeploy --format '{{range .Config.Env}}{{println .}}{{end}}' 2>/dev/null | sed -n 's/^MD_DEMO_BACKUP=//p' | head -n 1 || true)
  fi
  if [ -z "$DEMO_PRIMARY" ] && docker inspect md-demo-11 >/dev/null 2>&1; then
    P_IP=$(docker inspect md-demo-11 --format '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' 2>/dev/null || true)
    [ -n "$P_IP" ] && DEMO_PRIMARY="${P_IP}:8080"
  fi
  if [ -z "$DEMO_BACKUP" ] && docker inspect md-demo-12 >/dev/null 2>&1; then
    B_IP=$(docker inspect md-demo-12 --format '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' 2>/dev/null || true)
    [ -n "$B_IP" ] && DEMO_BACKUP="${B_IP}:8080"
  fi
  if [ -n "$DEMO_PRIMARY" ] || [ -n "$DEMO_BACKUP" ]; then
    mkdir -p "$DEMO_CONF_DIR"
    TMP_DEMO=$(mktemp)
    {
      echo "[Service]"
      [ -n "$DEMO_PRIMARY" ] && echo "Environment=MD_DEMO_PRIMARY=${DEMO_PRIMARY}"
      [ -n "$DEMO_BACKUP" ] && echo "Environment=MD_DEMO_BACKUP=${DEMO_BACKUP}"
    } > "$TMP_DEMO"
    if ! cmp -s "$TMP_DEMO" "$DEMO_CONF_FILE" 2>/dev/null; then
      install -m 644 "$TMP_DEMO" "$DEMO_CONF_FILE"
      systemctl daemon-reload
      systemctl is-active --quiet mdpublic.service && systemctl restart mdpublic.service || true
      echo "[SETUP] mdpublic demo drop-in avtomatik sinxronlaşdırıldı: $DEMO_CONF_FILE"
    fi
    rm -f "$TMP_DEMO"
  fi
fi

# 7. Ensure md-vpn network exists (dynamic IP discovery, no hardcoded static IPs)
if ! docker network inspect md-vpn >/dev/null 2>&1; then
  echo "[SETUP] md-vpn Docker şəbəkəsi yaradılır..."
  docker network create md-vpn
fi

EXPECTED_MFA=$(python3 -B /data/mdupdate/updater.py expected-mfa)
# 8. Pull image BEFORE replacing running container (rollback-safe & topology-preserving)
TARGET_IMAGE="${MASTERDEPLOY_IMAGE:-ghcr.io/kral14/server-repo-rust:latest}"
HOST_PORT="${MASTERDEPLOY_PORT:-3000}"

PRESERVED_ENV_FILE=""
EXTRA_NETS=()
EXTRA_MOUNTS=()
PORT_SPEC="${HOST_PORT}:3000"
NEED_RECREATE=1

if docker inspect masterdeploy >/dev/null 2>&1; then
  # Extract existing topology without printing secrets
  PRESERVED_ENV_FILE=$(mktemp)
  chmod 600 "$PRESERVED_ENV_FILE"
  TOPO_OUT=$(python3 - <<'PY' "$PRESERVED_ENV_FILE"
import json, subprocess, sys
env_file = sys.argv[1]
raw = subprocess.check_output(["docker", "inspect", "masterdeploy"], text=True)
info = json.loads(raw)[0]
hc = info.get("HostConfig") or {}
cfg = info.get("Config") or {}
nets = list(((info.get("NetworkSettings") or {}).get("Networks") or {}).keys())
pb = (hc.get("PortBindings") or {}).get("3000/tcp") or []
host_ip = ""
host_port = "3000"
if pb:
    host_ip = (pb[0].get("HostIp") or "").strip()
    host_port = (pb[0].get("HostPort") or "3000").strip()
with open(env_file, "w", encoding="utf-8") as fh:
    for item in (cfg.get("Env") or []):
        if "=" not in item:
            continue
        k, _ = item.split("=", 1)
        if k in ("PATH", "MD_UPDATE_SECRET"):
            continue
        fh.write(item + "\n")
has_mdupdate = False
mounts = []
for m in (info.get("Mounts") or []):
    if m.get("Type") != "bind":
        continue
    src = m.get("Source", "")
    dst = m.get("Destination", "")
    if dst == "/var/run/docker.sock":
        continue  # CRITICAL: never re-mount raw docker.sock
    if dst == "/run/mdupdate":
        has_mdupdate = True
    if dst in ("/app/data", "/run/mdupdate", "/run/mdpublic", "/run/mdwg"):
        continue
    mode = ":ro" if not m.get("RW", True) else ""
    mounts.append(f"{src}:{dst}{mode}")
print(f"HOST_IP={host_ip}")
print(f"HOST_PORT={host_port}")
print(f"IMAGE={cfg.get('Image','')}")
print(f"HAS_MDUPDATE={1 if has_mdupdate else 0}")
for n in nets:
    if n != "md-vpn":
        print(f"NET={n}")
for m in mounts:
    print(f"MOUNT={m}")
PY
)
  OLD_HOST_IP=""
  OLD_IMAGE=""
  HAS_MDUPDATE=0
  while IFS= read -r line; do
    case "$line" in
      HOST_IP=*) OLD_HOST_IP="${line#HOST_IP=}" ;;
      HOST_PORT=*) HOST_PORT="${line#HOST_PORT=}" ;;
      IMAGE=*) OLD_IMAGE="${line#IMAGE=}" ;;
      HAS_MDUPDATE=*) HAS_MDUPDATE="${line#HAS_MDUPDATE=}" ;;
      NET=*) EXTRA_NETS+=("${line#NET=}") ;;
      MOUNT=*) EXTRA_MOUNTS+=("${line#MOUNT=}") ;;
    esac
  done <<< "$TOPO_OUT"

  if [ -n "$BIND_ADDR" ]; then
    PORT_SPEC="${BIND_ADDR}:${HOST_PORT}:3000"
  elif [ -n "$OLD_HOST_IP" ]; then
    PORT_SPEC="${OLD_HOST_IP}:${HOST_PORT}:3000"
  else
    PORT_SPEC="${HOST_PORT}:3000"
  fi

  if [ "$SKIP_PULL" -eq 1 ] && [ "$HAS_MDUPDATE" -eq 1 ]; then
    TARGET_IMAGE="$OLD_IMAGE"
    NEED_RECREATE=0
    echo "[SETUP] Mövcud sağlam konteyner qorundu (--skip-pull, /run/mdupdate aktivdir)."
  elif [ "$SKIP_PULL" -eq 1 ]; then
    TARGET_IMAGE="$OLD_IMAGE"
  fi
elif [ -n "$BIND_ADDR" ]; then
  PORT_SPEC="${BIND_ADDR}:${HOST_PORT}:3000"
fi

if [ "$NEED_RECREATE" -eq 1 ]; then
  if [ "$SKIP_PULL" -eq 0 ]; then
    echo "[SETUP] MasterDeploy imici endirilir: $TARGET_IMAGE"
    if [ -n "$GHCR_TOKEN" ]; then
      printf '%s\n' "$GHCR_TOKEN" | docker login ghcr.io -u oauth2 --password-stdin
      unset GHCR_TOKEN
    fi
    docker pull "$TARGET_IMAGE"
  fi

  ROLLBACK_NAME=""
  if docker inspect masterdeploy >/dev/null 2>&1; then
    ROLLBACK_NAME="masterdeploy-before-install-$(date -u +%s)"
    echo "[SETUP] Mövcud konteyner rollback üçün saxlanılır: $ROLLBACK_NAME"
    if ! docker stop --time 15 masterdeploy || ! docker rename masterdeploy "$ROLLBACK_NAME"; then
      echo "[ERROR] Konteyner dəyişdirilmədi. Əvvəlki xidmət bərpa edilir." >&2
      docker start masterdeploy
      exit 1
    fi
  fi

  RECOVERY_SNAPSHOT=""
  if [ -n "${ROLLBACK_NAME:-}" ] && [ -f /data/masterdeploy/masterdeploy.db ]; then
    if ! RECOVERY_SNAPSHOT=$(python3 -B /data/mdupdate/updater.py snapshot); then
      docker rename "$ROLLBACK_NAME" masterdeploy
      docker start masterdeploy
      exit 1
    fi
  fi

  # CRITICAL: /data/masterdeploy:/app/data preserved; docker.sock is NEVER mounted into the web container.
  RUN_ARGS=(
    docker run -d --name masterdeploy --restart unless-stopped
    --network md-vpn
    -p "$PORT_SPEC"
    --env-file /etc/mdupdate.env
    -v /data/masterdeploy:/app/data
    -v /data/mdupdate/control:/run/mdupdate
    -v /data/mdpublic/report:/run/mdpublic:ro
    -v /data/mdwg/control:/run/mdwg:ro
  )
  if [ -n "$PRESERVED_ENV_FILE" ] && [ -s "$PRESERVED_ENV_FILE" ]; then
    RUN_ARGS+=(--env-file "$PRESERVED_ENV_FILE")
  fi
  for m in "${EXTRA_MOUNTS[@]}"; do
    RUN_ARGS+=(-v "$m")
  done
  RUN_ARGS+=("$TARGET_IMAGE")

  if ! "${RUN_ARGS[@]}"; then
    echo "[ERROR] Yeni konteyner başladıla bilmədi!"
    [ -n "$PRESERVED_ENV_FILE" ] && rm -f "$PRESERVED_ENV_FILE"
    if [ -n "$ROLLBACK_NAME" ]; then
      docker rm -f masterdeploy >/dev/null 2>&1 || true
      docker rename "$ROLLBACK_NAME" masterdeploy
      docker start masterdeploy
    fi
    exit 1
  fi
  [ -n "$PRESERVED_ENV_FILE" ] && rm -f "$PRESERVED_ENV_FILE"

  for net in "${EXTRA_NETS[@]}"; do
    docker network connect "$net" masterdeploy >/dev/null 2>&1 || true
  done
else
  [ -n "$PRESERVED_ENV_FILE" ] && rm -f "$PRESERVED_ENV_FILE"
fi

# 9. Verify new container health before removing rollback container
APP_HEALTHY=0
for _ in $(seq 1 30); do
  if curl -fsS --max-time 3 "http://127.0.0.1:${HOST_PORT}/api/auth/status" >/dev/null 2>&1 && curl -fsS --max-time 3 "http://127.0.0.1:${HOST_PORT}/" >/dev/null 2>&1 && \
     [ "$(curl --max-time 3 -s -o /dev/null -w '%{http_code}' "http://127.0.0.1:${HOST_PORT}/_mfa_ready")" = "$EXPECTED_MFA" ]; then
    APP_HEALTHY=1
    break
  fi
  sleep 1
done

if [ "$APP_HEALTHY" -ne 1 ]; then
  echo "[ERROR] Yeni konteyner sağlamlıq yoxlamasından keçmədi — rollback icra olunur!"
  if [ "$NEED_RECREATE" -eq 1 ]; then
    docker rm -f masterdeploy >/dev/null
    if [ -n "${ROLLBACK_NAME:-}" ]; then
      if [ -n "${RECOVERY_SNAPSHOT:-}" ]; then
        python3 -B /data/mdupdate/updater.py restore "$RECOVERY_SNAPSHOT"
      fi
      docker rename "$ROLLBACK_NAME" masterdeploy
      docker start masterdeploy
    fi
  fi
  exit 1
fi

# Clean rollback container only after health confirmation
if [ "${NEED_RECREATE:-0}" -eq 1 ] && [ -n "${ROLLBACK_NAME:-}" ]; then
  docker rm -f "$ROLLBACK_NAME" >/dev/null 2>&1 || true
fi

IP_ADDR=$(curl -fsS --max-time 4 https://ifconfig.me 2>/dev/null || echo "SERVER_IP")
ui_msg "Təbrik edirik!" "MasterDeploy və host helper uğurla quruldu!\n\nÜnvan: http://${IP_ADDR}:${HOST_PORT}\n\n(docker.sock web konteynerinə verilməyib.)"
echo "[SUCCESS] Quraşdırma və sağlamlıq yoxlaması tamamlandı."
