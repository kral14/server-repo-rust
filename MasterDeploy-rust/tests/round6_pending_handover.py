"""Run from MasterDeploy-rust with python -B tests/round6_pending_handover.py. No network."""
from pathlib import Path
import sys
import sqlite3
from unittest.mock import patch
import unittest
sys.path.insert(0, str(Path.cwd() / "deploy" / "public"))
import os, tempfile, json
os.environ["MD_PUBLIC_SUFFIX"]="projects.invalid"
os.environ["MD_LOOPBACK_BRIDGE"]="0"
import remote
import controller as c

class Tunnel:
    def __init__(self, ident, name, port, ip, user, host, key, signature, container_port=None):
        self.signature = signature
        self.address = "unix:/run/md-socks/" + name + ".sock"
        self.closed = False
        self.ready = name == "v1" and not created
        self.name = name
        created.append(self)

    def poll(self):
        return self.ready and not self.closed

    def close(self):
        self.closed = True

created = []

def direct_503(conf):
    site=conf.split('server_name example.projects.invalid;',1)[1]
    body=site.split('location / {',1)[1].split('}',1)[0]
    return 'return 503 ' in body and 'proxy_pass ' not in body

class Handover(unittest.TestCase):
    def test_reload_while_pending(self):
        self.exercise(True)

    def test_failed_final_commit(self):
        self.exercise(False)

    def exercise(self,restart):
        created.clear()
        remote.links.clear()
        remote.pending_links.clear()
        remote.retiring_links.clear()
        remote.active_meta.clear()
        remote.failures.clear()
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root=Path(tmp.name)
        (root/"split-edge").touch()
        (root/"cloudflare.confirmed").write_text("projects.invalid")
        db = sqlite3.connect(root/"test.db")
        self.addCleanup(db.close)
        db.executescript("""
        CREATE TABLE plugins(id,installed);
        INSERT INTO plugins VALUES ('mastergateway',1);
        CREATE TABLE gateway_public(slug,primary_id,backup_id,health,revision);
        CREATE TABLE servers(id,ip,ssh_user,host_key_public,ssh_key_id,ssh_key,host_key_status);
        CREATE TABLE applications(id,name,port,server_id,env_vars,active_container_name,active_host_port,container_port,active_container_port);
        CREATE TABLE ssh_keys(id,private_key);
        INSERT INTO gateway_public VALUES('example.projects.invalid','a',NULL,'/','aabbccdd-1234-5678-9012-123456789abc');
        INSERT INTO servers VALUES('s','10.0.0.2','ubuntu','ssh-ed25519 AAAA',NULL,'-----BEGIN OPENSSH PRIVATE KEY-----','trusted');
        INSERT INTO applications VALUES('a','v1',8082,'s','','v1',8082,8080,8080);
        """)
        db.executescript("""
        ALTER TABLE applications ADD COLUMN pending_container_name TEXT;
        ALTER TABLE applications ADD COLUMN pending_host_port INTEGER;
        ALTER TABLE applications ADD COLUMN pending_container_port INTEGER;
        ALTER TABLE applications ADD COLUMN pending_deploy_id TEXT;
        ALTER TABLE applications ADD COLUMN status TEXT;
        UPDATE applications SET status='running';
        """)
        db.commit()
        configs=[]
        reports=[]
        def capture(path,data):
            if path.name=="status.json":
                reports.append(json.loads(data)["routes"]["example.projects.invalid"])
        with patch.object(remote,'Tunnel',Tunnel), patch.dict(remote.links,{},clear=True), patch.dict(remote.failures,{},clear=True), patch.multiple(c,
            ROOT=root, DB=(root/'test.db').as_uri()+'?mode=ro', STATE_PATH=root/'state',
            discover_bridge_gateway=lambda: '172.20.0.1', discover_container_ip=lambda *_:'172.20.0.2',
            edge_connected=lambda:True, edge_settings=lambda:{}, cloudflare_zone=lambda:'projects.invalid',
            health_probes_enabled=lambda:False, metrics=lambda *_:{}, read_check_requests=lambda *_:{},
            resolve_auth_upstream=lambda:'http://127.0.0.1:3000', save_state=lambda *_:None,
            run=lambda *_args,**_kwargs: '', atomic=capture, apply=configs.append):
            c.sync()
            self.assertIn('/v1.sock',configs[-1])
            db.execute("UPDATE applications SET pending_container_name='v3',pending_host_port=41001,pending_container_port=8080,pending_deploy_id='d3'")
            db.commit()
            if restart:
                # Fresh Gateway process, V1 remains available on the app host.
                for t in created: t.close()
                remote.links.clear()
                remote.active_meta.clear()
                created.clear()
                c.sync()
                print('cold pending:',[x.name for x in created],'direct503',direct_503(configs[-1]))
                self.assertIn('v1',[x.name for x in created],"Gateway did not attempt the confirmed V1")
                self.assertIn('/v1.sock',configs[-1])
                self.assertFalse(direct_503(configs[-1]))
                return
            c.sync()
            self.assertIn('/v1.sock',configs[-1])
            self.assertEqual(created[-1].name,'v3')
            created[-1].ready=True
            c.sync()
            early_close=created[0].closed
            # Mirror the state after the Rust final write fails: V1 still active, V3 removed.
            db.execute("UPDATE applications SET pending_container_name=NULL,pending_host_port=NULL,pending_container_port=NULL,pending_deploy_id=NULL")
            db.commit()
            for t in created:
                if t.name=='v3': t.close()
            c.sync()
            print('rollback: V1 closed before DB commit',early_close,'targets',[x.name for x in created],
                  'direct503',direct_503(configs[-1]),'v3_still_routed','/v3.sock' in configs[-1])
            self.assertFalse(early_close,'confirmed route was retired before active version commit')
            self.assertIn('/v1.sock',configs[-1])
            self.assertFalse(direct_503(configs[-1]))
            self.assertNotIn('/v3.sock',configs[-1])

if __name__=="__main__":
    unittest.main()
