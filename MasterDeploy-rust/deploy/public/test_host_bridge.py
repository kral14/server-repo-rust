import json
import socket
import unittest
from unittest.mock import Mock, patch
from pathlib import Path

import funnel
import host_bridge as bridge


class HostBridgeTests(unittest.TestCase):
    def test_landing_stays_on_current_funnel(self):
        shared = "node.team.ts.net:8443"
        text = funnel.landing_redirect(shared, "md-path-a", "node.team.ts.net")
        self.assertIn("location = /p/a/", text)
        self.assertIn("return 307 https://node.team.ts.net/$is_args$args", text)
        for target in ("untrusted.net", shared, "node.team.ts.net:9443"):
            with self.assertRaises(ValueError):
                funnel.landing_redirect(shared, "md-path-a", target)

    def test_loopback_data_and_teardown(self):
        with socket.socket() as origin, socket.socket() as probe:
            origin.bind(("127.0.0.1", 0))
            origin.listen()
            origin.settimeout(3)
            for port in range(18990, 18999):
                try:
                    probe.bind(("127.0.0.1", port))
                    break
                except OSError:
                    continue
            else:
                self.skipTest("No local testing port")
            probe.close()
            self.addCleanup(bridge.reconcile, [], {}, Path("/tmp"))
            addresses = {"app": "127.0.0.1:" + str(origin.getsockname()[1])}
            self.assertEqual(bridge.reconcile([(port,"app",None),(22,"app",None)], addresses, Path("/tmp")), [port])
            with socket.create_connection(("127.0.0.1", port),timeout=3) as client, origin.accept()[0] as server:
                server.settimeout(3)
                client.sendall(b"request")
                self.assertEqual(server.recv(7), b"request")
                server.sendall(b"response")
                self.assertEqual(client.recv(8), b"response")
            self.assertEqual(bridge.reconcile([], {}, Path("/tmp")), [])
            with self.assertRaises(OSError):
                socket.create_connection(("127.0.0.1", port), timeout=1)

    def test_recover_stopped_and_throttle(self):
        cfg = [{"Id":"abc","State":{"Running":True}}, {"HostConfig":{"NetworkMode":"container:abc"},"State":{"Running":False,"Restarting":False}}]
        run = Mock(return_value=json.dumps(cfg))
        with patch.object(bridge,"next_check",0):
            bridge.recover(run)
            run.assert_called_with("docker","start","md-links")
            bridge.recover(run)
            self.assertEqual(run.call_count,2)

    def test_nginx_recovery_rejoins_sidecar_immediately(self):
        cfg = [{"Id":"abc","State":{"Running":False,"Restarting":False}}, {"HostConfig":{"NetworkMode":"container:abc"},"State":{"Running":True}}]
        run = Mock(return_value=json.dumps(cfg))
        with patch.object(bridge,"next_check",0):
            bridge.recover(run)
            self.assertEqual(run.call_args_list[-2].args, ("docker","start","mdhttps"))
            run.assert_called_with("docker","restart","md-links",timeout=25)

    def test_recover_isolated_namespace(self):
        cfg = [{"Id":"abc","State":{"Running":True}}, {"HostConfig":{"NetworkMode":"container:abc"},"State":{"Running":True}}]
        run = Mock(side_effect=[json.dumps(cfg), "", "default via 172.20.0.1", "", ""])
        with patch.object(bridge,"next_check",0):
            bridge.recover(run)
            run.assert_any_call("docker","restart","md-links",timeout=25)
