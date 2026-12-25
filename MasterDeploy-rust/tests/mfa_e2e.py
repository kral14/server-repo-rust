"""Offline test using the release image, ephemeral DB and a test-only user."""
import base64, hashlib, hmac, http.cookiejar, json, secrets, subprocess, time, urllib.request, urllib.error

def run():
    token=secrets.token_hex(20)
    docker=['docker','run','--rm','-d','-p','127.0.0.1:15303:3000','--tmpfs','/app/data','-e','MASTERDEPLOY_BOOTSTRAP_TOKEN='+token,'masterdeploy:mfa152']
    cid=subprocess.check_output(docker,text=True).strip()
    try:
        time.sleep(2)
        client=urllib.request.build_opener(urllib.request.ProxyHandler({}),urllib.request.HTTPCookieProcessor(http.cookiejar.CookieJar()))
        def request(path,data=None,expected=200):
            req=urllib.request.Request('http://127.0.0.1:15303/'+path, None if data is None else json.dumps(data).encode(),{'Content-Type':'application/json','X-MD-CSRF':'1'})
            try: res=client.open(req,timeout=10)
            except urllib.error.HTTPError as exc:res=exc
            assert res.code==expected,(path,res.code,expected)
            return json.loads(res.read() or b'{}') if expected==200 else None
        credentials=dict(username='admin',password='Temp!7'+secrets.token_hex(16))
        path='api/auth/mfa'
        request('_mfa_ready',expected=403)
        request('api/auth/setup',dict(credentials,bootstrap_token=token))
        request(path,dict(password='wrong'),403)
        result=request(path,credentials)
        assert base64.b64decode(result['qr']).startswith(b'\x89PNG')
        key=base64.b32decode(result['key'])
        def otp(offset=0):
            counter=int(time.time()//30)+offset
            mac=hmac.digest(key,counter.to_bytes(8,'big'),hashlib.sha1)
            index=mac[-1]&15
            return '%06d'%((int.from_bytes(mac[index:index+4],'big')&0x7fffffff)%1000000)
        request(path,dict(code='bad'),403)
        used=otp()
        codes=request(path,dict(code=used))['codes']
        assert len(set(codes))==8
        request('_mfa_ready',expected=204)
        request('api/auth/logout',{})
        login='api/auth/login'
        request(login,credentials,401)
        request(login,dict(credentials,code=used),401)
        assert not request('api/auth/status')['authenticated']
        request(login,dict(credentials,code=otp(1)))
        request('api/auth/logout',{})
        request(login,dict(credentials,code=codes[0]))
        request('api/auth/logout',{})
        request(login,dict(credentials,code=codes[0]),401)
        print('PASS: enrollment, readiness, password-only denial, OTP, replay rejection, recovery')
    finally:subprocess.run(['docker','stop','-t','2',cid],check=True)
if __name__=='__main__':run()

