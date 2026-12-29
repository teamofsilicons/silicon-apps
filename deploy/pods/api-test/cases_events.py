"""Events: lists, open streams, subscriptions and webhooks."""
import hmac

from kit import *

HOOKS = 'https://hooks.example.com'
PUBLIC_TYPES = ['app.published', 'release.created', 'release.promoted', 'release.withdrawn']


def subscribe(who, app, delivery, **more):
    return call('POST', '/v1/subscriptions', {'app_id': app, 'delivery': delivery, **more}, who, expect=201).json


def hook(path):
    return {'mode': 'webhook', 'url': HOOKS + path}


def new_version(app, who, version, **more):
    """A release for testing with the first package of the app."""
    pack = get(f'/v1/apps/{app}/packages', who)['items'][0]
    return call('POST', f'/v1/apps/{app}/releases', release_body(version, pack['id']), who, **more).json


@group
def event_lists():
    ama, bo = Person('ama'), Person('bo')
    ready_app('ama-public', ama)
    ready_app('ama-hidden', ama, publish=False)

    route = 'GET /v1/apps/{app_id}/events'
    with case(route, NORMAL, 'lists what happened to the app in order, in pages, by type'):
        found = get('/v1/apps/ama-public/events', ama)
        kinds, numbers = [e['type'] for e in found['items']], [e['seq'] for e in found['items']]
        same((kinds[0], kinds.count('app.published'), numbers == sorted(set(numbers))), ('app.created', 1, True), 'the events')
        page = get('/v1/apps/ama-public/events?limit=2', ama)
        rest = get(f'/v1/apps/ama-public/events?after={page["next_after"]}', ama)
        same([e['id'] for e in page['items'] + rest['items']], [e['id'] for e in found['items']], 'the events of two pages')
        same({e['type'] for e in get('/v1/apps/ama-public/events?types=release.*', ama)['items']}, {'release.created', 'release.promoted'}, 'the types')
    only_authors(route, 'ama-public', 'ama-hidden', ama, bo, signed_out_hidden=401)
    with case(route, WRONG, 'refuses unknown types, wrong pages and a wrong start'):
        call('GET', '/v1/apps/ama-public/events?types=x.y', who=ama, expect=400, code='unknown_event_type')
        for query in 'limit=0', 'limit=501', 'after=-1', 'after=x':
            call('GET', '/v1/apps/ama-public/events?' + query, who=ama, expect=400, code='invalid_input')

    route = 'GET /v1/events'
    with case(route, NORMAL, 'lists the events of my apps and of the apps I installed'):
        same({e['app_id'] for e in get('/v1/events?types=app.created', ama)['items']}, {'ama-public', 'ama-hidden'}, 'the apps')
        app = get('/v1/apps/ama-public')
        call('POST', '/v1/apps/ama-public/installs', {'release_id': app['latest_production']['id'], 'package_id': app['latest_production']['package_ids'][0]}, bo)
        new_version('ama-public', ama, '1.0.1')
        same({(e['app_id'], e['type'] in PUBLIC_TYPES) for e in get('/v1/events', bo)['items']}, {('ama-public', True)}, 'the events of a person with the app')
    with case(route, SIGNED_OUT, 'says 401'):
        call('GET', '/v1/events', expect=401, code='authentication_required')
    with case(route, SOMEONE_ELSE, 'shows nothing to a person who has no app'):
        same(get('/v1/events', Person('no-apps'))['items'], [], 'the events')
    with case(route, WRONG, 'refuses unknown types and wrong pages'):
        call('GET', '/v1/events?types=x', who=ama, expect=400, code='unknown_event_type')
        for query in 'limit=0', 'after=x':
            call('GET', '/v1/events?' + query, who=ama, expect=400, code='invalid_input')


@group
def streams():
    cleo, dirk = Person('cleo'), Person('dirk')
    ready_app('cleo-public', cleo)
    ready_app('cleo-hidden', cleo, publish=False)
    path = '/v1/apps/cleo-public/events/stream'

    route = 'GET /v1/apps/{app_id}/events/stream'
    with case(route, NORMAL, 'stays open for 20 quiet seconds and then gets a new change, once'):
        stream = Stream(path + '?transport=direct', cleo, copy=0)
        same((stream.response.headers['Content-Type'].split(';')[0], stream.response.headers['X-Apps-Event-Transport']), ('text/event-stream', 'direct'), 'the head of the stream')
        time.sleep(20)
        same((stream.ended, stream.events), (False, []), 'the quiet stream')
        made = new_version('cleo-public', cleo, '1.1.0', copy=1)
        event = stream.wait(lambda e: e['type'] == 'release.created' and e['data']['data']['version'] == '1.1.0', 'the event')
        same((event['data']['app_id'], event['data']['data']['id'], str(event['data']['seq'])), ('cleo-public', made['id'], event['id']), 'the event')
        time.sleep(1)
        same(len({e['id'] for e in stream.events}), len(stream.events), 'the number of events')
    with case(route, NORMAL, 'after a broken line it goes on where it stopped, with nothing missing and nothing twice'):
        last = stream.events[-1]['id']
        stream.close()
        for version in '1.2.0', '1.3.0':
            new_version('cleo-public', cleo, version)
        again = Stream(path, cleo, copy=1, headers={'Last-Event-ID': last})
        again.wait(lambda e: e['data']['data'].get('version') == '1.3.0', 'the last event')
        new_version('cleo-public', cleo, '1.4.0', copy=0)
        again.wait(lambda e: e['data']['data'].get('version') == '1.4.0', 'the new event')
        same([e['data']['data']['version'] for e in again.events], ['1.2.0', '1.3.0', '1.4.0'], 'the versions')
        again.close()
    with case(route, NORMAL, 'works through Ting too'):
        stream = Stream(path + '?transport=ting&types=release.*', cleo, copy=0)
        same(stream.response.headers['X-Apps-Event-Transport'], 'ting', 'the way of the news')
        new_version('cleo-public', cleo, '1.5.0', copy=1)
        stream.wait(lambda e: e['data']['data'].get('version') == '1.5.0', 'the event')
        check([t for t in arrived('tings') if t['type'] == 'silicon-apps.eventsAvailable'], 'Ting got no news')
        stream.close()
    only_authors(route, 'cleo-public', 'cleo-hidden', cleo, dirk, signed_out_hidden=401)
    with case(route, WRONG, 'refuses another way, unknown types and a wrong start'):
        call('GET', path + '?transport=pigeon', who=cleo, expect=400, code='invalid_input')
        call('GET', path + '?types=x', who=cleo, expect=400, code='unknown_event_type')
        call('GET', path, who=cleo, headers={'Last-Event-ID': 'x'}, expect=400, code='invalid_input')

    route = 'GET /v1/events/stream'
    with case(route, NORMAL, 'brings the news of all my apps, also of one that I make now'):
        stream = Stream('/v1/events/stream', cleo, copy=0)
        other = Stream('/v1/events/stream', dirk, copy=1)
        new_app('cleo-later', cleo)
        stream.wait(lambda e: (e['type'], e['data']['app_id']) == ('app.created', 'cleo-later'), 'the event')
        new_version('cleo-public', cleo, '1.6.0')
        stream.wait(lambda e: e['data']['data'].get('version') == '1.6.0', 'the event')
    with case(route, SOMEONE_ELSE, 'brings nothing about foreign apps; a foreign subscription looks like a missing one'):
        time.sleep(1)
        same((other.ended, other.events), (False, []), 'the stream of the other person')
        mine = subscribe(cleo, 'cleo-hidden', {'mode': 'stream'})['subscription']['id']
        answers = [call('GET', '/v1/events/stream?subscription=' + id, who=dirk, expect=404, code='subscription_not_found').json for id in (mine, 'sub_none')]
        same(answers[0], answers[1], 'the answer')
    with case(route, SIGNED_OUT, 'says 401'):
        call('GET', '/v1/events/stream', expect=401, code='authentication_required')
    with case(route, WRONG, 'refuses another way, unknown types, a wrong start and a paused subscription'):
        for query, code in ('transport=x', 'invalid_input'), ('types=x', 'unknown_event_type'), ('last_event_id=-1', 'invalid_input'):
            call('GET', '/v1/events/stream?' + query, who=cleo, expect=400, code=code)
        call('PATCH', '/v1/subscriptions/' + mine, {'status': 'paused'}, cleo)
        call('GET', '/v1/events/stream?subscription=' + mine, who=cleo, expect=409, code='subscription_inactive')
    with also('an author who is removed gets nothing more on an open stream'):
        invite('cleo-hidden', cleo, dirk)
        theirs = Stream('/v1/apps/cleo-hidden/events/stream', dirk, copy=0)
        call('DELETE', f'/v1/apps/cleo-hidden/authors/{dirk.uuid}', who=cleo, copy=1)
        new_version('cleo-hidden', cleo, '3.0.0', copy=1)
        time.sleep(3)
        same([e for e in theirs.events if e['data']['data'].get('version') == '3.0.0'], [], 'the events after the removal')
    for one in stream, other, theirs:
        one.close()


def trusted(who, app):
    """Whether the server trusts the certificate of the receiver. If not, no webhook can arrive in this setup."""
    sub = subscribe(who, app, hook('/first'))
    ping = call('POST', f'/v1/subscriptions/{sub["subscription"]["id"]}/ping', {}, who).json
    tried = wait_for(lambda: next((d for d in deliveries(sub, who) if d['id'] == ping['delivery_id'] and d['attempts']), None), 'the first webhook', 25)
    return sub, ping, tried['status'] == 'delivered' or not (tried['last_error'] or '').startswith('Could not connect')


def deliveries(sub, who, query=''):
    return get(f'/v1/subscriptions/{sub["subscription"]["id"]}/deliveries{query}', who)['items']


def hooks(path):
    return [h for h in arrived('hooks') if h['path'].startswith(path)]


def well_signed(hook, secret):
    headers = {k.lower(): v for k, v in hook['headers'].items()}
    text = f'{headers["x-apps-timestamp"]}.{hook["body"]}'.encode()
    check(headers['x-apps-signature'] == 'v1=' + hmac.new(secret.encode(), text, 'sha256').hexdigest(), 'the signature of the webhook is wrong')
    check(abs(hook['at'] - int(headers['x-apps-timestamp'])) < 30, 'the time in the webhook is wrong')
    body = json.loads(hook['body'])
    same((headers['x-apps-event-id'], headers['x-apps-event-type'], headers['x-apps-subscription-id']), (body['event_id'], body['type'], body['subscription_id']), 'the head of the webhook')
    return body


NO_TRUST = 'the server does not take the test certificate from SSL_CERT_FILE, and the check for https and public addresses stays on'


@group
def subscriptions():
    enzo, flor, gina = Person('enzo'), Person('flor'), Person('gina')
    ready_app('enzo-public', enzo)
    ready_app('enzo-hidden', enzo, publish=False)
    first, ping, works = trusted(enzo, 'enzo-public')
    id = first['subscription']['id']
    at = '/v1/subscriptions/{subscription_id}'

    def foreign(route, method, more='', body=None):
        """The refusals that all routes of one subscription share."""
        with case(route, SIGNED_OUT, 'says 401'):
            call(method, f'/v1/subscriptions/{id}{more}', body, expect=401, code='authentication_required')
        def settings():
            # The numbers of webhooks change while one is on its way.
            return {k: v for k, v in get(f'/v1/subscriptions/{id}', enzo).items() if k != 'deliveries'}
        with case(route, SOMEONE_ELSE, 'the subscription of another person looks like a missing one and stays as it is'):
            before = settings()
            answers = [call(method, f'/v1/subscriptions/{one}{more}', body, flor, expect=404, code='subscription_not_found').json for one in (id, 'sub_none')]
            same(answers[0], answers[1], 'the answer')
            same(settings(), before, 'the subscription')

    route = 'POST /v1/subscriptions'
    with case(route, NORMAL, 'keeps the wish and gives the secret once'):
        same((first['subscription']['app_id'], first['subscription']['status'], first['subscription']['delivery'], first['secret'][:6]), ('enzo-public', 'active', hook('/first'), 'whsec_'), 'the subscription')
        made = subscribe(flor, 'enzo-public', {'mode': 'stream'}, description='For Flor')
        same((sorted(made['subscription']['types']), 'secret' in made), (PUBLIC_TYPES, False), 'the subscription of a person who is no author')
    with case(route, SIGNED_OUT, 'says 401'):
        call('POST', '/v1/subscriptions', {'app_id': 'enzo-public', 'delivery': {'mode': 'stream'}}, expect=401, code='authentication_required')
    with case(route, SOMEONE_ELSE, 'gives no private news to strangers; a hidden app looks like a missing one'):
        for types in ['app.installed'], ['author.*'], ['app.published', 'package.accepted']:
            call('POST', '/v1/subscriptions', {'app_id': 'enzo-public', 'types': types, 'delivery': {'mode': 'stream'}}, flor, expect=403, code='event_type_not_visible')
        answers = [call('POST', '/v1/subscriptions', {'app_id': app, 'delivery': {'mode': 'stream'}}, flor, expect=404, code='not_found').json for app in ('enzo-hidden', 'no-such-app')]
        same(answers[0], answers[1], 'the answer')
    with case(route, WRONG, 'sends webhooks only to https and public addresses, and refuses unknown types and fields'):
        for url in ('http://hooks.example.com/x', 'https://127.0.0.1/x', 'https://10.0.0.1/x', 'https://192.168.1.1/x', 'https://172.16.0.1/x', 'https://169.254.169.254/latest/meta-data', 'https://[::1]/x', 'https://[fd00::1]/x',
                    'https://[::ffff:10.0.0.1]/x', 'https://100.64.0.1/x', 'https://2130706433/x', 'https://localhost/x', 'https://postgres/x', 'https://a.internal/x', 'https://u:p@hooks.example.com/x', 'ftp://hooks.example.com', 'x'):
            call('POST', '/v1/subscriptions', {'app_id': 'enzo-public', 'delivery': {'mode': 'webhook', 'url': url}}, enzo, expect=400, code='invalid_webhook_url')
        for body, code in ({}, 'invalid_input'), ({'delivery': {'mode': 'mail'}}, 'invalid_input'), ({'delivery': {'mode': 'webhook'}}, 'invalid_input'), ({'delivery': {'mode': 'stream'}, 'x': 1}, 'invalid_input'), ({'delivery': {'mode': 'stream'}, 'types': ['x']}, 'unknown_event_type'), ({'delivery': {'mode': 'stream'}, 'channels': ['x']}, 'invalid_input'):
            call('POST', '/v1/subscriptions', body, enzo, expect=400, code=code)

    route = 'GET /v1/subscriptions'
    with case(route, NORMAL, 'lists my subscriptions, by status'):
        same([[s['id'] for s in get('/v1/subscriptions' + query, enzo)['items']] for query in ('', '?status=paused')], [[id], []], 'the subscriptions')
    with case(route, SIGNED_OUT, 'says 401'):
        call('GET', '/v1/subscriptions', expect=401, code='authentication_required')
    with case(route, SOMEONE_ELSE, 'shows only the own ones'):
        same([s['id'] for s in get('/v1/subscriptions', flor)['items']], [made['subscription']['id']], 'the subscriptions')
    with case(route, WRONG, 'refuses an unknown status'):
        call('GET', '/v1/subscriptions?status=x', who=enzo, expect=400, code='invalid_input')

    route = 'GET ' + at
    with case(route, NORMAL, 'shows one subscription with its numbers, without the secret'):
        found = get(f'/v1/subscriptions/{id}', enzo)
        same((found['id'], sorted(found['deliveries']), first['secret'] in json.dumps(found)), (id, ['delivered', 'failed', 'pending'], False), 'the subscription')
    foreign(route, 'GET')
    with case(route, WRONG, 'says 404 for something that is no subscription'):
        call('GET', '/v1/subscriptions/x', who=enzo, expect=404, code='subscription_not_found')

    route = 'PATCH ' + at
    with case(route, NORMAL, 'changes types, text and address'):
        change = {'types': ['release.created'], 'description': 'Changed', 'delivery': hook('/changed')}
        found = call('PATCH', f'/v1/subscriptions/{id}', change, enzo, copy=0).json
        found = get(f'/v1/subscriptions/{id}', enzo, copy=1)
        same({k: found[k] for k in change}, change, 'the subscription')
    foreign(route, 'PATCH', body={'status': 'paused'})
    with case(route, WRONG, 'refuses http, private addresses, another app and an unknown status'):
        for url in 'http://hooks.example.com/x', 'https://10.0.0.1/x':
            call('PATCH', f'/v1/subscriptions/{id}', {'delivery': {'mode': 'webhook', 'url': url}}, enzo, expect=400, code='invalid_webhook_url')
        for body in {'app_id': 'enzo-hidden'}, {'status': 'cancelled'}, {'types': []}, []:
            call('PATCH', f'/v1/subscriptions/{id}', body, enzo, expect=400, code='invalid_input')

    route = 'GET ' + at + '/deliveries'
    with case(route, NORMAL, 'lists every webhook with its tries'):
        found = next(d for d in deliveries(first, enzo) if d['id'] == ping['delivery_id'])
        same((found['event_id'], found['attempts'] >= 1), (ping['event_id'], True), 'the webhook')
    foreign(route, 'GET', '/deliveries')
    with case(route, WRONG, 'refuses an unknown status and wrong pages'):
        for query in 'status=x', 'limit=0', 'limit=101':
            call('GET', f'/v1/subscriptions/{id}/deliveries?{query}', who=enzo, expect=400, code='invalid_input')

    stream = subscribe(enzo, 'enzo-public', {'mode': 'stream'})['subscription']['id']
    route = 'POST ' + at + '/ping'
    with case(route, NORMAL, 'sends a test webhook'):
        found = call('POST', f'/v1/subscriptions/{id}/ping', {}, enzo).json
        same((found['status'], found['delivery_id'] in [d['id'] for d in deliveries(first, enzo)]), ('pending', True), 'the answer')
    foreign(route, 'POST', '/ping', {})
    with case(route, WRONG, 'refuses a subscription without a webhook'):
        call('POST', f'/v1/subscriptions/{stream}/ping', {}, enzo, expect=409, code='not_a_webhook_subscription')

    route = 'POST ' + at + '/secret/rotate'
    with case(route, NORMAL, 'gives a new secret, the same one for the same key'):
        found = [call('POST', f'/v1/subscriptions/{id}/secret/rotate', {}, enzo, key='enzo-rotates-once', copy=copy).json['secret'] for copy in (0, 1)]
        same((found[0] == found[1], found[0] != first['secret'], found[0][:6]), (True, True, 'whsec_'), 'the secret')
    foreign(route, 'POST', '/secret/rotate', {})
    with case(route, WRONG, 'refuses a subscription without a webhook'):
        call('POST', f'/v1/subscriptions/{stream}/secret/rotate', {}, enzo, expect=409, code='not_a_webhook_subscription')

    if works:
        webhooks(enzo, gina, found[0], first)
    else:
        for words in 'a webhook arrives once with a valid signature', 'a webhook that is refused comes again once', 'a paused webhook waits', 'a webhook does not follow to another address':
            not_covered(None, 'also', f'{words}: {NO_TRUST}')

    route = 'DELETE ' + at
    foreign(route, 'DELETE')
    with case(route, NORMAL, 'ends the subscription for good'):
        same(call('DELETE', f'/v1/subscriptions/{id}', who=enzo, copy=0).json['subscription']['status'], 'cancelled', 'the status')
        same([s['id'] for s in get('/v1/subscriptions', enzo, copy=1)['items'] if s['id'] == id], [], 'whether it is in the list')
        before = len(hooks('/changed'))
        new_version('enzo-public', enzo, '8.0.0')
        time.sleep(2)
        same(len(hooks('/changed')), before, 'the number of webhooks after the end')
    with case(route, WRONG, 'an ended subscription does not come back, and an unknown one says 404'):
        call('PATCH', f'/v1/subscriptions/{id}', {'status': 'active'}, enzo, expect=409, code='subscription_cancelled')
        call('DELETE', '/v1/subscriptions/sub_none', who=enzo, expect=404, code='subscription_not_found')


def webhooks(owner, stranger, secret, first):
    app = 'enzo-public'
    with also('a webhook arrives once, with a valid signature'):
        sub = subscribe(owner, app, hook('/once'), types=['release.created'])
        made = new_version(app, owner, '2.0.0', copy=1)
        wait_for(lambda: hooks('/once'), 'the webhook')
        time.sleep(3)
        got = hooks('/once')
        same(len(got), 1, 'the number of webhooks')
        body = well_signed(got[0], sub['secret'])
        same((body['type'], body['app_id'], body['data']['id'], body['subscription_id']), ('release.created', app, made['id'], sub['subscription']['id']), 'the webhook')
        same([(d['status'], d['attempts'], d['last_status']) for d in deliveries(sub, owner)], [('delivered', 1, 200)], 'the webhook in the list')
    with also('after a change of the secret the new one counts'):
        ping = call('POST', f'/v1/subscriptions/{first["subscription"]["id"]}/ping', {}, owner).json
        got = wait_for(lambda: [h for h in hooks('/changed') if h['key'] == ping['delivery_id']], 'the webhook')
        well_signed(got[0], secret)
    with also('a webhook that is refused comes again after about 10 seconds, once, with the same id'):
        sub = subscribe(owner, app, hook('/refuse-once'), types=['release.created'])
        new_version(app, owner, '2.1.0')
        wait_for(lambda: len(hooks('/refuse-once')) > 1, 'the second try', 25)
        time.sleep(12)  # time for a third one, which must not come
        got = hooks('/refuse-once')
        same(([h['status'] for h in got], len({h['key'] for h in got})), ([503, 200], 1), 'the tries')
        check(9 <= got[1]['at'] - got[0]['at'] <= 20, f'the second try came after {got[1]["at"] - got[0]["at"]:.1f} seconds')
        for one in got:
            well_signed(one, sub['secret'])
        same([(d['status'], d['attempts']) for d in deliveries(sub, owner)], [('delivered', 2)], 'the webhook in the list')
    with also('a paused webhook waits and comes when it goes on'):
        sub = subscribe(owner, app, hook('/paused'), types=['release.created'])
        path = '/v1/subscriptions/' + sub['subscription']['id']
        call('PATCH', path, {'status': 'paused'}, owner)
        new_version(app, owner, '2.2.0')
        time.sleep(2)
        same(hooks('/paused'), [], 'the webhooks while it is paused')
        call('PATCH', path, {'status': 'active'}, owner)
        wait_for(lambda: hooks('/paused'), 'the webhook')
    with also('a webhook does not follow to another address, and a public name with a private address gets nothing'):
        turned = subscribe(owner, app, hook('/redirect'), types=['release.created'])
        inside = subscribe(owner, app, {'mode': 'webhook', 'url': 'https://inside.example.com/inside'}, types=['release.created'])
        new_version(app, owner, '2.3.0')
        tried = [wait_for(lambda: next((d for d in deliveries(sub, owner) if d['attempts']), None), 'the first try') for sub in (turned, inside)]
        same((tried[0]['status'], tried[0]['last_status'], hooks('/followed')), ('pending', 302, []), 'the webhook to the address that points elsewhere')
        check('private' in (tried[1]['last_error'] or ''), f'the webhook to a private address says {tried[1]["last_error"]}')
        same(hooks('/inside'), [], 'the webhooks at the private address')
        for sub in turned, inside:
            call('DELETE', '/v1/subscriptions/' + sub['subscription']['id'], who=owner)
    with also('a person who is no author gets only the public news of an app'):
        subscribe(stranger, app, hook('/stranger'))
        call('PATCH', '/v1/apps/' + app, {'tagline': 'News'}, owner)
        new_version(app, owner, '2.4.0')
        wait_for(lambda: hooks('/stranger'), 'the webhook')
        time.sleep(1)
        same([json.loads(h['body'])['type'] for h in hooks('/stranger')], ['release.created'], 'the news')
