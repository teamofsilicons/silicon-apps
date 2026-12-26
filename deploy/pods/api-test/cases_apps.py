"""Apps: making, finding, changing, publishing and deleting them, and who may see them."""
from kit import *

APP = '/v1/apps/{app}'


@group
def life_of_an_app():
    ada, bob = Person('ada'), Person('bob')
    public, hidden = 'ada-in-the-store', 'ada-hidden'

    route = 'GET /v1/apps/availability/{app_id}'
    with case(route, NORMAL, 'says which names are free, and knows a name that was just taken'):
        same(get('/v1/apps/availability/' + public, ada)['available'], True, 'whether the name is free')
        ready_app(public, ada)
        for copy in 0, 1:
            same(get('/v1/apps/availability/' + public, ada, copy=copy)['available'], False, 'whether the name is free')
        same(get('/v1/apps/availability/from-accounts', ada)['available'], False, 'whether the name of an app in Accounts is free')
    with case(route, SIGNED_OUT, 'gives the same answer without a sign-in'):
        same([get('/v1/apps/availability/' + app)['available'] for app in (public, 'nobody-has-this')], [False, True], 'the answers')
    no_sense(route, SOMEONE_ELSE, OPEN)
    with also('an old short name is free only for the person it belongs to'):
        same([get('/v1/apps/availability/dm', who)['available'] for who in (Person('dm-owner'), ada, None)], [True, False, False], 'whether the name is free')
    with case(route, WRONG, 'says no for reserved names and names that no app can have'):
        for app in 'developer', 'Big', 'a', 'x.y':
            same(get('/v1/apps/availability/' + app, ada)['available'], False, 'whether ' + app + ' is free')
        call('GET', '/v1/apps/availability/a/b', who=ada, expect=404, code='not_found')

    ready_app(hidden, ada, publish=False)

    route = 'POST /v1/apps'
    with case(route, NORMAL, 'makes a hidden app of this person, tells Accounts, and makes it once for the same key'):
        made = together_on_both('POST', '/v1/apps', {'app_id': 'ada-new', 'name': 'New'}, ada, key='ada-makes-one-app')
        same(made[0].json, made[1].json, 'the answer of the other copy')
        same(sorted(a.headers['Idempotent-Replayed'] for a in made), ['false', 'true'], 'which answer is a repeated one')
        app = made[0].json['app']
        same((app['app_id'], app['name'], app['published'], app['is_admin'], app['authors'][0]['uuid']), ('ada-new', 'New', False, True, ada.uuid), 'the new app')
        check(made[0].json['app_secret'].startswith('sa_app_'), 'the app got no secret')
        sent = [a for a in arrived('sync') if a['app_id'] == 'ada-new']
        same((sent[0]['owner_uuid'], sent[0]['secret'] == made[0].json['app_secret']), (ada.uuid, True), 'what Accounts was told')
        same(len([h for h in get('/v1/apps/ada-new/history', ada)['items'] if h['kind'] == 'app.created']), 1, 'how often the app was made')
    with case(route, SIGNED_OUT, 'says 401'):
        call('POST', '/v1/apps', {'app_id': 'ada-none', 'name': 'x'}, expect=401, code='authentication_required')
    with case(route, SOMEONE_ELSE, 'nobody else gets a taken name, nor can they publish for a foreign organization'):
        call('POST', '/v1/apps', {'app_id': hidden, 'name': 'Mine'}, bob, expect=409, code='conflict')
        same(get(f'/v1/apps/{hidden}', ada)['authors'][0]['uuid'], ada.uuid, 'the author')
        tell('organization', {'org_id': 'closed-team', 'name': 'Closed', 'members': {}})
        call('POST', '/v1/apps', {'app_id': 'bob-org', 'name': 'x', 'organization_id': 'closed-team'}, bob, expect=403)
    with case(route, WRONG, 'refuses bad names, no key, another body with the same key, and no JSON'):
        for body in {}, {'app_id': 'Big Name', 'name': 'x'}, {'app_id': 'ada-x'}, {'app_id': 'ada-x', 'name': ''}, {'app_id': 'developer', 'name': 'x'}, b'{':
            call('POST', '/v1/apps', body, ada, expect=(400, 409))
        call('POST', '/v1/apps', {'app_id': 'from-accounts', 'name': 'x'}, ada, expect=409, code='conflict')
        call('POST', '/v1/apps', {'app_id': 'ada-x', 'name': 'x'}, ada, key=False, expect=400, code='invalid_input')
        call('POST', '/v1/apps', {'app_id': 'ada-other', 'name': 'x'}, ada, key='ada-makes-one-app', expect=409, code='conflict')

    route = 'GET /v1/apps'
    with case(route, NORMAL, 'finds an app by its name, in pages, and my own apps only for me'):
        found = get('/v1/apps?q=' + public, ada)
        same((found['items'][0]['app_id'], found['total'], found['sort']), (public, 1, 'relevance'), 'the search')
        mine = get('/v1/apps?mine=true&sort=name&limit=2', ada)
        same(([a['app_id'] for a in mine['items']], mine['total'], mine['next_offset']), ([hidden, public], 3, 2), 'the first page of my apps')
        same([a['app_id'] for a in get('/v1/apps?mine=true&sort=name&limit=2&offset=2', ada)['items']], ['ada-new'], 'the second page')
    with case(route, SIGNED_OUT, 'shows published apps only, and says 401 for "mine"'):
        same([a['app_id'] for a in get('/v1/apps?q=ada-')['items']], [public], 'the apps')
        for query in 'mine=true', 'visibility=private':
            call('GET', '/v1/apps?' + query, expect=401, code='authentication_required')
    with case(route, SOMEONE_ELSE, 'shows no hidden app to another person'):
        same([a['app_id'] for a in get('/v1/apps?q=ada-', bob)['items']], [public], 'the apps')
        same(get('/v1/apps?mine=true', bob)['total'], 0, 'the own apps of the other person')
    with case(route, WRONG, 'refuses wrong filters and pages'):
        for query in 'visibility=x', 'min_level=4', 'tags=a', 'target=amiga', 'sort=x', 'limit=0', 'limit=101', 'limit=x', 'offset=-1', 'q=' + 'x' * 513:
            call('GET', '/v1/apps?' + query, who=ada, expect=400, code='invalid_input')

    route = 'GET /v1/apps/{app_id}'
    with case(route, NORMAL, 'shows the author everything about the app'):
        views = [get(f'/v1/apps/{hidden}', ada, copy=copy) for copy in (0, 1)]
        same(views[0], views[1], 'the app on copy 2')
        view = views[0]
        same((view['app_id'], view['published'], view['is_author'], view['targets'], view['latest_production']['version'], view['signed']), (hidden, False, True, ['macos-aarch64'], '1.0.0', True), 'the app')
        check('domains' in view and 'organization_access' in view, 'the author does not see who has access')
    with case(route, SIGNED_OUT, 'shows a published app without the notes for authors, and a hidden one looks missing'):
        view = get(f'/v1/apps/{public}')
        same((view['published'], view['is_author'], view['name']), (True, False, 'Ada In The Store'), 'the app')
        same([k for k in ('domains', 'account_ids', 'user_storage', 'organization_access', 'friendliness_request') if k in view], [], 'the fields only for authors')
        refused_alike('GET', APP, None, None, hidden)
    with case(route, SOMEONE_ELSE, 'a hidden app looks like a missing one'):
        refused_alike('GET', APP, None, bob, hidden)
    with case(route, WRONG, 'says 404 for names that no app can have'):
        for app in 'No%20App', '%2e%2e', "x'y", 'a' * 300:
            call('GET', '/v1/apps/' + app, who=ada, expect=404, code='not_found')

    route = 'PATCH /v1/apps/{app_id}'
    with case(route, NORMAL, 'changes the details at once, and tells Accounts'):
        change = {'name': 'Ada Renamed', 'tags': ['one', 'two'], 'links': {'website': 'https://ada.example.com'}}
        call('PATCH', f'/v1/apps/{public}', change, ada, copy=0)
        view = get(f'/v1/apps/{public}', copy=1)
        same({k: view[k] for k in change}, change, 'the changed app')
        wait_for(lambda: [a for a in arrived('sync') if a['app_id'] == public and a['name'] == 'Ada Renamed'], 'the news for Accounts')
    refused_change(route, public, hidden, ada, bob, {'name': 'Taken'}, lambda: get(f'/v1/apps/{public}')['name'])
    with case(route, WRONG, 'refuses unknown fields and values that do not fit, and changes nothing'):
        before = get(f'/v1/apps/{public}', ada)
        for body in ({'published': False}, {'name': ''}, {'name': 'Kept', 'tagline': 'x\ny'}, {'description': 'too short'}, {'tags': ['x'] * 21}, {'links': {'website': 'javascript:x'}}, {'logo': 'x'},
                     {'setup_step': 9}, {'interface_api_documentation_url': 'http://docs.example.com'}, [], b'{'):
            call('PATCH', f'/v1/apps/{public}', body, ada, expect=400, code='invalid_input')
        same(get(f'/v1/apps/{public}', ada), before, 'the app after refused changes')
        call('PATCH', '/v1/apps/no-such-app', {'name': 'x'}, ada, expect=404, code='not_found')

    with also('changes of one app at the same time are all kept'):
        jobs = [lambda n=n: call('PUT', f'/v1/apps/{public}/review', {'rating': 1 + n % 5}, crowd[n], copy=n % 2) for n in range(12)]
        crowd = [Person(f'crowd-{n}') for n in range(12)]
        same([getattr(a, 'status', a) for a in together(jobs)], [200] * 12, 'the answers')
        same(get(f'/v1/apps/{public}')['review_count'], 12, 'the number of reviews')


def together_on_both(method, path, body, who, key):
    return [answer if isinstance(answer, Answer) else fail(answer) for answer in together([lambda copy=copy: call(method, path, body, who, key=key, copy=copy) for copy in (0, 1)])]


def fail(error):
    raise error


@group
def publishing():
    eva, max_ = Person('eva'), Person('max')
    ready_app('eva-public', eva)
    ready_app('eva-hidden', eva, publish=False)
    new_app('eva-empty', eva)

    route = 'GET /v1/apps/{app_id}/readiness'
    with case(route, NORMAL, 'names every step that is missing, and none for an app that is complete'):
        found = get('/v1/apps/eva-empty/readiness', eva)
        same((found['ready'], sorted(e['field'] for e in found['errors'])), (False, ['description', 'interface_api_documentation_url', 'packages', 'tagline']), 'the missing steps')
        same(sorted(found['required_targets']), ['linux-x86_64', 'macos-aarch64', 'windows-x86_64'], 'the targets')
        same((lambda r: (r['ready'], r['errors']))(get('/v1/apps/eva-hidden/readiness', eva)), (True, []), 'the complete app')
    only_authors(route, 'eva-public', 'eva-hidden', eva, max_)

    route = 'POST /v1/apps/{app_id}/publish'
    with case(route, NORMAL, 'publishes a complete app for everybody and asks the reviewers once'):
        ready_app('eva-second', eva, publish=False)
        refused_alike('GET', APP, None, None, 'eva-second')
        same(call('POST', '/v1/apps/eva-second/publish', {}, eva, copy=0).json['published'], True, 'whether it is published')
        same(get('/v1/apps/eva-second', copy=1)['published'], True, 'whether it is published on copy 2')
        call('POST', '/v1/apps/eva-second/publish', {}, eva)
        wait_for(lambda: mails('eva-second'), 'the mail for the reviewers')
        same(len(mails('eva-second')), 1, 'the number of mails')
    refused_change(route, 'eva-public', 'eva-hidden', eva, max_, {}, lambda: get('/v1/apps/eva-hidden', eva)['published'])
    with case(route, WRONG, 'refuses an app that is not complete and says what is missing'):
        refused = call('POST', '/v1/apps/eva-empty/publish', {}, eva, expect=400, code='invalid_input')
        same((refused.json['error']['details']['ready'], len(refused.json['error']['details']['errors'])), (False, 4), 'the details')
        call('POST', '/v1/apps/no-such-app/publish', {}, eva, expect=404, code='not_found')

    route = 'POST /v1/apps/{app_id}/secret/rotate'
    with case(route, NORMAL, 'gives a new secret, the same one for the same key, and tells Accounts'):
        found = [call('POST', '/v1/apps/eva-public/secret/rotate', {}, eva, key='eva-rotates-once', copy=copy).json['app_secret'] for copy in (0, 1)]
        check(found[0].startswith('sa_app_') and found[0] == found[1], 'the two copies give different secrets')
        same([a['secret'] for a in arrived('sync') if a['app_id'] == 'eva-public' and a.get('secret')][-1] == found[0], True, 'whether Accounts has the new secret')
        check(call('POST', '/v1/apps/eva-public/secret/rotate', {}, eva).json['app_secret'] != found[0], 'the next secret is the old one')
    refused_change(route, 'eva-public', 'eva-hidden', eva, max_, {}, lambda: len(get('/v1/apps/eva-public/history', eva)['items']))
    with case(route, WRONG, 'refuses a request without a key and an unknown app'):
        call('POST', '/v1/apps/eva-public/secret/rotate', {}, eva, key=False, expect=400, code='invalid_input')
        call('POST', '/v1/apps/no-such-app/secret/rotate', {}, eva, expect=404, code='not_found')

    route = 'PUT /v1/apps/{app_id}/mcp'
    endpoint = {'url': 'https://mcp.example.com/v1'}
    with case(route, NORMAL, 'connects an MCP server, and the resolver offers it'):
        same(call('PUT', '/v1/apps/eva-public/mcp', {'endpoint': endpoint}, eva).json['mcp']['endpoint']['url'], endpoint['url'], 'the endpoint')
        found = get('/v1/apps/eva-public/resolve?target=linux-x86_64&variant=mcp')
        same((found['variant'], found['mcp']['endpoint']['url']), ('mcp', endpoint['url']), 'what the resolver says')
    refused_change(route, 'eva-public', 'eva-hidden', eva, max_, {'endpoint': None}, lambda: get('/v1/apps/eva-public')['mcp'])
    with case(route, WRONG, 'refuses http, unknown fields and an app that would lose its only way to be installed'):
        for body in {}, {'endpoint': {'url': 'http://mcp.example.com'}}, {'endpoint': {'url': 'https://127.0.0.1/x'}}, {'endpoint': {**endpoint, 'x': 1}}, {'endpoint': endpoint, 'x': 1}:
            call('PUT', '/v1/apps/eva-public/mcp', body, eva, expect=400, code='invalid_input')
        new_app('eva-mcp', eva)
        call('PATCH', '/v1/apps/eva-mcp', DETAILS, eva)
        call('PUT', '/v1/apps/eva-mcp/mcp', {'endpoint': endpoint}, eva)
        call('POST', '/v1/apps/eva-mcp/publish', {}, eva)
        call('PUT', '/v1/apps/eva-mcp/mcp', {'endpoint': None}, eva, expect=409, code='conflict')

    route = 'GET /v1/apps/{app_id}/history'
    with case(route, NORMAL, 'lists what happened, newest first, in pages'):
        found = get('/v1/apps/eva-second/history', eva)
        kinds = [h['kind'] for h in found['items']]
        same((kinds[-1], 'app.published' in kinds, 'release.promoted' in kinds, found['total']), ('app.created', True, True, len(kinds)), 'the history')
        same(get('/v1/apps/eva-second/history?limit=2&offset=1', eva)['items'], found['items'][1:3], 'the page')
    only_authors(route, 'eva-public', 'eva-hidden', eva, max_)


def mails(app):
    return [m for m in arrived('mail') if m['kind'] == 'mail.friendliness' and m['data']['app_id'] == app]


@group
def reviews_of_the_team():
    fay, joe, reviewer = Person('fay'), Person('joe'), Person('reviewer')
    ready_app('fay-public', fay)
    ready_app('fay-hidden', fay, publish=False)

    def queue(who=reviewer, **more):
        return {i['app_id']: i for i in get('/v1/friendliness', who, **more)['items']}

    route = 'POST /v1/apps/{app_id}/friendliness'
    with case(route, NORMAL, 'keeps the request that is already waiting'):
        found = [call('POST', '/v1/apps/fay-public/friendliness', {}, fay, copy=copy).json for copy in (0, 1)]
        same((found[0], found[0]['reason']), (found[1], 'published'), 'the request')
    refused_change(route, 'fay-public', 'fay-hidden', fay, joe, {}, lambda: get('/v1/apps/fay-public', fay)['friendliness_request'])
    with case(route, WRONG, 'refuses a level from the author and an app that is not published'):
        call('POST', '/v1/apps/fay-public/friendliness', {'level': 3}, fay, expect=400, code='invalid_input')
        call('POST', '/v1/apps/fay-hidden/friendliness', {}, fay, expect=400, code='invalid_input')

    route = 'GET /v1/friendliness'
    with case(route, NORMAL, 'shows the reviewer the waiting apps'):
        same(queue()['fay-public']['request']['id'], found[0]['id'], 'the request in the list')
        check('fay-hidden' not in queue(), 'an app that is not published waits for a review')
    with case(route, SIGNED_OUT, 'says 401'):
        call('GET', '/v1/friendliness', expect=401, code='authentication_required')
    with case(route, SOMEONE_ELSE, 'says 403 to everybody who is no reviewer'):
        for who in fay, joe:
            call('GET', '/v1/friendliness', who=who, expect=403, code='reviewer_required')
    refuses_token_for_the_catalog(route, reviewer)

    route = 'PUT /v1/friendliness/{app_id}'
    decision = {'request_id': found[0]['id'], 'level': 3}
    with case(route, SIGNED_OUT, 'says 401'):
        call('PUT', '/v1/friendliness/fay-public', decision, expect=401, code='authentication_required')
    with case(route, SOMEONE_ELSE, 'refuses the author, strangers, and a reviewer who is an author; a hidden app looks missing'):
        for who in fay, joe:
            call('PUT', '/v1/friendliness/fay-public', decision, who, expect=403, code='reviewer_required')
        refused_alike('PUT', '/v1/friendliness/{app}', decision, reviewer, 'fay-hidden')
        ready_app('reviewer-own', reviewer)
        call('PUT', '/v1/friendliness/reviewer-own', {'request_id': queue()['reviewer-own']['request']['id'], 'level': 3}, reviewer, expect=403, code='independent_review_required')
        same(get('/v1/apps/fay-public')['silicon_friendly_level'], None, 'the level')
    with case(route, WRONG, 'refuses other levels, an old request and unknown fields'):
        for body in {**decision, 'level': 4}, {**decision, 'level': 0}, {**decision, 'x': 1}, {'level': 1}:
            call('PUT', '/v1/friendliness/fay-public', body, reviewer, expect=400, code='invalid_input')
        call('PUT', '/v1/friendliness/fay-public', {**decision, 'request_id': 'old'}, reviewer, expect=409, code='conflict')
    with case(route, NORMAL, 'gives the level, for everybody to see, and takes the app from the list'):
        same(call('PUT', '/v1/friendliness/fay-public', decision, reviewer, copy=0).json, {'app_id': 'fay-public', 'request_id': found[0]['id'], 'silicon_friendly_level': 3}, 'the decision')
        same(get('/v1/apps/fay-public', copy=1)['silicon_friendly_level'], 3, 'the level')
        check('fay-public' not in queue(), 'the app still waits')
        call('PUT', '/v1/friendliness/fay-public', decision, reviewer, expect=409, code='conflict')
        same(call('POST', '/v1/apps/fay-public/friendliness', {}, fay).json['reason'], 'manual', 'the reason of the next request')


def refuses_token_for_the_catalog(route, person):
    method, path = route.split(' ')
    with case(route, WRONG, 'refuses forged and old tokens and a token that is only for the catalog'):
        for claims in {'forged': True}, {'seconds': -120}, {'aud': 'silicon-apps-catalog'}:
            call(method, path, who=person.other_token(**claims), expect=(401, 403))


@group
def access():
    gil, hana, ivo = Person('gil'), Person('hana'), Person('ivo')
    ready_app('gil-public', gil)
    ready_app('gil-shared', gil)
    ready_app('gil-hidden', gil, publish=False)
    invite('gil-public', gil, hana)
    private = {'visibility': 'private', 'domains': [], 'account_ids': [ivo.id]}

    route = 'PUT /v1/apps/{app_id}/access'
    with case(route, NORMAL, 'shows a private app only to the named person, at once'):
        call('PUT', '/v1/apps/gil-shared/access', private, gil, copy=0)
        same(get('/v1/apps/gil-shared', ivo, copy=1)['visibility'], 'private', 'the app for the named person')
        for who in hana, None:
            refused_alike('GET', APP, None, who, 'gil-shared')
        same([get('/v1/apps?q=gil-shared', who)['total'] for who in (ivo, hana, None)], [1, 0, 0], 'who finds the app')
        call('PUT', '/v1/apps/gil-shared/access', {**private, 'account_ids': [], 'domains': ['people.example.com']}, gil)
        same(get('/v1/apps/gil-shared', hana)['app_id'], 'gil-shared', 'the app for a person of the mail domain')
        call('PUT', '/v1/apps/gil-shared/access', private, gil)
    refused_change(route, 'gil-public', 'gil-hidden', gil, ivo, private, lambda: get('/v1/apps/gil-public')['visibility'])
    with also('an author who is not the admin may not change access, delete the app or remove authors'):
        call('PUT', '/v1/apps/gil-public/access', private, hana, expect=403, code='admin_required')
        call('DELETE', '/v1/apps/gil-public', who=hana, expect=403, code='admin_required')
        call('DELETE', f'/v1/apps/gil-public/authors/{gil.uuid}', who=hana, expect=403, code='admin_required')
        call('POST', '/v1/apps/gil-public/admin', {'uuid': hana.uuid}, hana, expect=403, code='admin_required')
    with case(route, WRONG, 'refuses other words, bad domains and people who do not exist'):
        for body in {}, {'visibility': 'secret'}, {**private, 'domains': ['*.x']}, {**private, 'domains': ['nodot']}, {**private, 'account_ids': ['ivo']}:
            call('PUT', '/v1/apps/gil-public/access', body, gil, expect=400, code='invalid_input')
        call('PUT', '/v1/apps/gil-public/access', {**private, 'account_ids': ['c:nobody-here']}, gil, expect=404, code='accounts_error')
        same(get('/v1/apps/gil-public')['visibility'], 'public', 'the visibility')

    route = 'DELETE /v1/apps/{app_id}'
    refused_change(route, 'gil-public', 'gil-hidden', gil, ivo, None, lambda: get('/v1/apps/gil-public')['deleted_at'])
    with case(route, WRONG, 'refuses a request without a key and an unknown app'):
        call('DELETE', '/v1/apps/gil-public', who=gil, key=False, expect=400, code='invalid_input')
        call('DELETE', '/v1/apps/no-such-app', who=gil, expect=404, code='not_found')
    with case(route, NORMAL, 'takes the app away for everybody except the admin, at once, and tells Accounts'):
        ready_app('gil-gone', gil)
        invite('gil-gone', gil, hana)
        check(call('DELETE', '/v1/apps/gil-gone', who=gil, copy=0).json['deleted_at'], 'the app is not deleted')
        for who in hana, ivo, None:
            refused_alike('GET', APP, None, who, 'gil-gone', copy=1)
        view = get('/v1/apps/gil-gone', gil, copy=1)
        check(view['deleted_at'] and view['restore_until'], 'the admin does not see until when it can come back')
        same([get('/v1/apps/availability/gil-gone')['available'], get('/v1/apps?q=gil-gone')['total']], [False, 0], 'whether the name is free and found')
        same([a['app_id'] for a in get('/v1/apps?mine=true&deleted=true', gil)['items']], ['gil-gone'], 'my deleted apps')
        wait_for(lambda: [a for a in arrived('sync') if a['app_id'] == 'gil-gone' and a['status'] == 'disabled'], 'the news for Accounts')

    route = 'POST /v1/apps/{app_id}/restore'
    with case(route, SIGNED_OUT, 'says 401'):
        call('POST', '/v1/apps/gil-gone/restore', {}, expect=401, code='authentication_required')
    with case(route, SOMEONE_ELSE, 'refuses strangers and authors who are not the admin'):
        call('POST', '/v1/apps/gil-gone/restore', {}, ivo, expect=(403, 404))
        call('POST', '/v1/apps/gil-gone/restore', {}, hana, expect=(403, 404))
        same(bool(get('/v1/apps/gil-gone', gil)['deleted_at']), True, 'whether the app is deleted')
    with case(route, NORMAL, 'brings the app back for everybody'):
        call('POST', '/v1/apps/gil-gone/restore', {}, gil, copy=0)
        same((lambda a: (a['published'], a['latest_production']['version']))(get('/v1/apps/gil-gone', copy=1)), (True, '1.0.0'), 'the app')
    with case(route, WRONG, 'refuses an app that is not deleted and an unknown app'):
        call('POST', '/v1/apps/gil-gone/restore', {}, gil, expect=409, code='conflict')
        call('POST', '/v1/apps/no-such-app/restore', {}, gil, expect=404, code='not_found')


@group
def organizations():
    olga, otto, omar = Person('olga'), Person('otto'), Person('omar')
    tell('organization', {'org_id': 'test-team', 'name': 'The Test Team', 'members': {
        'olga': {'admin': True, 'permissions': ['create', 'read', 'edit', 'publish', 'manage']}, 'otto': {'permissions': []}}})
    app = new_app('team-app', olga)
    call('PATCH', '/v1/apps/team-app', DETAILS, olga)
    release = upload('team-app', olga).json
    dev = call('POST', '/v1/apps/team-app/releases', release_body('1.0.0', release['id']), olga).json
    call('POST', f'/v1/apps/team-app/releases/{dev["id"]}/promote', {'version': '1.0.0'}, olga)
    ready_app('omar-public', omar)

    with also('an app of a person with one organization belongs to it, is private and has no secret'):
        same(('app_secret' in app, app['app']['visibility'], app['app']['publisher']['type']), (False, 'private', 'organization'), 'the app')
    policy = {'grants': [{'subject': {'type': 'account', 'id': olga.uuid}, 'permissions': ['read', 'edit', 'publish', 'manage']}],
              'audience': {'mode': 'organization', 'include': [], 'exclude': []}}

    route = 'GET /v1/apps/{app_id}/organization-access'
    with case(route, NORMAL, 'shows who may do what'):
        found = get('/v1/apps/team-app/organization-access', olga)
        same([g['subject']['id'] for g in found['grants']], [olga.uuid], 'the people with rights')
    with case(route, SIGNED_OUT, 'says 401 for a public app, and nothing about a hidden one'):
        call('GET', '/v1/apps/omar-public/organization-access', expect=401, code='authentication_required')
        refused_alike('GET', '/v1/apps/{app}/organization-access', None, None, 'team-app')
    with case(route, SOMEONE_ELSE, 'says 403 for a public app, and a hidden app looks like a missing one'):
        call('GET', '/v1/apps/omar-public/organization-access', who=olga, expect=403)
        refused_alike('GET', '/v1/apps/{app}/organization-access', None, omar, 'team-app')
    with case(route, WRONG, 'says 404 for an app that does not exist'):
        call('GET', '/v1/apps/no-such-app/organization-access', who=olga, expect=404, code='not_found')

    route = 'PUT /v1/apps/{app_id}/organization-access'
    with case(route, NORMAL, 'gives a colleague rights, at once, and takes them away again'):
        call('POST', '/v1/apps/team-app/publish', {}, olga)
        same(get('/v1/apps/team-app', otto)['name'], 'Team App', 'the published app for a colleague')
        call('PATCH', '/v1/apps/team-app', {'tagline': 'By Otto'}, otto, expect=403)
        more = {**policy, 'grants': [*policy['grants'], {'subject': {'type': 'account', 'id': otto.uuid}, 'permissions': ['read', 'edit']}]}
        call('PUT', '/v1/apps/team-app/organization-access', more, olga, copy=0)
        same(call('PATCH', '/v1/apps/team-app', {'tagline': 'By Otto'}, otto, copy=1).json['tagline'], 'By Otto', 'the change of the colleague')
        call('POST', '/v1/apps/team-app/secret/rotate', {}, otto, expect=403)
        call('PUT', '/v1/apps/team-app/organization-access', policy, olga, copy=1)
        call('PATCH', '/v1/apps/team-app', {'tagline': 'Again'}, otto, copy=0, expect=403)
    with case(route, SIGNED_OUT, 'says 401 and changes nothing'):
        call('PUT', '/v1/apps/team-app/organization-access', policy, expect=401, code='authentication_required')
    with case(route, SOMEONE_ELSE, 'refuses colleagues without rights and strangers'):
        for who in otto, omar:
            call('PUT', '/v1/apps/team-app/organization-access', more, who, expect=(403, 404))
        same(len(get('/v1/apps/team-app/organization-access', olga)['grants']), 1, 'the number of people with rights')
    with case(route, WRONG, 'refuses unknown fields, unknown rights, people outside the organization and an app of a person'):
        for body in {'grants': 'all'}, {**policy, 'x': 1}, {**policy, 'audience': {'mode': 'everybody', 'include': [], 'exclude': []}}, {**policy, 'grants': [{'subject': {'type': 'account', 'id': omar.uuid}, 'permissions': ['read']}]}:
            call('PUT', '/v1/apps/team-app/organization-access', body, olga, expect=400, code='invalid_input')
        call('PUT', '/v1/apps/omar-public/organization-access', policy, omar, expect=400, code='invalid_input')


@group
def accounts_webhook():
    kai, liz = Person('kai'), Person('liz')
    ready_app('kai-public', kai)
    ready_app('kai-hidden', kai, publish=False)
    wanted = {'url': 'https://kai.example.com/accounts', 'events': ['id_change']}

    route = 'PUT /v1/apps/{app_id}/webhook'
    with case(route, NORMAL, 'gives the address to Accounts and notes it in the history'):
        same(call('PUT', '/v1/apps/kai-public/webhook', wanted, kai).json['url'], wanted['url'], 'the answer')
        same(get('/v1/apps/kai-public/history', kai)['items'][0]['kind'], 'accounts.webhook_changed', 'the last entry of the history')
    refused_change(route, 'kai-public', 'kai-hidden', kai, liz, {**wanted, 'url': 'https://liz.example.com'}, lambda: get('/v1/apps/kai-public/webhook', kai)['url'])
    with case(route, WRONG, 'refuses no address and events that are no list of words'):
        for body in {}, {**wanted, 'events': 'all'}, {**wanted, 'events': [1]}:
            call('PUT', '/v1/apps/kai-public/webhook', body, kai, expect=400, code='invalid_input')

    route = 'GET /v1/apps/{app_id}/webhook'
    with case(route, NORMAL, 'shows what Accounts has'):
        found = get('/v1/apps/kai-public/webhook', kai)
        same((found['url'], found['events']), (wanted['url'], wanted['events']), 'the webhook')
    with case(route, SIGNED_OUT, 'shows nothing'):
        for app in 'kai-public', 'kai-hidden':
            call('GET', f'/v1/apps/{app}/webhook', expect=(401, 403, 404))
    with case(route, SOMEONE_ELSE, 'shows nothing to a person who is no author'):
        for app in 'kai-public', 'kai-hidden':
            call('GET', f'/v1/apps/{app}/webhook', who=liz, expect=(403, 404))
    with case(route, WRONG, 'says 404 for an app that does not exist'):
        call('GET', '/v1/apps/no-such-app/webhook', who=kai, expect=404, code='not_found')

    route = 'POST /v1/apps/{app_id}/webhook/rotate'
    with case(route, NORMAL, 'gives a new secret, the same one for the same key'):
        found = [call('POST', '/v1/apps/kai-public/webhook/rotate', {}, kai, key='kai-rotates-once', copy=copy).json['webhook_secret'] for copy in (0, 1)]
        same((found[0].startswith('accounts-'), found[0] == found[1]), (True, True), 'the secret')
    refused_change(route, 'kai-public', 'kai-hidden', kai, liz, {}, lambda: len(get('/v1/apps/kai-public/history', kai)['items']))
    with case(route, WRONG, 'refuses a request without a key and an unknown app'):
        call('POST', '/v1/apps/kai-public/webhook/rotate', {}, kai, key=False, expect=400, code='invalid_input')
        call('POST', '/v1/apps/no-such-app/webhook/rotate', {}, kai, expect=404, code='not_found')
