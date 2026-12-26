"""Runs all cases and prints the table. run.sh starts it once with one copy and once with two."""
import collections
import sys
import threading
import time
import traceback

import kit
import cases_apps
import cases_events
import cases_files
import cases_people
import cases_server
import cases_service
from kit import COPIES, KINDS


def run_together(groups, seconds):
    def run(group):
        try:
            group()
        except Exception:
            kit.note(None, 'also', 'failed', f'the group "{group.__name__}" stopped before its end', '\n' + traceback.format_exc() + '\n'.join(getattr(kit.now, 'requests', [])[-2:]))
    threads = [threading.Thread(target=run, args=(group,), name=group.__name__, daemon=True) for group in groups]
    for thread in threads:
        thread.start()
    end = time.time() + seconds
    for thread in threads:
        thread.join(max(0, end - time.time()))
        if thread.is_alive():
            kit.note(None, 'also', 'failed', f'the group "{thread.name}" was not ready after {seconds} seconds')


def missing_cases(routes, results):
    """Every route of the server needs all four kinds, and no case may be about a route that does not exist."""
    have = {(route, kind) for route, kind, _, _ in results}
    for route in routes:
        for kind in KINDS:
            if (route, kind) not in have:
                yield route, kind, 'there is no case for this'
    for route in sorted({route for route, _, _, _ in results if route} - set(routes)):
        yield route, 'also', 'there are cases for this route, but it is not in routes.rs'


def table(routes, results):
    cells, reasons = collections.defaultdict(list), []
    for route, kind, state, words in results:
        cells[route, kind].append(state)
        if route and state in ('makes no sense', 'not covered'):
            reasons.append((route, kind, state, words))

    def cell(states):
        for state, word in ('failed', 'FAILED'), ('not covered', 'not covered'), ('makes no sense', 'no sense'):
            if state in states:
                return word
        return f'passed {len(states)}' if len(states) > 1 else 'passed' if states else 'NO CASE'
    width = max(map(len, routes))
    print(f'\n{"route":{width}} | ' + ' | '.join(f'{kind:12}' for kind in KINDS))
    for route in routes:
        print(f'{route:{width}} | ' + ' | '.join(f'{cell(cells[route, kind]):12}' for kind in KINDS))
    if reasons:
        print('\nWhy a case makes no sense or is not covered:')
    for route, kind, state, words in reasons:
        print(f'  {route} | {kind} | {state}: {words}')


def main():
    began = time.time()
    for copy in COPIES + cases_server.LIMITED:
        kit.wait_for(lambda: cases_server.is_ready(copy), f'the start of {copy}', 60)
    routes = kit.routes()
    run_together(kit.groups, 200)
    restarts = [cases_server.stop_and_start, cases_server.kill_and_start] if len(COPIES) == 1 else []
    for alone in cases_server.limits, cases_files.updates_calls, cases_server.one_slow_check, *restarts, cases_server.without_database, cases_server.same_tables:
        run_together([alone], 180)
    for route, kind, words in missing_cases(routes, list(kit.results)):
        kit.note(route, kind, 'failed', words)

    results = list(kit.results)
    table(routes, results)
    print('\nCases about more than one route, and numbers:')
    for route, _, state, words in results:
        if not route:
            print(f'  {state}: {words}')
    count = collections.Counter((kind, state) for _, kind, state, _ in results)
    print(f'\n{"cases":12} | passed | failed | no sense | not covered')
    for kind in *KINDS, 'also':
        print(f'{kind:12} | {count[kind, "passed"]:6} | {count[kind, "failed"]:6} | {count[kind, "makes no sense"]:8} | {count[kind, "not covered"]:11}')
    failed, uncovered, passed = ([r for r in results if r[2] == state] for state in ('failed', 'not covered', 'passed'))
    for route, kind, state, words in failed + uncovered:
        print(f'{state.upper()} {route or ""} | {kind} | {words}')
    print(f'\nWith {len(COPIES)} {"copy" if len(COPIES) == 1 else "copies"}: {len(routes)} routes, {len(passed)} cases passed, {len(failed)} failed, {len(uncovered)} not covered, in {time.time() - began:.0f} seconds.', flush=True)
    # A case that could not run proves nothing, so it does not count as passed.
    return 0 if passed and not failed and not uncovered else 1


if __name__ == '__main__':
    sys.exit(main())
