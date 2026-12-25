"""Run MasterDeploy on localhost with a persistent development database."""

import argparse
import os
from pathlib import Path
import subprocess
import time
import uuid
from urllib.error import URLError
from urllib.request import urlopen


ROOT = Path(__file__).resolve().parent
DATA = ROOT / ".masterdeploy-dev"
REVISION = DATA / "revision"


def snapshot(paths):
    files = {}
    for path in paths:
        for file in path.rglob("*") if path.is_dir() else (path,):
            try:
                if file.is_file():
                    stat = file.stat()
                    files[file] = (stat.st_mtime_ns, stat.st_size)
            except FileNotFoundError:
                continue
    return files


def advance_revision():
    temporary = REVISION.with_suffix(".tmp")
    temporary.write_text(uuid.uuid4().hex, encoding="ascii")
    temporary.replace(REVISION)


def stop(server):
    if server is None or server.poll() is not None:
        return
    server.terminate()
    try:
        server.wait(timeout=5)
    except subprocess.TimeoutExpired:
        server.kill()
        server.wait()


def wait_until_ready(server, url):
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline and server.poll() is None:
        try:
            with urlopen(f"{url}/__dev/revision", timeout=1) as response:
                return response.status == 200
        except (URLError, TimeoutError):
            time.sleep(0.25)
    return False


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--port", default=4310, type=int)
    args = parser.parse_args()
    if not 1 <= args.port <= 65535:
        parser.error("Port must be between 1 and 65535")

    DATA.mkdir(exist_ok=True)
    advance_revision()
    url = f"http://127.0.0.1:{args.port}"
    env = dict(os.environ, PORT=str(args.port), DATABASE_URL=str(DATA / "masterdeploy.db"),
               MASTERDEPLOY_DEV_REVISION=str(REVISION))
    target = Path(env.get("CARGO_TARGET_DIR", ROOT / "target"))
    executable = ROOT / target / "debug" / ("masterdeploy-rust.exe" if os.name == "nt" else "masterdeploy-rust")
    backend_paths = [ROOT / name for name in ("src", "migrations", "Cargo.toml", "Cargo.lock", "build.rs")]
    frontend_paths = [ROOT / "static", ROOT / "templates"]
    backend = None
    frontend = snapshot(frontend_paths)
    server = None

    try:
        while True:
            next_backend = snapshot(backend_paths)
            next_frontend = snapshot(frontend_paths)
            if backend != next_backend:
                stop(server)
                server = None
                backend = next_backend
                if subprocess.run(["cargo", "build", "--locked", "--bin", "masterdeploy-rust"],
                                  cwd=ROOT, env=env, check=False).returncode == 0:
                    server = subprocess.Popen([str(executable)], cwd=ROOT, env=env)
                    if not wait_until_ready(server, url):
                        raise SystemExit(f"Dev server could not start at {url}")
                    advance_revision()
                    print(f"MasterDeploy dev: {url}/", flush=True)
                else:
                    print("Build xətası. Növbəti Rust dəyişikliyi gözlənilir.", flush=True)
            elif frontend != next_frontend:
                advance_revision()
            frontend = next_frontend
            if server is not None and server.poll() is not None:
                raise SystemExit(f"Dev server stopped with exit code {server.returncode}")
            time.sleep(0.5)
    except KeyboardInterrupt:
        pass
    finally:
        stop(server)


if __name__ == "__main__":
    main()
