"""Stand-ins for everything the server calls: Accounts, Organizations, Ting, the package checker, mail and one webhook
receiver. All people, tokens and keys are made up here. Port 8099 lets the test look at what arrived."""
import base64
import collections
import hashlib
import http.client
import http.server
import json
import os
import secrets
import ssl
import sys
import threading
import time
import urllib.parse
import uuid

import ed25519

ACCOUNTS, ORGANIZATIONS, TING, RUNNER, MAIL, CONTROL, HOOKS = 8090, 8091, 8092, 8093, 8094, 8099, 443
# The name of the Accounts service is not the address where it answers.
ISSUER = 'https://accounts.example.com'
APP_SECRET, SERVICE_TOKEN, RUNNER_TOKEN, MAIL_TOKEN = 'app-secret', 'service-token', 'runner-token', 'mail-token'

lock = threading.RLock()
seen = collections.defaultdict(list)  # what arrived, by kind
people, organizations, proofs, grants, answers, registry, webhooks, signed_in_with, receivers = [{} for _ in range(9)]
seed, other_seed = os.urandom(32), os.urandom(32)
public_key = ed25519.public(seed)


def uuid_of(name):
    return str(uuid.uuid5(uuid.NAMESPACE_DNS, name + '.people.example.com'))


def stamp(seconds=0):
    return time.strftime('%Y-%m-%dT%H:%M:%S.000Z', time.gmtime(time.time() + seconds))


def person(name):
    """Whoever is asked for exists, except nobody."""
    if name.startswith('nobody'):
        return None
    with lock:
        return people.setdefault(uuid_of(name), {
            'uuid': uuid_of(name), 'kind': 'carbon', 'id': 'c:' + name, 'display_name': name.replace('-', ' ').title(),
            'pfp_url': '', 'status': 'active', 'email': name + '@people.example.com'})


def b64(data):
    return base64.urlsafe_b64encode(data).rstrip(b'=').decode()


def token(name, aud='silicon-apps', seconds=3600, issuer=ISSUER, forged=False, **claims):
    claims = {'iss': issuer, 'sub': person(name)['uuid'], 'aud': aud, 'iat': int(time.time()), 'exp': int(time.time() + seconds),
              'fid': 'test-family', 'mid': f'silicon-apps:{name}', 'kind': 'carbon', 'id': 'c:' + name, 'scope': 'profile email',
              'jti': secrets.token_hex(8), **claims}
    head = {'alg': 'EdDSA', 'typ': 'JWT', 'kid': 'test-key'}
    text = '.'.join(b64(json.dumps(part).encode()) for part in (head, {k: v for k, v in claims.items() if v is not None}))
    raw = text + '.' + b64(ed25519.sign(other_seed if forged else seed, text.encode()))
    if not forged:
        signed_in_with[raw] = claims
    return raw


def owner_of(raw):
    """The person of a token that this service signed itself and did not take back."""
    claims = signed_in_with.get(raw)
    return people.get(claims['sub']) if claims and claims['exp'] > time.time() else None


def new_tokens(name, seconds=3600):
    refresh = 'refresh-' + secrets.token_hex(12)
    grants[refresh] = {'name': name, 'grant': 'refresh_token'}
    return {'access_token': token(name, seconds=seconds), 'token_type': 'Bearer', 'expires_in': seconds, 'refresh_token': refresh,
            'access_token_expires_at': stamp(seconds), 'scope': 'profile email'}


def context(name):
    """What Organizations says about one person."""
    orgs = [{'org_id': org['org_id'], 'name': org['name'], 'logo_url': None, 'admin': bool(org['members'][name].get('admin')),
             'teams': [], 'permissions': {'apps': org['members'][name].get('permissions', [])}}
            for org in organizations.values() if name in org['members']]
    return {'account_uuid': person(name)['uuid'], 'organizations': orgs}


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.1'

    def log_message(self, *args):
        pass

    def answer(self, body, status=200, headers=()):
        data = body if isinstance(body, bytes) else json.dumps(body).encode()
        self.send_response(status)
        for name, value in [('Content-Type', 'application/json'), ('Content-Length', str(len(data))), *headers]:
            self.send_header(name, value)
        self.end_headers()
        self.wfile.write(data)

    def refuse(self, status, code):
        self.answer({'error': {'code': code, 'message': f'The stand-in says {code}.', 'hint': 'This is a test.', 'details': None}}, status)

    def handle_any(self):
        self.raw = self.rfile.read(int(self.headers.get('Content-Length') or 0))
        url = urllib.parse.urlsplit(self.path)
        self.parts = [urllib.parse.unquote(part) for part in url.path.strip('/').split('/')]
        self.query = dict(urllib.parse.parse_qsl(url.query))
        kind, _, self.credential = (self.headers.get('Authorization') or '').partition(' ')
        if self.server.server_port in (ACCOUNTS, ORGANIZATIONS):
            seen['calls'].append(f'{self.command} {url.path}')
        self.basic = kind == 'Basic' and self.credential == base64.b64encode(f'silicon-apps:{APP_SECRET}'.encode()).decode()
        getattr(self, {ACCOUNTS: 'accounts', ORGANIZATIONS: 'organizations', TING: 'ting', RUNNER: 'runner', MAIL: 'mail',
                       CONTROL: 'control'}.get(self.server.server_port, 'hook'))()

    do_GET = do_POST = do_PUT = do_PATCH = do_DELETE = handle_any

    def json(self):
        return json.loads(self.raw or b'{}')

    # Accounts

    def accounts(self):
        where = 'http://127.0.0.1:%d' % ACCOUNTS
        signed_in = owner_of(self.credential)
        match self.command, *self.parts:
            case 'GET', '.well-known', 'openid-configuration':
                self.answer({'issuer': ISSUER, 'authorization_endpoint': ISSUER + '/authorize', 'token_endpoint': where + '/v1/oauth/token',
                             'jwks_uri': where + '/.well-known/jwks.json'})
            case 'GET', '.well-known', 'jwks.json':
                self.answer({'keys': [{'kty': 'OKP', 'crv': 'Ed25519', 'use': 'sig', 'alg': 'EdDSA', 'kid': 'test-key',
                                       'x': b64(public_key)}]})
            case 'GET', 'v1', 'userinfo' if signed_in:
                self.answer({**signed_in, 'sub': signed_in['uuid'], 'email_verified': True, 'verified_emails': [signed_in['email']]})
            case 'GET', 'v1', 'me' if signed_in:
                self.answer({**signed_in, 'emails': [{'email': signed_in['email'], 'is_primary': True, 'verified_at': stamp(-60)}]})
            case ('POST', 'v1', 'oauth', 'token') if self.basic:
                self.tokens(dict(urllib.parse.parse_qsl(self.raw.decode())))
            case ('POST', 'v1', 'oauth', 'revoke') if self.basic:
                gone = dict(urllib.parse.parse_qsl(self.raw.decode()))['token']
                signed_in_with.pop(gone, None), grants.pop(gone, None)
                seen['revoked'].append(gone)
                self.answer({})
            case ('POST', 'v1', 'proofs', 'verify') if self.basic:
                proof = proofs.get(self.json().get('proof_token'))
                self.answer({'valid': True, **proof} if proof else {'valid': False, 'expires_at': None})
            case ('POST', 'v1', 'proofs', 'app-verification') if self.basic:
                self.answer(new_proof('silicon-apps', self.json()['receiving_app'], self.json().get('scopes', [])))
            case ('GET', 'v1', 'accounts', 'by-id', handle) if self.basic:
                found = person(handle.partition(':')[2])
                self.answer(found) if found else self.refuse(404, 'account_not_found')
            case ('GET', 'v1', 'accounts', key) if self.basic:
                self.answer(people[key]) if key in people else self.refuse(404, 'account_not_found')
            case ('GET', 'v1', 'apps', 'silicon-apps', 'users', key) if self.basic:
                self.answer({**people[key], 'account_status': 'active'}) if key in people else self.refuse(404, 'user_not_found')
            case (method, 'v1', 'apps', app, 'webhook') if signed_in and method in ('GET', 'PUT'):
                if method == 'PUT':
                    webhooks[app] = {'url': self.json()['url'], 'events': self.json().get('events')}
                self.answer(webhooks.get(app, {'url': '', 'events': []}))
            case ('POST', 'v1', 'apps', app, 'webhook', 'generate-secret') if signed_in:
                key = (app, self.headers.get('Idempotency-Key'))
                self.answer({'secret': answers.setdefault(key, 'accounts-' + secrets.token_hex(8))})
            case ('GET', 'v1', 'internal', 'apps') if self.credential == SERVICE_TOKEN:
                self.answer({'apps': list(registry.values())})
            case ('POST', 'v1', 'internal', 'apps', 'sync') if self.credential == SERVICE_TOKEN:
                seen['sync'] += self.json()['apps']
                self.answer({'synced': len(self.json()['apps'])})
            case _:
                self.refuse(401 if len(self.parts) > 1 else 404, 'invalid_token' if len(self.parts) > 1 else 'not_found')

    def tokens(self, form):
        kind = form.get('grant_type', '').rpartition(':')[2]
        secret = form.get({'authorization_code': 'code', 'slt': 'slt'}.get(kind, 'refresh_token'), '')
        with lock:
            again = answers.get((secret, self.headers.get('Idempotency-Key')))
            if again:
                return self.answer(again)
            grant = grants.pop(secret, None)
            if not grant or grant['grant'] != kind:
                return self.answer({'error': 'invalid_grant', 'error_description': 'This was already used.'}, 400)
            tokens = new_tokens(grant['name'], grant.get('seconds', 3600))
            seen['granted'].append({'grant': kind, 'name': grant['name'], 'redirect_uri': form.get('redirect_uri'), 'verifier': bool(form.get('code_verifier'))})
            if self.headers.get('Idempotency-Key'):
                answers[secret, self.headers['Idempotency-Key']] = tokens
        self.answer(tokens)

    # Organizations

    def organizations(self):
        signed_in = owner_of(self.credential)
        match self.command, *self.parts:
            case 'GET', 'v1', 'integrations', _, 'publishing' if signed_in:
                name = signed_in['id'].partition(':')[2]
                self.refuse(500, 'broken') if name.startswith('no-organizations') else self.answer(context(name))
            case ('GET', 'v1', 'integrations', _, 'publishing', 'accounts', key) if self.basic and key in people:
                self.answer(context(people[key]['id'].partition(':')[2]))
            case ('GET', 'v1', 'integrations', _, 'publishers', org) if signed_in:
                self.answer({'org_id': org, 'name': organizations[org]['name']}) if org in organizations else self.refuse(404, 'not_found')
            case ('POST', 'v1', 'integrations', _, 'orgs', org, 'publishing-policy', 'validate') if signed_in:
                members = [uuid_of(name) for name in organizations.get(org, {'members': {}})['members']]
                strangers = [g for g in self.json()['grants'] if g['subject']['id'] not in members]
                self.refuse(422, 'not_a_member') if strangers else self.answer({'valid': True})
            case _:
                self.refuse(401, 'invalid_token')

    # Ting: only what the server uses of its WebSocket

    def ting(self):
        accept = base64.b64encode(hashlib.sha1((self.headers['Sec-WebSocket-Key'] + '258EAFA5-E914-47DA-95CA-C5AB0DC85B11').encode()).digest()).decode()
        self.close_connection = True
        self.send_response(101)
        for name, value in ('Upgrade', 'websocket'), ('Connection', 'Upgrade'), ('Sec-WebSocket-Accept', accept):
            self.send_header(name, value)
        self.end_headers()
        self.session, self.writing = 'session-' + secrets.token_hex(8), threading.Lock()
        self.send_frame({'op': 'ready', 'protocol': 'v1', 'session_id': self.session})
        try:
            while (frame := self.read_frame()) is not None:
                self.ting_command(json.loads(frame))
        except OSError:
            pass
        receivers.pop(self.session, None)

    def ting_command(self, frame):
        reply = {'request_id': frame['request_id']}
        if frame['op'] == 'register':
            receivers[self.session] = self
            self.send_frame({**reply, 'op': 'registered', 'session_id': self.session, 'for': None, 'app_ids': frame['app_ids']})
        elif frame['op'] == 'send' and frame['proof_token'] in proofs:
            ting = json.loads(frame['body'])
            seen['tings'].append(ting)
            if ting['session_id'] in receivers:
                receivers[ting['session_id']].send_frame({'op': 'tings', 'session_id': ting['session_id'], 'tings': [ting]})
            self.send_frame({**reply, 'op': 'accepted', 'result': {'id': secrets.token_hex(8), 'status': 'accepted'}})
        else:
            self.send_frame({**reply, 'op': 'error', 'error': {'code': 'refused', 'message': 'no', 'hint': '', 'retryable': False}})

    def send_frame(self, body, kind=1):
        data = body if isinstance(body, bytes) else json.dumps(body).encode()
        size = bytes([len(data)]) if len(data) < 126 else b'\x7e' + len(data).to_bytes(2, 'big')
        with self.writing:
            self.wfile.write(bytes([0x80 | kind]) + size + data)

    def read_frame(self):
        while True:
            head = self.rfile.read(2)
            if len(head) < 2 or head[0] & 15 == 8:
                return None
            size = head[1] & 127
            if size > 125:
                size = int.from_bytes(self.rfile.read(2 if size == 126 else 8), 'big')
            mask, data = self.rfile.read(4), self.rfile.read(size)
            data = bytes(byte ^ mask[n % 4] for n, byte in enumerate(data))
            if head[0] & 15 == 9:
                self.send_frame(data, 10)
            elif head[0] & 15 == 1:
                return data

    # The package checker. Its answer depends on the name of the app.

    def runner(self):
        if self.command != 'POST':
            return self.answer({'error': 'Unsupported method'}, 501)
        if self.parts != ['validate'] or self.credential != RUNNER_TOKEN:
            return self.answer({'error': 'Invalid runner credential.'}, 401)
        body = self.json()
        app, data = body['app_id'], base64.b64decode(body['package_base64'])
        seen['checked'].append({'app_id': app, 'target': body['target'], 'same': hashlib.sha256(data).hexdigest() == body['package_sha256']})
        if app.endswith('-refused'):
            return self.answer({'error': 'The target binary must be a regular file in the package.'}, 422)
        if app.endswith('-down'):
            return self.answer({'error': 'No isolated runner is configured.'}, 503)
        if app.endswith('-slow'):
            time.sleep(5)
        said = app if not app.endswith('-liar') else 'another-app'
        results = [('--help', f'Usage: {app}'), ('accounts --json', json.dumps({'app_id': said})), ('login status --json', '{"authenticated": false}')]
        self.answer({'isolated': True, 'target': body['target'], 'validation': [
            {'command': command, 'exit_code': 0, 'stdout': text, 'stderr': '', 'passed': True, 'expected': ''} for command, text in results]})

    # Mail and webhooks. "refuse-once" anywhere in the text or address makes the first try fail.

    def refuse_first(self, kind, key, text):
        with lock:
            first = not any(entry['key'] == key for entry in seen[kind])
            return 503 if 'refuse-once' in text and first else 200

    def mail(self):
        if self.credential != MAIL_TOKEN:
            return self.answer({}, 401)
        body = self.json()
        body['data'].pop('recipients', None)  # the addresses of the maintainers do not belong in a test log
        status = self.refuse_first('mail', body['id'], json.dumps(body))
        seen['mail'].append({'key': body['id'], 'header': self.headers.get('Idempotency-Key'), 'kind': body['kind'], 'data': body['data'], 'status': status, 'at': time.time()})
        self.answer({}, status)

    def hook(self):
        key = self.headers.get('X-Apps-Delivery-Id')
        status = 302 if 'redirect' in self.path else self.refuse_first('hooks', key, self.path)
        seen['hooks'].append({'key': key, 'path': self.path, 'headers': dict(self.headers.items()), 'body': self.raw.decode(), 'status': status, 'at': time.time()})
        time.sleep(0.1)  # a stop or another copy may come in between
        self.answer({}, status, [('Location', 'https://hooks.example.com/followed')] if status == 302 else [])

    # For the test

    def control(self):
        if self.command == 'GET':
            return self.answer(seen[self.parts[0]])
        body = self.json()
        match self.parts:
            case ['person']:
                self.answer(person(body['name']))
            case ['token']:
                self.answer({'token': token(**body)})
            case ['grant']:
                secret = body['grant'] + '-' + secrets.token_hex(12)
                grants[secret] = body
                self.answer({'secret': secret})
            case ['proof']:
                self.answer(new_proof(**body))
            case ['organization']:
                organizations[body['org_id']] = body
                self.answer({})
            case ['relay']:
                # A caller with another address than the test.
                connection = http.client.HTTPConnection(body['host'], 8080, timeout=30)
                connection.request('GET', body['path'], headers=body['headers'])
                self.answer({'status': connection.getresponse().status})
                connection.close()
            case ['registry']:
                registry[body['app_id']] = body
                self.answer({})


def new_proof(issuing_app, receiving_app='silicon-apps', scopes=(), user=None, seconds=600):
    """A proof as Accounts issues it. The answer for the one who asks names the apps, the check describes them."""
    proof = {'proof_id': str(uuid.uuid4()), 'kind': 'user_verification' if user else 'app_verification', 'expires_at': stamp(seconds),
             'scopes': list(scopes), 'user': {k: person(user)[k] for k in ('uuid', 'id', 'kind')} if user else None}
    secret = 'sap_' + secrets.token_hex(20)
    proofs[secret] = {**proof, 'issuing_app': {'app_id': issuing_app, 'name': issuing_app}, 'receiving_app': {'app_id': receiving_app, 'name': receiving_app}}
    return {**proof, 'proof_token': secret, 'issuing_app': issuing_app, 'receiving_app': receiving_app}


class Server(http.server.ThreadingHTTPServer):
    daemon_threads = True
    request_queue_size = 128
    tls = None

    def finish_request(self, request, address):
        if self.tls:
            try:
                request.settimeout(10)
                request = self.tls.wrap_socket(request, server_side=True)
            except OSError as error:
                # A server that does not trust the certificate ends here.
                seen['tls'].append({'error': str(error), 'at': time.time()})
                return
        try:
            super().finish_request(request, address)
        finally:
            request.close()

    def handle_error(self, request, address):
        if not isinstance(sys.exception(), (ConnectionError, TimeoutError)):
            super().handle_error(request, address)


def start(host='0.0.0.0', certificate=None):
    """All services in this process. The webhook receiver needs a certificate."""
    old_owner = person('old-owner')
    registry['from-accounts'] = {'app_id': 'from-accounts', 'name': 'From Accounts', 'description': 'It was there before.', 'logo_url': '',
                                 'homepage_url': 'https://old.example.com', 'owner_uuid': old_owner['uuid'], 'organization_id': None,
                                 'authors': [{'uuid': old_owner['uuid'], 'id': old_owner['id'], 'display_name': old_owner['display_name'], 'joined_at': stamp(-9999)}],
                                 'status': 'active', 'created_at': stamp(-9999), 'source': 'test'}
    for port in ACCOUNTS, ORGANIZATIONS, TING, RUNNER, MAIL, CONTROL, *([HOOKS] if certificate else []):
        server = Server((host, port), Handler)
        if port == HOOKS:
            server.tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            server.tls.load_cert_chain(*certificate)
        threading.Thread(target=server.serve_forever, daemon=True).start()


if __name__ == '__main__':
    start(certificate=sys.argv[1:3])
    print('ready', flush=True)
    threading.Event().wait()
