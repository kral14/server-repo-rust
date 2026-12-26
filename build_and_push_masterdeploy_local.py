import json
import os
import re
import subprocess
import sys
import tempfile
import time
import urllib.request
from datetime import datetime

try:
    sys.stdout.reconfigure(encoding="utf-8")
except Exception:
    pass

IMAGE_BASE = "ghcr.io/kral14/server-repo-rust"
CHANGELOG_RAW_URL = (
    "https://raw.githubusercontent.com/kral14/server-repo-rust/main/"
    "MasterDeploy-rust/static/changelog.json"
)
EXACT_RELEASE_FILES = {
    ".github/workflows/docker-build.yml",
    ".gitignore",
    "build_and_push_masterdeploy_local.py",
    "install.sh",
    "MasterDeploy-rust/.dockerignore",
    "MasterDeploy-rust/Cargo.toml",
    "MasterDeploy-rust/Cargo.lock",
    "MasterDeploy-rust/Dockerfile",
    "MasterDeploy-rust/start_dev.py",
}
RELEASE_DIR_PREFIXES = (
    "MasterDeploy-rust/src/",
    "MasterDeploy-rust/static/",
    "MasterDeploy-rust/templates/",
    "MasterDeploy-rust/migrations/",
    "MasterDeploy-rust/tests/",
    "MasterDeploy-rust/deploy/",
    "MasterDeploy-rust/wireguard/",
    "MasterDeploy-rust/examples/",
    "MasterDeploy-rust/fixtures/",
)
ALLOWED_TRACKED_PNGS = {"MasterDeploy-rust/static/favicon.png"}
FORBIDDEN_SEGMENTS = {
    "__pycache__",
    ".masterdeploy-dev",
    "target",
    "node_modules",
    ".cargo_cache",
    "local_data",
    "archive_unused",
    ".codeatlas",
}
FORBIDDEN_BASENAMES = {".env", "config.json"}
FORBIDDEN_SUFFIXES = (".key", ".db", ".db-shm", ".db-wal", ".db.backup", ".pyc")
SECRET_REGEXES = [
    ("url_creds", re.compile(r"https://[^@\s/]+@github\.com")),
    ("gh_token", re.compile(r"gh[pousr]_[A-Za-z0-9_]{20,}")),
    ("github_pat", re.compile(r"github_pat_[A-Za-z0-9_]{20,}")),
    ("aws_key", re.compile(r"AKIA[0-9A-Z]{16}")),
]
KNOWN_SECRETS = []


def redact(text):
    if not text:
        return ""
    out = str(text)
    for sec in KNOWN_SECRETS:
        if sec:
            out = out.replace(sec, "***")
    out = re.sub(r"https://[^@\s/]+@github\.com", "https://***@github.com", out)
    out = re.sub(r"gh[pousr]_[A-Za-z0-9_]{12,}", "***", out)
    out = re.sub(r"github_pat_[A-Za-z0-9_]{12,}", "***", out)
    return out


def log(msg):
    print(f"[*] {redact(msg)}", flush=True)


def run_cmd(args, cwd=None, input_text=None, check=True, capture=True):
    proc = subprocess.run(
        args,
        cwd=cwd,
        input=input_text,
        capture_output=capture,
        text=True,
        encoding="utf-8",
        errors="replace",
        shell=False,
    )
    if check and proc.returncode != 0:
        err = redact((proc.stderr or proc.stdout or "").strip())
        raise RuntimeError(
            f"Komanda xeta ile bitdi (exit {proc.returncode}): {' '.join(args[:3])} | {err}"
        )
    return proc


def load_github_token(server_repo_dir):
    base_dir = os.path.dirname(server_repo_dir)
    for env_key in ("GITHUB_TOKEN", "GH_TOKEN"):
        val = os.environ.get(env_key, "").strip()
        if val:
            return val, f"env:{env_key}"

    for cfg in (
        os.path.join(server_repo_dir, "config.json"),
        os.path.join(base_dir, "config.json"),
    ):
        if os.path.exists(cfg):
            try:
                with open(cfg, "r", encoding="utf-8") as f:
                    val = str(json.load(f).get("github_token", "")).strip()
                if val:
                    return val, f"config:{os.path.basename(cfg)}"
            except Exception:
                pass

    token_files = [
        os.path.join(server_repo_dir, ".env"),
        os.path.join(base_dir, "mezuniyyet", ".env.build"),
        os.path.join(base_dir, ".env.build"),
        os.path.join(base_dir, ".env"),
        os.path.join(base_dir, "github", ".github_token"),
    ]
    for tp in token_files:
        if os.path.exists(tp):
            try:
                with open(tp, "r", encoding="utf-8") as f:
                    for line in f.read().splitlines():
                        line = line.strip()
                        if line.startswith("GITHUB_TOKEN="):
                            val = line.split("=", 1)[1].strip().strip('"').strip("'")
                            if val:
                                return val, f"file:{os.path.basename(tp)}"
                        if line.startswith("GH_TOKEN="):
                            val = line.split("=", 1)[1].strip().strip('"').strip("'")
                            if val:
                                return val, f"file:{os.path.basename(tp)}"
                        if line.startswith("ghp_") or line.startswith("github_pat_"):
                            return line, f"file:{os.path.basename(tp)}"
            except Exception:
                pass
    return "", ""


def extract_package_version(cargo_toml_text):
    pkg_match = re.search(
        r"(?ms)^\[package\]\s*(.*?)(?=^\[|\Z)", cargo_toml_text
    )
    if not pkg_match:
        raise RuntimeError("Cargo.toml icinde [package] bolmesi tapilmadi.")
    pkg_body = pkg_match.group(1)
    ver_match = re.search(r'(?m)^version\s*=\s*"(\d+)\.(\d+)\.(\d+)"', pkg_body)
    if not ver_match:
        raise RuntimeError("Cargo.toml [package] version formati tapilmadi.")
    return tuple(int(g) for g in ver_match.groups()), ver_match.group(0)


def replace_package_version(cargo_toml_text, new_version):
    pkg_match = re.search(
        r"(?ms)^(\[package\]\s*)(.*?)(?=^\[|\Z)", cargo_toml_text
    )
    if not pkg_match:
        raise RuntimeError("Cargo.toml icinde [package] bolmesi tapilmadi.")
    pkg_body = pkg_match.group(2)
    new_body, count = re.subn(
        r'(?m)^(version\s*=\s*")\d+\.\d+\.\d+(")',
        rf"\g<1>{new_version}\g<2>",
        pkg_body,
        count=1,
    )
    if count != 1:
        raise RuntimeError("Cargo.toml [package] version yenilene bilmedi.")
    return (
        cargo_toml_text[: pkg_match.start(2)]
        + new_body
        + cargo_toml_text[pkg_match.end(2) :]
    )


def sync_cargo_lock(root_dir, new_version):
    lock_path = os.path.join(root_dir, "MasterDeploy-rust", "Cargo.lock")
    with open(lock_path, "r", encoding="utf-8", newline="") as f:
        lock_text = f.read()

    pattern = re.compile(
        r'(name\s*=\s*"masterdeploy-rust"\r?\nversion\s*=\s*")\d+\.\d+\.\d+(")'
    )
    new_lock, count = pattern.subn(rf"\g<1>{new_version}\g<2>", lock_text, count=1)
    if count != 1:
        raise RuntimeError(
            f"Cargo.lock icinde masterdeploy-rust paketi tapilmadi (count={count})."
        )
    if new_lock != lock_text:
        with open(lock_path, "w", encoding="utf-8", newline="") as f:
            f.write(new_lock)
        log(f"Cargo.lock yenilendi: masterdeploy-rust {new_version}")
    else:
        log(f"Cargo.lock artiq uygundur: masterdeploy-rust {new_version}")

    # Linker teleb etmeden lockfile tutarliligini yoxla
    run_cmd(
        [
            "cargo",
            "metadata",
            "--locked",
            "--no-deps",
            "--format-version",
            "1",
            "--manifest-path",
            os.path.join(root_dir, "MasterDeploy-rust", "Cargo.toml"),
        ],
        cwd=root_dir,
    )
    log("cargo metadata --locked yoxlamasi kecdi.")


def update_changelog(root_dir, version_tag):
    changelog_path = os.path.join(
        root_dir, "MasterDeploy-rust", "static", "changelog.json"
    )
    with open(changelog_path, "r", encoding="utf-8") as f:
        logs = json.load(f)

    if logs and logs[0].get("version") == version_tag:
        log(f"changelog.json artiq {version_tag} ile yenilenib.")
        return

    logs = [entry for entry in logs if entry.get("version") != version_tag]
    logs.insert(
        0,
        {
            "version": version_tag,
            "date": datetime.now().strftime("%d.%m.%Y %H:%M"),
            "changes": [
                "Lokal release build, tehlukesizlik ve sabitlik tekmillesdirmeleri."
            ],
        },
    )
    with open(changelog_path, "w", encoding="utf-8") as f:
        json.dump(logs, f, indent=2, ensure_ascii=False)
        f.write("\n")
    log(f"changelog.json yenilendi: {version_tag}")


def prepare_version(root_dir):
    cargo_path = os.path.join(root_dir, "MasterDeploy-rust", "Cargo.toml")
    with open(cargo_path, "r", encoding="utf-8", newline="") as f:
        local_text = f.read()
    local_tuple, _ = extract_package_version(local_text)

    remote_proc = run_cmd(
        ["git", "show", "origin/main:MasterDeploy-rust/Cargo.toml"],
        cwd=root_dir,
    )
    remote_tuple, _ = extract_package_version(remote_proc.stdout)

    if local_tuple <= remote_tuple:
        target_tuple = (remote_tuple[0], remote_tuple[1], remote_tuple[2] + 1)
        new_version = ".".join(str(x) for x in target_tuple)
        updated_text = replace_package_version(local_text, new_version)
        with open(cargo_path, "w", encoding="utf-8", newline="") as f:
            f.write(updated_text)
        log(f"Versiya bir defe artirildi: v{'.'.join(str(x) for x in remote_tuple)} -> v{new_version}")
    else:
        new_version = ".".join(str(x) for x in local_tuple)
        log(f"Versiya artiq origin/main-den yuxaridir, yeniden artirilmadi: v{new_version}")

    version_tag = f"v{new_version}"
    sync_cargo_lock(root_dir, new_version)
    update_changelog(root_dir, version_tag)
    return new_version, version_tag


def verify_actions_disabled(root_dir):
    wf_path = os.path.join(root_dir, ".github", "workflows", "docker-build.yml")
    with open(wf_path, "r", encoding="utf-8") as f:
        wf = f.read()
    on_block = re.search(r"(?ms)^on:\s*(.*?)(?=^\S|\Z)", wf)
    if on_block and re.search(r"(?m)^\s+push\s*:", on_block.group(1)):
        raise RuntimeError(
            ".github/workflows/docker-build.yml icinde 'push:' triggeri aktivdir. Actions tetiklenmemesi ucun dayandirildi."
        )
    if "if: ${{ false }}" not in wf:
        raise RuntimeError(
            ".github/workflows/docker-build.yml build-and-push jobu deaktiv deyil."
        )
    log("GitHub Actions push triggeri deaktiv oldugu tesdiqlendi.")


def is_forbidden_path(rel_path):
    norm = rel_path.replace("\\", "/")
    parts = norm.split("/")
    base = parts[-1]
    if base in FORBIDDEN_BASENAMES:
        return True
    if any(seg in FORBIDDEN_SEGMENTS for seg in parts):
        return True
    if norm.lower().endswith(FORBIDDEN_SUFFIXES):
        return True
    if norm.lower().endswith(".png") and norm not in ALLOWED_TRACKED_PNGS:
        return True
    return False


def is_allowed_release_path(rel_path):
    norm = rel_path.replace("\\", "/")
    if is_forbidden_path(norm):
        return False
    if norm in EXACT_RELEASE_FILES:
        return True
    return any(norm.startswith(prefix) for prefix in RELEASE_DIR_PREFIXES)


def collect_release_changes(root_dir):
    proc = run_cmd(
        ["git", "status", "--porcelain=v1", "-z", "-uall"],
        cwd=root_dir,
    )
    entries = proc.stdout.split("\0")
    to_stage = []
    skipped = []
    i = 0
    while i < len(entries):
        entry = entries[i]
        i += 1
        if not entry:
            continue
        status = entry[:2]
        path = entry[3:].replace("\\", "/")
        if "R" in status or "C" in status:
            if i < len(entries):
                orig = entries[i].replace("\\", "/")
                i += 1
                if is_allowed_release_path(orig):
                    to_stage.append(orig)
        if is_allowed_release_path(path):
            to_stage.append(path)
        else:
            skipped.append(path)

    # Unikal ve sirali siyahı
    return sorted(set(to_stage)), sorted(set(skipped))


def scan_staged_for_secrets(root_dir, staged_paths):
    hits = []
    for rel in staged_paths:
        if is_forbidden_path(rel):
            hits.append(f"FORBIDDEN_PATH: {rel}")
            continue
        if rel.endswith(".lock") or rel.endswith(".png"):
            continue
        full = os.path.join(root_dir, rel)
        if not os.path.isfile(full):
            continue
        try:
            with open(full, "r", encoding="utf-8", errors="ignore") as f:
                txt = f.read()
        except Exception:
            continue
        for sec in KNOWN_SECRETS:
            if sec and sec in txt:
                hits.append(f"ACTIVE_TOKEN_MATCH: {rel}")
        for name, rx in SECRET_REGEXES:
            for m in rx.finditer(txt):
                val = m.group(0)
                if name == "gh_token" and (
                    rel.startswith("MasterDeploy-rust/tests/")
                    or (
                        rel == "MasterDeploy-rust/static/js/ssh_keys_helpers.js"
                        and val.startswith("ghp_xxx")
                    )
                ):
                    continue
                if name == "url_creds" and (
                    "***@" in val
                    or "token@" in val
                    or "TOKEN@" in val
                    or "{}@" in val
                    or rel.startswith("MasterDeploy-rust/tests/")
                ):
                    continue
                ln = txt.count("\n", 0, m.start()) + 1
                hits.append(f"{name}: {rel}:{ln}")
    if hits:
        raise RuntimeError(
            "Stage olunmus fayllarda icaze verilmeyen fayl/secret tapildi:\n  - "
            + "\n  - ".join(hits[:20])
        )


def check_git_state(root_dir):
    branch = run_cmd(
        ["git", "rev-parse", "--abbrev-ref", "HEAD"], cwd=root_dir
    ).stdout.strip()
    if branch != "main":
        raise RuntimeError(f"Aktiv branch 'main' deyil ('{branch}'). Dayandirildi.")

    log("origin/main ile divergence yoxlanilir...")
    run_cmd(["git", "fetch", "origin", "main"], cwd=root_dir)
    counts = run_cmd(
        ["git", "rev-list", "--left-right", "--count", "HEAD...origin/main"],
        cwd=root_dir,
    ).stdout.strip()
    parts = counts.split()
    ahead, behind = int(parts[0]), int(parts[1])
    log(f"Git sync veziyyeti: ahead={ahead}, behind={behind}")
    if behind > 0:
        raise RuntimeError(
            f"Konflikt riski: lokal branch origin/main-den {behind} commit geridedir. Force push edilmir, dayandirildi."
        )


def docker_login_ghcr(token):
    log("Lokal Docker GHCR-a giris edir (stdin ile)...")
    run_cmd(
        ["docker", "login", "ghcr.io", "-u", "kral14", "--password-stdin"],
        input_text=token + "\n",
    )
    log("GHCR girisi ugurludur.")


def extract_digest_from_imagetools(tag):
    proc = run_cmd(["docker", "buildx", "imagetools", "inspect", tag])
    m = re.search(r"(?m)^Digest:\s*(sha256:[0-9a-f]+)\s*$", proc.stdout)
    if not m:
        raise RuntimeError(f"Digest oxuna bilmedi: {tag}")
    return m.group(1)


def build_and_push_image(root_dir, version_tag):
    tags = [f"{IMAGE_BASE}:{version_tag}", f"{IMAGE_BASE}:latest"]
    with tempfile.NamedTemporaryFile(
        prefix="md_build_meta_", suffix=".json", delete=False
    ) as tf:
        meta_path = tf.name

    cmd = [
        "docker",
        "buildx",
        "build",
        "--platform",
        "linux/amd64",
        "--provenance=false",
        "--metadata-file",
        meta_path,
        "-t",
        tags[0],
        "-t",
        tags[1],
        "--push",
        os.path.join(root_dir, "MasterDeploy-rust"),
    ]
    log(f"Docker imici build ve push edilir: {tags}")
    start_time = time.time()
    proc = subprocess.Popen(
        cmd,
        cwd=root_dir,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        text=True,
        encoding="utf-8",
        errors="replace",
        bufsize=1,
        shell=False,
    )
    assert proc.stdout is not None
    for line in proc.stdout:
        print(redact(line.rstrip()), flush=True)
    proc.wait()
    elapsed = time.time() - start_time
    if proc.returncode != 0:
        try:
            os.remove(meta_path)
        except OSError:
            pass
        raise RuntimeError(f"Docker buildx build/push xetasi (exit {proc.returncode}).")

    build_digest = ""
    try:
        with open(meta_path, "r", encoding="utf-8") as f:
            meta = json.load(f)
        build_digest = str(meta.get("containerimage.digest", "")).strip()
    except Exception:
        pass
    finally:
        try:
            os.remove(meta_path)
        except OSError:
            pass

    ver_digest = extract_digest_from_imagetools(tags[0])
    latest_digest = extract_digest_from_imagetools(tags[1])
    if ver_digest != latest_digest:
        raise RuntimeError(
            f"Digest uygunsuzluğu: {version_tag}={ver_digest}, latest={latest_digest}"
        )
    if build_digest and build_digest != ver_digest:
        raise RuntimeError(
            f"Build metadata digest uygunsuzluğu: meta={build_digest}, remote={ver_digest}"
        )

    log(f"Docker build/push tamamlandi ({elapsed:.1f} san). Digest: {ver_digest}")
    return ver_digest


def stage_commit_and_push(root_dir, version_tag):
    # Evvelceden tesadufen stage edilmis icaze verilmeyen fayllari yoxla
    existing_staged = run_cmd(
        ["git", "diff", "--cached", "--name-only"], cwd=root_dir
    ).stdout.splitlines()
    for p in existing_staged:
        if p and not is_allowed_release_path(p):
            raise RuntimeError(
                f"Evvelceden stage edilmis icaze verilmeyen fayl tapildi: {p}"
            )

    to_stage, skipped = collect_release_changes(root_dir)
    log(
        f"Stage edilecek release fayllari: {len(to_stage)} | Kenarda saxlanilan: {len(skipped)}"
    )
    if to_stage:
        chunk_size = 50
        for idx in range(0, len(to_stage), chunk_size):
            chunk = to_stage[idx : idx + chunk_size]
            run_cmd(["git", "add", "--"] + chunk, cwd=root_dir)

    staged = [
        p.replace("\\", "/")
        for p in run_cmd(
            ["git", "diff", "--cached", "--name-only"], cwd=root_dir
        ).stdout.splitlines()
        if p.strip()
    ]
    if not staged:
        raise RuntimeError("Commit ucun stage olunmus release deyisikliyi yoxdur.")

    scan_staged_for_secrets(root_dir, staged)
    log(f"Stage yoxlamasi kecdi ({len(staged)} fayl).")

    # Commit-den evvel bir daha divergence yoxla
    run_cmd(["git", "fetch", "origin", "main"], cwd=root_dir)
    counts = run_cmd(
        ["git", "rev-list", "--left-right", "--count", "HEAD...origin/main"],
        cwd=root_dir,
    ).stdout.strip()
    _, behind = (int(x) for x in counts.split())
    if behind > 0:
        raise RuntimeError(
            f"Push-dan evvel origin/main ireli kecib (behind={behind}). Dayandirildi."
        )

    commit_msg = f"Release MasterDeploy {version_tag}"
    run_cmd(["git", "commit", "-m", commit_msg], cwd=root_dir)
    commit_sha = run_cmd(
        ["git", "rev-parse", "HEAD"], cwd=root_dir
    ).stdout.strip()
    log(f"Commit yaradildi: {commit_sha}")

    run_cmd(["git", "push", "origin", "main"], cwd=root_dir)
    remote_line = run_cmd(
        ["git", "ls-remote", "origin", "refs/heads/main"], cwd=root_dir
    ).stdout.strip()
    remote_sha = remote_line.split()[0] if remote_line else ""
    if remote_sha != commit_sha:
        raise RuntimeError(
            f"Remote commit tesdiqlenmedi: local={commit_sha}, remote={remote_sha}"
        )
    log(f"Remote origin/main tesdiqlendi: {remote_sha}")
    return commit_sha


def verify_update_detection(version_tag):
    url = f"{CHANGELOG_RAW_URL}?t={int(time.time())}"
    for attempt in range(1, 5):
        try:
            req = urllib.request.Request(url, headers={"User-Agent": "DeployMaster"})
            with urllib.request.urlopen(req, timeout=10) as resp:
                data = json.loads(resp.read().decode("utf-8"))
            top_ver = data[0].get("version") if isinstance(data, list) and data else None
            if top_ver == version_tag:
                log(f"Update detection tesdiqlendi: changelog[0]={top_ver}")
                return True, top_ver
            log(
                f"Update detection gozlenir (cehd {attempt}/4): changelog[0]={top_ver}"
            )
        except Exception as ex:
            log(f"Update detection yoxlama xetasi (cehd {attempt}/4): {ex}")
        time.sleep(2)
    return False, None


def main():
    log("=== LOKAL MASTERDEPLOY RELEASE SKRIPTI ===")
    server_repo_dir = os.path.dirname(os.path.abspath(__file__))

    check_git_state(server_repo_dir)
    verify_actions_disabled(server_repo_dir)
    new_version, version_tag = prepare_version(server_repo_dir)
    log("Movcud Docker sessiyasi ile GHCR push edilir (token login/probing edilmir).")
    digest = build_and_push_image(server_repo_dir, version_tag)
    commit_sha = stage_commit_and_push(server_repo_dir, version_tag)
    upd_ok, upd_ver = verify_update_detection(version_tag)

    summary = {
        "version": version_tag,
        "cargo_version": new_version,
        "commit": commit_sha,
        "digest": digest,
        "image_version_tag": f"{IMAGE_BASE}:{version_tag}",
        "image_latest_tag": f"{IMAGE_BASE}:latest",
        "update_detection_ok": upd_ok,
        "update_detection_top": upd_ver,
    }
    log("RELEASE_SUMMARY=" + json.dumps(summary, ensure_ascii=False))
    log("RELEASE TAMAMLANDI (deploy/restart edilmedi).")


if __name__ == "__main__":
    try:
        main()
    except Exception as exc:
        log(f"XETA: {exc}")
        sys.exit(1)
