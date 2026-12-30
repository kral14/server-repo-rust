"""Funnel is opt-in. Never publish a direct fallback for a relay slot."""
import json
import re
import subprocess


PORTS = {443:19443, 8443:19444, 10000:19445}
NODE = 'md-links'

def hostname(status):
    name = status.get('Self',{}).get('DNSName','').rstrip('.').lower()
    if status.get('BackendState') != 'Running':return ''
    if not re.fullmatch(r'[a-z0-9-]+\.[a-z0-9-]+\.ts\.net',name):return ''
    return name

def available(run, enabled):
    if not enabled:return {}
    try:
        dns=hostname(json.loads(run('docker','exec',NODE,'tailscale','status','--json',timeout=3)))
        if not dns:return {}
        cfg=json.loads(run('docker','exec',NODE,'tailscale','funnel','status','--json',timeout=3))
        return slots(dns,cfg)
    except (ValueError,AttributeError,TypeError,subprocess.SubprocessError,OSError):
        return {}

def slots(dns,cfg):
    result={}
    for port,backend in PORTS.items():
        name=f'{dns}:{port}'
        proxy=cfg.get('Web',{}).get(name,{}).get('Handlers',{}).get('/',{}).get('Proxy','')
        if cfg.get('AllowFunnel',{}).get(name) is True and proxy.rstrip('/')==f'http://127.0.0.1:{backend}':
            result[port]=dns if port==443 else name
    return result

def render(text,port,public):
    dns=public.split(':')[0]
    if not re.fullmatch(r'[a-z0-9-]+\.[a-z0-9-]+\.ts\.net',dns):raise ValueError('invalid domain')
    if public != (dns if port==443 else f'{dns}:{port}'):raise ValueError('port mismatch')
    prefix=text[:text.index('    listen 443 ssl;')]
    tail=text[text.index('    access_log '):]
    tail=tail.replace('access_log /dev/stdout md_public_v2;',f'access_log /dev/stdout md_funnel_{port};')
    tail=tail.replace('access_log /dev/stdout md_public;',f'access_log /dev/stdout md_funnel_{port};')
    tail=tail.replace('proxy_set_header Host $host;',f'proxy_set_header Host {public};')
    tail=tail.replace('proxy_set_header X-Forwarded-Host $host;',f'proxy_set_header X-Forwarded-Host {public};')
    return prefix+f"""    listen 127.0.0.1:{PORTS[port]};
    server_name {dns};
    if ($host != {dns}) {{ return 421; }}
"""+tail

# Shared public paths are for trusted, prefix-aware, cookie-free apps.
def path_site(text, public, slug, revision, locations):
    if not re.fullmatch('md-path-[a-z0-9-]{0,23}[a-z0-9]',slug):
        raise ValueError('path')
    name=slug[8:]
    base='/p/'+name
    sock='unix:/tmp/md-path-'+revision+'.sock'
    site=render(text,8443,public).replace('listen 127.0.0.1:19444;',f'listen {sock};')
    site=site.replace('access_log /dev/stdout md_funnel_8443;', 'access_log /dev/stdout md_paths;')
    site=site.replace('access_log /dev/stdout md_public_v2;', 'access_log /dev/stdout md_paths;')
    site=site.replace('access_log /dev/stdout md_public;', 'access_log /dev/stdout md_paths;')
    site=site.replace('server_name '+public.split(':')[0]+';', 'server_name '+slug+';')
    locations.append(f"""
    location = {base} {{ return 308 {base}/$is_args$args; }}
    location ^~ {base}/ {{
        proxy_pass http://{sock}:/;
        proxy_set_header Host {public};
        proxy_set_header X-Forwarded-Prefix {base};
        proxy_set_header X-Forwarded-Port 8443;
        proxy_set_header Cookie "";
        proxy_hide_header Set-Cookie;
        proxy_hide_header Service-Worker-Allowed;
        proxy_hide_header Clear-Site-Data;
        proxy_ignore_headers X-Accel-Redirect;
        proxy_http_version 1.1;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection $md_connection;
        proxy_redirect https://{public}/ {base}/;
        proxy_redirect / {base}/;
    }}""")
    return site

def path_server(public,locations):
    dns=public.split(':')[0]
    if not re.fullmatch(r'[a-z0-9-]+\.[a-z0-9-]+\.ts\.net:8443',public):
        raise ValueError('path host')
    return """log_format md_paths 'MDPUB2 $server_name $time_iso8601 $status $body_bytes_sent $request_time "$upstream_addr" "$upstream_status"';
server {
    listen 127.0.0.1:19444;
    absolute_redirect off;
    access_log off;
    server_name """+dns+';\n    if ($host != '+dns+""") { return 421; }
    location / { return 404; }
""" + ''.join(locations)+'\n}'

def landing_redirect(shared,slug,full):
    if not re.fullmatch(r'[a-z0-9-]+[.][a-z0-9-]+[.]ts[.]net:8443', shared):
        raise ValueError('invalid shared address')
    dns=shared.split(':')[0]
    if full not in (dns, dns+':10000') or not re.fullmatch('md-path-[a-z0-9-]{1,24}',slug):
        raise ValueError('invalid destination')
    return f"""    location = /p/{slug[8:]}/ {{
        if ($request_method !~ ^(GET|HEAD)$) {{ return 405; }}
        add_header Cache-Control no-store;
        return 307 https://{full}/$is_args$args;
    }}"""
