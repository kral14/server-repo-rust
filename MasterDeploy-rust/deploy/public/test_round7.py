import os
import sqlite3
import unittest
from types import SimpleNamespace
from unittest.mock import patch

os.environ.setdefault('MD_PUBLIC_SUFFIX','projects.invalid')
import controller as c
import remote


class Forwarding(unittest.TestCase):
    def test_port_mapping_is_not_http_readiness(self):
        tunnel = SimpleNamespace(address='unix:/x', proc=object())
        with patch.dict(remote.links, {'a':tunnel}), patch.dict(remote.errors, {}, clear=True), \
             patch.object(c,'probe',side_effect=['Əlçatmaz','200']) as check:
            def verify():
                return c.check_new_forward('a',tunnel.address,None,'site.projects.invalid','/')
            self.assertFalse(verify())
            self.assertIn('SSH',remote.errors['a'])
            self.assertTrue(verify())
            self.assertTrue(verify())
            self.assertEqual(check.call_count,2)

    def test_candidate_private_only_and_attempt_scoped(self):
        db=sqlite3.connect(':memory:')
        self.addCleanup(db.close)
        db.execute("CREATE TABLE applications(id,pending_deploy_id,pending_health_path,pending_health_expected)")
        db.execute("INSERT INTO applications VALUES('a','attempt1','/ready','2xx')")
        routes=[('site.projects.invalid','a',None,'/','123')]
        with patch.dict(remote.active_meta,{},clear=True), patch.dict(c._attempt_checks,{},clear=True), \
             patch.dict(remote.errors,{},clear=True), patch.object(c,'probe',side_effect=['200','500']) as check:
            def run(attempt):
                apps={'a':'new'}
                remote.active_meta['a']={'deploy_id':attempt, 'fallback':('old',{'container_name':'v1'})}
                result=c.verify_staged(db,apps,routes,{})
                self.assertEqual(apps['a'],'old')
                self.assertEqual(remote.active_meta['a']['container_name'],'v1')
                return result
            self.assertEqual(run('attempt1')['a']['http'][routes[0][0]],200)
            self.assertTrue(run('attempt1'))
            db.execute("UPDATE applications SET pending_deploy_id='attempt2'")
            self.assertFalse(run('attempt2'))
            self.assertEqual(check.call_count,2)
