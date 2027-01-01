"""Run from MasterDeploy-rust with python -B round4_tunnel_handover.py. No network."""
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
        self.ready = name == "v1"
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
    def test_healthy_old_tunnel_remains_during_slow_new_connection(self):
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
            db.execute("UPDATE applications SET active_container_name='v3',active_host_port=41001")
            db.commit()
            c.sync()
            old_closed=created[0].closed
            self.assertGreaterEqual(len(created),2)
            created[-1].ready=True
            c.sync()
            for phase,conf,rep in zip(['before','warming','after'],configs,reports):
                print(phase, 'active',rep['active'],'pending',rep['pending'],'direct_503',direct_503(conf),
                      'v1','/v1.sock' in conf,'v3','/v3.sock' in conf)
            self.assertEqual(len(configs),3)
            self.assertIn('/v1.sock',configs[0])
            self.assertIn('/v3.sock',configs[2])
            self.assertFalse(direct_503(configs[0]) or direct_503(configs[2]))
            self.assertFalse(old_closed,"V1 closed while V3 is still connecting")
            self.assertFalse(direct_503(configs[1]))
            self.assertIn('/v1.sock',configs[1])

if __name__=="__main__":
    unittest.main()
