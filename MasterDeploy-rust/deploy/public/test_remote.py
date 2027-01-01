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

    def test_separate_host_and_container_ports(self):
        import controller
        # remote.reconcile passes container_port=8080 separately from host port=8082
        db = sqlite3.connect(':memory:')
        self.addCleanup(db.close)
        db.executescript("""
        CREATE TABLE gateway_public(primary_id,backup_id);
        CREATE TABLE servers(id,ip,ssh_user,host_key_public,ssh_key_id,ssh_key,host_key_status);
        CREATE TABLE applications(id,name,port,container_port,server_id,env_vars);
        CREATE TABLE ssh_keys(id,private_key);
        INSERT INTO gateway_public VALUES('a',NULL);
        INSERT INTO servers VALUES('s','10.0.0.2','ubuntu','ssh-ed25519 AAAA',NULL,'-----BEGIN OPENSSH PRIVATE KEY-----','trusted');
        INSERT INTO applications VALUES('a','api-split',8082,8080,'s','');
        """)
        with patch.object(remote, 'Tunnel') as factory:
            factory.return_value.address = 'unix:/run/md-socks/test.sock'
            remote.reconcile(db, {'a'})
            factory.assert_called_once()
            self.assertEqual(factory.call_args.kwargs.get('container_port'), 8080)
            self.assertEqual(factory.call_args.args[2], 8082)

        # controller.private_docker_target matches HostPort=8082 on 8080/tcp and connects to container IP:8080
        inspect_json = ('{"Networks":{"' + controller.VPN_NETWORK + '":{"IPAddress":"172.22.0.9"}},'
                        '"Ports":{"8080/tcp":[{"HostIp":"0.0.0.0","HostPort":"8082"}]}}')
        with patch.object(controller, 'run', return_value=inspect_json):
            self.assertEqual(controller.private_docker_target('api-split', 8082, '172.22.0.1', 8080), '172.22.0.9:8080')
        # Same port mapping (8082->8082) still works seamlessly
        same_json = ('{"Networks":{"' + controller.VPN_NETWORK + '":{"IPAddress":"172.22.0.10"}},'
                     '"Ports":{"8082/tcp":[{"HostIp":"127.0.0.1","HostPort":"8082"}]}}')
        with patch.object(controller, 'run', return_value=same_json):
            self.assertEqual(controller.private_docker_target('api-same', 8082, '172.22.0.1', 8082), '172.22.0.10:8082')

        # remote.Tunnel verifies docker port {name} 8080/tcp maps to :8082 while forwarding 127.0.0.1:8082
        class FakeStdout:
            def fileno(self): return 3
            def close(self): pass
        class FakeProc:
            def __init__(self): self.stdout = FakeStdout()
            def poll(self): return None
            def terminate(self): pass
            def wait(self, timeout=None): return 0
            def kill(self): pass
        with patch.object(remote.subprocess, 'Popen', return_value=FakeProc()) as popen_mock, \
             patch.object(remote.os, 'set_blocking', create=True):
            t = remote.Tunnel('a', 'api-split', 8082, '10.0.0.2', 'ubuntu', 'ssh-ed25519 AAAA',
                              '-----BEGIN OPENSSH PRIVATE KEY-----', 'sig', container_port=8080)
            ssh_cmd = popen_mock.call_args.args[0]
            self.assertIn('docker port api-split 8080/tcp', ssh_cmd[-1])
            self.assertIn(':8082', ssh_cmd[-1])
            self.assertTrue(any('127.0.0.1:8082' in a for a in ssh_cmd), 'SSH tunnel must forward to host port 127.0.0.1:8082')
            t.close()

    def test_gateway_reads_active_version_snapshot_over_editable_fields(self):
        # Round 3: editing next-deploy name/port/container_port must NOT break active V1 Gateway route!
        db = sqlite3.connect(':memory:')
        self.addCleanup(db.close)
        db.executescript("""
        CREATE TABLE gateway_public(primary_id,backup_id);
        CREATE TABLE servers(id,ip,ssh_user,host_key_public,ssh_key_id,ssh_key,host_key_status);
        CREATE TABLE applications(id,name,port,container_port,active_container_name,active_host_port,active_container_port,server_id,env_vars);
        CREATE TABLE ssh_keys(id,private_key);
        INSERT INTO gateway_public VALUES('a',NULL);
        INSERT INTO servers VALUES('s','10.0.0.2','ubuntu','ssh-ed25519 AAAA',NULL,'-----BEGIN OPENSSH PRIVATE KEY-----','trusted');
        INSERT INTO applications VALUES('a','next-v2-name',9099,9090,'active-v1-api',8082,8080,'s','');
        """)
        with patch.object(remote, 'Tunnel') as factory:
            factory.return_value.address = 'unix:/run/md-socks/v1.sock'
            remote.reconcile(db, {'a'})
            factory.assert_called_once()
            self.assertEqual(factory.call_args.args[1], 'active-v1-api')
            self.assertEqual(factory.call_args.args[2], 8082)
            self.assertEqual(factory.call_args.kwargs.get('container_port'), 8080)

    def test_handover_safety_untrusted_stopped_failed_and_rollback(self):
        # Round 5:
        # 1. Slow/failing candidate keeps healthy V1 alive.
        # 2. Nginx apply failure triggers rollback_handover() keeping V1 active.
        # 3. Stopping app or revoking server trust closes BOTH active and pending tunnels.
        class StubTunnel:
            def __init__(self, ident, name, port, ip, user, host, key, signature, container_port=None):
                self.name = name
                self.signature = signature
                self.address = f'unix:/run/md-socks/{name}.sock'
                self.closed = False
                self.ready = name == 'v1'
                self.fail = False
                made.append(self)
            def poll(self):
                if self.fail:
                    raise OSError('cand down')
                return self.ready and not self.closed
            def close(self):
                self.closed = True

        made = []
        db = sqlite3.connect(':memory:')
        self.addCleanup(db.close)
        db.executescript("""
        CREATE TABLE gateway_public(primary_id,backup_id);
        CREATE TABLE servers(id,ip,ssh_user,host_key_public,ssh_key_id,ssh_key,host_key_status);
        CREATE TABLE applications(id,name,port,container_port,active_container_name,active_host_port,active_container_port,server_id,env_vars,status);
        CREATE TABLE ssh_keys(id,private_key);
        INSERT INTO gateway_public VALUES('a',NULL);
        INSERT INTO servers VALUES('s','10.0.0.2','ubuntu','ssh-ed25519 AAAA',NULL,'-----BEGIN OPENSSH PRIVATE KEY-----','trusted');
        INSERT INTO applications VALUES('a','demo',8082,8080,'v1',8082,8080,'s','','running');
        """)
        with patch.object(remote, 'Tunnel', StubTunnel), \
             patch.dict(remote.links, {}, clear=True), \
             patch.dict(remote.pending_links, {}, clear=True), \
             patch.dict(remote.failures, {}, clear=True), \
             patch.dict(remote.active_meta, {}, clear=True):
            remote.retiring_links.clear()
            # Step 1: V1 active
            r1 = remote.reconcile(db, {'a'})
            self.assertEqual(r1, {'a': 'unix:/run/md-socks/v1.sock'})
            v1 = made[0]
            # Step 2: V2 fails -> V1 MUST stay open and serving!
            db.execute("UPDATE applications SET active_container_name='v2', active_host_port=41002")
            r2 = remote.reconcile(db, {'a'})
            self.assertEqual(r2, {'a': 'unix:/run/md-socks/v1.sock'})
            v2 = made[1]
            v2.fail = True
            r3 = remote.reconcile(db, {'a'})
            self.assertEqual(r3, {'a': 'unix:/run/md-socks/v1.sock'})
            self.assertFalse(v1.closed)
            self.assertTrue(v2.closed)
            # Step 3: V3 ready -> promoted, rollback_handover restores V1 without closing V1
            db.execute("UPDATE applications SET active_container_name='v3', active_host_port=41003")
            remote.reconcile(db, {'a'})
            v3 = made[2]
            v3.ready = True
            r4 = remote.reconcile(db, {'a'})
            self.assertEqual(r4, {'a': 'unix:/run/md-socks/v3.sock'})
            self.assertFalse(v1.closed, 'V1 must remain open until nginx apply succeeds')
            remote.rollback_handover()
            self.assertIs(remote.links['a'], v1)
            self.assertIs(remote.pending_links['a'], v3)
            # Step 4: commit_handover closes V1 after apply succeeds
            r5 = remote.reconcile(db, {'a'})
            self.assertEqual(r5, {'a': 'unix:/run/md-socks/v3.sock'})
            remote.commit_handover()
            self.assertTrue(v1.closed)
            self.assertFalse(v3.closed)
            # Step 5: Stop app -> tunnel closes immediately!
            db.execute("UPDATE applications SET status='stopped'")
            self.assertEqual(remote.reconcile(db, {'a'}), {})
            self.assertTrue(v3.closed)
            # Step 6: Running again but untrusted -> tunnel never opens!
            db.execute("UPDATE applications SET status='running'")
            db.execute("UPDATE servers SET host_key_status='unverified'")
            self.assertEqual(remote.reconcile(db, {'a'}), {})

if __name__=='__main__':unittest.main()
