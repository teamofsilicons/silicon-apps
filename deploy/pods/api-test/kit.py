"""What the cases need: requests to both copies, the list of results, people, packages and event streams."""
import base64
import contextlib
import gzip
import hashlib
import http.client
import io
import itertools
import json
import os
import re
import socket
import tarfile
import threading
import time
import traceback
import urllib.parse
import uuid

import ed25519
import neighbours

COPIES = os.environ.get('COPIES', 'copy-1').split()  # the same cases run with one copy and with two
WORK = '/work'
NORMAL, SIGNED_OUT, SOMEONE_ELSE, WRONG = KINDS = ['normal', 'signed out', 'someone else', 'wrong input']
VERSION = '2026-10-09'
BACKEND, PAGES = 'https://backend.example.com', 'https://example.com'
# A release may leave out a target only with a public reason of at least 200 characters.
REASON = 'This target is left out because the app only exists for the test of the API. ' * 3

results = []  # (route or None, kind, 'passed' | 'failed' | 'not covered' | 'makes no sense' | 'measured', words)
printing = threading.Lock()
now = threading.local()  # the requests of the running case


class Wrong(Exception):
    pass


def check(good, words):
    if not good:
        raise Wrong(words)


def same(got, want, what):
    check(got == want, f'{what} is {short(got)}, not {short(want)}')


def short(value, size=600):
    text = value if isinstance(value, str) else repr(value)
    return text if len(text) <= size else text[:size] + '…'


# Results

def note(route, kind, state, words, more=''):
    with printing:
        results.append((route, kind, state, words))
        with open(f'{WORK}/results.jsonl', 'a') as out:
            out.write(json.dumps([route, kind, state, words]) + '\n')
        print(f'{state.upper():14} {route or "-"} | {kind} | {words}{more}', flush=True)


@contextlib.contextmanager
def case(route, kind, words):
    """One line in the output and one entry in the table."""
    now.requests = []
    try:
        yield
    except Exception as error:
        what = str(error) if isinstance(error, (Wrong, OSError)) else traceback.format_exc()
        note(route, kind, 'failed', words, ''.join(f'\n    {line}' for line in [*what.splitlines(), *now.requests[-2:], *server_logs()]))
    else:
        note(route, kind, 'passed', words)


def also(words):
    """A case that is not about one route."""
    return case(None, 'also', words)


def no_sense(route, kind, reason):
    note(route, kind, 'makes no sense', reason)


def not_covered(route, kind, reason):
    note(route, kind, 'not covered', reason)


def measured(words):
    """A number for the reader. It is shown again at the end."""
    note(None, 'also', 'measured', words)


def server_logs(lines=8):
    for name in sorted(os.listdir(WORK)):
        if name.endswith('.log'):
            with open(f'{WORK}/{name}', errors='replace') as file:
                last = file.read().splitlines()[-lines:]
            yield from (f'{name[:-4]} says: {short(line)}' for line in last)


# Requests

class Answer:
    def __init__(self, response, body, request):
        self.status, self.headers, self.body, self.request = response.status, response.headers, body, request

    @property
    def json(self):
        try:
            return json.loads(self.body)
        except ValueError:
            raise Wrong(f'{self.request} does not answer JSON: {short(self.body)}') from None

    @property
    def code(self):
        return self.json['error']['code']

    def cookie(self, name):
        for value in self.headers.get_all('Set-Cookie') or []:
            if value.startswith(name + '='):
                return value.split(';')[0]
        raise Wrong(f'{self.request} sets no cookie {name}')


turns = itertools.count()


def send(host, method, path, body=None, headers=(), timeout=60):
    connection = http.client.HTTPConnection(host, 8080, timeout=timeout)
    try:
        connection.request(method, path, body, dict(headers))
        response = connection.getresponse()
        return response, response.read()
    finally:
        connection.close()


def call(method, path, body=None, who=None, expect=200, code=None, copy=None, key=None, headers=(), timeout=60, copies=COPIES):
    """Send one request, to the copies in turn, and check status and form of the answer.

    `who` is a person or a raw token. `key` is the Idempotency-Key: made up when None, left out when False."""
    headers = dict(headers)
    if who:
        headers['Authorization'] = 'Bearer ' + (who if isinstance(who, str) else who.token)
    if method != 'GET' and key is not False and not path.startswith('/v1/auth/'):
        headers['Idempotency-Key'] = key or str(uuid.uuid4())
    if body is not None and not isinstance(body, bytes):
        body = json.dumps(body).encode()
        headers.setdefault('Content-Type', 'application/json')
    host = copies[(next(turns) if copy is None else copy) % len(copies)]
    request = f'{method} {path} on {host}'
    response, data = send(host, method, path, body, headers, timeout)
    answer = Answer(response, data, request)
    shown = {k: v if k != 'Authorization' else v[:12] + '…' for k, v in headers.items()}
    now.requests = [*getattr(now, 'requests', []), f'request: {request} {shown} {short(body or b"", 300)}', f'answer:  {answer.status} {short(data)}']
    if expect is not None:
        wanted = expect if isinstance(expect, tuple) else (expect,)
        check(answer.status in wanted, f'{request} says {answer.status}, not {expect}')
    check(answer.headers.get('Apps-Version') == VERSION, f'{request} does not name the version of the API')
    if answer.status >= 400:
        error = answer.json.get('error')
        check(isinstance(error, dict) and set(error) == {'code', 'message', 'hint', 'details'}, f'{request} gives an error in another form')
        check(all(isinstance(error[k], str) and error[k] for k in ('code', 'message', 'hint')), f'{request} gives an error without words')
        check(code is None or error['code'] == code, f'{request} says {error["code"]}, not {code}')
    return answer


def get(path, who=None, **more):
    return call('GET', path, who=who, **more).json


def refused_alike(method, template, body, who, hidden, missing='no-such-app', **more):
    """A hidden app and a missing app must give the same answer."""
    answers = [call(method, template.replace('{app}', app), body, who, expect=404, code='not_found', **more) for app in (hidden, missing)]
    same(answers[0].json, answers[1].json, 'the answer for a hidden app')


def wait_for(what, words, seconds=20):
    """Ask again until there is something."""
    end = time.time() + seconds
    while True:
        found = what()
        if found:
            return found
        check(time.time() < end, f'{words} did not happen in {seconds} seconds')
        time.sleep(0.2)


def together(jobs):
    """Run all jobs at the same time and give their results in order."""
    found, start = [None] * len(jobs), threading.Barrier(len(jobs))

    def run(n, job):
        start.wait()
        try:
            found[n] = job()
        except Exception as error:
            found[n] = error
    threads = [threading.Thread(target=run, args=(n, job)) for n, job in enumerate(jobs)]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    return found



# People and the stand-ins

def tell(path, body):
    connection = http.client.HTTPConnection('neighbours', neighbours.CONTROL, timeout=30)
    try:
        connection.request('POST', '/' + path, json.dumps(body))
        return json.loads(connection.getresponse().read())
    finally:
        connection.close()


def arrived(kind):
    connection = http.client.HTTPConnection('neighbours', neighbours.CONTROL, timeout=30)
    try:
        connection.request('GET', '/' + kind)
        return json.loads(connection.getresponse().read())
    finally:
        connection.close()


class Person:
    def __init__(self, name):
        self.name = name
        self.uuid, self.id = neighbours.uuid_of(name), 'c:' + name
        self.email = name + '@people.example.com'
        tell('person', {'name': name})
        self.token = tell('token', {'name': name})['token']

    def other_token(self, **claims):
        return tell('token', {'name': self.name, **claims})['token']


def proof(issuing_app, scopes, user=None, **more):
    return tell('proof', {'issuing_app': issuing_app, 'scopes': scopes, 'user': user and user.name, **more})['proof_token']


# Packages and releases

def package(app, target='macos-aarch64', extra=b'', files=None):
    manifest = f'schema_version: 1\napp_id: {app}\nversion: 0.1.0\ncommand: {app}\ntargets:\n  {target}:\n    binary: bin/{app}\n'
    out = io.BytesIO()
    with tarfile.open(fileobj=out, mode='w', format=tarfile.GNU_FORMAT) as tar:
        for name, data in (files or {'apps.yaml': manifest.encode(), f'bin/{app}': b'#!/bin/sh\necho ' + app.encode() + b'\n' + extra}).items():
            info = tarfile.TarInfo(name)
            info.size, info.mode = len(data), 0o755
            tar.addfile(info, io.BytesIO(data))
    return gzip.compress(out.getvalue(), 1, mtime=0)


UPLOAD = {'Content-Type': 'application/gzip', 'X-Apps-Platform-Confirmed': 'true'}


def upload(app, who, data=None, target='macos-aarch64', headers=UPLOAD, **more):
    return call('POST', f'/v1/apps/{app}/packages/{target}', data or package(app, target), who, headers=headers, **more)


def release_body(version, *packages, left_out=('linux-x86_64', 'windows-x86_64')):
    return {'version': version, 'package_ids': list(packages), 'notes': 'Notes of ' + version, 'unsupported_targets': {target: REASON for target in left_out}}


def new_app(app, who, **more):
    return call('POST', '/v1/apps', {'app_id': app, 'name': app.replace('-', ' ').title(), **more}, who).json


DETAILS = {'description': 'An app that only exists while the test of the API runs. ' * 4, 'tagline': 'Only for the test',
           'interface_api_documentation_url': 'https://docs.example.com/api'}


def ready_app(app, who, publish=True, **more):
    """An app with one package, a release on both channels and all details, published when asked."""
    new_app(app, who, **more)
    call('PATCH', f'/v1/apps/{app}', DETAILS, who)
    data = package(app)
    found = {'app': app, 'data': data, 'package': upload(app, who, data).json}
    found['development'] = call('POST', f'/v1/apps/{app}/releases', release_body('1.0.0', found['package']['id']), who).json
    found['production'] = call('POST', f'/v1/apps/{app}/releases/{found["development"]["id"]}/promote', {'version': '1.0.0'}, who).json
    if publish:
        call('POST', f'/v1/apps/{app}/publish', {}, who)
    return found


def invite(app, who, *guests):
    """Make the guests authors."""
    for guest in guests:
        invitation = call('POST', f'/v1/apps/{app}/invites', {'to': guest.id}, who).json
        call('POST', f'/v1/invites/{invitation["id"]}/accept', {}, guest)


def release_text(signature):
    """The text that the server signs, written again from what it says about the release."""
    m = signature['manifest']
    names = 'app_id', 'target', 'version', 'channel', 'sha256', 'size', 'release_id'
    return ('silicon-apps-release-v1\n' + ''.join(f'{name}={m[name]}\n' for name in names)
            + f'install_script_sha256={m.get("install_script_sha256") or "none"}\n').encode()


def signed_by(keys, key_id, text, signature):
    """Whether the signature belongs to this key of the keys document."""
    key = next((key for key in keys['keys'] if key['key_id'] == key_id and key['status'] != 'revoked'), None)
    check(key, f'the keys document has no good key {key_id}')
    return ed25519.verify(base64.b64decode(key['public_key']), text, base64.b64decode(signature))


class AuthorKey:
    def __init__(self):
        self.seed = os.urandom(32)
        self.public = base64.b64encode(ed25519.public(self.seed)).decode()
        self.id = 'ak_' + hashlib.sha256(ed25519.public(self.seed)).hexdigest()[:16]

    def headers(self, app, target, data):
        text = f'silicon-apps-author-package-v1\napp_id={app}\ntarget={target}\nsha256={hashlib.sha256(data).hexdigest()}\nsize={len(data)}\ninstall_script_sha256=none\n'
        return {'X-Apps-Author-Key-Id': self.id, 'X-Apps-Author-Signature': base64.b64encode(ed25519.sign(self.seed, text.encode())).decode()}


# Event streams

class Stream:
    """An open event stream. Its events and comments arrive in the background."""
    def __init__(self, path, who, copy=0, headers=(), copies=COPIES):
        self.events, self.comments, self.ended = [], [], False
        host = copies[copy % len(copies)]
        self.connection = http.client.HTTPConnection(host, 8080, timeout=60)
        self.connection.connect()
        self.socket = self.connection.sock
        self.connection.request('GET', path, headers={'Authorization': 'Bearer ' + who.token, 'Accept': 'text/event-stream', **dict(headers)})
        self.response = self.connection.getresponse()
        if self.response.status != 200:
            raise Wrong(f'GET {path} on {host} says {self.response.status}: {short(self.response.read())}')
        threading.Thread(target=self._read, daemon=True).start()
        self.ready = wait_for(lambda: next((c for c in self.comments if c.startswith('ready')), None), 'the first line of the stream')

    def _read(self):
        event = {}
        try:
            for line in self.response:
                name, _, value = line.decode().rstrip('\n').partition(':')
                value = value.removeprefix(' ')
                if not line.strip():
                    if 'data' in event:
                        self.events.append({'id': event.get('id'), 'type': event.get('event'), 'data': json.loads(event['data']), 'at': time.time()})
                    event = {}
                elif not name:
                    self.comments.append(value)
                else:
                    event[name] = value
        except (OSError, ValueError, AttributeError, http.client.HTTPException):
            pass
        self.ended = True

    def wait(self, good, words, seconds=12):
        return wait_for(lambda: next((event for event in list(self.events) if good(event)), None), words, seconds)

    def close(self):
        with contextlib.suppress(OSError):
            self.socket.shutdown(socket.SHUT_RDWR)
        self.connection.close()


# Routes

def routes(path='/routes.rs'):
    with open(path) as file:
        found = [f'{method} {route}' for method, route in re.findall(r'\("([A-Z]+)",\s*"(/[^"]*)"\)', file.read())]
    check(len(found) > 50, 'the list of routes could not be read')
    return found


def quoted(value):
    return urllib.parse.quote(value, safe='')


# Groups of cases. Each group has its own people and apps, so all of them run at the same time.

groups = []


def group(run):
    groups.append(run)
    return run


OPEN = 'everybody gets the same answer, signed in or not'
OWN = 'it only shows the person who asks, and nobody can name another person'


def only_authors(route, public, hidden, owner, stranger, query='', signed_out_hidden=404):
    """The three refusals of a GET that only authors of the app may use."""
    method, template = route.split(' ')
    path = template.replace('{app_id}', '{app}') + query
    with case(route, SIGNED_OUT, 'says 401 for a public app, and nothing about a hidden one'):
        call(method, path.replace('{app}', public), expect=401, code='authentication_required')
        if signed_out_hidden == 404:
            refused_alike(method, path, None, None, hidden)
        else:
            call(method, path.replace('{app}', hidden), expect=signed_out_hidden)
    with case(route, SOMEONE_ELSE, 'says 403 for a public app, and a hidden app looks like a missing one'):
        call(method, path.replace('{app}', public), who=stranger, expect=403, code='author_required')
        refused_alike(method, path, None, stranger, hidden)
    with case(route, WRONG, 'says 404 for an app that does not exist'):
        call(method, path.replace('{app}', 'no-such-app'), who=owner, expect=404, code='not_found')


def refused_change(route, public, hidden, owner, stranger, body, untouched=None, path=lambda template, app: template.replace('{app_id}', app)):
    """The two refusals of a change that only authors of the app may make. `untouched` reads what must stay as it is."""
    method, template = route.split(' ')
    with case(route, SIGNED_OUT, 'says 401 and changes nothing'):
        before = untouched and untouched()
        call(method, path(template, public), body, expect=401, code='authentication_required')
        same(untouched and untouched(), before, 'the app after a refused change')
    with case(route, SOMEONE_ELSE, 'refuses a person who is no author and changes nothing'):
        before = untouched and untouched()
        call(method, path(template, public), body, stranger, expect=403, code='author_required')
        call(method, path(template, hidden), body, stranger, expect=(403, 404))
        call(method, path(template, 'no-such-app'), body, stranger, expect=404, code='not_found')
        same(untouched and untouched(), before, 'the app after a refused change')
