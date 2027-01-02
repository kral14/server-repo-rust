"""Run the local release suites once. Only the summary goes to the console."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time

SCRIPTS = Path(__file__).resolve().parent
APP = SCRIPTS.parent / "MasterDeploy-rust"


def suites(image):
    yield "rust", ["cargo", "test", "--locked", "--no-fail-fast", "--quiet"]
    yield "gateway", [sys.executable, "-B", "-m", "unittest", "discover", "-s", "deploy/public"]
    # Run the POSIX/root cases inside an isolated Linux container even on Windows.
    yield "updater", ["docker", "run", "--rm", "--network=none", "-v",
                      f"{APP / 'deploy'}:/tests:ro", "-w", "/tests/updater",
                      "python:3.12-slim", "python", "-B", "-m", "unittest", "discover"]
    files = sorted((APP / "tests").glob("*.test.cjs"))
    if not files:
        raise RuntimeError("Missing Node test files")
    yield "node", ["node", "--test", *map(str, files)]
    yield "ssh-deploy-gateway", [sys.executable, "-B", "tests/round7_edge.py"]
    for suite in ("server_terminal", "split_edge", "crystal_loader"):
        yield suite, ["node", f"tests/{suite}_browser.cjs"]
    yield "git-docker-recovery", [shutil.which("pwsh") or "powershell", "-NoProfile",
                                  "-File", str(SCRIPTS / "test_phase_e_real_deploy.ps1"), "-Image", image]


def reason(text):
    lines = [line.strip() for line in text.splitlines() if line.strip()]
    for pattern in (r"FAILED$|^FAIL: |^ERROR: |^not ok |panicked at|^error\[",
                    r"Error:|Exception:|^error:|^fatal:|^(\S+Error)$"):
        for line in lines:
            if re.search(pattern, line):
                return line[:200]
    return lines[-1][:200] if lines else "No diagnostic output"


def run(job, env, folder):
    name, command = job
    path = folder / (name + ".log")
    start = time.monotonic()
    with path.open("wb") as log:
        try:
            code = subprocess.run(command, cwd=APP, env=env, stdout=log,
                                  stderr=subprocess.STDOUT, timeout=1200).returncode
        except (OSError, subprocess.TimeoutExpired) as exc:
            log.write(str(exc).encode())
            code = 1
    text = path.read_text(encoding="utf8", errors="replace")
    skipped = sum(map(int, re.findall(r"skipped=(\d+)", text)))
    if name == "node":
        skipped += sum(map(int, re.findall(r"(?:#|ℹ) skipped (\d+)", text)))
    if name == "rust":
        skipped += sum(map(int, re.findall(r"; (\d+) ignored;", text)))
    return dict(suite=name, exit=code, skipped=skipped, seconds=round(time.monotonic()-start, 1),
                error=reason(text) if code else "", log=path.name)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", required=True, help="Already built local MasterDeploy image")
    parser.add_argument("--dev", action="store_true", help="Mount local static files for browser suites")
    parser.add_argument("--only", nargs="+", help="Rerun named suites after a failure")
    args = parser.parse_args()
    jobs = dict(suites(args.image))
    if args.only:
        unknown = set(args.only) - jobs.keys()
        if unknown:
            parser.error("Unknown suites: " + ", ".join(sorted(unknown)))
        jobs = {key: jobs[key] for key in args.only}
    env = dict(os.environ, TEST_IMAGE=args.image, MOUNT_STATIC="1" if args.dev else "0",
               PYTHONIOENCODING="utf-8", NO_COLOR="1")
    env.pop("PYTHONOPTIMIZE", None)
    env.pop("MD_UI_PREVIEW", None)
    env.setdefault("PUPPETEER_PATH", "puppeteer-core")
    if os.name == "nt":
        local = Path(tempfile.gettempdir()) / "md-terminal-browser/node_modules/puppeteer-core"
        if local.is_dir() and "PUPPETEER_PATH" not in os.environ:
            env["PUPPETEER_PATH"] = str(local)
        env.setdefault("CHROME_PATH", str(Path(os.environ["ProgramFiles"]) / "Google/Chrome/Application/chrome.exe"))
    folder = Path(tempfile.mkdtemp(prefix="md-checks-"))
    start = time.monotonic()
    print("Logs:", folder, flush=True)
    with ThreadPoolExecutor(max_workers=3) as pool:
        results = list(pool.map(lambda job: run(job, env, folder), jobs.items()))
    failed = [r for r in results if r["exit"]]
    skipped = sum(r["skipped"] for r in results)
    report = dict(image=args.image, dev=args.dev, suites=results, failed=len(failed),
                  skipped=skipped, seconds=round(time.monotonic()-start, 1))
    (folder / "summary.json").write_text(json.dumps(report, indent=2), encoding="utf8")
    print(f"{len(results)-len(failed)}/{len(results)} suites passed, {skipped} tests skipped, {report['seconds']}s")
    for r in failed:
        print(f"FAIL {r['suite']} - {r['error']} ({r['log']})")
    if failed:
        print("Retry only:", "--only", *(r["suite"] for r in failed))
    return int(bool(failed))


if __name__ == "__main__":
    sys.exit(main())
