"""Packages, releases, signatures, installs, reviews and pictures."""
from kit import *

PNG = b'\x89PNG\r\n\x1a\n' + b'picture'


@group
def packages():
    wim, xena = Person('wim'), Person('xena')
    public, hidden = ready_app('wim-public', wim), ready_app('wim-hidden', wim, publish=False)

    route = 'POST /v1/apps/{app_id}/packages/{target}'
    with case(route, NORMAL, 'keeps a package for macOS with the right size and SHA-256, once for the same key'):
        data = package('wim-public', extra=b'# second')
        found = [upload('wim-public', wim, data, key='wim-uploads-once', copy=copy) for copy in (0, 1)]
        same((found[0].json, found[1].headers['Idempotent-Replayed']), (found[1].json, 'true'), 'the answer of the other copy')
        pack = found[0].json
        same((pack['target'], pack['size'], pack['sha256'], pack['command']), ('macos-aarch64', len(data), hashlib.sha256(data).hexdigest(), 'wim-public'), 'the package')
        same(len(get('/v1/apps/wim-public/packages', wim)['items']), 2, 'the number of packages')
    with case(route, NORMAL, 'has a Linux package checked, with the same bytes, and keeps the result'):
        checked = upload('wim-public', wim, target='linux-x86_64').json
        same([(v['command'], v['passed']) for v in checked['validation']], [('--help', True), ('accounts --json', True), ('login status --json', True)], 'the result')
        same([(c['target'], c['same']) for c in arrived('checked') if c['app_id'] == 'wim-public'], [('linux-x86_64', True)], 'what the checker got')
    refused_change(route, 'wim-public', 'wim-hidden', wim, xena, None, lambda: len(get('/v1/apps/wim-public/packages', wim)['items']),
                   path=lambda template, app: template.replace('{app_id}', app).replace('{target}', 'macos-aarch64'))
    with case(route, WRONG, 'refuses other targets, no confirmation, broken archives and packages of another app'):
        path = '/v1/apps/wim-public/packages/'
        call('POST', path + 'amiga', data, wim, headers=UPLOAD, expect=400, code='invalid_input')
        for target in 'macos-aarch64', 'windows-x86_64':
            call('POST', path + target, package('wim-public', target), wim, headers={'Content-Type': 'application/gzip'}, expect=400, code='platform_confirmation_required')
        call('POST', path + 'macos-aarch64', data, wim, headers={**UPLOAD, 'X-Apps-Platform-Confirmed': 'yes'}, expect=400, code='invalid_input')
        for broken in b'no archive', b'', data[:200], package('wim-public', files={'readme': b'x'}):
            call('POST', path + 'macos-aarch64', broken, wim, headers=UPLOAD, expect=422, code='invalid_archive')
        call('POST', path + 'macos-aarch64', package('xena-app'), wim, headers=UPLOAD, expect=400, code='invalid_input')
        call('POST', path + 'macos-aarch64', package('wim-public', 'windows-x86_64'), wim, headers=UPLOAD, expect=400, code='invalid_input')
        call('POST', path + 'linux-aarch64', package('wim-public', 'linux-aarch64'), wim, headers=UPLOAD, expect=503, code='dependency_unavailable')
        call('POST', path + 'macos-aarch64', data, wim, headers=UPLOAD, key=False, expect=400, code='invalid_input')

    with also('a package that the checker refuses, or that says wrong things, is not kept; the reason is'):
        for app in 'wim-refused', 'wim-liar':
            new_app(app, wim)
            refused = upload(app, wim, target='linux-x86_64', expect=422, code='package_validation_failed')
            same(get(f'/v1/apps/{app}/packages', wim)['items'], [], 'the packages')
            check('package.validation_failed' in [h['kind'] for h in get(f'/v1/apps/{app}/history', wim)['items']], 'the history does not name the failure')
    with also('when the checker does not work, the upload says 503 and works later with the same key'):
        new_app('wim-down', wim)
        for _ in range(2):
            upload('wim-down', wim, target='linux-x86_64', key='wim-tries-again', expect=503, code='dependency_unavailable')

    route = 'GET /v1/apps/{app_id}/packages'
    with case(route, NORMAL, 'lists all packages of the app'):
        same([p['id'] for p in get('/v1/apps/wim-public/packages', wim)['items']], [public['package']['id'], pack['id'], checked['id']], 'the packages')
    only_authors(route, 'wim-public', 'wim-hidden', wim, xena)

    route = 'GET /v1/apps/{app_id}/packages/{package_id}/download'
    path = '/v1/apps/{app}/packages/%s/download'
    with case(route, NORMAL, 'a package comes back with the same bytes, SHA-256 and signature'):
        fresh = package('wim-public', extra=os.urandom(3_000_000))
        up = upload('wim-public', wim, fresh, copy=0).json
        dev = call('POST', '/v1/apps/wim-public/releases', release_body('2.0.0', up['id']), wim, copy=0).json
        call('POST', f'/v1/apps/wim-public/releases/{dev["id"]}/promote', {'version': '2.0.0'}, wim, copy=0)
        resolved = get('/v1/apps/wim-public/resolve?target=macos-aarch64', copy=1)
        down = call('GET', resolved['download_path'], copy=1)
        same((down.body == fresh, down.headers['Content-Type'], int(down.headers['Content-Length'])), (True, 'application/gzip', len(fresh)), 'the download')
        manifest = resolved['signature']['manifest']
        same((manifest['sha256'], manifest['size'], manifest['release_id']), (hashlib.sha256(down.body).hexdigest(), len(down.body), resolved['release']['id']), 'what was signed')
        check(signed_by(get('/.well-known/silicon-apps-keys.json', copy=1), resolved['signature']['key_id'], release_text(resolved['signature']), resolved['signature']['signature']), 'the signature is wrong')
        check(not ed25519.verify(base64.b64decode(get('/.well-known/silicon-apps-keys.json')['keys'][0]['public_key']), release_text(resolved['signature']) + b'x', base64.b64decode(resolved['signature']['signature'])), 'the signature fits another text too')
    with case(route, SIGNED_OUT, 'gives everybody a published package, but none that is in no release, and nothing of a hidden app'):
        same(call('GET', (path % public['package']['id']).replace('{app}', 'wim-public')).body == public['data'], True, 'whether the bytes are the same')
        call('GET', (path % pack['id']).replace('{app}', 'wim-public'), expect=404, code='not_found')
        refused_alike('GET', path % hidden['package']['id'], None, None, 'wim-hidden')
    with case(route, SOMEONE_ELSE, 'gives nothing of a hidden app to a person who is no author'):
        refused_alike('GET', path % hidden['package']['id'], None, xena, 'wim-hidden')
        call('GET', (path % pack['id']).replace('{app}', 'wim-public'), who=xena, expect=404, code='not_found')
        same(call('GET', (path % pack['id']).replace('{app}', 'wim-public'), who=wim).body == data, True, 'whether the author gets the bytes')
    with case(route, WRONG, 'says 404 for an unknown package and one of another app'):
        for id in 'none', '..%2f..%2fetc', hidden['package']['id']:
            call('GET', (path % id).replace('{app}', 'wim-public'), who=wim, expect=404, code='not_found')

    with also('a package with the signature of its author keeps it; a wrong or half signature is refused'):
        mine = AuthorKey()
        call('POST', '/v1/keys', {'public_key': mine.public}, wim, expect=201)
        data = package('wim-public', extra=b'# signed')
        good = mine.headers('wim-public', 'macos-aarch64', data)
        same(upload('wim-public', wim, data, headers={**UPLOAD, **good}).json['author_signature']['key_id'], mine.id, 'the key of the author')
        for headers in mine.headers('wim-other', 'macos-aarch64', data), AuthorKey().headers('wim-public', 'macos-aarch64', data):
            upload('wim-public', wim, data, headers={**UPLOAD, **headers}, expect=422, code='invalid_author_signature')
        upload('wim-public', wim, data, headers={**UPLOAD, 'X-Apps-Author-Key-Id': mine.id}, expect=400, code='invalid_input')


@group
def releases():
    yara, zeno = Person('yara'), Person('zeno')
    public, hidden = ready_app('yara-public', yara), ready_app('yara-hidden', yara, publish=False)
    other = upload('yara-hidden', yara, package('yara-hidden', extra=b'2')).json
    second = upload('yara-public', yara, package('yara-public', extra=b'2')).json
    versions = lambda query='', who=None, **more: [(r['version'], r['channel']) for r in get('/v1/apps/yara-public/releases' + query, who, **more)['items']]

    route = 'POST /v1/apps/{app_id}/releases'
    with case(route, NORMAL, 'makes a release for testing, signed, and shows it'):
        dev = call('POST', '/v1/apps/yara-public/releases', release_body('1.1.0', second['id']), yara, copy=0).json
        same((dev['version'], dev['channel'], dev['package_ids'], sorted(dev['signatures'])), ('1.1.0', 'development', [second['id']], [second['id']]), 'the release')
        same(versions('?channel=development', copy=1), [('1.1.0', 'development'), ('1.0.0', 'development')], 'the releases')
    refused_change(route, 'yara-public', 'yara-hidden', yara, zeno, release_body('9.0.0', second['id']), versions)
    with case(route, WRONG, 'refuses bad versions, missing targets, foreign packages and a version that exists'):
        for body in {}, release_body('v1', second['id']), release_body('1.02.0', second['id']), release_body('1.2.0', other['id']), release_body('1.2.0', 'none'), {**release_body('1.2.0', second['id']), 'unsupported_targets': {'amiga': REASON}}:
            call('POST', '/v1/apps/yara-public/releases', body, yara, expect=400, code='invalid_input')
        for body, code in (release_body('1.2.0', second['id'], left_out=['linux-x86_64']), 'required_targets_missing'), ({**release_body('1.2.0', second['id']), 'unsupported_targets': {'linux-x86_64': 'no'}}, 'unsupported_reason_length'):
            call('POST', '/v1/apps/yara-public/releases', body, yara, expect=400, code=code)
        call('POST', '/v1/apps/yara-public/releases', release_body('1.1.0', second['id']), yara, expect=409, code='conflict')

    route = 'POST /v1/apps/{app_id}/releases/{release_id}/promote'
    at = lambda template, app: template.replace('{app_id}', app).replace('{release_id}', dev['id'])
    with case(route, NORMAL, 'gives the same package to everybody, and one of two attempts at the same time wins'):
        answers = together([lambda copy=copy: call('POST', f'/v1/apps/yara-public/releases/{dev["id"]}/promote', {'version': '1.1.0'}, yara, copy=copy, expect=None) for copy in (0, 1)])
        same(sorted(getattr(a, 'status', a) for a in answers), [200, 409], 'the two answers')
        made = next(a.json for a in answers if a.status == 200)
        same((made['channel'], made['package_ids'], made['promoted_from']), ('production', [second['id']], dev['id']), 'the release')
        same(get('/v1/apps/yara-public')['latest_production']['version'], '1.1.0', 'the latest version')
    refused_change(route, 'yara-public', 'yara-hidden', yara, zeno, {'version': '9.0.0'}, versions, path=at)
    with case(route, WRONG, 'refuses an unknown release, one that everybody has already, and a bad version'):
        for id in 'none', made['id'], hidden['development']['id']:
            call('POST', f'/v1/apps/yara-public/releases/{id}/promote', {'version': '1.3.0'}, yara, expect=404, code='not_found')
        call('POST', at('/v1/apps/{app_id}/releases/{release_id}/promote', 'yara-public'), {'version': 'x'}, yara, expect=400, code='invalid_input')

    route = 'GET /v1/apps/{app_id}/releases'
    with case(route, NORMAL, 'lists the releases, newest first'):
        same(versions('', yara), [('1.1.0', 'production'), ('1.1.0', 'development'), ('1.0.0', 'production'), ('1.0.0', 'development')], 'the releases')
    with case(route, SIGNED_OUT, 'shows them for a published app, and nothing about a hidden one'):
        same(len(versions()), 4, 'the number of releases')
        refused_alike('GET', '/v1/apps/{app}/releases', None, None, 'yara-hidden')
    with case(route, SOMEONE_ELSE, 'a hidden app looks like a missing one'):
        refused_alike('GET', '/v1/apps/{app}/releases', None, zeno, 'yara-hidden')
    with case(route, WRONG, 'has nothing for an unknown channel, and says 404 for an unknown app'):
        same(versions('?channel=x'), [], 'the releases')
        call('GET', '/v1/apps/no-such-app/releases', who=yara, expect=404, code='not_found')

    resolve = '/v1/apps/{app}/resolve?target=macos-aarch64'
    mine = resolve.replace('{app}', 'yara-public')
    route = 'GET /v1/apps/{app_id}/resolve'
    with case(route, NORMAL, 'finds the latest version, a chosen one and the one for testing'):
        found = [get(mine + more, yara)['release'] for more in ('', '&version=1.0.0', '&channel=development')]
        same([(r['version'], r['channel']) for r in found], [('1.1.0', 'production'), ('1.0.0', 'production'), ('1.1.0', 'development')], 'the releases')
    with case(route, SIGNED_OUT, 'works for a published app, and says nothing about a hidden one'):
        same(get(mine)['package']['id'], second['id'], 'the package')
        refused_alike('GET', resolve, None, None, 'yara-hidden')
    with case(route, SOMEONE_ELSE, 'a hidden app looks like a missing one'):
        refused_alike('GET', resolve, None, zeno, 'yara-hidden')
    with case(route, WRONG, 'refuses no target, bad words, unknown versions and targets, and gives the public reason'):
        call('GET', '/v1/apps/yara-public/resolve', expect=400, code='invalid_input')
        for more in '&channel=x', '&variant=x', '&variant=mcp', '&variant=mcp&version=1.0.0':
            call('GET', mine + more, expect=400, code='invalid_input')
        call('GET', mine + '&version=7.0.0', expect=404, code='release_not_found')
        gone = call('GET', '/v1/apps/yara-public/resolve?target=linux-x86_64', expect=404, code='target_unavailable')
        same(gone.json['error']['details'], {'target': 'linux-x86_64', 'reason': REASON.strip()}, 'the reason')

    route = 'POST /v1/apps/{app_id}/releases/{release_id}/withdraw'
    refused_change(route, 'yara-public', 'yara-hidden', yara, zeno, {'reason': 'x'}, versions, path=lambda template, app: template.replace('{app_id}', app).replace('{release_id}', made['id']))
    with case(route, NORMAL, 'stops a release at once and names the one to use instead'):
        gone = call('POST', f'/v1/apps/yara-public/releases/{made["id"]}/withdraw', {'reason': 'It broke.'}, yara, copy=0).json
        same((gone['withdrawn']['reason'], gone['replacement']['version']), ('It broke.', '1.0.0'), 'the answer')
        same(get(mine, copy=1)['release']['version'], '1.0.0', 'the latest version')
        refused = call('GET', mine + '&version=1.1.0', copy=1, expect=410, code='release_withdrawn')
        same(refused.json['error']['details']['replacement']['version'], '1.0.0', 'the version to use instead')
        call('POST', f'/v1/apps/yara-public/releases/{dev["id"]}/withdraw', {'reason': 'Same package.'}, yara)
        call('GET', f'/v1/apps/yara-public/packages/{second["id"]}/download', expect=410, code='release_withdrawn')
        same([w['version'] for w in get('/v1/apps/yara-public')['withdrawn_releases']], ['1.1.0', '1.1.0'], 'the withdrawn releases')
    with case(route, WRONG, 'refuses no reason, a second time and an unknown release'):
        for body in {}, {'reason': ' '}, {'reason': 'x' * 501}:
            call('POST', f'/v1/apps/yara-public/releases/{public["production"]["id"]}/withdraw', body, yara, expect=400, code='invalid_input')
        call('POST', f'/v1/apps/yara-public/releases/{made["id"]}/withdraw', {'reason': 'x'}, yara, expect=409, code='release_withdrawn')
        call('POST', '/v1/apps/yara-public/releases/none/withdraw', {'reason': 'x'}, yara, expect=404, code='not_found')


@group
def installs_and_reviews():
    abe, bea, cem = Person('abe'), Person('bea'), Person('cem')
    public, hidden = ready_app('abe-public', abe), ready_app('abe-hidden', abe, publish=False)
    body = lambda app: {'release_id': app['production']['id'], 'package_id': app['package']['id']}

    route = 'POST /v1/apps/{app_id}/installs'
    with case(route, NORMAL, 'counts an install once, also when the same request comes several times at once'):
        found = together([lambda copy=copy: call('POST', '/v1/apps/abe-public/installs', body(public), bea, key='bea-installs-once', copy=copy).json for copy in (0, 1) * 3])
        same(found, [{'installs': 1}] * 6, 'the answers')
        same([get('/v1/apps/abe-public', copy=copy)['installs'] for copy in (0, 1)], [1, 1], 'the number of installs')
    with case(route, SIGNED_OUT, 'counts an install without a sign-in, and says nothing about a hidden app'):
        same(call('POST', '/v1/apps/abe-public/installs', body(public)).json, {'installs': 2}, 'the answer')
        refused_alike('POST', '/v1/apps/{app}/installs', body(hidden), None, 'abe-hidden')
    with case(route, SOMEONE_ELSE, 'a hidden app looks like a missing one'):
        refused_alike('POST', '/v1/apps/{app}/installs', body(hidden), cem, 'abe-hidden')
    with case(route, WRONG, 'refuses packages that do not belong to the release'):
        for wrong in {}, body(hidden), {**body(public), 'package_id': 'none'}:
            call('POST', '/v1/apps/abe-public/installs', wrong, bea, expect=400, code='invalid_input')
        same(get('/v1/apps/abe-public')['installs'], 2, 'the number of installs')

    route = 'PUT /v1/apps/{app_id}/review'
    with case(route, NORMAL, 'keeps one review of each person, the last one'):
        call('PUT', '/v1/apps/abe-public/review', {'rating': 1, 'text': 'Bad'}, bea, copy=0)
        same((lambda r: (r['rating'], r['text'], r['id']))(call('PUT', '/v1/apps/abe-public/review', {'rating': 5, 'text': 'Good'}, bea, copy=1).json), (5, 'Good', bea.id), 'the review')
        call('PUT', '/v1/apps/abe-public/review', {'rating': 2}, abe)
    with case(route, SIGNED_OUT, 'says 401'):
        call('PUT', '/v1/apps/abe-public/review', {'rating': 1}, expect=401, code='authentication_required')
    with case(route, SOMEONE_ELSE, 'a hidden app looks like a missing one'):
        refused_alike('PUT', '/v1/apps/{app}/review', {'rating': 1}, cem, 'abe-hidden')
    with case(route, WRONG, 'refuses other numbers and long texts'):
        for wrong in {}, {'rating': 0}, {'rating': 6}, {'rating': '5'}, {'rating': 4.5}, {'rating': 5, 'text': 'x' * 601}:
            call('PUT', '/v1/apps/abe-public/review', wrong, bea, expect=400, code='invalid_input')

    route = 'GET /v1/apps/{app_id}/reviews'
    with case(route, NORMAL, 'lists the reviews and the average'):
        found = get('/v1/apps/abe-public/reviews', bea)
        same((found['count'], found['rating'], sorted((r['id'], r['rating']) for r in found['items'])), (2, 3.5, [(abe.id, 2), (bea.id, 5)]), 'the reviews')
    with case(route, SIGNED_OUT, 'shows the same, and nothing about a hidden app'):
        same(get('/v1/apps/abe-public/reviews'), found, 'the reviews')
        refused_alike('GET', '/v1/apps/{app}/reviews', None, None, 'abe-hidden')
    with case(route, SOMEONE_ELSE, 'a hidden app looks like a missing one'):
        refused_alike('GET', '/v1/apps/{app}/reviews', None, cem, 'abe-hidden')
    with case(route, WRONG, 'says 404 for an unknown app'):
        call('GET', '/v1/apps/no-such-app/reviews', expect=404, code='not_found')

    route = 'DELETE /v1/apps/{app_id}/review'
    with case(route, SIGNED_OUT, 'says 401'):
        call('DELETE', '/v1/apps/abe-public/review', expect=401, code='authentication_required')
    with case(route, SOMEONE_ELSE, 'takes away only the own review; a hidden app looks like a missing one'):
        call('DELETE', '/v1/apps/abe-public/review', who=cem)
        same(get('/v1/apps/abe-public/reviews')['count'], 2, 'the number of reviews')
        refused_alike('DELETE', '/v1/apps/{app}/review', None, cem, 'abe-hidden')
    with case(route, NORMAL, 'takes the own review away'):
        same(call('DELETE', '/v1/apps/abe-public/review', who=bea, copy=0).json, {'status': 'removed'}, 'the answer')
        same([r['id'] for r in get('/v1/apps/abe-public/reviews', copy=1)['items']], [abe.id], 'the people with a review')
    with case(route, WRONG, 'refuses a request without a key and an unknown app'):
        call('DELETE', '/v1/apps/abe-public/review', who=bea, key=False, expect=400, code='invalid_input')
        call('DELETE', '/v1/apps/no-such-app/review', who=bea, expect=404, code='not_found')


@group
def pictures():
    dora, emil = Person('dora'), Person('emil')
    ready_app('dora-public', dora)
    ready_app('dora-hidden', dora, publish=False)
    image = {'Content-Type': 'image/png'}

    route = 'POST /v1/apps/{app_id}/media'
    with case(route, NORMAL, 'keeps a picture under the SHA-256 of its bytes'):
        made = call('POST', '/v1/apps/dora-public/media', PNG, dora, headers=image, copy=0).json
        digest = hashlib.sha256(PNG).hexdigest()
        same(made, {'url': f'/v1/apps/dora-public/media/{digest}', 'id': digest, 'kind': 'image', 'size': len(PNG), 'content_type': 'image/png'}, 'the answer')
        secret = call('POST', '/v1/apps/dora-hidden/media', PNG, dora, headers=image).json
    with case(route, SIGNED_OUT, 'says 401'):
        call('POST', '/v1/apps/dora-public/media', PNG, headers=image, expect=401, code='authentication_required')
    with case(route, SOMEONE_ELSE, 'refuses a person who is no author'):
        before = len(get('/v1/apps/dora-public/history', dora)['items'])
        call('POST', '/v1/apps/dora-public/media', PNG + b'2', emil, headers=image, expect=403, code='author_required')
        call('POST', '/v1/apps/dora-hidden/media', PNG + b'2', emil, headers=image, expect=(403, 404))
        call('GET', '/v1/apps/dora-public/media/' + hashlib.sha256(PNG + b'2').hexdigest(), expect=404, code='not_found')
        same(len(get('/v1/apps/dora-public/history', dora)['items']), before, 'the length of the history')
    with case(route, WRONG, 'refuses SVG, bytes that are no picture, nothing, and another type for the same bytes'):
        for kind, data in ('image/svg+xml', b'<svg/>'), ('image/png', b'GIF89a'), ('image/png', b''), ('text/html', b'<html>'), ('image/jpeg', PNG):
            call('POST', '/v1/apps/dora-public/media', data, dora, headers={'Content-Type': kind}, expect=400, code='invalid_input')

    route = 'GET /v1/apps/{app_id}/media/{media_id}'
    with case(route, NORMAL, 'a picture comes back with the same bytes and type'):
        found = call('GET', made['url'], who=dora, copy=1)
        same((found.body == PNG, found.headers['Content-Type'], found.headers['X-Content-Type-Options']), (True, 'image/png', 'nosniff'), 'the picture')
    with case(route, SIGNED_OUT, 'shows it to everybody, and nothing of a hidden app'):
        same(call('GET', made['url']).body == PNG, True, 'whether the bytes are the same')
        refused_alike('GET', '/v1/apps/{app}/media/' + secret['id'], None, None, 'dora-hidden')
    with case(route, SOMEONE_ELSE, 'a hidden app looks like a missing one'):
        refused_alike('GET', '/v1/apps/{app}/media/' + secret['id'], None, emil, 'dora-hidden')
    with case(route, WRONG, 'says 404 for something that is no picture'):
        for id in 'x', '0' * 64, 'z' * 64, '..%2f..%2fpackages':
            call('GET', '/v1/apps/dora-public/media/' + id, expect=404, code='not_found')


UPDATES = 'POST /v1/updates'


def ask(items, who=None, **more):
    """One question about many installed apps. It changes nothing and needs no Idempotency-Key."""
    return call('POST', '/v1/updates', {'items': items}, who, key=False, **more)


def installed(app, release='', target='macos-aarch64', channel='production'):
    return {'app_id': app, 'channel': channel, 'target': target, 'release_id': release}


@group
def updates():
    if UPDATES not in routes():
        return
    noa, oda = Person('noa'), Person('oda')
    public, hidden = ready_app('noa-public', noa), ready_app('noa-hidden', noa, publish=False)
    second = upload('noa-public', noa, package('noa-public', extra=b'2')).json
    dev = call('POST', '/v1/apps/noa-public/releases', release_body('1.1.0', second['id']), noa).json
    new = call('POST', f'/v1/apps/noa-public/releases/{dev["id"]}/promote', {'version': '1.1.0'}, noa).json
    old = installed('noa-public', public['production']['id'])
    changed = {k: old[k] for k in ('app_id', 'channel', 'target')} | {'release_id': new['id'], 'version': '1.1.0'}

    route = UPDATES
    with case(route, NORMAL, 'names only the apps with something new, and says the same as resolve'):
        items = [old, installed('noa-public', new['id']), installed('noa-hidden', hidden['production']['id']), installed('noa-hidden', 'old', channel='development')]
        for copy in 0, 1:
            found = ask(items, noa, copy=copy).json
            same(found, {'changed': [changed, installed('noa-hidden', hidden['development']['id'], channel='development') | {'version': '1.0.0'}], 'unavailable': []}, 'the answer')
        same(get('/v1/apps/noa-public/resolve?target=macos-aarch64')['release']['id'], new['id'], 'what resolve says')
        same(ask([]).json, {'changed': [], 'unavailable': []}, 'the answer to an empty question')

    def like_missing(who):
        found = ask([installed('noa-hidden'), installed('no-such-app'), old], who).json
        same(([i['app_id'] for i in found['unavailable']], found['changed']), (['noa-hidden', 'no-such-app'], [changed]), 'the answer')
        same(found['unavailable'][0]['error'], found['unavailable'][1]['error'], 'the error for a hidden app')
        same(set(found['unavailable'][0]['error']), {'status', 'code', 'message', 'hint', 'details'}, 'the fields of the error')
        same((found['unavailable'][0]['error']['status'], found['unavailable'][0]['error']['code']), (404, 'not_found'), 'the error')
    with case(route, SIGNED_OUT, 'works for public apps, and a hidden app looks like a missing one'):
        like_missing(None)
    with case(route, SOMEONE_ELSE, 'a hidden app looks like a missing one'):
        like_missing(oda)
    with case(route, WRONG, 'refuses more than 100 apps, missing fields and no JSON; a bad app or sign-in spoils only its own answer'):
        same(len(ask([old] * 100).json['changed']), 100, 'the number of answers')
        call('POST', '/v1/updates', {'items': [old] * 101}, key=False, expect=400, code='invalid_input')
        for body in {}, [], {'items': [{'app_id': 'noa-public'}]}, {'items': [{**old, 'release_id': None}]}, b'{':
            call('POST', '/v1/updates', body, key=False, expect=400, code='invalid_input')
        found = ask([installed('noa-public', 'x', 'linux-x86_64'), old, installed('noa-public', 'x', channel='x')]).json
        same(([(i['error']['status'], i['error']['code']) for i in found['unavailable']], found['changed']), ([(404, 'target_unavailable'), (400, 'invalid_input')], [changed]), 'the answer')
        found = ask([installed('noa-hidden'), old], noa.other_token(forged=True)).json
        same(([i['error']['code'] for i in found['unavailable']], found['changed']), (['invalid_token'], [changed]), 'the answer with a forged token')


def updates_calls():
    """How often one question asks Accounts and Organizations. It runs when nothing else does."""
    if UPDATES not in routes():
        return
    owner, one, many, other = Person('fleet'), Person('fleet-one'), Person('fleet-many'), Person('fleet-other')
    public, private = [f'fleet-public-{n}' for n in range(10)], [f'fleet-private-{n}' for n in range(10)]
    together([lambda app=app: ready_app(app, owner) for app in public + private])
    for app in private:
        call('PUT', f'/v1/apps/{app}/access', {'visibility': 'private', 'domains': [], 'account_ids': [one.id, many.id]}, owner)

    def calls(work):
        """The calls that arrive while `work` runs. The server's own regular work does not count."""
        ours = lambda: [c for c in arrived('calls') if '/internal/' not in c]
        wait_for(lambda: quiet(ours), 'a moment without calls', 60)
        before = len(ours())
        work()
        time.sleep(1)
        return ours()[before:]

    def quiet(ours):
        before = len(ours())
        time.sleep(2)
        return len(ours()) == before

    def question(apps, who):
        return lambda: same(len(ask([installed(app) for app in apps], who, copy=0).json['changed']), 10, 'the number of apps with something new')
    with also('a question about 10 public apps asks neither Accounts nor Organizations'):
        found = calls(question(public, None)), calls(question(public, other))
        measured(f'calls to Accounts and Organizations for 10 public apps in one question: {len(found[0])} without a sign-in, {len(found[1])} with one')
        same(found, ([], []), 'the calls')
    with also('a question about 10 private apps asks as often as one resolve for one private app'):
        single = calls(lambda: get(f'/v1/apps/{private[0]}/resolve?target=macos-aarch64', one, copy=0))
        ten = calls(question(private, many))
        measured(f'calls for one resolve of one private app: {len(single)} {single}; for 10 private apps in one question: {len(ten)} {ten}')
        check(single, 'the single resolve asked nobody, so the comparison says nothing')
        same(len(ten), len(single), 'the number of calls for 10 private apps')
