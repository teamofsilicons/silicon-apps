"""The client side of measure.sh. Runs in a container that shares the network of the server, next to two_copies.py."""
import copy
import http.client
import json
import sys
import time

from two_copies import ALICE, UPLOAD, check, ok, package, release, together

PORT = 8081
FIRST = 'the-first-app'
APPS, RELEASES, OF_ALICE = 35, 30, 3
TARGETS = ['linux-x86_64', 'windows-x86_64', 'macos-aarch64']
AT_ONCE, WARM_UP, SECONDS = 8, 5, 20


def one_app():
    ok(PORT, 'POST', '/v1/apps', {'app_id': FIRST, 'name': 'Made up', 'tagline': 'Only here to be counted',
                                  'description': 'This app exists only to measure the server. ' * 8})
    uploaded = ok(PORT, 'POST', f'/v1/apps/{FIRST}/packages/macos-aarch64', package(FIRST, 1000), UPLOAD)
    release(PORT, FIRST, uploaded['id'], '1.0.0')


def many_apps():
    """Reads the saved catalog with the first app, and writes the SQL that puts many public apps in its place."""
    catalog = json.load(sys.stdin)
    first = catalog['apps'][FIRST]
    [one_package], [one_release] = first['packages'], first['releases']
    of_a_release = [event for event in first['history'] if event['kind'].split('.')[0] in ('package', 'release')]
    check(of_a_release, 'the first app has no history')
    catalog['apps'] = {}
    for a in range(APPS):
        app = copy.deepcopy(first)
        app.update(visibility='public', published=True, packages=[], releases=[], tags=['tools', f'tag-{a % 7}'])
        for n in range(RELEASES):
            packages = [{**one_package, 'id': f'{FIRST}-package-{n}-{target}', 'target': target} for target in TARGETS]
            app['packages'] += packages
            app['releases'].append({**one_release, 'id': f'{FIRST}-release-{n}', 'version': f'1.{n}.0', 'unsupported_targets': {},
                                    'channel': 'production' if n % 2 else 'development', 'signatures': {},
                                    'package_ids': [p['id'] for p in packages]})
            app['history'] += [{**event, 'id': f'{FIRST}-{n}-{e}'} for e, event in enumerate(of_a_release)]
        text = json.dumps(app).replace(FIRST, f'app-{a:02}')
        if a >= OF_ALICE:
            text = text.replace('"alice"', f'"person-{a}"').replace('c:alice', f'c:person-{a}')
        catalog['apps'][f'app-{a:02}'] = json.loads(text)
    text = json.dumps(catalog, separators=(',', ':'), ensure_ascii=False)
    check('$made_up$' not in text, 'the catalog can not be written as SQL')
    print(f'UPDATE catalog SET document=$made_up${text}$made_up$, revision=revision+1 WHERE id=1;')
    print(f'Catalog: {APPS} apps with {RELEASES} releases each, {len(text) / 1e6:.1f} MB before signing', file=sys.stderr)


def used():
    now = json.load(sys.stdin)
    memory = now['memory_stats']
    print(now['cpu_stats']['cpu_usage']['total_usage'], memory['usage'] - memory['stats'].get('inactive_file', 0))


def idle(seconds, *numbers):
    processor, _, processor_later, memory = map(int, numbers)
    part = (processor_later - processor) / (int(seconds) * 1e9)
    print(f'Idle for {seconds} seconds: {memory / 1e6:.0f} MB of memory, {part:.2%} of one processor')


def load(words, method, path, body=None, token=None):
    """Asks the same again and again, AT_ONCE at a time, and counts after WARM_UP seconds."""
    headers = {'Content-Type': 'application/json'} if body else {}
    if token:
        headers['Authorization'] = 'Bearer ' + token
    body = json.dumps(body).encode() if body else None
    begin = time.perf_counter() + WARM_UP
    took, wrong, sizes = [], [], set()

    def ask():
        connection = http.client.HTTPConnection('127.0.0.1', PORT, timeout=60)
        while not wrong and (start := time.perf_counter()) < begin + SECONDS:
            try:
                connection.request(method, path, body, headers)
                response = connection.getresponse()
                answer = response.read()
            except OSError as error:
                wrong.append(error)
                return
            if response.status != 200:
                wrong.append((response.status, answer[:300]))
                return
            sizes.add(len(answer))
            if start >= begin:
                took.append(time.perf_counter() - start)

    together([ask] * AT_ONCE)
    check(not wrong and took, f'{words}: {wrong[:1]}')
    took.sort()
    print(f'{words}: {len(took) / SECONDS:.1f} requests a second, half take up to {took[len(took) // 2] * 1000:.0f} ms, '
          f'the slowest 5 in 100 take {took[len(took) * 95 // 100] * 1000:.0f} ms or more, {max(sizes) / 1000:.1f} KB an answer', flush=True)


def requests():
    newest = f'release-{RELEASES - 1}'
    items = [{'app_id': f'app-{a:02}', 'channel': 'production', 'target': TARGETS[a % 3],
              'release_id': f'app-{a:02}-{newest if a else "release-1"}'} for a in range(10)]
    changed = ok(PORT, 'POST', '/v1/updates', {'items': items}, token=None)
    check([c['app_id'] for c in changed['changed']] == ['app-00'] and not changed['unavailable'], f'the updates are {changed}')
    load('Public list of apps', 'GET', '/v1/apps')
    load('Resolve one public app', 'GET', f'/v1/apps/app-05/resolve?target={TARGETS[0]}')
    load('Updates for 10 public apps', 'POST', '/v1/updates', {'items': items})
    load('List of apps with a sign-in', 'GET', '/v1/apps', token=ALICE)


if __name__ == '__main__':
    globals()[sys.argv[1]](*sys.argv[2:])
