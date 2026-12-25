import json
import os
import socket
import sys
import tempfile
import threading
import unittest
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import updater  # noqa: E402


def sample_inspect():
    return {
        "Config": {
            "Image": "ghcr.io/kral14/server-repo-rust@sha256:" + "a" * 64,
            "Env": ["MASTERDEPLOY_TRUST_PROXY=1", "MD_UPDATE_SECRET=s3cr3t"],
        },
        "HostConfig": {
            "RestartPolicy": {"Name": "unless-stopped"},
            "PortBindings": {
                "3000/tcp": [{"HostIp": "127.0.0.1", "HostPort": "3000"}]
            },
        },
        "Mounts": [
            {"Type": "bind", "Source": "/data/masterdeploy", "Destination": "/app/data", "RW": True},
            {"Type": "bind", "Source": "/data/mdwg/control", "Destination": "/run/mdwg", "RW": False},
            {"Type": "bind", "Source": "/data/mdpublic/report", "Destination": "/run/mdpublic", "RW": False},
            {"Type": "bind", "Source": "/data/mdupdate/control", "Destination": "/run/mdupdate", "RW": True},
        ],
        "NetworkSettings": {
            "Networks": {
                "md-vpn": {"IPAMConfig": {"IPv4Address": "172.18.0.3"}},
                "md-demo": {"IPAMConfig": {}},
            }
        },
    }


class UpdaterTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.ctrl = Path(self.tmp.name)
        self.env_patch = mock.patch.dict(
            os.environ,
            {
                "MD_UPDATE_CONTROL_DIR": str(self.ctrl),
                "MD_UPDATE_SECRET": "test-hmac-secret-value-1234",
            },
        )
        self.env_patch.start()
        updater.UPDATE_RUNNING = False

    def tearDown(self):
        updater.UPDATE_RUNNING = False
        self.env_patch.stop()
        self.tmp.cleanup()

    def test_auth_and_strict_allowlist_rejection(self):
        code, _ = updater.handle_request({"action": "status", "auth": "wrong"})
        self.assertEqual(code, 401)

        # Reject shell / repo / extra keys / bad version / bad digest
        for bad in [
            {"action": "exec", "auth": "test-hmac-secret-value-1234", "cmd": "id"},
            {"action": "update", "auth": "test-hmac-secret-value-1234", "version": "latest"},
            {"action": "update", "auth": "test-hmac-secret-value-1234", "version": "v1.0.192;id"},
            {"action": "update", "auth": "test-hmac-secret-value-1234", "version": "v1.0.192", "repo": "evil/img"},
            {"action": "update", "auth": "test-hmac-secret-value-1234", "version": "v1.0.192", "digest": "sha256:bad"},
        ]:
            code, _ = updater.handle_request(bad)
            self.assertEqual(code, 400, f"Expected 400 for {bad}")

    def test_build_docker_create_args_preserves_topology_and_forbids_docker_sock(self):
        info = sample_inspect()
        args, extra = updater.build_docker_create_args(
            info, Path("/tmp/env"), f"{updater.FIXED_IMAGE}@sha256:" + "b" * 64
        )
        joined = " ".join(args)
        self.assertIn("--restart unless-stopped", joined)
        self.assertIn("--network md-vpn --ip 172.18.0.3", joined)
        self.assertIn("-p 127.0.0.1:3000:3000", joined)
        self.assertIn("-v /data/masterdeploy:/app/data", joined)
        self.assertIn("-v /data/mdwg/control:/run/mdwg:ro", joined)
        self.assertIn("-v /data/mdpublic/report:/run/mdpublic:ro", joined)
        self.assertIn("-v /data/mdupdate/control:/run/mdupdate", joined)
        self.assertNotIn("docker.sock", joined)
        self.assertEqual(extra, [("md-demo", "")])

        # Must reject docker.sock mount
        bad_sock = sample_inspect()
        bad_sock["Mounts"].append(
            {"Type": "bind", "Source": "/var/run/docker.sock", "Destination": "/var/run/docker.sock", "RW": True}
        )
        with self.assertRaises(RuntimeError):
            updater.build_docker_create_args(bad_sock, Path("/tmp/env"), "img")

        # Must reject missing locked data mount
        bad_data = sample_inspect()
        bad_data["Mounts"] = bad_data["Mounts"][1:]
        with self.assertRaises(RuntimeError):
            updater.build_docker_create_args(bad_data, Path("/tmp/env"), "img")

    def test_single_flight_and_durable_status(self):
        started = threading.Event()
        release = threading.Event()

        def fake_update(ver, dig):
            started.set()
            updater.save_status({"state": "running", "step": "pulling", "target_version": ver, "digest": dig})
            release.wait(timeout=5)
            updater.save_status({"state": "succeeded", "step": "done", "target_version": ver, "digest": dig})
            with updater.STATE_LOCK:
                updater.UPDATE_RUNNING = False

        with mock.patch.object(updater, "perform_update", side_effect=fake_update):
            c1, b1 = updater.handle_request({"action": "update", "auth": "test-hmac-secret-value-1234", "version": "v1.0.192"})
            self.assertEqual(c1, 202)
            self.assertTrue(started.wait(timeout=2))

            c2, _ = updater.handle_request({"action": "update", "auth": "test-hmac-secret-value-1234", "version": "v1.0.193"})
            self.assertEqual(c2, 409)

            release.set()

        import time
        for _ in range(50):
            st = updater.load_status()
            if st.get("state") == "succeeded":
                break
            time.sleep(0.05)

        c3, st = updater.handle_request({"action": "status", "auth": "test-hmac-secret-value-1234"})
        self.assertEqual(c3, 200)
        self.assertEqual(st["state"], "succeeded")
        self.assertEqual(st["target_version"], "v1.0.192")

    def test_rollback_on_validation_failure(self):
        digest = "sha256:" + "c" * 64
        info = sample_inspect()
        calls = []

        def fake_run(args, timeout=180, check=True):
            calls.append(args)
            m = mock.Mock(returncode=0, stdout="", stderr="")
            if args[:2] == ["docker", "inspect"] and args[2] == "masterdeploy":
                m.stdout = json.dumps([info])
            elif args[:2] == ["docker", "inspect"] and "@" in args[2]:
                m.stdout = json.dumps([{"RepoDigests": [f"{updater.FIXED_IMAGE}@{digest}"], "Os": "linux", "Architecture": "amd64"}])
            elif args[:2] == ["docker", "inspect"] and "before-" in args[2]:
                m.returncode = 1
            elif "PRAGMA integrity_check;" in args:
                m.stdout = "ok\n"
            elif args[:2] == ["docker", "exec"] and "SELECT 'users='" in " ".join(args):
                m.stdout = "users=1\n"
            return m

        with mock.patch.object(updater, "resolve_ghcr_digest", return_value=digest), \
             mock.patch.object(updater, "run_cmd", side_effect=fake_run), \
             mock.patch.object(updater, "validate_rolled_out", side_effect=RuntimeError("synthetic health fail")):
            updater.perform_update("v1.0.192")

        st = updater.load_status()
        self.assertEqual(st["state"], "rolled_back")
        self.assertEqual(st["backup_path"], "/data/masterdeploy/before-v1.0.192.db")
        self.assertTrue(any(c[:3] == ["docker", "rename", "masterdeploy-before-v1.0.192"] for c in calls))
        self.assertTrue(any(c[:3] == ["docker", "start", "masterdeploy"] for c in calls))

    def test_mask_text_redacts_secret(self):
        msg = updater.mask_text("boom test-hmac-secret-value-1234 Bearer abcdef123")
        self.assertNotIn("test-hmac-secret-value-1234", msg)
        self.assertNotIn("abcdef123", msg)

    def test_unix_socket_roundtrip_if_supported(self):
        if not hasattr(socket, "AF_UNIX"):
            self.skipTest("AF_UNIX not supported on this Python build")
        sock_path = updater.get_socket_path()
        server = updater.UnixUpdaterServer(str(sock_path), updater.UpdaterHandler)
        t = threading.Thread(target=server.serve_forever, daemon=True)
        t.start()
        try:
            with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as cli:
                cli.connect(str(sock_path))
                cli.sendall((json.dumps({"action": "status", "auth": "test-hmac-secret-value-1234"}) + "\n").encode("utf-8"))
                resp = json.loads(cli.recv(4096).decode("utf-8"))
            self.assertEqual(resp["http_status"], 200)
            self.assertEqual(resp["body"]["state"], "idle")
        finally:
            server.shutdown()
            server.server_close()


if __name__ == "__main__":
    unittest.main()
