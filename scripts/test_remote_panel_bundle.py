"""Offline installer handoff test. No host mounts, Docker socket or external network."""
import subprocess
import sys
from pathlib import Path
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from remote_installer import remote_panel_script

for bad in ("0", "65536", "3000;false"):
    try:
        remote_panel_script(bad)
    except ValueError:
        continue
    raise AssertionError("invalid port accepted")
for token, swap in [("", None), ("mock'key", 1)]:
    script = remote_panel_script(3300, token, swap)
    check = """
sudo() {
  test "$1" = -n
  test "$3" = MASTERDEPLOY_PORT=3300
  test "$6" = --local
  test "$7" = --migrate
  test "$8" = "--path=$stage"
  bash -n "$5"
  test "$(find "$stage" -type f | wc -l)" = 8
  test -s "$stage/MasterDeploy-rust/deploy/updater/mdupdate.service"
  test -s "$stage/MasterDeploy-rust/deploy/public/site.template"
  if [[ "$*" == *--ghcr-stdin* ]]; then
    test "$9" = --swap=1
    read -r secret
    test "$secret" = "mock'key"
  fi
  echo PASS
}
"""
    out = subprocess.run(["docker","run","--rm","--network","none","-i","python:3.12-slim","bash","-s"],
                         input=(check+script).encode(), stdout=subprocess.PIPE, check=True)
    assert out.stdout.strip() == b"PASS"
print("PASS remote installer bundle (public/private) and port validation")
