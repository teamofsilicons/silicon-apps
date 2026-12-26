#!/usr/bin/env python3
"""Verify our just-built release archive and its three required discovery commands."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tarfile
import tempfile

# The newest glibc a Linux program may need. Debian 12 has 2.36, Ubuntu 22.04 has 2.35, Amazon Linux 2023 has 2.34.
NEWEST_GLIBC = (2, 34)


def needed_glibc(program):
    """The glibc version the program can't start without. Weak names don't count: it can do without them."""
    objdump = os.environ.get('APPS_VERIFY_OBJDUMP', 'objdump')
    names = subprocess.run([objdump, '-T', str(program)], capture_output=True, text=True, check=True).stdout
    needed = [tuple(map(int, found.groups())) for line in names.splitlines()
              if '*UND*' in line and not re.match(r'[0-9a-f]+\s+w', line)
              and (found := re.search(r'GLIBC_(\d+)\.(\d+)', line))]
    if not needed:
        raise SystemExit('Could not read which glibc the program needs')
    return max(needed)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--target', required=True)
    parser.add_argument('--version', help='Select one version when the directory contains older archives')
    parser.add_argument('--directory', type=Path, default=Path('dist'))
    args = parser.parse_args()
    archives = list(args.directory.glob(f'apps-{args.version or "*"}-{args.target}.tar.gz'))
    if len(archives) != 1:
        raise SystemExit(f'Expected one archive for {args.target}; found {len(archives)}')
    archive = archives[0].resolve()
    digest = hashlib.sha256(archive.read_bytes()).hexdigest()
    expected = archive.with_name(archive.name + '.sha256').read_text().split()[0]
    if digest != expected:
        raise SystemExit('Archive SHA-256 differs from its sidecar; no binary executed')
    binary_name = 'silicon-apps.exe' if args.target.startswith('windows-') else 'silicon-apps'
    runner = json.loads(os.environ.get('APPS_VERIFY_RUNNER', '[]'))
    with tempfile.TemporaryDirectory(prefix='apps-release-verify-') as temporary:
        home = Path(temporary)
        binary = home / binary_name
        with tarfile.open(archive, mode='r:gz') as package:
            member = package.getmember(f'bin/{binary_name}')
            if not member.isfile():
                raise SystemExit('Release command must be a regular file')
            with package.extractfile(member) as source:
                binary.write_bytes(source.read())
        binary.chmod(0o755)
        glibc = needed_glibc(binary) if args.target.startswith('linux-') else None
        if glibc and glibc > NEWEST_GLIBC:
            raise SystemExit('The program needs glibc %d.%d; it may need %d.%d at most' % (*glibc, *NEWEST_GLIBC))
        environment = os.environ.copy()
        for name in ('APPS_TOKEN', 'SILICON_ACCOUNTS_BACKEND_URL'):
            environment.pop(name, None)
        environment['SILICON_HOME'] = str(home)
        environment['SILICON_APPS_BACKEND_URL'] = 'http://127.0.0.1:9'
        command_results = []
        def run(arguments):
            result = subprocess.run(runner + [str(binary)] + arguments, env=environment,
                                    capture_output=True, text=True, encoding='utf-8', timeout=45, check=False)
            command_results.append({'argv': arguments, 'exit_code': result.returncode, 'stdout': result.stdout, 'stderr': result.stderr})
            if result.returncode != 0:
                raise SystemExit(f'{arguments!r} failed ({result.returncode}): {result.stderr}\n{result.stdout}')
            return result.stdout
        if not run(['--help']).strip():
            raise SystemExit('--help returned empty output')
        account = json.loads(run(['accounts', '--json']))
        status = json.loads(run(['login', 'status', '--json']))
        validation = json.loads(run(['validate', str(archive), '--json']))
        for topic in ('start', 'publish', 'manifest', 'install', 'auth', 'why', 'tree'):
            docs = json.loads(run(['docs', topic, '--json']))
            if docs.get('topic') != topic or len(docs.get('content', '')) < 100:
                raise SystemExit(f'Bundled documentation contract failed for {topic}')
        if account.get('app_id') != 'silicon-apps' or status.get('authenticated') is not False or validation.get('valid') is not True:
            raise SystemExit('Release discovery/validation contract failed')
        evidence = {'archive': archive.name, 'sha256': digest, 'size': archive.stat().st_size,
                    'target': args.target, 'version': run(['--version']).strip(),
                    'commands': ['--help', 'accounts --json', 'login status --json'],
                    'authenticated': status['authenticated'], 'app_id': account['app_id'],
                    'runtime': runner or ['native-or-host-compatible'],
                    'needs_glibc': glibc and '%d.%d' % glibc,
                    'source_commit': os.environ.get('APPS_SOURCE_COMMIT', os.environ.get('GITHUB_SHA')),
                    'verifier_commit': os.environ.get('GITHUB_SHA'),
                    'command_results': command_results}
    output = archive.with_name(archive.name.removesuffix('.tar.gz') + '.verification.json')
    output.write_text(json.dumps(evidence, indent=2) + '\n')
    print(json.dumps(evidence, indent=2))


if __name__ == '__main__':
    main()
