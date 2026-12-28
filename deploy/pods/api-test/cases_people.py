"""Authors, invitations and what the server keeps for the users of an app."""
from kit import *


@group
def authors():
    ann, ben, cora, dan = Person('ann'), Person('ben'), Person('cora'), Person('dan')
    ready_app('ann-public', ann)
    ready_app('ann-hidden', ann, publish=False)
    invite('ann-public', ann, ben, cora)

    def names(who=None):
        return sorted(a['id'] for a in get('/v1/apps/ann-public/authors', who)['items'])

    route = 'GET /v1/apps/{app_id}/authors'
    with case(route, NORMAL, 'lists the authors'):
        same([sorted(a['id'] for a in get('/v1/apps/ann-public/authors', ann, copy=copy)['items']) for copy in (0, 1)], [[ann.id, ben.id, cora.id]] * 2, 'the authors')
    with case(route, SIGNED_OUT, 'shows the authors of a published app, and nothing about a hidden one'):
        same(names(), [ann.id, ben.id, cora.id], 'the authors')
        refused_alike('GET', '/v1/apps/{app}/authors', None, None, 'ann-hidden')
    with case(route, SOMEONE_ELSE, 'a hidden app looks like a missing one'):
        refused_alike('GET', '/v1/apps/{app}/authors', None, dan, 'ann-hidden')
    with case(route, WRONG, 'says 404 for an app that does not exist'):
        call('GET', '/v1/apps/no-such-app/authors', who=ann, expect=404, code='not_found')

    route = 'GET /v1/authors/{uuid}'
    with case(route, NORMAL, 'shows the person and their published apps'):
        found = get('/v1/authors/' + ann.uuid, ann)
        same((found['id'], found['display_name'], [a['app_id'] for a in found['items']], found['total']), (ann.id, 'Ann', ['ann-public'], 1), 'the page of the author')
    with case(route, SIGNED_OUT, 'shows the same page without a sign-in'):
        same([a['app_id'] for a in get('/v1/authors/' + ann.uuid)['items']], ['ann-public'], 'the apps')
    with case(route, SOMEONE_ELSE, 'names no hidden app, and an author with hidden apps only looks like nobody'):
        same([a['app_id'] for a in get('/v1/authors/' + ann.uuid, dan)['items']], ['ann-public'], 'the apps')
        only_hidden = Person('ann-in-secret')
        new_app('ann-secret', only_hidden)
        answers = [call('GET', '/v1/authors/' + uuid, who=dan, expect=404, code='not_found').json for uuid in (only_hidden.uuid, dan.uuid)]
        same(answers[0], answers[1], 'the answer')
    with case(route, WRONG, 'says 404 for something that is no person'):
        call('GET', '/v1/authors/nobody', who=ann, expect=404, code='not_found')

    route = 'POST /v1/apps/{app_id}/admin'
    refused_change(route, 'ann-public', 'ann-hidden', ann, dan, {'uuid': dan.uuid}, lambda: get('/v1/apps/ann-public', ann)['is_admin'])
    with case(route, WRONG, 'refuses a person who is no author, and no person'):
        for body in {}, {'uuid': dan.uuid}, {'uuid': 5}:
            call('POST', '/v1/apps/ann-public/admin', body, ann, expect=400, code='invalid_input')
    with case(route, NORMAL, 'makes another author the admin, at once'):
        same(call('POST', '/v1/apps/ann-public/admin', {'uuid': ben.uuid}, ann, copy=0).json, {'status': 'transferred'}, 'the answer')
        same([get('/v1/apps/ann-public', who, copy=1)['is_admin'] for who in (ann, ben)], [False, True], 'who is the admin')
        call('POST', '/v1/apps/ann-public/admin', {'uuid': ann.uuid}, ben)

    route = 'DELETE /v1/apps/{app_id}/authors/{uuid}'
    refused_change(route, 'ann-public', 'ann-hidden', ann, dan, None, names, path=lambda template, app: template.replace('{app_id}', app).replace('{uuid}', cora.uuid))
    with case(route, WRONG, 'refuses to remove oneself and a person who is no author'):
        call('DELETE', f'/v1/apps/ann-public/authors/{ann.uuid}', who=ann, expect=400, code='invalid_input')
        call('DELETE', f'/v1/apps/ann-public/authors/{dan.uuid}', who=ann, expect=404, code='not_found')
    with case(route, NORMAL, 'takes all rights from the person, at once'):
        same(call('DELETE', f'/v1/apps/ann-public/authors/{cora.uuid}', who=ann, copy=0).json, {'status': 'removed'}, 'the answer')
        call('PATCH', '/v1/apps/ann-public', {'tagline': 'By Cora'}, cora, copy=1, expect=403, code='author_required')
        same(names(), [ann.id, ben.id], 'the authors')

    route = 'POST /v1/apps/{app_id}/authors/leave'
    refused_change(route, 'ann-public', 'ann-hidden', ann, dan, {}, names)
    with case(route, NORMAL, 'lets an author go'):
        same(call('POST', '/v1/apps/ann-public/authors/leave', {}, ben, copy=0).json, {'status': 'left'}, 'the answer')
        same((names(), get('/v1/apps/ann-public', ben, copy=1)['is_author']), ([ann.id], False), 'the authors')
    with case(route, WRONG, 'keeps the last author, and refuses an unknown app'):
        call('POST', '/v1/apps/ann-public/authors/leave', {}, ann, expect=409, code='conflict')
        call('POST', '/v1/apps/no-such-app/authors/leave', {}, ann, expect=404, code='not_found')

    route = 'DELETE /v1/apps/{app_id}/organization-authors/{org_id}'
    boss = Person('boss')
    tell('organization', {'org_id': 'guest-team', 'name': 'Guests', 'members': {'boss': {'admin': True, 'permissions': ['create', 'read', 'edit', 'publish', 'manage']}}})
    guests = lambda: get('/v1/apps/ann-public/authors')['organizations']
    with also('an organization becomes an author when one of its managers accepts'):
        invitation = call('POST', '/v1/apps/ann-public/invites', {'to': 'org:guest-team'}, ann).json
        call('POST', f'/v1/invites/{invitation["id"]}/accept', {}, dan, expect=404, code='not_found')
        call('POST', f'/v1/invites/{invitation["id"]}/accept', {}, boss)
        same((guests(), get('/v1/apps/ann-public', boss)['is_author']), (['guest-team'], True), 'the organizations')
    refused_change(route, 'ann-public', 'ann-hidden', ann, dan, None, guests, path=lambda template, app: template.replace('{app_id}', app).replace('{org_id}', 'guest-team'))
    with case(route, NORMAL, 'takes the rights from the organization'):
        same(call('DELETE', '/v1/apps/ann-public/organization-authors/guest-team', who=ann, copy=0).json, {'removed': True}, 'the answer')
        same((guests(), get('/v1/apps/ann-public', boss, copy=1)['is_author']), ([], False), 'the organizations')
    with case(route, WRONG, 'says that nothing was removed for an organization that is no author'):
        same(call('DELETE', '/v1/apps/ann-public/organization-authors/other-team', who=ann).json, {'removed': False}, 'the answer')


@group
def invitations():
    pia, quin, rosa, sven = Person('pia'), Person('quin'), Person('rosa'), Person('sven')
    ready_app('pia-public', pia)
    ready_app('pia-hidden', pia, publish=False)

    def ask(to, app='pia-public'):
        return call('POST', f'/v1/apps/{app}/invites', {'to': to}, pia).json

    route = 'POST /v1/apps/{app_id}/invites'
    with case(route, NORMAL, 'invites a person by name and another by mail, and sends one mail each'):
        for_quin, for_rosa = ask(quin.id), ask(rosa.email)
        same((for_quin['status'], for_quin['account_uuid'], for_rosa['to']), ('pending', quin.uuid, rosa.email), 'the invitations')
        for one in for_quin, for_rosa:
            wait_for(lambda: [m for m in arrived('mail') if m['kind'] == 'mail.invite' and m['data']['id'] == one['id']], 'the mail')
    refused_change(route, 'pia-public', 'pia-hidden', pia, sven, {'to': sven.id}, lambda: len(get('/v1/apps/pia-public/invites', pia)['items']))
    with case(route, WRONG, 'refuses bad names, people who do not exist, authors and a second invitation'):
        for body in {}, {'to': ''}, {'to': 'quin'}, {'to': 'a@b'}, {'to': 'org:no-such-team'}:
            call('POST', '/v1/apps/pia-public/invites', body, pia, expect=400, code='invalid_input')
        call('POST', '/v1/apps/pia-public/invites', {'to': 'c:nobody-here'}, pia, expect=404, code='accounts_error')
        for to in pia.id, quin.id, rosa.email:
            call('POST', '/v1/apps/pia-public/invites', {'to': to}, pia, expect=409, code='conflict')

    route = 'GET /v1/apps/{app_id}/invites'
    with case(route, NORMAL, 'lists the invitations of the app'):
        same(sorted(i['id'] for i in get('/v1/apps/pia-public/invites', pia)['items']), sorted([for_quin['id'], for_rosa['id']]), 'the invitations')
    only_authors(route, 'pia-public', 'pia-hidden', pia, sven)

    route = 'GET /v1/invites'
    with case(route, NORMAL, 'shows my invitations, by name and by mail'):
        same([[i['id'] for i in get('/v1/invites', who, copy=copy)['items']] for who, copy in ((quin, 0), (quin, 1), (rosa, 1))], [[for_quin['id']], [for_quin['id']], [for_rosa['id']]], 'the invitations')
    with case(route, SIGNED_OUT, 'says 401'):
        call('GET', '/v1/invites', expect=401, code='authentication_required')
    with case(route, SOMEONE_ELSE, 'shows no invitation of another person'):
        same(get('/v1/invites', sven)['items'], [], 'the invitations')
    with case(route, WRONG, 'refuses forged and old tokens'):
        for claims in {'forged': True}, {'seconds': -120}:
            call('GET', '/v1/invites', who=quin.other_token(**claims), expect=401, code='invalid_token')

    def not_mine(route, invitation, word):
        path = '/v1/invites/{}/' + word
        with case(route, SIGNED_OUT, 'says 401'):
            call('POST', path.format(invitation['id']), {}, expect=401, code='authentication_required')
        with case(route, SOMEONE_ELSE, "another person's invitation looks like a missing one"):
            answers = [call('POST', path.format(n), {}, sven, expect=404, code='not_found').json for n in (invitation['id'], 'no-such-invite')]
            same(answers[0], answers[1], 'the answer')

    route = 'POST /v1/invites/{invite_id}/accept'
    not_mine(route, for_quin, 'accept')
    with case(route, NORMAL, 'makes the person an author, once for two answers at the same time'):
        together([lambda copy=copy: call('POST', f'/v1/invites/{for_quin["id"]}/accept', {}, quin, copy=copy, expect=None) for copy in (0, 1)])
        same([get('/v1/apps/pia-public', quin, copy=copy)['is_author'] for copy in (0, 1)], [True, True], 'whether the person is an author')
        same(len([h for h in get('/v1/apps/pia-public/history', pia)['items'] if h['kind'] == 'author.joined']), 1, 'how often the person joined')
        same(get('/v1/invites', quin)['items'], [], 'the waiting invitations')
    with case(route, WRONG, 'refuses an invitation that was already answered'):
        call('POST', f'/v1/invites/{for_quin["id"]}/accept', {}, quin, expect=409, code='conflict')

    route = 'POST /v1/invites/{invite_id}/decline'
    not_mine(route, for_rosa, 'decline')
    with case(route, NORMAL, 'ends the invitation and gives no rights'):
        same(call('POST', f'/v1/invites/{for_rosa["id"]}/decline', {}, rosa).json, {'status': 'declined'}, 'the answer')
        same(get('/v1/apps/pia-public', rosa)['is_author'], False, 'whether the person is an author')
    with case(route, WRONG, 'refuses an invitation that was already answered'):
        call('POST', f'/v1/invites/{for_rosa["id"]}/decline', {}, rosa, expect=409, code='conflict')

    route = 'DELETE /v1/apps/{app_id}/invites/{invite_id}'
    waiting = ask(rosa.id)
    refused_change(route, 'pia-public', 'pia-hidden', pia, sven, None, lambda: [i['status'] for i in get('/v1/apps/pia-public/invites', pia)['items']],
                   path=lambda template, app: template.replace('{app_id}', app).replace('{invite_id}', waiting['id']))
    with case(route, NORMAL, 'takes the invitation back'):
        same(call('DELETE', f'/v1/apps/pia-public/invites/{waiting["id"]}', who=pia, copy=0).json, {'status': 'cancelled'}, 'the answer')
        same(get('/v1/invites', rosa, copy=1)['items'], [], 'the waiting invitations')
        call('POST', f'/v1/invites/{waiting["id"]}/accept', {}, rosa, expect=409, code='conflict')
    with case(route, WRONG, 'refuses an unknown invitation, one of another app and a second time'):
        call('DELETE', '/v1/apps/pia-public/invites/none', who=pia, expect=404, code='not_found')
        call('DELETE', f'/v1/apps/pia-hidden/invites/{waiting["id"]}', who=pia, expect=404, code='not_found')
        call('DELETE', f'/v1/apps/pia-public/invites/{waiting["id"]}', who=pia, expect=409, code='conflict')

    route = 'GET /v1/people'
    with case(route, NORMAL, 'lists the people I worked with and how often I invited them'):
        found = {p['uuid']: p for p in get('/v1/people', pia)['items']}
        same((sorted(found), found[quin.uuid]['id'], found[quin.uuid]['sent'], found[quin.uuid]['received']), (sorted([quin.uuid, rosa.uuid]), quin.id, 1, 0), 'the people')
        same([(p['uuid'], p['received']) for p in get('/v1/people', quin)['items']], [(pia.uuid, 1)], 'the people of the invited person')
    with case(route, SIGNED_OUT, 'says 401'):
        call('GET', '/v1/people', expect=401, code='authentication_required')
    with case(route, SOMEONE_ELSE, 'shows nothing of other people'):
        same(get('/v1/people', sven)['items'], [], 'the people')
    with case(route, WRONG, 'refuses forged and old tokens'):
        for claims in {'forged': True}, {'seconds': -120}:
            call('GET', '/v1/people', who=quin.other_token(**claims), expect=401, code='invalid_token')


@group
def storage():
    tom, uli, vera = Person('tom'), Person('uli'), Person('vera')
    ready_app('tom-public', tom)
    ready_app('tom-hidden', tom, publish=False)
    ready_app('tom-other', tom)
    schema = {'theme': {'type': 'string', 'default': 'light'}, 'size': {'type': 'number', 'default': 1}}

    route = 'PUT /v1/apps/{app_id}/storage-schema'
    with case(route, NORMAL, 'keeps the list of settings'):
        same(call('PUT', '/v1/apps/tom-public/storage-schema', schema, tom, copy=0).json, {'app_id': 'tom-public', 'schema': schema}, 'the answer')
        same(get('/v1/apps/tom-public/storage-schema', tom, copy=1)['schema'], schema, 'the settings')
        call('PUT', '/v1/apps/tom-hidden/storage-schema', schema, tom)
    refused_change(route, 'tom-public', 'tom-hidden', tom, uli, {**schema, 'x': {'type': 'string', 'default': ''}}, lambda: get('/v1/apps/tom-public/storage-schema', tom))
    with case(route, WRONG, 'refuses wrong types, and never changes or drops a setting that is in use'):
        for body in [], {**schema, 'x': {'type': 'date', 'default': ''}}, {**schema, 'x': {'type': 'number', 'default': '1'}}, {**schema, '__proto__': {'type': 'string', 'default': ''}}, {**schema, 'x': {'type': 'string'}}:
            call('PUT', '/v1/apps/tom-public/storage-schema', body, tom, expect=400, code='invalid_input')
        for body in {'theme': schema['theme']}, {**schema, 'theme': {'type': 'string', 'default': 'dark'}}:
            call('PUT', '/v1/apps/tom-public/storage-schema', body, tom, expect=409, code='conflict')

    route = 'GET /v1/apps/{app_id}/storage-schema'
    with case(route, NORMAL, 'shows the author the settings'):
        same(get('/v1/apps/tom-public/storage-schema', tom), {'app_id': 'tom-public', 'schema': schema}, 'the settings')
    only_authors(route, 'tom-public', 'tom-hidden', tom, uli)

    path = f'/v1/apps/tom-public/storage/users/{uli.uuid}'
    may_read, may_write = proof('tom-public', ['storage:tom-public:read'], uli), proof('tom-public', ['storage:tom-public:write'], uli)
    app_may = proof('tom-public', ['storage:write'])
    reading, writing = {'Authorization': 'Proof ' + may_read}, {'Authorization': 'Proof ' + may_write, 'X-App-Verification': app_may}

    def refuses(method, path, body=None):
        """Every wrong pair of proofs gets the same 403."""
        other = proof('tom-other', ['storage:tom-other:read', 'storage:tom-other:write'], uli)
        for headers in ({'Authorization': 'Proof ' + other, 'X-App-Verification': proof('tom-other', ['storage:write'])},
                        {'Authorization': 'Proof ' + proof('tom-public', ['storage:tom-public:read', 'storage:tom-public:write'], vera), 'X-App-Verification': app_may},
                        {'Authorization': 'Proof ' + proof('tom-public', ['storage:tom-public:write'], uli, receiving_app='ting'), 'X-App-Verification': app_may},
                        {'Authorization': 'Proof ' + proof('tom-public', ['storage:tom-public:write'], uli, seconds=-60), 'X-App-Verification': app_may}):
            call(method, path, body, headers=headers, expect=403, code='storage_access_denied')
        call(method, path, body, uli, expect=403, code='storage_access_denied')

    route = 'GET /v1/apps/{app_id}/storage/users/{user_uuid}'
    with case(route, NORMAL, 'gives the settings of the user, with the defaults of the app'):
        found = call('GET', path, headers=reading)
        same((found.json['values'], found.json['revision'], found.json['user_uuid']), ({'theme': 'light', 'size': 1}, 0, uli.uuid), 'the settings')
        same(found.headers['Cache-Control'], 'private, no-store', 'the note for caches')
    with case(route, SIGNED_OUT, 'says 403 without a proof'):
        call('GET', path, expect=403, code='storage_access_denied')
    with case(route, SOMEONE_ELSE, 'refuses proofs for another app, another person, another service, old ones, and a normal sign-in'):
        refuses('GET', path)
    with case(route, WRONG, 'refuses an invented proof and an app without settings'):
        call('GET', path, headers={'Authorization': 'Proof sap_invented'}, expect=403, code='storage_access_denied')
        call('GET', f'/v1/apps/tom-other/storage/users/{uli.uuid}', headers={'Authorization': 'Proof ' + proof('tom-other', ['storage:tom-other:read'], uli)}, expect=404, code='storage_not_defined')

    route = 'PATCH /v1/apps/{app_id}/storage/users/{user_uuid}'
    with case(route, NORMAL, 'keeps a setting, and counts two changes at the same time as two'):
        first = call('PATCH', path, {'values': {'theme': 'dark'}}, headers=writing, key='uli-goes-dark', copy=0)
        same((first.json['values'], first.json['revision']), ({'theme': 'dark', 'size': 1}, 1), 'the settings')
        again = call('PATCH', path, {'values': {'theme': 'dark'}}, headers=writing, key='uli-goes-dark', copy=1)
        same(again.json['revision'], 1, 'the number of changes after the same request again')
        together([lambda n=n: call('PATCH', path, {'values': {'size': n}}, headers=writing, copy=n % 2) for n in (2, 3)])
        same(call('GET', path, headers=reading).json['revision'], 3, 'the number of changes')
    with case(route, SIGNED_OUT, 'says 403 without a proof'):
        call('PATCH', path, {'values': {'size': 9}}, expect=403, code='storage_access_denied')
    with case(route, SOMEONE_ELSE, 'refuses proofs for others, a proof for reading and a user without the app'):
        refuses('PATCH', path, {'values': {'size': 9}})
        call('PATCH', path, {'values': {'size': 9}}, headers={**writing, **reading}, expect=403, code='storage_access_denied')
        call('PATCH', path, {'values': {'size': 9}}, headers={'Authorization': 'Proof ' + may_write}, expect=403, code='storage_access_denied')
        check(call('GET', path, headers=reading).json['values']['size'] != 9, 'a refused change was kept')
    with case(route, WRONG, 'refuses unknown settings, wrong types and an old revision'):
        for body in {}, {'values': {'color': 'x'}}, {'values': {'size': 'big'}}, {'values': {'size': 1}, 'x': 1}:
            call('PATCH', path, body, headers=writing, expect=400, code='invalid_input')
        call('PATCH', path, {'values': {'size': 5}, 'if_revision': 1}, headers=writing, expect=409)

    route = 'POST /v1/apps/{app_id}/storage/users/{user_uuid}/reset'
    with case(route, NORMAL, 'puts one setting back, and then all'):
        same(call('POST', path + '/reset', {'keys': ['theme']}, headers=writing, copy=0).json['values']['theme'], 'light', 'the theme')
        call('POST', path + '/reset', {}, headers=writing, copy=1)
        same(call('GET', path, headers=reading, copy=0).json['values'], {'theme': 'light', 'size': 1}, 'the settings')
    with case(route, SIGNED_OUT, 'says 403 without a proof'):
        call('POST', path + '/reset', {}, expect=403, code='storage_access_denied')
    with case(route, SOMEONE_ELSE, 'refuses proofs for others and a proof for reading'):
        refuses('POST', path + '/reset', {})
        call('POST', path + '/reset', {}, headers={**writing, **reading}, expect=403, code='storage_access_denied')
    with case(route, WRONG, 'refuses unknown settings and an old revision'):
        call('POST', path + '/reset', {'keys': ['color']}, headers=writing, expect=400, code='invalid_input')
        call('POST', path + '/reset', {'if_revision': 1}, headers=writing, expect=409)

    with also('a person without an account has settings too, with the proof of the app alone'):
        anon = {'Authorization': 'Proof ' + app_may}
        call('PATCH', '/v1/apps/tom-public/storage/users/anon', {'values': {'size': 7}}, headers=anon, copy=0)
        same(call('GET', '/v1/apps/tom-public/storage/users/anon', headers=anon, copy=1).json['values']['size'], 7, 'the size')
        same(call('GET', path, headers=reading).json['values']['size'], 1, 'the size of the person with an account')
