"""Public pages, sign-in, tokens, reports, platforms and author keys."""
import base64
import re
import time
import urllib.parse

from kit import *

PNG = b'\x89PNG\r\n\x1a\n' + bytes(range(256)) * 20


@group
def public_pages():
    amir = Person('amir')

    def page(route, look, words, signed_in=True):
        path = route.split(' ')[1]
        def stable_health(answer):
            return tuple(answer.json[k] for k in ('status', 'service', 'version'))
        with case(route, NORMAL, words):
            answers = [call('GET', path, who=amir, copy=copy) for copy in (0, 1)]
            if path == '/health':
                # Process metrics naturally vary between copies. Compare the stable health
                # contract while `health` below still validates the version format.
                same(stable_health(answers[0]), stable_health(answers[1]), 'the stable health fields of copy 1')
            else:
                same(answers[0].body, answers[1].body, 'the answer of copy 1')
            look(answers[0])
        with case(route, SIGNED_OUT, 'gives the same answer without a sign-in'):
            answer = call('GET', path)
            if path == '/health':
                same(stable_health(answer), stable_health(answers[0]), 'the stable health fields without a sign-in')
            else:
                same(answer.body, answers[0].body, 'the answer without a sign-in')
        no_sense(route, SOMEONE_ELSE, OPEN)
        with case(route, WRONG, 'refuses an unknown version of the API and another method'):
            call('GET', path, headers={'Apps-Version': '1999-01-01'}, expect=400, code='unsupported_api_version')
            call('DELETE', path, expect=(404, 405))

    def health(answer):
        same({k: answer.json[k] for k in ('status', 'service')}, {'status': 'ok', 'service': 'silicon-apps'}, 'the health')
        check(re.fullmatch(r'\d+\.\d+\.\d+', answer.json['version']), 'no version')
    page('GET /health', health, 'says that it is well and names its version')

    def openapi(answer):
        described = {f'{method.upper()} {path}' for path, methods in answer.json['paths'].items() for method in methods if method in ('get', 'post', 'put', 'patch', 'delete')}
        same(sorted(described ^ set(routes())), [], 'the difference between openapi.json and routes.rs')
    page('GET /openapi.json', openapi, 'describes exactly the routes of routes.rs')
    page('GET /v1/openapi.json', openapi, 'describes exactly the routes of routes.rs')

    def card(answer):
        same((answer.json['name'], answer.json['url']), ('Silicon Apps', BACKEND), 'the name and address in the card')
        same(answer.json['links']['signing_keys'], BACKEND + '/.well-known/silicon-apps-keys.json', 'the address of the keys')
        check(len(answer.json['skills']) >= 4 and answer.json['capabilities']['streaming'], 'the card names no skills')
    page('GET /.well-known/agent.json', card, 'introduces the service with its own address')
    page('GET /.well-known/agent-card.json', card, 'introduces the service with its own address')

    def keys(answer):
        document = answer.json
        same((document['algorithm'], document['active_key_id'], document['revoked']), ('ed25519', 'test-new', []), 'the head of the keys document')
        same([(k['key_id'], k['status']) for k in document['keys']], [('test-new', 'active'), ('test-old', 'retired')], 'the list of keys')
        new = document['keys'][0]
        text = f'silicon-apps-key-endorsement-v1\nkey_id=test-new\npublic_key={new["public_key"]}\n'.encode()
        endorsement = next(e for e in new['endorsements'] if e['key_id'] == 'test-old')
        check(signed_by(document, 'test-old', text, endorsement['signature']), 'the old key does not vouch for the new one')
    page('GET /.well-known/silicon-apps-keys.json', keys, 'lists the signing keys, and the old key vouches for the new one')

    def script(first):
        def look(answer):
            check(answer.headers['Content-Type'].startswith('text/plain'), 'the installer is not sent as text')
            check(answer.body.startswith(first) or first in answer.body[:3000], 'this is not the installer')
            check(b'silicon-apps' in answer.body and len(answer.body) > 1000, 'the installer is too short')
        return look
    page('GET /install.sh', script(b'#!'), 'sends the installer for Linux and macOS')
    page('GET /install.ps1', script(b'$'), 'sends the installer for Windows')

    route = 'GET /v1/capabilities'
    with case(route, NORMAL, 'says what the server can do and answers a question about it'):
        found = get('/v1/capabilities?require=webhooks,signing,user_storage,target:linux-x86_64,version:' + VERSION, amir)
        same(found['requirements']['satisfied'], True, 'the answer to require')
        same((found['auth']['issuer'], found['auth']['audience']), ('https://accounts.example.com', 'silicon-apps'), 'who signs people in')
        same((found['streaming']['ting']['configured'], found['subscriptions']['https_only'], found['signing']['active_key_id']), (True, True, 'test-new'), 'the settings')
        targets = {t['target']: t['validation'] for t in found['targets']}
        same((targets['linux-x86_64'], targets['linux-aarch64'], targets['macos-aarch64']), ('live', 'not_configured', 'uploader_confirmation'), 'the targets')
    def stable(who=None):
        # Each copy asks the package checker by itself, so the time of that differs.
        found = get('/v1/capabilities', who)
        found['validation_runner'].pop('checked_at')
        return found
    with case(route, SIGNED_OUT, 'gives the same answer without a sign-in'):
        same(stable(), stable(amir), 'the answer without a sign-in')
    no_sense(route, SOMEONE_ELSE, OPEN)
    with case(route, WRONG, 'says 422 and names what it cannot do'):
        refused = call('GET', '/v1/capabilities?require=webhooks,flying', expect=422, code='capabilities_missing')
        same([m['requirement'] for m in refused.json['error']['details']['missing']], ['flying'], 'what is missing')

    with also('an unknown address and a wrong method say 404 or 405 before any sign-in is read'):
        for method, path in ('GET', '/v1/nothing'), ('GET', '/v1/apps/x/y/z/1/2'), ('DELETE', '/v1/apps'), ('PUT', '/v1/me'), ('GET', '/v1/auth/logout'):
            call(method, path, who='not-a-token', expect=404, code='not_found')
        call('GET', '/nothing', expect=404, code='not_found')
    with also('every copy says on /healthz and /readyz that it is well'):
        for copy in COPIES:
            for path, word in ('/healthz', 'ok'), ('/readyz', 'ready'):
                response, body = send(copy, 'GET', path)
                same((response.status, json.loads(body)), (200, {'status': word}), f'{path} of {copy}')


def bad_tokens(person):
    yield 'a forged token', person.other_token(forged=True), 'invalid_token'
    yield 'a token that is over', person.other_token(seconds=-120), 'invalid_token'
    yield 'a token for another app', person.other_token(aud='another-app'), 'invalid_token'
    yield 'a token of another service', person.other_token(issuer='https://other.example.com'), 'invalid_token'
    yield 'a token without fid', person.other_token(fid=None), 'invalid_token'
    yield 'a token without mid', person.other_token(mid=None), 'invalid_token'
    yield 'no token at all', 'nonsense', 'invalid_token'


def refuses_bad_tokens(route, person):
    with case(route, WRONG, 'refuses forged, old and foreign tokens and another kind of sign-in'):
        path = route.split(' ')[1]
        for words, token, code in bad_tokens(person):
            check(call('GET', path, who=token, expect=None).status == 401, f'{path} accepts {words}')
            same(call('GET', path, who=token, expect=401).code, code, 'the reason for ' + words)
        call('GET', path, headers={'Authorization': 'Basic YTpi'}, expect=401, code='authentication_required')


@group
def who_am_i():
    mia, noor = Person('mia'), Person('noor')
    tell('organization', {'org_id': 'mia-team', 'name': 'Team of Mia', 'members': {'mia': {'admin': True, 'permissions': ['create', 'read']}}})

    route = 'GET /v1/session'
    with case(route, NORMAL, 'says who is signed in'):
        found = get('/v1/session', mia)
        same((found['authenticated'], found['account']['uuid'], found['account']['id']), (True, mia.uuid, mia.id), 'the session')
    with case(route, SIGNED_OUT, 'says that nobody is signed in'):
        same(get('/v1/session'), {'authenticated': False, 'account': None}, 'the session')
    no_sense(route, SOMEONE_ELSE, OWN)
    refuses_bad_tokens(route, mia)

    route = 'GET /v1/me'
    with case(route, NORMAL, 'shows the own account'):
        for copy in 0, 1:
            found = get('/v1/me', mia, copy=copy)
            same((found['uuid'], found['id'], found['display_name'], found['verified_emails']), (mia.uuid, mia.id, 'Mia', [mia.email]), 'the account')
    with case(route, SIGNED_OUT, 'says 401'):
        call('GET', '/v1/me', expect=401, code='authentication_required')
    no_sense(route, SOMEONE_ELSE, OWN)
    refuses_bad_tokens(route, mia)

    route = 'GET /v1/organizations'
    with case(route, NORMAL, 'lists the organizations a person may publish for'):
        found = get('/v1/organizations', mia)
        same((found['account_uuid'], [(o['org_id'], o['name'], o['admin']) for o in found['organizations']]), (mia.uuid, [('mia-team', 'Team of Mia', True)]), 'the organizations')
    with case(route, SIGNED_OUT, 'says 401'):
        call('GET', '/v1/organizations', expect=401, code='authentication_required')
    with case(route, SOMEONE_ELSE, 'shows nothing of the organization to a person who is no member'):
        same(get('/v1/organizations', noor)['organizations'], [], 'the organizations of a stranger')
    with case(route, WRONG, 'says 503, and no empty list, when Organizations fails, and refuses bad tokens'):
        call('GET', '/v1/organizations', who=Person('no-organizations'), expect=503, code='dependency_unavailable')
        call('GET', '/v1/organizations', who=mia.other_token(forged=True), expect=401, code='invalid_token')

    with also('a token for the developer portal works for authoring only, one for the catalog for reading only'):
        portal, catalog = mia.other_token(aud='developer'), mia.other_token(aud='silicon-apps-catalog')
        same(get('/v1/me', portal)['verified_emails'], [mia.email], 'the account in the portal')
        call('GET', '/v1/keys', who=portal, expect=401)
        get('/v1/apps', catalog)
        call('GET', '/v1/me', who=catalog, expect=401)
        call('POST', '/v1/apps', {'app_id': 'by-catalog', 'name': 'x'}, catalog, expect=401)


@group
def platforms():
    pat = Person('pat')
    route = 'POST /v1/platforms'
    before = get('/v1/targets', pat)
    with case(route, NORMAL, 'notes the platform of the person once'):
        for _ in range(2):
            same(call('POST', '/v1/platforms', {'target': 'linux-i686'}, pat).json, {'registered': True, 'target': 'linux-i686'}, 'the answer')
    with case(route, SIGNED_OUT, 'says 401'):
        call('POST', '/v1/platforms', {'target': 'linux-i686'}, expect=401, code='authentication_required')
    no_sense(route, SOMEONE_ELSE, 'a person can only name their own platform')
    with case(route, WRONG, 'refuses an unknown platform, no platform and a request without a key'):
        for body in {'target': 'amiga'}, {}, {'target': 5}:
            call('POST', '/v1/platforms', body, pat, expect=400, code='invalid_input')
        call('POST', '/v1/platforms', {'target': 'linux-i686'}, pat, key=False, expect=400, code='invalid_input')
        call('POST', '/v1/platforms', {'target': 'linux-i686'}, pat, key='short', expect=400, code='invalid_input')

    def number(found, target):
        return next(t for t in found['items'] if t['target'] == target)

    route = 'GET /v1/targets'
    with case(route, NORMAL, 'counts the people of each platform and says which one can be checked'):
        found = get('/v1/targets?targets=linux-i686', pat)
        same(number(found, 'linux-i686')['population'], number(before, 'linux-i686')['population'] + 1, 'the people on linux-i686')
        same(found['total_reach'], number(found, 'linux-i686')['population'], 'the reach')
        same((number(found, 'linux-x86_64')['runner_available'], number(found, 'linux-i686')['runner_available']), (True, False), 'what can be checked')
        same(len(found['items']), 9, 'the number of platforms')
    with case(route, SIGNED_OUT, 'gives the same numbers without a sign-in'):
        same(number(get('/v1/targets'), 'linux-i686'), number(found, 'linux-i686'), 'the people on linux-i686')
    no_sense(route, SOMEONE_ELSE, OPEN)
    with case(route, WRONG, 'reaches nobody on an unknown platform and refuses a bad token'):
        same(get('/v1/targets?targets=amiga')['total_reach'], 0, 'the reach of an unknown platform')
        call('GET', '/v1/targets', who=pat.other_token(forged=True), expect=401, code='invalid_token')


@group
def sign_in():
    lea = Person('lea')

    def start(return_to='/apps?x=1', copy=0):
        answer = call('GET', '/v1/auth/login?return_to=' + quoted(return_to), expect=303, copy=copy)
        url = urllib.parse.urlsplit(answer.headers['Location'])
        return answer, url, dict(urllib.parse.parse_qsl(url.query))

    def come_back(state, cookie, copy=1, seconds=3600, **more):
        code = tell('grant', {'grant': 'authorization_code', 'name': lea.name, 'seconds': seconds})['secret']
        return call('GET', f'/v1/auth/callback?state={state}&code={code}', headers={'Cookie': cookie} if cookie else {}, copy=copy, **more)

    route = 'GET /v1/auth/login'
    with case(route, NORMAL, 'sends the browser to Accounts with all it needs'):
        answer, url, asked = start()
        same(f'{url.scheme}://{url.netloc}{url.path}', 'https://accounts.example.com/authorize', 'the address')
        same((asked['app_id'], asked['redirect_uri'], asked['response_type'], asked['code_challenge_method']), ('silicon-apps', PAGES + '/v1/auth/callback', 'code', 'S256'), 'the question')
        cookie = answer.headers['Set-Cookie']
        check(all(word in cookie for word in ('HttpOnly', 'Secure', 'SameSite=Lax')), 'the cookie of the sign-in is not protected')
    no_sense(route, SIGNED_OUT, 'it is the start of a sign-in, the normal case has none')
    no_sense(route, SOMEONE_ELSE, 'nobody is signed in yet')
    with case(route, WRONG, 'never sends the browser to another website'):
        for target in '//evil.example.com', 'https://evil.example.com', '/\\evil.example.com', '/\t/evil.example.com', 'apps':
            call('GET', '/v1/auth/login?return_to=' + quoted(target), expect=400, code='invalid_input')

    route = 'GET /v1/auth/callback'
    with case(route, NORMAL, 'ends the sign-in, and the server knows the person'):
        answer, _, asked = start()
        attempt = answer.cookie('apps_oauth_state_' + asked['state'])
        back = come_back(asked['state'], attempt, expect=303)
        same(back.headers['Location'], '/apps?x=1', 'the page after the sign-in')
        session = back.cookie('apps_session')
        for copy in 0, 1:
            same(get('/v1/me', headers={'Cookie': session}, copy=copy)['uuid'], lea.uuid, 'the person of the session')
        granted = [g for g in arrived('granted') if g['name'] == lea.name][-1]
        same((granted['redirect_uri'], granted['verifier']), (PAGES + '/v1/auth/callback', True), 'what Accounts was asked')
    with case(route, SIGNED_OUT, 'refuses another browser, which does not have the cookie of this sign-in'):
        _, _, asked = start()
        come_back(asked['state'], None, expect=403, code='oauth_state_mismatch')
    with case(route, SOMEONE_ELSE, 'refuses the state of another person\'s sign-in'):
        mine, _, my = start()
        _, _, other = start()
        come_back(other['state'], mine.cookie('apps_oauth_state_' + my['state']), expect=403, code='oauth_state_mismatch')
    with case(route, WRONG, 'refuses no state, no code, a second use and a code that Accounts refuses'):
        call('GET', '/v1/auth/callback', expect=400, code='invalid_input')
        answer, _, asked = start()
        cookie = {'Cookie': answer.cookie('apps_oauth_state_' + asked['state'])}
        call('GET', f'/v1/auth/callback?state={asked["state"]}', headers=cookie, expect=400, code='invalid_input')
        call('GET', f'/v1/auth/callback?state={asked["state"]}&code=x', headers=cookie, expect=400, code='invalid_input')
        answer, _, asked = start()
        call('GET', f'/v1/auth/callback?state={asked["state"]}&code=wrong', headers={'Cookie': answer.cookie('apps_oauth_state_' + asked['state'])}, expect=400, code='accounts_error')

    with also('a change with the cookie of a browser needs the address of the website'):
        for origin in {}, {'Origin': 'https://evil.example.com'}, {'Origin': BACKEND}:
            call('POST', '/v1/platforms', {'target': 'macos-x86_64'}, headers={'Cookie': session, **origin}, expect=403, code='origin_mismatch')
        call('POST', '/v1/platforms', {'target': 'macos-x86_64'}, headers={'Cookie': session, 'Origin': PAGES})
    with also('a browser sign-in that is almost over is renewed once, however many requests come at once'):
        answer, _, asked = start()
        short_session = come_back(asked['state'], answer.cookie('apps_oauth_state_' + asked['state']), seconds=20, expect=303).cookie('apps_session')
        before = len([g for g in arrived('granted') if g['name'] == lea.name and g['grant'] == 'refresh_token'])
        found = together([lambda copy=copy: get('/v1/me', headers={'Cookie': short_session}, copy=copy)['uuid'] for copy in (0, 1) * 4])
        same(found, [lea.uuid] * 8, 'the person of the session')
        after = len([g for g in arrived('granted') if g['name'] == lea.name and g['grant'] == 'refresh_token'])
        same(after - before, 1, 'the number of renewals')

    route = 'POST /v1/auth/exchange'
    with case(route, NORMAL, 'gives tokens for a short-lived token, and they work'):
        tokens = call('POST', '/v1/auth/exchange', {'slt': tell('grant', {'grant': 'slt', 'name': lea.name})['secret']}).json
        same((tokens['token_type'], tokens['expires_in']), ('Bearer', 3600), 'the tokens')
        same(get('/v1/me', tokens['access_token'])['uuid'], lea.uuid, 'the person of the new token')
    no_sense(route, SIGNED_OUT, 'it is a sign-in, the normal case has none')
    no_sense(route, SOMEONE_ELSE, 'the short-lived token itself says who it is')
    with case(route, WRONG, 'refuses a used or invented token, no token and no JSON'):
        used = tell('grant', {'grant': 'slt', 'name': lea.name})['secret']
        call('POST', '/v1/auth/exchange', {'slt': used})
        for slt in used, 'invented':
            call('POST', '/v1/auth/exchange', {'slt': slt}, expect=400, code='accounts_error')
        for body in {}, {'slt': 5}, b'{':
            call('POST', '/v1/auth/exchange', body, expect=400, code='invalid_input')

    route = 'POST /v1/auth/refresh'
    with case(route, NORMAL, 'gives new tokens, and they work'):
        renewed = call('POST', '/v1/auth/refresh', {'refresh_token': tokens['refresh_token']}).json
        check(renewed['access_token'] != tokens['access_token'] and renewed['refresh_token'] != tokens['refresh_token'], 'the tokens are the old ones')
        same(get('/v1/me', renewed['access_token'])['uuid'], lea.uuid, 'the person of the new token')
    no_sense(route, SIGNED_OUT, 'the refresh token is the sign-in, the normal case has no other')
    no_sense(route, SOMEONE_ELSE, 'the refresh token itself says who it is')
    with case(route, WRONG, 'refuses a used or invented token and no token'):
        for old in tokens['refresh_token'], 'invented':
            call('POST', '/v1/auth/refresh', {'refresh_token': old}, expect=400, code='accounts_error')
        call('POST', '/v1/auth/refresh', {}, expect=400, code='invalid_input')

    route = 'POST /v1/auth/logout'
    with case(route, NORMAL, 'takes the token back at Accounts and forgets the session'):
        same(call('POST', '/v1/auth/logout', {'token': renewed['access_token']}).json, {'authenticated': False}, 'the answer')
        check(renewed['access_token'] in arrived('revoked'), 'Accounts was not told')
        call('GET', '/v1/me', who=renewed['access_token'], expect=401)
        call('POST', '/v1/auth/logout', headers={'Cookie': session, 'Origin': PAGES}, copy=0)
        call('GET', '/v1/me', headers={'Cookie': session}, copy=1, expect=401, code='authentication_required')
    with case(route, SIGNED_OUT, 'answers a person who is not signed in the same way'):
        same(call('POST', '/v1/auth/logout').json, {'authenticated': False}, 'the answer')
    with case(route, SOMEONE_ELSE, 'another website cannot sign a person out'):
        call('POST', '/v1/auth/logout', headers={'Cookie': short_session, 'Origin': 'https://evil.example.com'}, expect=403, code='origin_mismatch')
        same(get('/v1/me', headers={'Cookie': short_session})['uuid'], lea.uuid, 'the person of the session')
    with case(route, WRONG, 'refuses a body that is no JSON'):
        call('POST', '/v1/auth/logout', b'{', expect=400, code='invalid_input')


@group
def reports():
    ron, uma = Person('ron'), Person('uma-reports')
    shot = {'name': 'a <picture>.png', 'content_type': 'image/png', 'data': base64.b64encode(PNG).decode()}

    def mails(report):
        return [m for m in arrived('mail') if m['kind'] == 'mail.report' and m['data']['id'] == report['id']]

    route = 'POST /v1/reports'
    with case(route, NORMAL, 'takes a report with a picture and mails it with a link'):
        report = call('POST', '/v1/reports', {'message': 'It broke.', 'pr': 'https://example.com/1', 'screenshot': shot}, ron).json
        same(report['status'], 'queued', 'the answer')
        mail = wait_for(lambda: mails(report), 'the mail')[0]
        same((mail['data']['actor_uuid'], mail['data']['pr'], mail['key']), (ron.uuid, 'https://example.com/1', mail['header']), 'the mail')
        url = urllib.parse.urlsplit(mail['data']['screenshot']['url'])
        same(f'{url.scheme}://{url.netloc}{url.path}', f'{BACKEND}/v1/reports/{report["id"]}/screenshot', 'the link')
    with case(route, SIGNED_OUT, 'takes a report without a picture, but a picture needs a sign-in'):
        same(call('POST', '/v1/reports', {'message': 'It broke without a sign-in.'}).json['status'], 'queued', 'the answer')
        call('POST', '/v1/reports', {'message': 'x', 'screenshot': shot}, expect=401, code='authentication_required')
    no_sense(route, SOMEONE_ELSE, 'a report belongs to no app and no other person')
    with case(route, WRONG, 'refuses no words, unknown fields and pictures that are none'):
        for body in ({}, {'message': '  '}, {'message': 'x' * 20001}, {'message': 'x', 'to': 'y'}, {'message': 'x', 'screenshot': 'y'}, {'message': 'x', 'screenshot': {**shot, 'data': '!'}},
                     {'message': 'x', 'screenshot': {**shot, 'content_type': 'image/svg+xml'}}, {'message': 'x', 'screenshot': {**shot, 'data': 'aGVsbG8='}}, []):
            call('POST', '/v1/reports', body, ron, expect=400, code='invalid_input')
        call('POST', '/v1/reports', {'message': 'x'}, ron, key=False, expect=400, code='invalid_input')

    route = 'GET /v1/reports/{report_id}/screenshot'
    path = f'/v1/reports/{report["id"]}/screenshot'
    with case(route, NORMAL, 'shows the picture to whoever has the link'):
        for copy in 0, 1:
            found = call('GET', path + '?' + url.query, copy=copy)
            same((found.body == PNG, found.headers['Content-Type']), (True, 'image/png'), 'the picture')
        check('sandbox' in found.headers['Content-Security-Policy'] and '<' not in found.headers['Content-Disposition'], 'the picture is sent without protection')
    with case(route, SIGNED_OUT, 'says 404 without the key of the link'):
        call('GET', path, expect=404, code='not_found')
    with case(route, SOMEONE_ELSE, 'a sign-in does not help without the key, and a real report looks like a missing one'):
        answers = [call('GET', p, who=who, expect=404, code='not_found').json for who in (uma, ron) for p in (path, '/v1/reports/none/screenshot')]
        same([a == answers[0] for a in answers], [True] * 4, 'whether all answers are the same')
    with case(route, WRONG, 'says 404 for a wrong key'):
        call('GET', path + '?key=' + '0' * 64, expect=404, code='not_found')

    with also('a mail that is refused goes out again once, about 10 seconds later'):
        report = call('POST', '/v1/reports', {'message': 'Please refuse-once this mail.'}, ron).json
        tries = wait_for(lambda: len(mails(report)) > 1 and mails(report), 'the second try', 25)
        time.sleep(12)  # time for a third one, which must not come
        tries = mails(report)
        same([t['status'] for t in tries], [503, 200], 'the answers to the tries')
        same(len({t['key'] for t in tries} | {t['header'] for t in tries}), 1, 'the number of different ids')
        check(9 <= tries[1]['at'] - tries[0]['at'] <= 20, f'the second try came after {tries[1]["at"] - tries[0]["at"]:.1f} seconds')


@group
def author_keys():
    kim, sam = Person('kim'), Person('sam-keys')
    mine = AuthorKey()
    route = 'POST /v1/keys'
    with case(route, NORMAL, 'keeps the public key under the id that belongs to it'):
        made = call('POST', '/v1/keys', {'public_key': mine.public, 'name': 'laptop'}, kim, expect=201, key='kim-first-key', copy=0)
        same({k: made.json['key'][k] for k in ('key_id', 'name', 'status', 'public_key')}, {'key_id': mine.id, 'name': 'laptop', 'status': 'active', 'public_key': mine.public}, 'the key')
        again = call('POST', '/v1/keys', {'public_key': mine.public, 'name': 'laptop'}, kim, expect=201, key='kim-first-key', copy=1)
        same((again.json, again.headers['Idempotent-Replayed']), (made.json, 'true'), 'the same request on the other copy')
    with case(route, SIGNED_OUT, 'says 401'):
        call('POST', '/v1/keys', {'public_key': AuthorKey().public}, expect=401, code='authentication_required')
    with case(route, SOMEONE_ELSE, 'nobody else can register the same key'):
        call('POST', '/v1/keys', {'public_key': mine.public}, sam, expect=409, code='author_key_exists')
    with case(route, WRONG, 'refuses no key, a broken key and unknown fields'):
        for body in {}, {'public_key': 'abc'}, {'public_key': AuthorKey().public, 'owner': 'x'}, {'public_key': AuthorKey().public, 'name': 'x' * 101}:
            call('POST', '/v1/keys', body, kim, expect=400)
        call('POST', '/v1/keys', {'public_key': AuthorKey().public}, kim, key=False, expect=400, code='invalid_input')

    route = 'GET /v1/keys'
    with case(route, NORMAL, 'lists the own keys'):
        same([k['key_id'] for k in get('/v1/keys', kim)['items']], [mine.id], 'the keys')
    with case(route, SIGNED_OUT, 'says 401'):
        call('GET', '/v1/keys', expect=401, code='authentication_required')
    with case(route, SOMEONE_ELSE, 'shows nothing of another person'):
        same(get('/v1/keys', sam)['items'], [], 'the keys of a stranger')
    refuses_bad_tokens(route, kim)

    route = 'DELETE /v1/keys/{key_id}'
    with case(route, SIGNED_OUT, 'says 401'):
        call('DELETE', '/v1/keys/' + mine.id, expect=401, code='authentication_required')
    with case(route, SOMEONE_ELSE, 'the key of another person looks like a missing one'):
        answers = [call('DELETE', '/v1/keys/' + key, who=sam, expect=404, code='author_key_not_found').json for key in (mine.id, 'ak_0000000000000000')]
        same(get('/v1/keys', kim)['items'][0]['status'], 'active', 'the key after a refused change')
        same([a['error']['message'].replace(mine.id, '') for a in answers[:1]], [answers[1]['error']['message'].replace('ak_0000000000000000', '')], 'the answer')
    with case(route, WRONG, 'refuses unknown fields and an unknown key'):
        call('DELETE', '/v1/keys/' + mine.id, {'why': 'x'}, kim, expect=400, code='invalid_input')
        call('DELETE', '/v1/keys/ak_0000000000000000', who=kim, expect=404, code='author_key_not_found')
    with case(route, NORMAL, 'revokes the key, with the reason'):
        gone = call('DELETE', '/v1/keys/' + mine.id, {'reason': 'lost'}, kim).json['key']
        same((gone['status'], gone['revoked_reason']), ('revoked', 'lost'), 'the key')
        for copy in 0, 1:
            same(get('/v1/keys', kim, copy=copy)['items'][0]['status'], 'revoked', 'the key in the list')
        call('POST', '/v1/keys', {'public_key': mine.public}, kim, expect=409, code='author_key_exists')
