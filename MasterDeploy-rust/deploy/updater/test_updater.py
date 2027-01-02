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
        split = mock.patch.object(updater, "_split_edge", return_value=False)
        split.start()
        self.addCleanup(split.stop)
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

    def test_legacy_update_guard(self):
        with mock.patch.object(updater, "run_cmd") as cmd:
            for version in ("v1.0.187", "v1.0.188"):
                code, body = updater.handle_request({"action":"update", "auth":"test-hmac-secret-value-1234", "version":version})
                self.assertEqual(code, 409)
                self.assertEqual(body["error"], updater.LEGACY_UPDATE_ERROR)
            cmd.assert_not_called()
        def fake(args, **kwargs):
            if args[1] == "cp":
                Path(args[-1]).write_bytes(b"/var/run/docker.sock")
            return mock.Mock(stdout="a"*64)
        with mock.patch.object(updater,"run_cmd",side_effect=fake) as cmd:
            with self.assertRaisesRegex(RuntimeError, "host yeniləyicisini"):
                updater.check_update_protocol("test", {})
            self.assertEqual([c.args[0][1] for c in cmd.call_args_list], ["create","cp","rm"])

    def test_progress_history_is_redacted_and_persists(self):
        st = dict(operation_id="demo", state="running", target_version="v1.2.3")
        updater.update_step(st, "pulling", "Bearer private-credential")
        updater.save_status(st)
        updater.update_step(st, "checking_db", "ok")
        st["state"] = "succeeded"
        updater.update_step(st, "done", "ready")
        stored = updater.load_status()
        self.assertNotIn("private-credential", str(stored))
        self.assertEqual([e["progress"] for e in stored["events"]], [15, 94, 100])

    def test_rollback_on_validation_failure(self):
        import sqlite3
        from contextlib import closing
        db = self.ctrl / "masterdeploy.db"
        for name, val in (("DB_FILE",db), ("RECOVERY_ROOT",self.ctrl / "snapshots")):
            patch = mock.patch.object(updater, name, val)
            patch.start()
            self.addCleanup(patch.stop)
        with closing(sqlite3.connect(db)) as con:
            con.executescript("PRAGMA journal_mode=WAL;CREATE TABLE users(id INTEGER);CREATE TABLE mfa(uid INTEGER);INSERT INTO users VALUES(1);INSERT INTO mfa VALUES(1);CREATE TABLE original(id INTEGER);INSERT INTO original VALUES(42)")
        digest = "sha256:" + "c" * 64
        info = sample_inspect()
        calls = []

        def fake_run(args, timeout=180, check=True):
            if args[:2] == ["docker", "create"]:
                with closing(sqlite3.connect(db)) as con:
                    con.executescript("DROP TABLE original; CREATE TABLE incompatible(id TEXT)")
            calls.append(args)
            m = mock.Mock(returncode=0, stdout="", stderr="")
            if args[:2] == ["docker", "inspect"] and args[2] == "masterdeploy":
                m.stdout = json.dumps([info])
            elif args[:2] == ["docker", "inspect"] and "@" in args[2]:
                m.stdout = json.dumps([{"RepoDigests": [f"{updater.FIXED_IMAGE}@{digest}"], "Os": "linux", "Architecture": "amd64", "Config": {"Labels": {updater.UPDATER_PROTOCOL_LABEL: "1"}}}])
            elif args[:2] == ["docker", "inspect"] and "before-" in args[2]:
                m.returncode = 1
            elif "PRAGMA integrity_check;" in args:
                m.stdout = "ok\n"
            elif args[:2] == ["docker", "exec"] and "SELECT 'users='" in " ".join(args):
                m.stdout = "users=1\n"
            return m

        def fake_http(url, timeout=3):
            return 204 if url.endswith("/_mfa_ready") else 200

        with mock.patch.object(updater, "resolve_ghcr_digest", return_value=digest), \
             mock.patch.object(updater, "run_cmd", side_effect=fake_run), \
             mock.patch.object(updater, "http_status", side_effect=fake_http), \
             mock.patch.object(updater, "validate_rolled_out", side_effect=RuntimeError("synthetic health fail")):
            updater.perform_update("v1.0.192")

        st = updater.load_status()
        self.assertEqual(st["state"], "rolled_back")
        steps = [entry["step"] for entry in st["events"]]
        self.assertEqual(steps[-3:], ["validating", "rolling_back", "rolled_back"])
        self.assertIn("creating", steps)
        self.assertIn("checking_backup", steps)
        self.assertIn("synthetic health fail", st["events"][-2]["message"])
        self.assertLess(st["progress"], 100)
        self.assertTrue(st["database_restored"])
        with closing(sqlite3.connect(db)) as con:
            self.assertEqual(con.execute("SELECT * FROM original").fetchall(), [(42,)])
        self.assertEqual(st["backup_path"], "/data/masterdeploy/before-v1.0.192.db")
        self.assertTrue(any(c[:3] == ["docker", "rename", "masterdeploy-before-v1.0.192"] for c in calls))
        self.assertTrue(any(c[:3] == ["docker", "start", "masterdeploy"] for c in calls))

        # Panel validation succeeds but the gateway cannot confirm its new code.
        def bundled(args, **kw):
            result = fake_run(args, **kw)
            if args[:2] == ["docker", "inspect"] and "@" in args[2]:
                meta = json.loads(result.stdout)
                meta[0]["Config"]["Labels"][updater.BUNDLE_LABEL] = "1"
                result.stdout = json.dumps(meta)
            return result

        with mock.patch.object(updater, "resolve_ghcr_digest", return_value=digest), \
             mock.patch.object(updater, "run_cmd", side_effect=bundled), \
             mock.patch.object(updater, "http_status", side_effect=fake_http), \
             mock.patch.object(updater, "_lock_gateway_update") as lock, \
             mock.patch.object(updater, "validate_rolled_out") as validate, \
             mock.patch.object(updater, "GatewayBundle") as package:
            package.return_value.apply.side_effect = RuntimeError("synthetic gateway failure")
            updater.perform_update("v1.0.204")
            validate.assert_called_once()
            package.return_value.rollback.assert_called_once()
            lock.return_value.close.assert_called_once()
        st = updater.load_status()
        self.assertEqual(st["state"], "rolled_back")
        self.assertIn("synthetic gateway failure", st["message"])
        with closing(sqlite3.connect(db)) as con:
            self.assertEqual(con.execute("SELECT id FROM original").fetchone(), (42,))

        # Unhealthy rollback must honestly report rollback_unhealthy (not lie as rolled_back)
        with mock.patch.object(updater, "resolve_ghcr_digest", return_value=digest), \
             mock.patch.object(updater, "run_cmd", side_effect=fake_run), \
             mock.patch.object(updater, "http_status", return_value=0), \
             mock.patch.object(updater, "validate_rolled_out", side_effect=RuntimeError("synthetic health fail")), \
             mock.patch.object(updater.time, "sleep", return_value=None):
            updater.perform_update("v1.0.192")
        st_bad = updater.load_status()
        self.assertEqual(st_bad["state"], "failed")
        self.assertEqual(st_bad["step"], "rollback_unhealthy")

        calls.clear()
        info["Id"] = "original-id"
        def fail_rename(args, **kw):
            if args[:3] == ["docker", "rename", "masterdeploy"]:
                raise RuntimeError("name conflict")
            if args[:3] == ["docker", "inspect", "--format"]:
                return mock.Mock(stdout="/masterdeploy")
            return fake_run(args, **kw)
        with mock.patch.object(updater, "resolve_ghcr_digest", return_value=digest), mock.patch.object(updater, "run_cmd", side_effect=fail_rename), mock.patch.object(updater, "http_status", side_effect=lambda u: 204 if u.endswith("_mfa_ready") else 200):
            updater.perform_update("v1.0.192")
        self.assertEqual(updater.load_status()["state"], "rolled_back")
        self.assertIn(["docker", "start", "masterdeploy"], calls)
        self.assertFalse(any(c[:2] == ["docker", "rm"] for c in calls))

    def test_initial_mfa_state(self):
        import sqlite3
        from contextlib import closing
        path = self.ctrl / "blank.db"
        with closing(sqlite3.connect(path)) as conn:
            conn.executescript("CREATE TABLE users(id INTEGER);CREATE TABLE mfa(uid INTEGER)")
            self.assertEqual(updater.expected_mfa_code(path), 403)
            conn.executescript("INSERT INTO users VALUES(1);")
            self.assertEqual(updater.expected_mfa_code(path), 403)
            conn.executescript("INSERT INTO mfa VALUES(1);")
            self.assertEqual(updater.expected_mfa_code(path), 204)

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

    def test_gateway_allowlist_rejection(self):
        secret = "test-hmac-secret-value-1234"
        for bad in [
            {"action": "gateway_status", "auth": secret, "extra": 1},
            {"action": "gateway_funnel_login", "auth": secret, "cmd": "id"},
            {"action": "gateway_install", "auth": secret, "mode": "shell"},
            {"action": "gateway_install", "auth": secret, "mode": "funnel", "suffix": "bad/suffix"},
            {"action": "gateway_install", "auth": secret, "mode": "funnel", "extra": "x"},
        ]:
            code, _ = updater.handle_request(bad)
            self.assertEqual(code, 400, f"Expected 400 for {bad}")

    def test_gateway_status_states(self):
        # Blocked by Caddy on 80/443 when funnel not enabled
        def fake_caddy_run(args, timeout=180, check=True):
            if args[:2] == ["docker", "info"]:
                return mock.Mock(returncode=0, stdout="27.0.0\n", stderr="")
            if args == ["ss", "-tlnp"]:
                return mock.Mock(
                    returncode=0,
                    stdout='LISTEN 0 4096 *:80 *:* users:(("caddy",pid=123,fd=7))\nLISTEN 0 4096 *:443 *:* users:(("caddy",pid=123,fd=8))\n',
                    stderr="",
                )
            return mock.Mock(returncode=1, stdout="", stderr="")

        with mock.patch.object(updater, "run_cmd", side_effect=fake_caddy_run), \
             mock.patch.object(Path, "is_file", return_value=False), \
             mock.patch.object(updater, "read_mdpublic_suffix", return_value=""):
            code, st = updater.handle_request({"action": "gateway_status", "auth": "test-hmac-secret-value-1234"})
        self.assertEqual(code, 200)
        self.assertEqual(st["runtime_state"], "blocked")
        self.assertEqual(st["port_conflicts"], [80, 443])
        self.assertEqual(st["port_conflict_details"], {80: "caddy", 443: "caddy"})
        self.assertFalse(st["checks"]["port_80_free"])
        self.assertFalse(st["checks"]["port_443_free"])

        removed = dict(step="uninstalled", state="not_installed", message="MasterGateway silindi.")
        with mock.patch.object(updater, "run_cmd", side_effect=fake_caddy_run), mock.patch.object(updater, "load_gateway_status", return_value=removed):
            result = updater.collect_gateway_status()
            self.assertEqual(result["runtime_state"], "not_installed")
            self.assertEqual(result["message"], removed["message"])
            self.assertEqual(result["port_conflicts"], [80, 443])
            removed.update(state="failed", step="uninstall_failed")
            self.assertEqual(updater.collect_gateway_status()["state"], "failed")

        # Ready state when funnel enabled, tailscale logged in, funnel active, nginx conf loaded & report fresh
        def fake_ready_run(args, timeout=180, check=True):
            if args[:2] == ["docker", "info"]:
                return mock.Mock(returncode=0, stdout="27.0.0\n", stderr="")
            if args[:3] == ["docker", "network", "inspect"]:
                return mock.Mock(returncode=0, stdout='[{"Gateway":"172.22.0.1"}]', stderr="")
            if args[:3] == ["systemctl", "is-active", "mdpublic.service"]:
                return mock.Mock(returncode=0, stdout="active\n", stderr="")
            if args[:3] == ["docker", "inspect", "--format"] and args[-1] in ("mdhttps", "md-links"):
                return mock.Mock(returncode=0, stdout="running\n", stderr="")
            if args[:3] == ["docker", "inspect", "mdhttps"] and "--format" in args:
                return mock.Mock(returncode=0, stdout='{"md-vpn":{"IPAddress":"172.22.0.10"}}', stderr="")
            if args[:3] == ["docker", "inspect", "mdhttps"]:
                return mock.Mock(
                    returncode=0,
                    stdout=json.dumps([{
                        "Mounts": [
                            {"Destination": "/etc/letsencrypt"},
                            {"Destination": "/etc/nginx/conf.d/mdpublic.conf"},
                        ]
                    }]),
                    stderr="",
                )
            if args[:3] == ["docker", "inspect", "masterdeploy"]:
                return mock.Mock(
                    returncode=0,
                    stdout=json.dumps([{
                        "Mounts": [{"Destination": "/run/mdpublic"}],
                        "Config": {"Env": ["MASTERDEPLOY_TRUSTED_PROXIES=172.22.0.10"]},
                    }]),
                    stderr="",
                )
            if args[:4] == ["docker", "exec", "mdhttps", "nginx"]:
                return mock.Mock(returncode=0, stdout="/etc/letsencrypt/public-routes/active.conf\n", stderr="")
            if args[:5] == ["docker", "exec", "md-links", "tailscale", "status"]:
                return mock.Mock(
                    returncode=0,
                    stdout=json.dumps({"BackendState": "Running", "Self": {"DNSName": "gw.example.ts.net."}}),
                    stderr="",
                )
            if args[:6] == ["docker", "exec", "md-links", "tailscale", "funnel", "status"]:
                return mock.Mock(
                    returncode=0,
                    stdout=json.dumps({
                        "Web": {"gw.example.ts.net:8443": {"Handlers": {"/": {"Proxy": "http://127.0.0.1:19444"}}}},
                        "AllowFunnel": {"gw.example.ts.net:8443": True},
                    }),
                    stderr="",
                )
            return mock.Mock(returncode=1, stdout="", stderr="")

        with mock.patch.object(updater, "run_cmd", side_effect=fake_ready_run), \
             mock.patch.object(Path, "is_file", return_value=True), \
             mock.patch.object(updater, "_check_report_fresh", return_value=(True, True, {"time": 9999999999})), \
             mock.patch.object(updater, "read_mdpublic_suffix", return_value="example.sslip.io"):
            st_ready = updater.collect_gateway_status()
        self.assertEqual(st_ready["runtime_state"], "ready")
        self.assertEqual(st_ready["updater_version"], updater.UPDATER_VERSION)
        self.assertIn("gateway_funnel_setup", st_ready["capabilities"])
        self.assertTrue(st_ready["checks"]["tailscale_logged_in"])
        self.assertTrue(st_ready["checks"]["funnel_active"])
        self.assertTrue(st_ready["checks"]["nginx_config_loaded"])
        self.assertTrue(st_ready["checks"]["report_fresh"])
        self.assertEqual(st_ready["funnel_slots"], [8443])

        def cloud_run(args, **kwargs):
            if args == ["systemctl","is-active","caddy"]:
                return mock.Mock(returncode=0, stdout="active")
            return fake_ready_run(args, **kwargs)
        with mock.patch.object(updater,"run_cmd",side_effect=cloud_run), \
             mock.patch.object(Path,"is_socket",return_value=True), \
             mock.patch.object(updater,"_check_report_fresh",return_value=(True,True,{"cloudflare_zone":"mdgate.win"})), \
             mock.patch.object(updater,"_read_tailscale_status",side_effect=AssertionError("Funnel is optional")):
            cloud=updater.collect_gateway_status()
            self.assertEqual(cloud["runtime_state"],"ready")
            self.assertTrue(cloud["checks"]["cloudflare_origin"])

        def split_run(args, **kwargs):
            if args == ["systemctl","is-active","md-edge.socket"]:
                return mock.Mock(returncode=0,stdout="active")
            return fake_ready_run(args, **kwargs)
        with mock.patch.object(updater,"_split_edge",return_value=True), \
             mock.patch.object(updater,"run_cmd",side_effect=split_run), \
             mock.patch.object(Path,"is_socket",return_value=True), \
             mock.patch.object(updater,"_check_report_fresh",return_value=(True,True,{"cloudflare_zone":"mdgate.win"})):
            remote = updater.collect_gateway_status()
            self.assertTrue(remote["checks"]["split_edge"])
            self.assertEqual(remote["runtime_state"],"ready")
            with mock.patch.object(Path,"is_socket",return_value=False):
                self.assertEqual(updater.collect_gateway_status()["runtime_state"],"failed")

        # Stale status.json must NOT report ready!
        with mock.patch.object(updater, "run_cmd", side_effect=fake_ready_run), \
             mock.patch.object(Path, "is_file", return_value=True), \
             mock.patch.object(updater, "_check_report_fresh", return_value=(True, False, {"time": 100})), \
             mock.patch.object(updater, "read_mdpublic_suffix", return_value="example.sslip.io"):
            st_stale = updater.collect_gateway_status()
        self.assertNotEqual(st_stale["runtime_state"], "ready")

        # Logged in to Tailscale, but Funnel NOT active -> funnel_setup_required
        def fake_no_funnel_run(args, timeout=180, check=True):
            if args[:6] == ["docker", "exec", "md-links", "tailscale", "funnel", "status"]:
                return mock.Mock(returncode=0, stdout="{}", stderr="")
            return fake_ready_run(args, timeout, check)

        with mock.patch.object(updater, "run_cmd", side_effect=fake_no_funnel_run), \
             mock.patch.object(Path, "is_file", return_value=True), \
             mock.patch.object(updater, "_check_report_fresh", return_value=(True, True, {"time": 9999999999})), \
             mock.patch.object(updater, "read_mdpublic_suffix", return_value="example.sslip.io"):
            st_fsetup = updater.collect_gateway_status()
        self.assertEqual(st_fsetup["runtime_state"], "funnel_setup_required")

        # Provider login required when funnel enabled and tailscale not running
        def fake_login_req_run(args, timeout=180, check=True):
            if args[:5] == ["docker", "exec", "md-links", "tailscale", "status"]:
                return mock.Mock(returncode=0, stdout=json.dumps({"BackendState": "NeedsLogin"}), stderr="")
            return fake_ready_run(args, timeout, check)

        with mock.patch.object(updater, "run_cmd", side_effect=fake_login_req_run), \
             mock.patch.object(Path, "is_file", return_value=True), \
             mock.patch.object(updater, "_check_report_fresh", return_value=(True, True, {"time": 9999999999})), \
             mock.patch.object(updater, "read_mdpublic_suffix", return_value="example.sslip.io"):
            st_login = updater.collect_gateway_status()
        self.assertEqual(st_login["runtime_state"], "provider_login_required")

    def test_gateway_install_blocks_direct_on_caddy_conflict(self):
        calls = []

        def fake_run(args, timeout=180, check=True):
            calls.append(args)
            if args[:2] == ["docker", "info"]:
                return mock.Mock(returncode=0, stdout="27.0.0\n", stderr="")
            if args == ["ss", "-tlnp"]:
                return mock.Mock(returncode=0, stdout='LISTEN 0 4096 *:80 *:* users:(("caddy",pid=1,fd=1))\n', stderr="")
            return mock.Mock(returncode=1, stdout="", stderr="")

        with mock.patch.object(updater, "run_cmd", side_effect=fake_run):
            updater.perform_gateway_install("direct", "example.sslip.io")

        st = updater.load_gateway_status()
        self.assertEqual(st["state"], "blocked")
        self.assertEqual(st["port_conflicts"], [80])
        self.assertFalse(any(c[:2] == ["docker", "run"] for c in calls))
        self.assertFalse(any(c[:2] == ["docker", "network"] for c in calls))

    @unittest.skipUnless(os.name == "posix", "Requires POSIX directory descriptors, ownership and mode bits")
    def test_gateway_install_funnel_preserves_caddy_and_is_idempotent(self):
        calls = []
        assets = self.ctrl / "assets"
        assets.mkdir()
        for fname in ("controller.py", "funnel.py", "remote.py", "host_bridge.py", "site.template", "include.conf"):
            (assets / fname).write_text("# fixture\n", encoding="utf-8")

        def fake_run(args, timeout=180, check=True):
            calls.append(args)
            if args == ["docker", "exec", "mdhttps", "id", "-g", "nginx"]:
                return mock.Mock(stdout="101")
            if args[:2] == ["docker", "info"]:
                return mock.Mock(returncode=0, stdout="27.0.0\n", stderr="")
            if args == ["ss", "-tlnp"]:
                return mock.Mock(returncode=0, stdout='LISTEN 0 4096 *:80 *:* users:(("caddy",pid=1,fd=1))\n', stderr="")
            if args[:3] == ["docker", "network", "inspect"]:
                return mock.Mock(returncode=0, stdout='[{"Gateway":"172.24.0.1"}]', stderr="")
            if args[:3] == ["docker", "inspect", "--format"] and args[-1] in ("mdhttps", "md-links"):
                return mock.Mock(returncode=0, stdout="running\n", stderr="")
            if args[:3] == ["docker", "inspect", "mdhttps"] and "--format" not in args:
                return mock.Mock(
                    returncode=0,
                    stdout=json.dumps([{
                        "Mounts": [
                            {"Destination": "/etc/letsencrypt"},
                            {"Destination": "/etc/nginx/conf.d/mdpublic.conf"},
                        ]
                    }]),
                    stderr="",
                )
            if args[:3] == ["docker", "inspect", "mdhttps"] and "--format" in args:
                return mock.Mock(returncode=0, stdout='{"md-vpn":{"IPAddress":"172.24.0.10"}}', stderr="")
            if args[:4] == ["docker", "exec", "mdhttps", "nginx"]:
                return mock.Mock(returncode=0, stdout="/etc/letsencrypt/public-routes/active.conf\n", stderr="")
            if args[:4] == ["docker", "exec", "md-links", "tailscale"]:
                return mock.Mock(returncode=0, stdout=json.dumps({"BackendState": "NeedsLogin"}), stderr="")
            if args[:3] == ["systemctl", "is-active", "mdpublic.service"]:
                return mock.Mock(returncode=0, stdout="active\n", stderr="")
            return mock.Mock(returncode=0, stdout="", stderr="")

        fake_root = self.ctrl / "host"
        orig_path = updater.Path

        def remap_path(val):
            p = orig_path(val)
            s = str(p).replace("\\", "/")
            if s.startswith("/data/mdpublic") or s.startswith("/data/mdhttps") or s.startswith("/data/md-links") or s.startswith("/etc/mdpublic.env") or s.startswith("/etc/systemd/system/mdpublic.service"):
                return fake_root / s.lstrip("/")
            return p

        with mock.patch.dict(os.environ, {"MD_GATEWAY_ASSETS_DIR": str(assets)}), \
             mock.patch.object(updater, "run_cmd", side_effect=fake_run), \
             mock.patch.object(updater, "Path", side_effect=remap_path), \
             mock.patch.object(updater, "read_mdpublic_suffix", return_value="example.sslip.io"), \
             mock.patch.object(updater, "_install_mdpublic_unit"), mock.patch.object(os, "fchown") as chown, mock.patch.object(os, "fstat", return_value=mock.Mock(st_uid=0)):
            updater.perform_gateway_install("funnel", "example.sslip.io")
            for folder in ("data/mdhttps", "data/mdhttps/tunnels"):
                self.assertEqual((fake_root / folder).stat().st_mode & 0o777, 0o710)
            chown.assert_has_calls([mock.call(mock.ANY, -1, 101)] * 2)

        st = updater.load_gateway_status()
        self.assertEqual(st["state"], "provider_login_required", st.get("message"))
        self.assertFalse(any(c[:2] == ["docker", "run"] for c in calls))
        self.assertFalse(any("80:80" in c or "443:443" in c for c in calls))
        self.assertFalse(any("docker.sock" in " ".join(c) for c in calls))

    def test_gateway_install_rollback_on_failure(self):
        calls = []
        assets = self.ctrl / "assets"
        assets.mkdir()
        # Intentionally omit required files to trigger failure after network creation

        def fake_run(args, timeout=180, check=True):
            calls.append(args)
            if args[:2] == ["docker", "info"]:
                return mock.Mock(returncode=0, stdout="27.0.0\n", stderr="")
            if args == ["ss", "-tlnp"]:
                return mock.Mock(returncode=0, stdout="", stderr="")
            if args[:3] == ["docker", "network", "inspect"]:
                return mock.Mock(returncode=1, stdout="", stderr="")
            return mock.Mock(returncode=0, stdout="", stderr="")

        fake_root = self.ctrl / "host_rb"
        orig_path = updater.Path

        def remap_path(val):
            p = orig_path(val)
            s = str(p).replace("\\", "/")
            if s.startswith("/data/mdpublic") or s.startswith("/data/mdhttps") or s.startswith("/data/md-links"):
                return fake_root / s.lstrip("/")
            return p

        with mock.patch.dict(os.environ, {"MD_GATEWAY_ASSETS_DIR": str(assets)}), \
             mock.patch.object(updater, "run_cmd", side_effect=fake_run), \
             mock.patch.object(updater, "Path", side_effect=remap_path):
            updater.perform_gateway_install("funnel", None)

        st = updater.load_gateway_status()
        self.assertEqual(st["state"], "failed")
        self.assertTrue(any(c[:3] == ["docker", "network", "rm"] for c in calls))

    def test_gateway_funnel_login_flow(self):
        # Missing md-links -> 409
        with mock.patch.object(updater, "run_cmd", return_value=mock.Mock(returncode=1, stdout="", stderr="")):
            code, _ = updater.handle_gateway_funnel_login()
        self.assertEqual(code, 409)

        # Valid Tailscale AuthURL returned
        def fake_login(args, timeout=180, check=True):
            if args[:2] == ["docker", "inspect"]:
                return mock.Mock(returncode=0, stdout="running\n", stderr="")
            if args[:5] == ["docker", "exec", "md-links", "tailscale", "status"]:
                return mock.Mock(returncode=0, stdout=json.dumps({"BackendState": "NeedsLogin"}), stderr="")
            return mock.Mock(
                returncode=0,
                stdout="",
                stderr="To authenticate, visit:\n\thttps://login.tailscale.com/a/12345abcde\n",
            )

        with mock.patch.object(updater, "run_cmd", side_effect=fake_login):
            code, body = updater.handle_gateway_funnel_login()
        self.assertEqual(code, 200)
        self.assertEqual(body["state"], "provider_login_required")
        self.assertEqual(body["auth_url"], "https://login.tailscale.com/a/12345abcde")

        # Post-login Funnel setup configures all backend ports without touching host 80/443
        configured = []
        funnel_state = {}

        def fake_funnel_setup(args, timeout=180, check=True):
            if args[:2] == ["docker", "inspect"]:
                return mock.Mock(returncode=0, stdout="running\n", stderr="")
            if args[:5] == ["docker", "exec", "md-links", "tailscale", "status"]:
                return mock.Mock(
                    returncode=0,
                    stdout=json.dumps({"BackendState": "Running", "Self": {"DNSName": "gw.example.ts.net."}}),
                    stderr="",
                )
            if args[:6] == ["docker", "exec", "md-links", "tailscale", "funnel", "--bg"]:
                configured.append(args)
                port = args[6].split("=")[1]
                proxy = args[7]
                funnel_state[f"gw.example.ts.net:{port}"] = proxy
                return mock.Mock(returncode=0, stdout="", stderr="")
            if args[:6] == ["docker", "exec", "md-links", "tailscale", "funnel", "status"]:
                return mock.Mock(
                    returncode=0,
                    stdout=json.dumps({
                        "Web": {k: {"Handlers": {"/": {"Proxy": v}}} for k, v in funnel_state.items()},
                        "AllowFunnel": {k: True for k in funnel_state},
                    }),
                    stderr="",
                )
            return mock.Mock(returncode=1, stdout="", stderr="")

        with mock.patch.object(updater, "run_cmd", side_effect=fake_funnel_setup):
            res = updater.configure_tailscale_funnel()
        self.assertTrue(res["ok"])
        self.assertEqual(res["slots"], [443, 8443, 10000])
        self.assertEqual(len(configured), 3)

        # Mutual exclusion between update and gateway_install
        with updater.STATE_LOCK:
            updater.UPDATE_RUNNING = True
        try:
            code, _ = updater.handle_request({"action": "gateway_install", "auth": "test-hmac-secret-value-1234", "mode": "funnel"})
            self.assertEqual(code, 409)
        finally:
            with updater.STATE_LOCK:
                updater.UPDATE_RUNNING = False

        # _build_mdhttps_run_args mounts include.conf and omits 80/443 in funnel mode
        f_args = updater._build_mdhttps_run_args("funnel")
        self.assertIn("/data/mdpublic/include.conf:/etc/nginx/conf.d/mdpublic.conf:ro", f_args)
        self.assertNotIn("80:80", f_args)
        self.assertNotIn("443:443", f_args)


    def test_direct_acme_has_exclusive_port_80(self):
        args = updater._build_mdhttps_run_args("direct")
        self.assertIn("443:443", args)
        self.assertNotIn("80:80", args)

    def test_gateway_repair_and_uninstall_actions(self):
        updater.GATEWAY_RUNNING = False
        with mock.patch.object(updater, "perform_gateway_install") as mock_install:
            code, body = updater.handle_request({
                "action": "gateway_repair",
                "auth": "test-hmac-secret-value-1234",
                "mode": "funnel",
            })
            self.assertEqual(code, 202)
            self.assertEqual(body["state"], "installing")
            updater.GATEWAY_RUNNING = False

        # Reject invalid extra fields on gateway_uninstall
        code_bad, _ = updater.handle_request({
            "action": "gateway_uninstall",
            "auth": "test-hmac-secret-value-1234",
            "purge": True,
        })
        self.assertEqual(code_bad, 400)

        with mock.patch.object(updater, "perform_gateway_uninstall") as mock_uninst:
            code_u, body_u = updater.handle_request({
                "action": "gateway_uninstall",
                "auth": "test-hmac-secret-value-1234",
            })
            self.assertEqual(code_u, 202)
            self.assertEqual(body_u["state"], "uninstalling")
            updater.GATEWAY_RUNNING = False

        self.assertIn("gateway_repair", updater.CAPABILITIES)
        self.assertIn("gateway_uninstall", updater.CAPABILITIES)
        self.assertIn("include.conf", updater.REQUIRED_GATEWAY_ASSETS)


if __name__ == "__main__":
    unittest.main()
