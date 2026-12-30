"""Host loopback bridge for containerized panels. Reuses pinned SSH tunnels."""
import asyncio
import logging
import os
import threading
import time

loop = None
servers = {}
clients = {}
updated = 0
ready = {}


async def _pump(reader, writer):
    while True:
        data = await asyncio.wait_for(reader.read(65536), 300)
        if not data:
            if writer.can_write_eof():
                writer.write_eof()
            return
        writer.write(data)
        await asyncio.wait_for(writer.drain(), 30)


async def _relay(port, targets, reader, writer):
    task = asyncio.current_task()
    upstream = None
    if len(clients) >= 128 or time.monotonic() - updated > 40 or ready.get(port) != targets:
        writer.close()
        return
    clients[task] = port
    pumps = []
    try:
        for target in targets:
            try:
                if isinstance(target, tuple):
                    request = asyncio.open_connection(*target)
                else:
                    request = asyncio.open_unix_connection(target)
                remote, upstream = await asyncio.wait_for(request, 3)
                break
            except (OSError, asyncio.TimeoutError):
                continue
        if upstream is None:
            return
        pumps = [asyncio.create_task(_pump(reader, upstream)), asyncio.create_task(_pump(remote, writer))]
        await asyncio.gather(*pumps)
    except (OSError, asyncio.TimeoutError):
        pass
    finally:
        clients.pop(task, None)
        for pump in pumps:
            pump.cancel()
        writer.close()
        if upstream:
            upstream.close()


async def _sync(desired):
    global updated
    updated = time.monotonic()
    for port in list(servers):
        if desired.get(port) != ready[port]:
            servers.pop(port).close()
            ready.pop(port)
            for task, active in list(clients.items()):
                if active == port:
                    task.cancel()
    for port, targets in desired.items():
        if port in servers:
            continue
        try:
            servers[port] = await asyncio.start_server(
                lambda r, w, p=port, t=targets: _relay(p, t, r, w),
                '127.0.0.1', port, limit=65536)
            ready[port] = targets
        except OSError as exc:
            logging.warning("Local gateway port %s unavailable (%s)", port, exc.errno)
    return sorted(ready)


def reconcile(routes, apps, sockets):
    global loop
    if loop is None:
        loop = asyncio.new_event_loop()
        threading.Thread(target=loop.run_forever, daemon=True).start()
    desired = {}
    for port, primary, fallback in routes:
        if not isinstance(port, int) or not 18000 <= port <= 18999:
            continue
        targets = []
        for ident in (primary, fallback):
            address = apps.get(ident, '')
            if address.startswith('unix:'):
                targets.append(str(sockets / os.path.basename(address)))
            elif address:
                host, _, number = address.rpartition(':')
                if host and number.isdigit():
                    targets.append((host, int(number)))
        if targets:
            desired[port] = tuple(targets)
    return asyncio.run_coroutine_threadsafe(_sync(desired), loop).result(timeout=4)

# No requests to applications. Recover only the two managed Funnel containers.
next_check = 0

def recover(run):
    global next_check
    now = time.monotonic()
    if now < next_check:
        return
    next_check = now + 30
    import json
    import subprocess
    try:
        nginx, links = json.loads(run('docker', 'inspect', 'mdhttps', 'md-links'))
        if links['HostConfig']['NetworkMode'] != 'container:' + nginx['Id']:
            return
        if not nginx['State']['Running']:
            if nginx['State']['Restarting']:
                next_check = now + 5
                return
            run('docker', 'start', 'mdhttps')
            next_check = now + 5
            # An existing sidecar is still attached to the previous namespace.
            if links['State']['Running']:
                run('docker', 'restart', 'md-links', timeout=25)
                return
        if not links['State']['Running']:
            if not links['State']['Restarting']:
                run('docker', 'start', 'md-links')
            next_check = now + 5
            return
        # Docker does not migrate an existing namespace when its owner restarts.
        if not run('docker', 'exec', 'md-links', 'ip', 'route', 'show', 'default').strip():
            if run('docker', 'exec', 'mdhttps', 'ip', 'route', 'show', 'default').strip():
                next_check = now + 90
                run('docker', 'restart', 'md-links', timeout=25)
        # A hard shutdown may leave filesystem sockets in legacy containers.
        # Only move unbound, generated socket files. New containers use tmpfs.
        result = run('docker', 'exec', 'mdhttps', 'sh', '-ec', """
            test -r /proc/net/unix
            for p in /tmp/md-path-*.sock /tmp/md-auth-*.sock; do
                test -S "$p" && test ! -L "$p" || continue
                grep -Fq " $p" /proc/net/unix && continue
                mv "$p" "$p.stale"
                echo moved
            done
            true
        """)
        if 'moved' in result:
            run('docker','exec','mdhttps','nginx','-t')
            run('docker','exec','mdhttps','nginx','-s','reload')
    except (OSError, subprocess.SubprocessError, KeyError, ValueError, TypeError):
        logging.warning('Funnel container recovery deferred')
