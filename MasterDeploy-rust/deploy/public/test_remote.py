import unittest
from unittest.mock import patch
import sqlite3
import remote

class RemoteTests(unittest.TestCase):
    def test_validate(self):
        pin = 'ssh-ed25519 AAAA'
        key = '-----BEGIN OPENSSH PRIVATE KEY-----'
        remote.validate_host('10.0.0.1','ubuntu',pin,key)
        for ip,user in [('127.0.0.1','root'),('169.254.169.254','ubuntu'),('::1','root'),
                        ('10.0.0.2','-bad'),('10.0.0.1','root;id')]:
            with self.assertRaises(ValueError): remote.validate_host(ip,user,pin,key)
        for name,port in [('masterdeploy',8080),('ok',2375),('a;id',8080),('a',22)]:
            self.assertFalse(remote.target_ok(name,port))
        self.assertTrue(remote.target_ok('my-docker-service',8080))

    def test_headers(self):
        self.assertEqual(remote.secret_for('FOO=bar'),'')
        self.assertEqual(remote.secret_for('GATEWAY_SECRET=test-only'),'test-only')
        for env in ['GATEWAY_SECRET=a"; return 200;', 'GATEWAY_SECRET=$http_host',
                    'GATEWAY_SECRET=test-only\nGATEWAY_SECRET=test-second']:
            with self.assertRaises(ValueError):remote.secret_for(env)

    def test_disabled_and_untrusted(self):
        db=sqlite3.connect(':memory:')
        self.addCleanup(db.close)
        db.executescript("""
        CREATE TABLE gateway_public(primary_id,backup_id);
        CREATE TABLE servers(id,ip,ssh_user,host_key_public,ssh_key_id,ssh_key,host_key_status);
        CREATE TABLE applications(id,name,port,server_id,env_vars);
        CREATE TABLE ssh_keys(id,private_key);
        INSERT INTO gateway_public VALUES('a',NULL);
        INSERT INTO servers VALUES('s','10.0.0.2','ubuntu','ssh-ed25519 AAAA',NULL,'-----BEGIN OPENSSH PRIVATE KEY-----','unverified');
        INSERT INTO applications VALUES('a','api',8080,'s','');
        """)
        with patch.object(remote,'Tunnel') as factory:
            self.assertFalse(remote.reconcile(db,{'a'}))
            factory.assert_not_called()
            db.execute("update servers set host_key_status='trusted'")
            factory.return_value.address='test'
            self.assertEqual(remote.reconcile(db,{'a'}),{'a':'test'})
            self.assertFalse(remote.reconcile(db,set()))
            factory.return_value.close.assert_called_once()

if __name__=='__main__':unittest.main()
