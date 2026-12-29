"""What concerns the server as a whole: limits, a restart in the middle of work, a database that is away."""
import urllib.parse

from kit import *

LIMITED = [copy.replace('copy', 'limited') for copy in COPIES]
READS, WRITES, STREAMS = 6, 3, 2  # the small limits that run.sh sets for these copies


def limited(method, path, who=None, **more):
    return call(method, path, who=who, copies=LIMITED, expect=None, **more)


def limits():
    """These copies have their own database, small limits, and believe only the address of this container as a proxy."""
    ida, jan, karl = Person('ida'), Person('jan'), Person('karl')

    with also(f'a client may read {READS} times a minute, counted over all copies, and is told how long to wait'):
        answers = [limited('GET', '/v1/me', ida, copy=n) for n in range(READS + 2)]
        same([a.status for a in answers], [200] * READS + [429] * 2, 'the answers')
        same((answers[0].headers['RateLimit-Limit'], answers[0].headers['RateLimit-Remaining'], answers[READS - 1].headers['RateLimit-Remaining']), (str(READS), str(READS - 1), '0'), 'the numbers in the head')
        same((answers[-1].code, 1 <= int(answers[-1].headers['Retry-After']) <= 60), ('rate_limited', True), 'the refusal')
    with also('another client has its own limit, and changes are counted apart from reading'):
        same(limited('GET', '/v1/me', jan).status, 200, 'the answer for another person')
        same([limited('POST', '/v1/platforms', ida, body={'target': 'linux-i686'}, copy=n).status for n in range(WRITES + 1)], [200] * WRITES + [429], 'the answers to changes')
    with also(f'a client may have {STREAMS} open streams over all copies, and a closed one makes room'):
        path = '/v1/events/stream'
        streams = [Stream(path, karl, copy=n, copies=LIMITED) for n in range(STREAMS)]
        refused = limited('GET', path, karl)
        same((refused.status, refused.code), (429, 'too_many_streams'), 'the answer to one stream too many')
        streams[0].close()
        wait_for(lambda: room(path, karl), 'room for a new stream', 40)
        streams[1].close()
    if 'POST /v1/updates' in routes():
        with also('one question about many apps counts every app'):
            lots = Person('lots')
            question = lambda n: limited('POST', '/v1/updates', lots, body={'items': [{'app_id': 'x', 'channel': 'production', 'target': 'linux-x86_64', 'release_id': ''}] * n}, key=False)
            same([question(4).status, question(4).status], [200, 429], f'the answers to two questions about 4 apps with a limit of {READS}')

    def visit(address, **more):
        return limited('GET', '/v1/apps', headers={'X-Forwarded-For': address}, **more).status

    with also('two visitors behind the trusted proxy have separate limits'):
        same([visit('203.0.113.1', copy=n) for n in range(READS + 1)], [200] * READS + [429], 'the answers for the first visitor')
        same(visit('203.0.113.2'), 200, 'the answer for the second visitor')
    with also('an address that a visitor writes in front changes nothing'):
        same([visit(f'198.51.100.{n}, 203.0.113.1', copy=n) for n in range(3)], [429] * 3, 'the answers for the first visitor')
        for n in range(READS - 1):
            visit('203.0.113.2')
        same([visit(front + '203.0.113.2') for front in ('203.0.113.77, ', 'x, ', ', ')], [429] * 3, 'the answers for the second visitor')
    with also('a caller outside the trusted networks cannot name another address'):
        relayed = [tell('relay', {'host': LIMITED[n % len(LIMITED)], 'path': '/v1/apps', 'headers': {'X-Forwarded-For': f'203.0.113.{100 + n}'}})['status'] for n in range(READS + 2)]
        same(relayed, [200] * READS + [429] * 2, 'the answers for a caller who names a new address each time')
        same(visit('203.0.113.100'), 200, 'the answer for the visitor whose address was named')


def room(path, who):
    time.sleep(1)
    try:
        Stream(path, who, copies=LIMITED).close()
        return True
    except Wrong:
        return False


# The rest runs alone, one after the other.

def docker(word):
    """Ask run.sh, which may use Docker, to do one of its hand_... functions. Returns what it printed."""
    with open(f'{WORK}/please.new', 'w') as file:
        file.write(word + '\n')
    os.rename(f'{WORK}/please.new', f'{WORK}/please')
    wait_for(lambda: os.path.exists(f'{WORK}/done'), f'"{word}" by run.sh', 60)
    with open(f'{WORK}/done') as file:
        *printed, code = file.read().split()
    os.remove(f'{WORK}/done')
    check(code == '0', f'"{word}" ended with {code}: {" ".join(printed)}')
    return ' '.join(printed)


def is_ready(copy):
    try:
        return send(copy, 'GET', '/readyz', timeout=5)[0].status == 200
    except (OSError, http.client.HTTPException):
        return False


def insist(method, path, body, who, key, cut, headers=()):
    """What a good client does: send the same request with the same key until there is an answer."""
    end = time.time() + 90
    while True:
        try:
            answer = call(method, path, body, who, key=key, expect=None, headers=headers)
            if answer.status != 503:
                return answer
        except ConnectionRefusedError:
            pass
        except (OSError, http.client.HTTPException):
            cut.append(path)
        check(time.time() < end, f'{method} {path} got no answer in 90 seconds')
        time.sleep(0.2)


def browser_session(who):
    start = call('GET', '/v1/auth/login?return_to=/', expect=303)
    state = dict(urllib.parse.parse_qsl(urllib.parse.urlsplit(start.headers['Location']).query))['state']
    cookie_name = '__Host-apps_login_' + hashlib.sha256(state.encode()).hexdigest()[:16]
    code = tell('grant', {'grant': 'authorization_code', 'name': who.name})['secret']
    back = call('GET', f'/v1/auth/callback?state={state}&code={code}', headers={'Cookie': start.cookie(cookie_name)}, expect=303)
    return back.cookie('silicon_apps_session')


def restart(way):
    """The only copy stops in the middle of work, and a new container takes over with nothing kept.

    way: "stop" as the cluster does it, or "kill" as when the machine fails."""
    lia, app, many = Person('lia-' + way), 'lia-' + way, 40
    with also(f'{way}: everything is still there afterwards'):
        made = ready_app(app, lia)
        slow = f'lia-{way}-slow'
        new_app(slow, lia)
        picture = call('POST', f'/v1/apps/{app}/media', b'\x89PNG\r\n\x1a\n' + way.encode(), lia, headers={'Content-Type': 'image/png'}).json
        cookie = {'Cookie': browser_session(lia)}
        hook_path = f'/restart-{way}'
        sub = call('POST', '/v1/subscriptions', {'app_id': app, 'types': ['app.installed'], 'delivery': {'mode': 'webhook', 'url': 'https://hooks.example.com' + hook_path}}, lia, expect=201).json['subscription']
        stream = Stream(f'/v1/apps/{app}/events/stream?types=app.installed', lia)
        start = stream.ready.partition('cursor=')[2].split()[0]
        report = call('POST', '/v1/reports', {'message': f'Please refuse-once this mail, {way}.'}, lia).json
        views = lambda: [get(f'/v1/apps/{app}', lia), get(f'/v1/apps/{app}/resolve?target=macos-aarch64'), get(f'/v1/apps/{app}/releases'), get('/.well-known/silicon-apps-keys.json')]
        wait_for(lambda: [m for m in arrived('mail') if m['data'].get('id') == report['id']], 'the first try of the mail')
        before = views()

        cut, install = [], {'release_id': made['production']['id'], 'package_id': made['package']['id']}
        jobs = [lambda n=n: [insist('POST', f'/v1/apps/{app}/installs', install, lia, f'{way}-install-{i}', cut).json for i in range(n, many, 4)] for n in range(4)]
        jobs.append(lambda: insist('POST', f'/v1/apps/{slow}/packages/linux-x86_64', package(slow, 'linux-x86_64'), lia, f'{way}-slow-package', cut, UPLOAD).status)

        def again():
            time.sleep(1)
            printed = docker(way)
            docker('start')
            return printed
        *installs, checked, printed = together([*jobs, again])
        for result in *installs, checked, printed:
            if isinstance(result, Exception):
                raise result
        wait_for(lambda: is_ready(COPIES[0]), 'the start of the new container', 40)
        measured(f'{way}: {printed}; {len(cut)} requests were cut off and sent again with the same key')
        after = views()
        same({k: after[0][k] for k in before[0] if k not in ('installs', 'updated_at')}, {k: before[0][k] for k in before[0] if k not in ('installs', 'updated_at')}, 'the app')
        same(after[1:], before[1:], 'the release, its signature and the keys')
        same(call('GET', after[1]['download_path']).body == made['data'], True, 'whether the package has the same bytes')
        same(call('GET', picture['url']).status, 200, 'the picture')
        same(get('/v1/me', headers=cookie)['uuid'], lia.uuid, 'the person of the browser session')
        same(get('/v1/subscriptions/' + sub['id'], lia)['status'], 'active', 'the subscription')
    with also(f'{way}: every change was made exactly once'):
        same(get(f'/v1/apps/{app}')['installs'], many, 'the number of installs')
        same(sorted(i['installs'] for some in installs for i in some), list(range(1, many + 1)), 'the numbers in the answers')
        same(call('POST', f'/v1/apps/{app}/installs', install, lia, key=f'{way}-install-0').headers['Idempotent-Replayed'], 'true', 'whether an old key is still known')
        same((checked, len(get(f'/v1/apps/{slow}/packages', lia)['items'])), (200, 1), 'the package that was being checked')
    with also(f'{way}: the stream goes on without a gap and brings nothing twice'):
        stream.close()
        rest = Stream(f'/v1/apps/{app}/events/stream?types=app.installed', lia, headers={'Last-Event-ID': stream.events[-1]['id'] if stream.events else start})
        found = lambda: [e['id'] for e in stream.events + rest.events]
        wait_for(lambda: len(found()) >= many, 'the rest of the events')
        time.sleep(1)
        same((len(found()), len(set(found()))), (many, many), 'the number of events')
        rest.close()
    words = 'every webhook and mail went out exactly once' if way == 'stop' else 'no webhook or mail is lost, and a repeated one has the same id'
    if not arrived('hooks'):
        return not_covered(None, 'also', f'{way}: {words}: no webhook arrives in this setup at all')
    with also(f'{way}: {words}'):
        events = lambda: [json.loads(h['body'])['event_id'] for h in arrived('hooks') if h['path'] == hook_path]
        wait_for(lambda: len(set(events())) >= many, 'the webhooks', 90)
        tries = lambda: [m for m in arrived('mail') if m['data'].get('id') == report['id']]
        wait_for(lambda: len(tries()) > 1, 'the second try of the mail', 90)
        time.sleep(3)
        got, keys = events(), {h['key'] for h in arrived('hooks') if h['path'] == hook_path}
        same((len(set(got)), len(keys)), (many, many), 'the number of different webhooks')
        if way == 'stop':
            same(([t['status'] for t in tries()], len(got)), ([503, 200], many), 'the tries of the mail and the number of webhooks')
        measured(f'{way}: {len(got) - many} of {many} webhooks came a second time')
        same(len({t['key'] for t in tries()}), 1, 'the number of different ids of the mail')


def stop_and_start():
    restart('stop')


def kill_and_start():
    restart('kill')


def one_slow_check():
    """How long a slow package check of one person holds up another person."""
    mona, nils = Person('mona'), Person('nils')
    new_app('mona-slow', mona)
    with also('a slow package check does not make another person fail'):
        began = {}

        def change():
            time.sleep(1)
            began['change'] = time.time()
            call('POST', '/v1/platforms', {'target': 'linux-i686'}, nils, copy=1)
            return time.time() - began['change']

        def read():
            time.sleep(1)
            begin = time.time()
            get('/v1/apps?limit=1', nils)
            return time.time() - begin
        uploaded, waited, read_for = together([lambda: upload('mona-slow', mona, target='linux-x86_64', copy=0).status, change, read])
        same(uploaded, 200, 'the upload')
        check(not isinstance(waited, Exception) and not isinstance(read_for, Exception), f'the other person got {waited} and {read_for}')
        measured(f'during a package check of 5 seconds a change of another person took {waited:.1f} seconds, and a read {read_for:.1f}')


def without_database():
    with also('without the database /readyz says 503 and /healthz stays well, and it comes back by itself'):
        docker('pause')
        try:
            states = lambda path: [send(copy, 'GET', path, timeout=30)[0].status for copy in COPIES]
            wait_for(lambda: states('/readyz') == [503] * len(COPIES), '503 on /readyz', 40)
            same(states('/healthz'), [200] * len(COPIES), 'the answers of /healthz')
        finally:
            docker('unpause')
        wait_for(lambda: all(map(is_ready, COPIES)), 'the way back', 40)
        get('/v1/apps?limit=1')


def same_tables():
    with also('only "migrate" makes tables: "serve" left them as they were'):
        docker('tables')
        tables = []
        for name in 'before', 'after':
            with open(f'{WORK}/tables-{name}.sql') as file:
                tables.append([line for line in file if not line.startswith(('\\restrict', '\\unrestrict'))])
        check(len(tables[0]) > 100, 'the list of tables is empty')
        check(tables[0] == tables[1], 'the tables changed: ' + ''.join(sorted(set(tables[0]) ^ set(tables[1])))[:600])
