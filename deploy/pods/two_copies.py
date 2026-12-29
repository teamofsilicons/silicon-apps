"""The client side of two-copies.sh and old-to-new.sh. Runs in a container that shares the network of the servers."""
import gzip
import hashlib
import http.client
import http.server
import io
import json
import os
import random
import sys
import tarfile
import threading
import time
import urllib.parse
import uuid

STATE = '/tmp/state.json'
HOOKS = '/tmp/hooks'
ALICE = 'dev:alice:c:alice'
OLD_SESSION = 'apps_session'  # the cookie of the old server
PHOTOGRAPH = '/tmp/photograph.json'
ONE_COPY = os.environ.get('ONE_COPY') == '1'  # the old server is only one: it gets what is meant for copy 2 too
REASON = 'This target is left out because the app only exists for the two copies test. ' * 3


def request(port, method, path, body=None, headers=None, token=ALICE, key=None, timeout=30):
    headers = dict(headers or {})
    if ONE_COPY and port == 8082:
        port = 8081
    if token:
        headers['Authorization'] = 'Bearer ' + token
    if method != 'GET':
        headers['Idempotency-Key'] = key or str(uuid.uuid4())
    if body is not None and not isinstance(body, bytes):
        body = json.dumps(body).encode()
        headers['Content-Type'] = 'application/json'
    connection = http.client.HTTPConnection('127.0.0.1', port, timeout=timeout)
    try:
        connection.request(method, path, body, headers)
        response = connection.getresponse()
        return response.status, response.read(), response
    finally:
        connection.close()


def ok(*args, **kwargs):
    status, body, _ = request(*args, **kwargs)
    if status not in (200, 201):
        raise SystemExit(f'  {args[1]} {args[2]} on port {args[0]} says {status}: {body[:400]!r}')
    return json.loads(body)


def check(good, words):
    if not good:
        raise SystemExit('  ' + words)


def package(app, size):
    """A small real package with random bytes, so that it does not shrink."""
    manifest = f'schema_version: 1\napp_id: {app}\nversion: 0.1.0\ncommand: {app}\ntargets:\n  macos-aarch64:\n    binary: bin/{app}\n'
    out = io.BytesIO()
    with tarfile.open(fileobj=out, mode='w', format=tarfile.GNU_FORMAT) as tar:
        for name, data, mode in [('apps.yaml', manifest.encode(), 0o644), (f'bin/{app}', b'#!/bin/sh\n' + random.randbytes(size), 0o755)]:
            info = tarfile.TarInfo(name)
            info.size, info.mode = len(data), mode
            tar.addfile(info, io.BytesIO(data))
    return gzip.compress(out.getvalue(), 1, mtime=0)


UPLOAD = {'Content-Type': 'application/gzip', 'X-Apps-Platform-Confirmed': 'true'}


def release(port, app, package_id, version):
    return ok(port, 'POST', f'/v1/apps/{app}/releases', {
        'version': version, 'package_ids': [package_id], 'notes': 'x',
        'unsupported_targets': {'linux-x86_64': REASON, 'windows-x86_64': REASON}})


class Neighbour(http.server.BaseHTTPRequestHandler):
    """Stands in for Accounts, and receives webhooks."""
    def answer(self, body):
        body = json.dumps(body).encode()
        self.send_response(200)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_GET(self):
        base = 'http://127.0.0.1:8090'
        self.answer({'issuer': base, 'authorization_endpoint': base + '/authorize', 'token_endpoint': base + '/v1/oauth/token',
                     'jwks_uri': base + '/.well-known/jwks.json', 'keys': []})

    def do_POST(self):
        body = self.rfile.read(int(self.headers.get('Content-Length', 0)))
        if self.path == '/hook':
            # Slow on purpose: another copy has time to send the same thing if it wants to.
            time.sleep(0.3)
            with open(HOOKS, 'ab') as out:
                out.write(json.dumps(json.loads(body)).encode() + b'\n')
            self.answer({})
        else:
            self.answer({'access_token': ALICE, 'token_type': 'Bearer', 'expires_in': 1800, 'refresh_token': 'made-up', 'scope': 'profile'})

    def log_message(self, *args):
        pass


def neighbours():
    http.server.ThreadingHTTPServer(('127.0.0.1', 8090), Neighbour).serve_forever()


def bucket():
    for _ in range(120):
        try:
            status, _, _ = request(9090, 'PUT', '/apps', token=None)
            check(status in (200, 409), f'the S3 service says {status}')
            return
        except OSError:
            time.sleep(0.5)
    raise SystemExit('  the S3 service does not answer')


def ready(*ports):
    for port in ports:
        last = None
        for _ in range(120):
            try:
                last = [request(int(port), 'GET', path, token=None)[0] for path in ('/healthz', '/readyz')]
                if last == [200, 200]:
                    break
            except OSError as error:
                last = error
            time.sleep(0.25)
        check(last == [200, 200], f'port {port} is not ready: {last}')


def cookies(response):
    return '; '.join(value.split(';')[0] for name, value in response.getheaders() if name.lower() == 'set-cookie')


def share():
    app = 'two-copies'
    ok(8081, 'POST', '/v1/apps', {'app_id': app, 'name': 'Two copies'})
    check(ok(8082, 'GET', f'/v1/apps/{app}')['name'] == 'Two copies', 'copy 2 does not know the new app')
    # Changes in turn on both copies: none may write over the other's.
    for n in range(20):
        ok(8081 + n % 2, 'PATCH', f'/v1/apps/{app}', {'description': f'description {n}', 'tags': [f'tag-{n}']})
        seen = ok(8082 - n % 2, 'GET', f'/v1/apps/{app}')
        check(seen['description'] == f'description {n}', f'change {n} is not on the other copy')
    # And at the same time.
    results = []
    def create(n):
        results.append(request(8081 + n % 2, 'POST', '/v1/apps', {'app_id': f'same-time-{n}', 'name': str(n)})[0])
    together([lambda n=n: create(n) for n in range(16)])
    check(results == [200] * 16, f'16 changes at the same time gave {results}')
    for n in range(16):
        ok(8082 - n % 2, 'GET', f'/v1/apps/same-time-{n}')
    # The same request to both copies counts once.
    key, body = str(uuid.uuid4()), {'app_id': 'only-once', 'name': 'Once'}
    results.clear()
    together([lambda port=port: results.append(request(port, 'POST', '/v1/apps', body, key=key)[0]) for port in (8081, 8082) * 4])
    check(results == [200] * 8, f'the same request 8 times gave {results}')

    data = package(app, 3_000_000)
    uploaded = ok(8081, 'POST', f'/v1/apps/{app}/packages/macos-aarch64', data, UPLOAD)
    release(8082, app, uploaded['id'], '1.0.0')
    path = f'/v1/apps/{app}/packages/{uploaded["id"]}/download'
    for port in (8081, 8082):
        status, got, _ = request(port, 'GET', path)
        check(status == 200 and got == data, f'port {port} sends another package ({status})')
    resolved = [ok(port, 'GET', f'/v1/apps/{app}/resolve?target=macos-aarch64&channel=development') for port in (8081, 8082)]
    check(resolved[0] == resolved[1], 'the copies describe the release differently')
    signature = resolved[1].get('signature') or {}
    check(signature.get('signature') and signature['manifest']['sha256'] == hashlib.sha256(data).hexdigest(), 'the release is not signed')
    keys = [ok(port, 'GET', '/.well-known/silicon-apps-keys.json', token=None)['keys'] for port in (8081, 8082)]
    check(keys[0] == keys[1] and signature['key_id'] in [k['key_id'] for k in keys[0]], 'the copies have different signing keys')

    picture = b'\x89PNG\r\n\x1a\n' + random.randbytes(50_000)
    media = ok(8082, 'POST', f'/v1/apps/{app}/media', picture, {'Content-Type': 'image/png'})
    status, got, response = request(8081, 'GET', media['url'])
    check(status == 200 and got == picture and response.getheader('Content-Type') == 'image/png', 'the picture is not on the other copy')

    # Sign-in starts on copy 1, comes back to copy 2, and copy 1 knows the person.
    status, _, response = request(8081, 'GET', '/v1/auth/login?return_to=/', token=None)
    check(status in (302, 303, 307), f'sign-in says {status}')
    state = urllib.parse.parse_qs(urllib.parse.urlsplit(response.getheader('Location')).query)['state'][0]
    status, body, response = request(8082, 'GET', f'/v1/auth/callback?state={state}&code=x', token=None, headers={'Cookie': cookies(response)})
    check(status in (302, 303, 307), f'the way back from sign-in says {status}: {body[:300]!r}')
    session = cookies(response).split(';')[0]
    check(session.split('=')[0] in ('silicon_apps_session', OLD_SESSION), 'no session was given')
    for port in (8081, 8082):
        check(ok(port, 'GET', '/v1/me', token=None, headers={'Cookie': session})['id'] == 'c:alice', 'the session is not known')
    with open(STATE, 'w') as out:
        json.dump({'app': app, 'package': uploaded['id'], 'sha256': hashlib.sha256(data).hexdigest(), 'resolved': resolved[0],
                   'picture': media['url'], 'picture_sha256': hashlib.sha256(picture).hexdigest(), 'session': session}, out)


def together(jobs):
    threads = [threading.Thread(target=job) for job in jobs]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()


class Stream:
    """A live event stream. `events` fills up in the background."""
    def __init__(self, port):
        self.events, self.ended = [], False
        self.connection = http.client.HTTPConnection('127.0.0.1', port, timeout=60)
        self.connection.request('GET', '/v1/events/stream', headers={'Authorization': 'Bearer ' + ALICE, 'Accept': 'text/event-stream'})
        self.response = self.connection.getresponse()
        check(self.response.status == 200, f'the stream says {self.response.status}')
        threading.Thread(target=self.read, daemon=True).start()

    def read(self):
        try:
            while line := self.response.readline():
                if line.startswith(b'data: '):
                    self.events.append(json.loads(line[6:]))
        except (OSError, http.client.HTTPException):
            pass
        self.ended = True

    def wait(self, app, seconds=5):
        end = time.time() + seconds
        while time.time() < end:
            if any(app in json.dumps(event) for event in self.events):
                return True
            time.sleep(0.02)
        return False


def live():
    slowest = 0
    for listen, change in ((8081, 8082), (8082, 8081)):
        stream = Stream(listen)
        time.sleep(0.5)
        for n in range(5):
            app = f'live-{listen}-{n}'
            ok(change, 'POST', '/v1/apps', {'app_id': app, 'name': 'Live'})
            start = time.time()
            check(stream.wait(app), f'an event from port {change} did not reach the stream on port {listen}')
            slowest = max(slowest, time.time() - start)
    print(f'  slowest event: {slowest * 1000:.0f} ms')


def hooks():
    try:
        with open(HOOKS) as lines:
            return [json.loads(line) for line in lines]
    except FileNotFoundError:
        return []


def delivered(want, seconds=40):
    """Every version in `want` reaches the webhook, and no event comes twice."""
    prefix = want[0].rsplit('.', 1)[0] + '.'
    def versions():
        return sorted((e['data']['version'] for e in hooks() if e['type'] == 'release.created' and e['data']['version'].startswith(prefix)),
                      key=lambda version: int(version.rsplit('.', 1)[1]))
    end = time.time() + seconds
    while time.time() < end and versions() != want:
        time.sleep(0.5)
    time.sleep(6)  # time for a second delivery that must not come
    check(versions() == want, f'the webhook got {versions()} and not {want}')
    ids = [e['event_id'] for e in hooks()]
    check(len(ids) == len(set(ids)), 'an event was delivered twice')
    return len(ids)


def once():
    ok(8081, 'POST', '/v1/apps', {'app_id': 'hooked', 'name': 'Hooked'})
    ok(8082, 'POST', '/v1/subscriptions', {'app_id': 'hooked', 'types': ['*'], 'delivery': {'mode': 'webhook', 'url': 'http://127.0.0.1:8090/hook'}})
    data = package('hooked', 1000)
    package_id = ok(8081, 'POST', '/v1/apps/hooked/packages/macos-aarch64', data, UPLOAD)['id']
    want = [f'1.0.{n}' for n in range(12)]
    for n, version in enumerate(want):
        release(8081 + n % 2, 'hooked', package_id, version)
    print(f'  {delivered(want)} deliveries, each once')


def stopping():
    """Slow uploads, many small requests and webhooks run on copy 1 while it is stopped."""
    ok(8082, 'POST', '/v1/apps', {'app_id': 'stopping', 'name': 'Stopping'})
    hooked = ok(8082, 'POST', '/v1/apps/hooked/packages/macos-aarch64', package('hooked', 1000), UPLOAD)['id']
    released = []
    stream = Stream(8081)
    uploads, problems, counts, moved = [], [], {8081: 0, 8082: 0}, []
    started = threading.Barrier(5)

    def slow_upload():
        data = package('stopping', 400_000)
        connection = http.client.HTTPConnection('127.0.0.1', 8081, timeout=60)
        try:
            connection.putrequest('POST', '/v1/apps/stopping/packages/macos-aarch64')
            for name, value in {**UPLOAD, 'Authorization': 'Bearer ' + ALICE, 'Idempotency-Key': str(uuid.uuid4()), 'Content-Length': str(len(data))}.items():
                connection.putheader(name, value)
            connection.endheaders()
            step = len(data) // 20 + 1
            for n, start in enumerate(range(0, len(data), step)):
                if n == 4:
                    started.wait()
                connection.send(data[start:start + step])
                time.sleep(0.2)
            response = connection.getresponse()
            body = response.read()
            if response.status != 200:
                problems.append(f'an upload got {response.status}: {body[:200]!r}')
            else:
                uploads.append((json.loads(body)['id'], data))
        except (OSError, http.client.HTTPException) as error:
            problems.append(f'an upload was cut off: {error!r}')

    def small(port, number):
        n = 0
        while not done.is_set():
            n += 1
            key, body = str(uuid.uuid4()), {'app_id': f's-{port}-{number}-{n}', 'name': 'x'}
            began = time.time()
            early = not os.path.exists('/tmp/stopping')
            try:
                status = request(port, 'POST', '/v1/apps', body, key=key)[0]
            except (OSError, http.client.HTTPException) as error:
                status = error
            if port == 8081 and status != 200 and not early:
                # A stopping copy takes no new work. The same request goes to the other copy, as a load balancer does it.
                moved.append(repr(status))
                port = 8082
                status = request(port, 'POST', '/v1/apps', body, key=key)[0]
            if status != 200:
                problems.append(f'a request to port {port} got {status!r}, {time.time() - began:.2f} s after it began')
            counts[port] += 1

    def webhooks():
        # Both copies deliver these, also in the moment when copy 1 stops.
        while not done.is_set():
            version = f'2.0.{len(released)}'
            try:
                release(8082, 'hooked', hooked, version)
            except (OSError, http.client.HTTPException, SystemExit) as error:
                problems.append(f'release {version} failed: {error!r}')
                return
            released.append(version)
            time.sleep(0.05)

    done = threading.Event()
    threads = [threading.Thread(target=slow_upload) for _ in range(4)]
    threads += [threading.Thread(target=small, args=(port, n)) for port in (8081, 8082) for n in range(3)]
    threads += [threading.Thread(target=webhooks)]
    for thread in threads:
        thread.start()
    started.wait()
    open('/tmp/started', 'w').close()
    for thread in threads[:4]:
        thread.join()
    time.sleep(1)
    done.set()
    for thread in threads[4:]:
        thread.join()
    for package_id, data in uploads:
        status, got, _ = request(8082, 'GET', f'/v1/apps/stopping/packages/{package_id}/download')
        if status != 200 or got != data:
            problems.append(f'copy 2 cannot send an upload that copy 1 accepted ({status})')
    end = time.time() + 5
    while not stream.ended and time.time() < end:
        time.sleep(0.05)
    if not stream.ended:
        problems.append('the live stream was not told to reconnect')
    os.remove('/tmp/stopping')
    print(f'  {len(uploads)} of 4 slow uploads finished, {counts[8081]} small requests on copy 1, {counts[8082]} on copy 2, {len(moved)} sent again to copy 2 {sorted(set(moved))}')
    check(len(uploads) == 4 and counts[8081] > 0 and counts[8082] > 0 and not problems, '\n  '.join(problems[:5]) or 'too few requests ran')
    delivered(released)
    print(f'  {len(released)} webhooks from the time of the stop, each once')


def again():
    with open(STATE) as file:
        state = json.load(file)
    for port in (8081, 8082):
        got = request(port, 'GET', f'/v1/apps/{state["app"]}/packages/{state["package"]}/download')[1]
        check(hashlib.sha256(got).hexdigest() == state['sha256'], 'the package is gone')
        check(hashlib.sha256(request(port, 'GET', state['picture'])[1]).hexdigest() == state['picture_sha256'], 'the picture is gone')
        now = ok(port, 'GET', f'/v1/apps/{state["app"]}/resolve?target=macos-aarch64&channel=development')
        found = list(differences(state['resolved'], now, 'the release'))
        check(not found, '\n  '.join(found[:5]))
        if state['session'].startswith(OLD_SESSION + '='):
            # Everybody signs in once more with the first server that knows only the new cookie.
            check(request(port, 'GET', '/v1/me', token=None, headers={'Cookie': state['session']})[0] == 401, 'the old session still works')
        else:
            check(ok(port, 'GET', '/v1/me', token=None, headers={'Cookie': state['session']})['id'] == 'c:alice', 'the person is signed out')
        ok(port, 'POST', '/v1/apps', {'app_id': f'again-{port}', 'name': 'Again'})


def old_ready():
    ok(8081, 'GET', '/v1/apps', token=None)


PAGES = ['/v1/me', '/v1/apps', '/v1/apps/two-copies', '/v1/apps/hooked', '/v1/apps/only-once', '/v1/subscriptions', '/v1/events',
         '/v1/apps/two-copies/resolve?target=macos-aarch64&channel=development', '/.well-known/silicon-apps-keys.json']


def photograph():
    with open(PHOTOGRAPH, 'w') as out:
        json.dump({path: ok(8081, 'GET', path) for path in PAGES}, out)


def differences(old, new, place):
    """Everything the old server said must be there with the same value. The new one may say more."""
    if isinstance(old, dict) and isinstance(new, dict):
        for name, value in old.items():
            if name in new:
                yield from differences(value, new[name], f'{place}.{name}')
            else:
                yield f'{place}.{name} is missing'
    elif isinstance(old, list) and isinstance(new, list) and len(old) == len(new):
        for n, (a, b) in enumerate(zip(old, new)):
            yield from differences(a, b, f'{place}[{n}]')
    elif old != new:
        yield f'{place} was {json.dumps(old)[:200]} and is {json.dumps(new)[:200]}'


def compare():
    with open(PHOTOGRAPH) as file:
        old = json.load(file)
    found = [text for port in (8081, 8082) for path in PAGES for text in differences(old[path], ok(port, 'GET', path), path)]
    check(not found, '\n  '.join([f'{len(found)} differences'] + found[:20]))
    print(f'  {len(PAGES)} answers are the same on both copies')


def carry_on():
    package_id = ok(8081, 'POST', '/v1/apps/hooked/packages/macos-aarch64', package('hooked', 1000), UPLOAD)['id']
    want = [f'3.0.{n}' for n in range(4)]
    for n, version in enumerate(want):
        release(8081 + n % 2, 'hooked', package_id, version)
    delivered(want)


def still():
    for port in (8081, 8082):
        ok(port, 'GET', f'/v1/apps/again-{port}')


if __name__ == '__main__':
    globals()[sys.argv[1]](*sys.argv[2:])
