#!/bin/bash
# Invoked with only the package IDs from server_terminal.rs.
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive LC_ALL=C
. /etc/os-release
echo "• $PRETTY_NAME"
case "$ID" in
  ubuntu|debian) ;;
  *) echo "Bu alətlər üçün Ubuntu və ya Debian tələb olunur." >&2; exit 1 ;;
esac
command -v apt-get >/dev/null
if [[ " $* " == *" docker "* ]] && ! docker info >/dev/null 2>&1 && [[ ! -d /run/systemd/system ]]; then
    echo "Docker üçün systemd işləyən Ubuntu və ya Debian serveri lazımdır." >&2
    exit 1
fi
packages=()
for tool in "$@"; do
    if command -v "$tool" >/dev/null; then
        echo "✓ $tool artıq quraşdırılıb"
    elif [[ "$tool" == docker ]]; then
        packages+=(docker.io)
    elif [[ "$tool" == curl ]]; then
        packages+=(curl ca-certificates)
    else
        packages+=("$tool")
    fi
done
if (( ${#packages[@]} )); then
    echo "→ Paket siyahısı yenilənir"
    apt-get -o Acquire::Retries=2 update -o APT::Update::Error-Mode=any
    echo "→ Quraşdırılır: ${packages[*]}"
    apt-get -o DPkg::Lock::Timeout=90 -o Dpkg::Use-Pty=0 install --no-remove -y "${packages[@]}"
fi
for tool in "$@"; do
    echo "→ $tool yoxlanılır"
    command -v "$tool" >/dev/null
    case "$tool" in
        docker)
            if ! docker info >/dev/null 2>&1; then
                echo "→ Docker xidməti başladılır"
                systemctl enable --now docker
            fi
            docker info --format 'Docker Engine {{.ServerVersion}}'
            mkdir -p /data/masterdeploy/apps
            if [[ -n "${SUDO_USER:-}" && "$SUDO_USER" != root ]]; then
                chown -- "$SUDO_USER" /data/masterdeploy/apps
            fi
            ;;
        unzip) unzip -v | sed -n '1p' ;;
        *) "$tool" --version | sed -n '1p' ;;
    esac
    echo "✓ $tool hazırdır"
done
