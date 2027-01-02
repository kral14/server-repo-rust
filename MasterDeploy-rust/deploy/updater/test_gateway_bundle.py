"""Gateway rollout tests. All host paths and service actions are isolated."""
import json
import os
from pathlib import Path
import sys
import tempfile
import time
import unittest
from unittest import mock

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import updater as u

META = {"Config": {"Labels": {u.BUNDLE_LABEL: "1"}}}
REF = u.FIXED_IMAGE + "@sha256:" + "a" * 64


class SourceTests(unittest.TestCase):
    def test_untrusted_source_or_protocol_rejected(self):
        with mock.patch.object(u, "run_cmd") as cmd:
            for ref in ("other@" + REF.split("@")[1], u.FIXED_IMAGE + ":latest"):
                with self.assertRaises(RuntimeError):
                    u._read_bundle(ref)
            with self.assertRaises(RuntimeError):
                u.GatewayBundle(REF, {"Config": {"Labels": {u.BUNDLE_LABEL: "9"}}})
            cmd.assert_not_called()

    def test_preloaded_requires_version_and_full_digest(self):
        with mock.patch.object(u, "save_status") as save:
            for args in (("nightly", REF.split("@")[1]), ("v1.0.204", "latest")):
                with self.assertRaises(ValueError):
                    u.perform_update(*args, preloaded=True)
            save.assert_not_called()

    def test_incomplete_bundle_cleans_up(self):
        cid = "b" * 64
        with mock.patch.object(u, "run_cmd", return_value=mock.Mock(stdout=cid)) as cmd:
            with self.assertRaises(RuntimeError):
                u._read_bundle(REF)
            cmd.assert_called_with(["docker", "rm", "-v", cid], timeout=20)

    def test_coherent_report_requires_fresh_healthy_route(self):
        report = dict(routes={"app":dict(active=True, route_status=200)}, cleanup=[], gateway_bundle="ok")
        with tempfile.TemporaryDirectory() as tmp, mock.patch.object(u, "PUBLIC_DIR", Path(tmp)), \
                mock.patch.object(u, "_gateway_active", return_value=True), mock.patch.object(u.time, "sleep"):
            path = Path(tmp) / "report/status.json"
            path.parent.mkdir()
            def emit(**kw):
                path.write_text(json.dumps({**report, "time":time.time(), **kw}))
            for overrides in ({"time":0}, {"gateway_bundle":"old"},
                              {"routes":{"app":dict(active=True, route_status=503)}}, {"routes":{}}):
                emit(**overrides)
                with self.assertRaises(RuntimeError):
                    u._wait_gateway("ok", 0, {"app"})
            emit()
            with self.assertRaises(RuntimeError):
                u._wait_gateway("ok", path.stat().st_mtime_ns, {"app"})
            u._wait_gateway("ok", 0, {"app"})


@unittest.skipUnless(getattr(os, "geteuid", lambda: -1)() == 0, "requires isolated Linux root directory")
class RolloutTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.cache, self.live = [Path(temp.name)/name for name in ("cache", "live")]
        for folder in (self.cache, self.live):
            folder.mkdir(mode=0o700)
        (self.live/"report").mkdir()
        (self.live/"split-edge").write_text("keep")
        self.files = {n: (HERE.parent/"public"/n).read_bytes() for n in u.REQUIRED_GATEWAY_ASSETS}
        (self.live/"include.conf").write_bytes(self.files["include.conf"])
        self.script = self.live/"controller.py"
        self.script.write_bytes(b"# legacy")
        self.report()
        for k, val in dict(ASSET_CACHE=self.cache, PUBLIC_DIR=self.live,
                           _gateway_active=mock.Mock(return_value=True),
                           _read_bundle=mock.Mock(return_value=self.files),
                           run_cmd=mock.Mock(side_effect=self.restart)).items():
            patch = mock.patch.object(u, k, val)
            patch.start()
            self.addCleanup(patch.stop)

    def report(self):
        path = self.live/"report/status.json"
        digest = None if self.script.read_bytes()==b"# legacy" else u._bundle_id(
            {n:(self.live/n).read_bytes() for n in self.files})
        path.write_text(json.dumps(dict(time=time.time(), gateway_bundle=digest, cleanup=[],
            routes={"ok":dict(active=True, route_status=200), "old":dict(active=True, route_status=503)})))
        os.utime(path, times=(time.time(), time.time()+1))

    def restart(self, args, **kw):
        self.assertEqual(args, ["systemctl","restart","mdpublic.service"])
        self.report()

    def test_update_and_restore(self):
        package = u.GatewayBundle(REF, META)
        self.assertEqual(package.protected, {"ok"})
        package.apply()
        self.assertEqual(self.script.read_bytes(), self.files["controller.py"])
        self.assertEqual(u._report()["gateway_bundle"], package.digest)
        package.rollback()
        self.assertEqual(self.script.read_bytes(), b"# legacy")
        self.assertFalse((self.live/"remote.py").exists())
        self.assertFalse(list(self.cache.iterdir()))
        self.assertEqual((self.live/"split-edge").read_text(), "keep")
        self.assertEqual(u.run_cmd.call_count, 2)

    def test_inactive_split_service_rejected(self):
        u._gateway_active.return_value = False
        u.run_cmd.side_effect = None
        u.run_cmd.return_value.stdout = "inactive"
        with self.assertRaises(RuntimeError):
            u.GatewayBundle(REF, META)

    def test_disabled_plugin_cache_only(self):
        (self.live/"split-edge").unlink()
        self.script.unlink()
        u._gateway_active.return_value = False
        u.GatewayBundle(REF,META).apply()
        self.assertTrue((self.cache/"controller.py").exists())
        self.assertFalse(self.script.exists())
        u.run_cmd.assert_not_called()

    def test_link_and_bind_mount_change_rejected(self):
        (self.live/"remote.py").symlink_to(self.script)
        with self.assertRaises(RuntimeError):
            u.GatewayBundle(REF, META)
        (self.live/"remote.py").unlink()
        (self.live/"include.conf").write_text("# custom")
        with self.assertRaises(RuntimeError):
            u.GatewayBundle(REF, META)
        u.run_cmd.assert_not_called()
