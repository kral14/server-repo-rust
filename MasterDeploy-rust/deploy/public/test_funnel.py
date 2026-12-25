import unittest
from pathlib import Path
import funnel

class FunnelTests(unittest.TestCase):
    def test_valid_ports_and_isolation(self):
        name='md.example.ts.net'
        config={'Web':{},'AllowFunnel':{}}
        for port, backend in funnel.PORTS.items():
            host=f'{name}:{port}'
            config['Web'][host]={'Handlers':{'/':{'Proxy':f'http://127.0.0.1:{backend}'}}}
            config['AllowFunnel'][host]=True
        slots=funnel.slots(name,config)
        self.assertEqual(slots,{443:name,8443:name+':8443',10000:name+':10000'})
        for port,host in slots.items():
            site=funnel.render(Path(__file__).with_name('site.template').read_text(encoding='utf-8'),port,host)
            self.assertIn(f'access_log /dev/stdout md_funnel_{port};',site)
            self.assertIn('listen 127.0.0.1:'+str(funnel.PORTS[port])+';',site)
            self.assertIn('auth_request /_md_check;',site)
            self.assertNotIn('listen 443 ssl',site)
            self.assertNotIn('ssl_certificate',site)
            self.assertIn('proxy_set_header Host '+host+';',site)
        config['AllowFunnel'][name+':443']=False
        config['Web'][name+':8443']['Handlers']['/']['Proxy']='http://127.0.0.1:3000'
        self.assertEqual(funnel.slots(name,config),{10000:name+':10000'})

    def test_offline_and_malformed(self):
        self.assertEqual(funnel.hostname({'BackendState':'NeedsLogin'}),'')
        self.assertEqual(funnel.hostname({'BackendState':'Running','Self':{'DNSName':'a.b.ts.net.'}}),'a.b.ts.net')
        self.assertEqual(funnel.hostname({'BackendState':'Running','Self':{'DNSName':'example.com'}}),'')
        self.assertEqual(funnel.available(lambda *a,**kw:'invalid',True),{})
        self.assertEqual(funnel.available(None,False),{})
        with self.assertRaises(ValueError):funnel.render('',443,'md.example.ts.net;')
if __name__=='__main__':unittest.main()
