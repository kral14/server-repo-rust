import json, os, unittest
from unittest.mock import patch
os.environ.setdefault('MD_PUBLIC_SUFFIX','projects.invalid')
import controller as c

class PrivateRoute(unittest.TestCase):
    def target(self,network="md-vpn",hostport="19091",name="web",address='172.18.0.4'):
        info={"Networks":{network:{"IPAddress":address}},
              "Ports":{"19091/tcp":[{"HostIp":"127.0.0.1","HostPort":hostport}]}}
        with patch.object(c,'run',return_value=json.dumps(info)):
            return c.private_docker_target(name,19091,'172.18.0.1')

    def test_same_network_binding(self):
        self.assertEqual(self.target(),'172.18.0.4:19091')

    def test_wrong_network_or_binding(self):
        self.assertFalse(self.target('other'))
        self.assertFalse(self.target(hostport="19092"))
        self.assertFalse(self.target(address=''))
        self.assertFalse(self.target(address='172.18.0.1'))

    def test_control_services(self):
        for name in ('masterdeploy','mdhttps','mdwg','portainer','md-demo-1'):
            self.assertFalse(self.target(name=name))

    def test_missing_link(self):
        with patch.object(c,'run',side_effect=OSError()):
            self.assertFalse(c.edge_connected())
