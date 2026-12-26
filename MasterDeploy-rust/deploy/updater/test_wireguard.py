import unittest
from unittest.mock import patch
import updater as u

class WireGuardTest(unittest.TestCase):
    def test_controls(self):
        req=dict(action="wireguard_install",auth="test",endpoint="192.0.2.1")
        with patch.object(u,"get_secret",return_value="test"),patch.object(u.threading,"Thread") as worker,patch.object(u,"WG_RUNNING",False):
            for extra,code in [({"auth":"wrong"},401),({"image":"other"},400),({"endpoint":"bad"},400)]:
                self.assertEqual(u.handle_request({**req,**extra})[0],code)
            worker.assert_not_called()
            self.assertEqual(u.handle_request(req)[0],202)
            self.assertEqual(u.handle_request(req)[0],409)
            self.assertEqual(u.handle_request(dict(action="wireguard_status",auth="test"))[1]["state"],"installing")
            worker.return_value.start.assert_called_once()
