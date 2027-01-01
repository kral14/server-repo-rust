import json
from contextlib import closing
import os
import sqlite3
import subprocess
import sys
import tempfile
import unittest
import uuid
from pathlib import Path
from unittest import mock

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
os.environ.setdefault("MD_PUBLIC_SUFFIX", "example.sslip.io")

import controller  # noqa: E402
import funnel  # noqa: E402


class PassiveHealthTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.cert = self.root / "cert"
        self.out = self.cert / "public-routes"
        self.report = self.root / "report"
        self.out.mkdir(parents=True)
        self.report.mkdir(parents=True)
        self.db_path = self.root / "masterdeploy.db"
        self.rev_a = str(uuid.uuid4())
        self.rev_b = str(uuid.uuid4())

        con = sqlite3.connect(self.db_path)
        con.execute("CREATE TABLE plugins(id TEXT PRIMARY KEY, installed INTEGER NOT NULL)")
        con.execute("INSERT INTO plugins VALUES('mastergateway', 1)")
        con.execute(
            "CREATE TABLE gateway_public(slug TEXT PRIMARY KEY, primary_id TEXT NOT NULL, backup_id TEXT, health TEXT NOT NULL, revision TEXT NOT NULL)"
        )
        con.execute(
            "CREATE TABLE gateway_public_checks(slug TEXT PRIMARY KEY, requested_at INTEGER NOT NULL)"
        )
        con.execute(
            "CREATE TABLE applications(id TEXT PRIMARY KEY, name TEXT NOT NULL, port INTEGER NOT NULL, server_id TEXT NOT NULL, env_vars TEXT NOT NULL DEFAULT '')"
        )
        con.execute(
            "CREATE TABLE servers(id TEXT PRIMARY KEY, name TEXT NOT NULL, ip TEXT NOT NULL, host_key_status TEXT, host_key_public TEXT)"
        )
        con.execute("INSERT INTO servers VALUES('s1','local','local','','')")
        con.execute("INSERT INTO applications VALUES('app-a','svc-a',8081,'s1','')")
        con.execute("INSERT INTO applications VALUES('app-b','svc-b',8082,'s1','')")
        con.execute("INSERT INTO gateway_public VALUES('route-a','app-a',NULL,'/health',?)", (self.rev_a,))
        con.execute("INSERT INTO gateway_public VALUES('route-b','app-b',NULL,'/health',?)", (self.rev_b,))
        con.commit()
        con.close()

        for slug in ("route-a", "route-b"):
            live = self.cert / "live" / f"{slug}.example.sslip.io"
            live.mkdir(parents=True)
            (live / "fullchain.pem").write_text("cert", encoding="utf-8")
            (live / "privkey.pem").write_text("key", encoding="utf-8")

        self.patches = [
            mock.patch.object(controller, "ROOT", self.root),
            mock.patch.object(controller, "CERT", self.cert),
            mock.patch.object(controller, "OUT", self.out),
            mock.patch.object(controller, "STATE_PATH", self.report / "state.json"),
            mock.patch.object(controller, "DB", f"file:{self.db_path}?mode=ro"),
            mock.patch.object(controller, "edge_settings", return_value={}),
            mock.patch.object(controller, "resolve_auth_upstream", return_value="http://127.0.0.1:19999"),
            mock.patch.object(controller, "apply", return_value=None),
            mock.patch.object(funnel, "available", return_value={}),
        ]
        for p in self.patches:
            p.start()

    def tearDown(self):
        for p in reversed(self.patches):
            p.stop()
        self.tmp.cleanup()

    def read_status(self):
        return json.loads((self.report / "status.json").read_text(encoding="utf-8"))

    def test_proxied_zone_is_scoped_and_coexists_with_old_sites(self):
        with closing(sqlite3.connect(self.db_path)) as db:
            db.execute("UPDATE gateway_public SET slug='lechek.mdgate.win' WHERE slug='route-a'")
            db.commit()
        with mock.patch.object(controller,'targets',return_value={'app-a':'127.0.0.1:8081'}), \
                mock.patch.object(controller,'run',return_value=''), \
                mock.patch.object(controller,'issue') as issue:
            controller.sync()
            self.assertNotIn('lechek.mdgate.win',self.read_status()['routes'])
            (self.root/'cloudflare.zone').write_text('mdgate.win')
            controller.sync()
            self.assertNotIn('lechek.mdgate.win',self.read_status()['routes'])
            self.assertEqual(self.read_status()['cloudflare_zone'],'')
            (self.root/'cloudflare.confirmed').write_text('mdgate.win')
            controller.sync()
            status=self.read_status()
            self.assertEqual(status['cloudflare_zone'],'mdgate.win')
            self.assertEqual(status['routes']['lechek.mdgate.win']['hostname'],'lechek.mdgate.win')
            rendered=controller.apply.call_args.args[0]
            self.assertIn('server_name route-b.example.sslip.io;',rendered)
            self.assertIn('md-zone.sock default_server;',rendered)
            self.assertIn('md-zone.sock;\n    server_name lechek.mdgate.win;',rendered)
            self.assertIn('/_public_gate/'+self.rev_a,rendered)
            self.assertNotIn('live/lechek',rendered)
            issue.assert_not_called()
            for slug in ('x.other.win','abc.other.win','admin.mdgate.win','md-path-test.mdgate.win','a.b.mdgate.win'):
                self.assertFalse(controller.validate(slug,'/',self.rev_a,'mdgate.win'))
            (self.root/'cloudflare.zone').write_text('bad.zone;deny all')
            controller.sync()
            self.assertNotIn('md-zone.sock',controller.apply.call_args.args[0])

    def test_only_compatible_saved_backups_are_routed(self):
        with closing(sqlite3.connect(self.db_path)) as con:
            con.execute("CREATE TABLE gateway_routes(port,app_id,fallback)")
            con.execute("INSERT INTO gateway_routes VALUES(18080,'app-a','app-b')")
            con.execute("UPDATE gateway_public SET backup_id='app-b' WHERE primary_id='app-a'")
            con.execute("CREATE TABLE pairs(primary_id,backup_id)")
            con.execute("CREATE VIEW gateway_replicas AS SELECT * FROM pairs")
            con.execute("INSERT INTO pairs VALUES('app-a','app-b')")
            self.assertEqual(controller.read_routes(con, local=True), [(18080,'app-a','app-b')])
            self.assertEqual(controller.read_routes(con)[0][2], 'app-b')
            con.execute("DELETE FROM pairs")
            self.assertEqual(controller.read_routes(con, local=True), [(18080,'app-a',None)])
            self.assertEqual(controller.read_routes(con)[0], ('route-a','app-a',None,'/health',self.rev_a))
            self.assertEqual(con.execute('SELECT fallback FROM gateway_routes').fetchone()[0], 'app-b')

    def test_zero_idle_probes_by_default_and_idle_does_not_imply_health(self):
        probes = []
        with mock.patch.dict(os.environ, {}, clear=False):
            os.environ.pop("MD_PUBLIC_ENABLE_HEALTH_PROBES", None)
            with mock.patch.object(controller, "targets", return_value={"app-a": "127.0.0.1:8081", "app-b": "127.0.0.1:8082"}), \
                 mock.patch.object(controller, "run", return_value=""), \
                 mock.patch.object(controller, "probe", side_effect=lambda *a, **kw: probes.append(a) or "200"):
                controller.sync()
                controller.sync()

        self.assertEqual(probes, [], "Default periodic sync must execute ZERO upstream probes")
        status = self.read_status()
        self.assertFalse(status["probes_enabled"])
        ra = status["routes"]["route-a"]
        self.assertEqual(ra["main"], "—")
        self.assertEqual(ra["status_source"], "idle")
        self.assertIsNone(ra["last_ok_at"])
        self.assertIn("avtomatik yoxlama söndürülüb", ra["message"].lower())

    def test_actual_visitor_responses_drive_status_and_retain_last_ok_at(self):
        # Legacy 6-field log must NOT falsely attribute final 200 to primary
        legacy_log = "MDPUB route-a.example.sslip.io 2026-12-26T00:55:00+00:00 200 512 0.010\n"
        # MDPUB2 primary 200
        logs_round_1 = (
            'MDPUB2 route-a.example.sslip.io 2026-12-26T01:00:00+00:00 200 512 0.012 '
            '"127.0.0.1:8081" "200"\n'
        )
        # MDPUB2 after rotation with only 502 on primary
        logs_round_2 = (
            'MDPUB2 route-a.example.sslip.io 2026-12-26T01:05:00+00:00 502 157 0.004 '
            '"127.0.0.1:8081" "502"\n'
        )

        with mock.patch.object(controller, "targets", return_value={"app-a": "127.0.0.1:8081", "app-b": "127.0.0.1:8082"}), \
             mock.patch.object(controller, "probe", side_effect=AssertionError("probe must not run")):
            with mock.patch.object(controller, "run", return_value=legacy_log):
                controller.sync()
            sl = self.read_status()["routes"]["route-a"]
            self.assertEqual(sl["route_status"], "200")
            self.assertEqual(sl["main"], "—")
            self.assertEqual(sl["served_by"], "unknown")
            self.assertIn("marşrut cavabı: 200", sl["message"])

            with mock.patch.object(controller, "run", return_value=logs_round_1):
                controller.sync()
            s1 = self.read_status()["routes"]["route-a"]
            self.assertEqual(s1["main"], "200")
            self.assertEqual(s1["route_status"], "200")
            self.assertEqual(s1["served_by"], "primary")
            self.assertEqual(s1["status_source"], "traffic")
            self.assertEqual(s1["last_ok_at"], "2026-12-26T01:00:00+00:00")

            # Simulate log rotation where earlier 200 scrolled out, only 502 remains
            with mock.patch.object(controller, "run", return_value=logs_round_2):
                controller.sync()
            s2 = self.read_status()["routes"]["route-a"]
            self.assertEqual(s2["main"], "502")
            self.assertEqual(s2["route_status"], "502")
            self.assertEqual(s2["served_by"], "none")
            self.assertEqual(s2["errors"], 1)
            self.assertEqual(s2["last_ok_at"], "2026-12-26T01:00:00+00:00")
            self.assertIn("502", s2["message"])

    def test_backup_failover_attributes_primary_502_and_backup_200(self):
        con = sqlite3.connect(self.db_path)
        con.execute("UPDATE gateway_public SET backup_id = 'app-b' WHERE slug = 'route-a'")
        con.commit()
        con.close()

        failover_log = (
            'MDPUB2 route-a.example.sslip.io 2026-12-26T01:10:00+00:00 200 120 0.008 '
            '"127.0.0.1:8081, 127.0.0.1:8082" "502, 200"\n'
        )
        with mock.patch.object(controller, "targets", return_value={"app-a": "127.0.0.1:8081", "app-b": "127.0.0.1:8082"}), \
             mock.patch.object(controller, "run", return_value=failover_log), \
             mock.patch.object(controller, "probe", side_effect=AssertionError("probe must not run")):
            controller.sync()
        ra = self.read_status()["routes"]["route-a"]
        self.assertEqual(ra["route_status"], "200")
        self.assertEqual(ra["main"], "502", "Primary must reflect 502, NOT backup 200")
        self.assertEqual(ra["backup"], "200")
        self.assertEqual(ra["served_by"], "backup")
        self.assertEqual(ra["last_ok_at"], "2026-12-26T01:10:00+00:00")
        self.assertIn("ehtiyat xidmət verdi: 200", ra["message"])
        self.assertIn("əsas: 502", ra["message"])

    def test_same_hostname_multiple_funnel_ports_isolation(self):
        con = sqlite3.connect(self.db_path)
        con.execute("DELETE FROM gateway_public")
        con.execute("INSERT INTO gateway_public VALUES('md-funnel-443','app-a',NULL,'/',?)", (self.rev_a,))
        con.execute("INSERT INTO gateway_public VALUES('md-funnel-10000','app-b',NULL,'/',?)", (self.rev_b,))
        con.commit()
        con.close()

        # Both Funnel ports share exact same DNS hostname!
        shared_dns = "md.example.ts.net"
        logs = (
            'MDPUB2 md-funnel-443 2026-12-26T01:20:00+00:00 200 100 0.003 "127.0.0.1:8081" "200"\n'
            'MDPUB2 md-funnel-10000 2026-12-26T01:21:00+00:00 503 383 0.002 "127.0.0.1:8082" "502"\n'
        )
        captured = []
        with mock.patch.object(funnel, "available", return_value={443: shared_dns, 10000: f"{shared_dns}:10000"}), \
             mock.patch.object(controller, "targets", return_value={"app-a": "127.0.0.1:8081", "app-b": "127.0.0.1:8082"}), \
             mock.patch.object(controller, "run", return_value=logs), \
             mock.patch.object(controller, "apply", side_effect=lambda cfg: captured.append(cfg)), \
             mock.patch.object(controller, "probe", side_effect=AssertionError("probe must not run")):
            controller.sync()

        self.assertIn("log_format md_funnel_443 'MDPUB2 md-funnel-443 ", captured[0])
        self.assertIn("log_format md_funnel_10000 'MDPUB2 md-funnel-10000 ", captured[0])
        self.assertIn("access_log /dev/stdout md_funnel_443;", captured[0])
        self.assertIn("access_log /dev/stdout md_funnel_10000;", captured[0])

        routes = self.read_status()["routes"]
        r443 = routes["md-funnel-443"]
        r10k = routes["md-funnel-10000"]
        self.assertEqual((r443["count"], r443["errors"], r443["main"], r443["route_status"]), (1, 0, "200", "200"))
        self.assertEqual((r10k["count"], r10k["errors"], r10k["main"], r10k["route_status"]), (1, 1, "502", "503"))
        self.assertEqual(r443["last_ok_at"], "2026-12-26T01:20:00+00:00")
        self.assertIsNone(r10k["last_ok_at"])

    def test_manual_check_now_is_project_scoped_and_runs_once_per_request(self):
        con = sqlite3.connect(self.db_path)
        con.execute("INSERT INTO gateway_public_checks VALUES('route-a', 1000)")
        con.commit()
        con.close()

        probed = []
        with mock.patch.object(controller, "targets", return_value={"app-a": "127.0.0.1:8081", "app-b": "127.0.0.1:8082"}), \
             mock.patch.object(controller, "run", return_value=""), \
             mock.patch.object(controller, "probe", side_effect=lambda addr, *a, **kw: probed.append(addr) or "200"):
            controller.sync()
            self.assertEqual(probed, ["127.0.0.1:8081", None])
            ra = self.read_status()["routes"]["route-a"]
            rb = self.read_status()["routes"]["route-b"]
            self.assertEqual(ra["main"], "200")
            self.assertEqual(ra["status_source"], "manual")
            self.assertIsNotNone(ra["checked_at"])
            self.assertFalse(ra["check_pending"])
            self.assertEqual(rb["main"], "—")
            self.assertEqual(rb["status_source"], "idle")

            # Subsequent sync with same requested_at must NOT probe again
            controller.sync()
            self.assertEqual(len(probed), 2)

            # New monotonic request triggers probe only for route-a again
            con = sqlite3.connect(self.db_path)
            con.execute("UPDATE gateway_public_checks SET requested_at = 2000 WHERE slug = 'route-a'")
            con.commit()
            con.close()
            controller.sync()
            self.assertEqual(len(probed), 4)

    def test_opt_in_periodic_probes_still_work(self):
        probed = []
        with mock.patch.dict(os.environ, {"MD_PUBLIC_ENABLE_HEALTH_PROBES": "1"}), \
             mock.patch.object(controller, "targets", return_value={"app-a": "127.0.0.1:8081", "app-b": "127.0.0.1:8082"}), \
             mock.patch.object(controller, "run", return_value=""), \
             mock.patch.object(controller, "probe", side_effect=lambda addr, *a, **kw: probed.append(addr) or "200"):
            controller.sync()
        self.assertEqual(len(probed), 4)
        self.assertTrue(self.read_status()["probes_enabled"])

    def test_missing_backends_emit_localized_503_and_preserve_routes(self):
        captured = []
        with mock.patch.object(controller, "targets", return_value={}), \
             mock.patch.object(controller, "run", return_value=""), \
             mock.patch.object(controller, "apply", side_effect=lambda cfg: captured.append(cfg)):
            controller.sync()
        self.assertEqual(len(captured), 1)
        self.assertIn("return 503", captured[0])
        self.assertIn("Xidmət müvəqqəti əlçatan deyil", captured[0])
        self.assertIn("route-a.example.sslip.io", captured[0])
        self.assertIn("route-b.example.sslip.io", captured[0])

        # Also compatible with Funnel render and shared path_site
        unavail = controller.render_unavailable("md-funnel-443.example.sslip.io", self.rev_a)
        funnel_cfg = funnel.render(unavail, 443, "gw.example.ts.net")
        self.assertIn("listen 127.0.0.1:19443;", funnel_cfg)
        self.assertIn("return 503", funnel_cfg)
        locs = []
        path_cfg = funnel.path_site(unavail, "gw.example.ts.net:8443", "md-path-demo", self.rev_a, locs)
        self.assertIn("return 503", path_cfg)
        self.assertEqual(len(locs), 1)

    def test_nginx_safe_failover_no_write_replay_and_localized_503(self):
        template = (HERE / "site.template").read_text(encoding="utf-8")
        site_ok = (
            template.replace("listen 443 ssl;", "listen 127.0.0.1:19001;")
            .replace("ssl_certificate /etc/letsencrypt/live/@HOST@/fullchain.pem;", "")
            .replace("ssl_certificate_key /etc/letsencrypt/live/@HOST@/privkey.pem;", "")
            .replace("ssl_protocols TLSv1.2 TLSv1.3;", "")
            .replace("@ID@", "t1")
            .replace("@HOST@", "one.test")
            .replace("@REV@", "r1")
            .replace("@PRIMARY@", "127.0.0.1:21001")
            .replace("@BACKUP@", "server 127.0.0.1:21002 backup;")
            .replace("@AUTH_UPSTREAM@", "http://127.0.0.1:19999")
        )
        site_down = (
            template.replace("listen 443 ssl;", "listen 127.0.0.1:19002;")
            .replace("ssl_certificate /etc/letsencrypt/live/@HOST@/fullchain.pem;", "")
            .replace("ssl_certificate_key /etc/letsencrypt/live/@HOST@/privkey.pem;", "")
            .replace("ssl_protocols TLSv1.2 TLSv1.3;", "")
            .replace("@ID@", "t2")
            .replace("@HOST@", "two.test")
            .replace("@REV@", "r2")
            .replace("@PRIMARY@", "127.0.0.1:21001")
            .replace("@BACKUP@", "server 127.0.0.1:21003 backup;")
            .replace("@AUTH_UPSTREAM@", "http://127.0.0.1:19999")
        )
        f443 = funnel.render(
            template.replace("@ID@", "f1").replace("@REV@", "rf1").replace("@PRIMARY@", "127.0.0.1:21002").replace("@BACKUP@", "").replace("@AUTH_UPSTREAM@", "http://127.0.0.1:19999"),
            443,
            "md.example.ts.net",
        )
        f10k = funnel.render(
            template.replace("@ID@", "f2").replace("@REV@", "rf2").replace("@PRIMARY@", "127.0.0.1:21003").replace("@BACKUP@", "").replace("@AUTH_UPSTREAM@", "http://127.0.0.1:19999"),
            10000,
            "md.example.ts.net:10000",
        )
        cfg = f"""log_format md_public_v2 'MDPUB2 $server_name $time_iso8601 $status $body_bytes_sent $request_time "$upstream_addr" "$upstream_status"';
log_format md_funnel_443 'MDPUB2 md-funnel-443 $time_iso8601 $status $body_bytes_sent $request_time "$upstream_addr" "$upstream_status"';
log_format md_funnel_10000 'MDPUB2 md-funnel-10000 $time_iso8601 $status $body_bytes_sent $request_time "$upstream_addr" "$upstream_status"';
map $http_upgrade $md_connection {{ default upgrade; '' close; }}
limit_req_zone $binary_remote_addr zone=md_public_rate:1m rate=1000r/s;
server {{ listen 127.0.0.1:19999; return 204; }}
server {{ listen 127.0.0.1:21001; return 502; }}
server {{
    listen 127.0.0.1:21002;
    location / {{
        access_log /tmp/backup.log;
        return 200 "BACKUP_OK";
    }}
}}
server {{ listen 127.0.0.1:21003; return 502; }}
{site_ok}
{site_down}
{f443}
{f10k}
"""
        script = f"""set -eu
cat >/etc/nginx/conf.d/default.conf <<'CONF'
{cfg}
CONF
: >/tmp/backup.log
nginx
# 1. GET must safely fail over to backup
out=$(wget -qO- --header='Host: one.test' http://127.0.0.1:19001/)
test "$out" = "BACKUP_OK"
# 2. POST must NOT replay to backup and must return localized 503
before=$(wc -l < /tmp/backup.log)
(printf 'POST / HTTP/1.1\r\nHost: one.test\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: 3\r\nConnection: close\r\n\r\nx=1'; sleep 0.3) | nc 127.0.0.1 19001 > /tmp/post_body
after=$(wc -l < /tmp/backup.log)
grep -q "HTTP/1.1 503" /tmp/post_body
test "$before" = "$after"
grep -q "Xidmət müvəqqəti əlçatan deyil" /tmp/post_body
# 3. GET when BOTH primary and backup fail must return localized 503
(printf 'GET / HTTP/1.1\r\nHost: two.test\r\nConnection: close\r\n\r\n'; sleep 0.3) | nc 127.0.0.1 19002 > /tmp/down_body
grep -q "HTTP/1.1 503" /tmp/down_body
grep -q "Xidmət müvəqqəti əlçatan deyil" /tmp/down_body
# 4. Same hostname, bare Host header on two Funnel ports must log distinct slot keys
(printf 'GET / HTTP/1.1\r\nHost: md.example.ts.net\r\nConnection: close\r\n\r\n'; sleep 0.2) | nc 127.0.0.1 19443 >/dev/null
(printf 'GET / HTTP/1.1\r\nHost: md.example.ts.net\r\nConnection: close\r\n\r\n'; sleep 0.2) | nc 127.0.0.1 19445 >/dev/null
echo NGINX_PASS
"""
        proc = subprocess.run(
            ["docker", "run", "--rm", "--network", "none", "-i", "nginx:stable-alpine", "sh"],
            input=script.encode("utf-8"),
            capture_output=True,
        )
        if proc.returncode != 0:
            self.fail(f"nginx test failed (exit {proc.returncode})\nSTDOUT:\n{proc.stdout.decode(errors='replace')}\nSTDERR:\n{proc.stderr.decode(errors='replace')}")
        out_txt = proc.stdout.decode("utf-8", errors="replace")
        self.assertIn("NGINX_PASS", out_txt)
        # Prove nginx emitted real upstream telemetry for failover (502, 200) and isolated Funnel keys!
        self.assertIn('"127.0.0.1:21001, 127.0.0.1:21002" "502, 200"', out_txt)
        self.assertRegex(out_txt, r'MDPUB2 md-funnel-443 .* 200 .* "127\.0\.0\.1:21002" "200"')
        self.assertRegex(out_txt, r'MDPUB2 md-funnel-10000 .* 503 .* "127\.0\.0\.1:21003" "502"')

    def test_dynamic_network_discovery_and_no_152_hardcoding(self):
        # Default samples empty (no 172.29.152.x hardcoding)
        with mock.patch.dict(os.environ, {}, clear=False):
            os.environ.pop("MD_DEMO_PRIMARY", None)
            os.environ.pop("MD_DEMO_BACKUP", None)
            self.assertEqual(controller.load_samples(), {})

        # Arbitrary valid slug allowed in edge.json (no 'stafftime'-only lock)
        edge_file = self.root / "edge.json"
        edge_file.write_text(json.dumps({"my-app": "app.custom-domain.org"}), encoding="utf-8")
        with mock.patch.object(controller, "EDGE", edge_file):
            # Undo setUp edge_settings mock temporarily
            self.patches[-4].stop()
            try:
                loaded = controller.edge_settings()
                self.assertEqual(loaded, {"my-app": "app.custom-domain.org"})
            finally:
                self.patches[-4].start()

        # Dynamic auth upstream & bridge gateway (non-172.18 subnet)
        def fake_docker(cmd, *args, **kw):
            if cmd == "docker" and args[:2] == ("network", "inspect"):
                return '[{"Gateway":"172.25.0.1"}]'
            if cmd == "docker" and args[:2] == ("inspect", "masterdeploy"):
                return '{"md-vpn":{"IPAddress":"172.25.0.7"}}'
            if cmd == "docker" and args[:2] == ("inspect", "mdhttps"):
                return '{"md-vpn":{"IPAddress":"172.25.0.9"}}'
            raise AssertionError(f"unexpected docker call: {cmd} {args}")

        with mock.patch.dict(os.environ, {}, clear=False):
            for k in ("MD_CONTROL_URL", "MD_BRIDGE_GATEWAY", "MD_NGINX_IP"):
                os.environ.pop(k, None)
            self.patches[-3].stop()
            try:
                with mock.patch.object(controller, "run", side_effect=fake_docker):
                    self.assertEqual(controller.discover_bridge_gateway(), "172.25.0.1")
                    self.assertEqual(controller.resolve_auth_upstream(), "http://172.25.0.7:3000")
                    self.assertEqual(controller.resolve_nginx_ip(), "172.25.0.9")
            finally:
                self.patches[-3].start()

    def test_nginx_include_conf_mount_loads_active_conf_and_dynamic_auth(self):
        include_conf = (HERE / "include.conf").read_text(encoding="utf-8")
        site_rendered = controller.render(
            "dynamic.example.sslip.io",
            self.rev_a,
            "127.0.0.1:21010",
            "",
            auth_upstream="http://127.0.0.1:19998",
        )
        site_rendered = (
            site_rendered.replace("listen 443 ssl;", "listen 127.0.0.1:19010;")
            .replace(f"ssl_certificate /etc/letsencrypt/live/dynamic.example.sslip.io/fullchain.pem;", "")
            .replace(f"ssl_certificate_key /etc/letsencrypt/live/dynamic.example.sslip.io/privkey.pem;", "")
            .replace("ssl_protocols TLSv1.2 TLSv1.3;", "")
        )
        active_conf = (
            "log_format md_public_v2 'MDPUB2 $server_name $time_iso8601 $status $body_bytes_sent $request_time \"$upstream_addr\" \"$upstream_status\"';\n"
            + site_rendered
            + "\nserver { listen 127.0.0.1:19998; return 204; }\n"
            + "server { listen 127.0.0.1:21010; location / { return 200 \"DYN_OK|$http_x_gateway_secret\"; } }\n"
        )
        script = f"""set -eu
mkdir -p /etc/letsencrypt/public-routes
cat >/etc/nginx/conf.d/mdpublic.conf <<'INC'
{include_conf}
INC
cat >/etc/letsencrypt/public-routes/active.conf <<'ACT'
{active_conf}
ACT
nginx -t
nginx -T | grep -q "/etc/letsencrypt/public-routes/active.conf"
nginx
out=$(wget -qO- --header='Host: dynamic.example.sslip.io' --header='X-Gateway-Secret: spoofed' http://127.0.0.1:19010/)
test "$out" = "DYN_OK|"
echo INCLUDE_MOUNT_PASS
"""
        proc = subprocess.run(
            ["docker", "run", "--rm", "--network", "none", "-i", "nginx:stable-alpine", "sh"],
            input=script.encode("utf-8"),
            capture_output=True,
        )
        if proc.returncode != 0:
            self.fail(
                f"include.conf mount test failed (exit {proc.returncode})\n"
                f"STDOUT:\n{proc.stdout.decode(errors='replace')}\nSTDERR:\n{proc.stderr.decode(errors='replace')}"
            )
        self.assertIn("INCLUDE_MOUNT_PASS", proc.stdout.decode("utf-8", errors="replace"))


if __name__ == "__main__":
    unittest.main()
