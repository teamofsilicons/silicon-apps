#!/usr/bin/env python3
"""Create an auditable native production bundle from a clean source revision.

The bundle holds the Linux ARM64 API, Caddy, the worker and the deployment tools,
with a file-by-file hash manifest in build.json. The store and the installers are
not in it: Vercel builds and serves them.
"""
import argparse
import hashlib
import json
import os
import pathlib
import shutil
import subprocess
import tarfile
import tempfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
CADDY_VERSION = '2.11.7'
CADDY_SHA256 = 'd8fc6d179a5d283028a472a5618564f6ad8a86fed513e64f032b3b0b7cc45e42'


def git(*args):
    return subprocess.check_output(['git', '-C', str(ROOT), *args], text=True).strip()


def sha(path):
    digest = hashlib.sha256()
    with open(path, 'rb') as source:
        for block in iter(lambda: source.read(1024 * 1024), b''):
            digest.update(block)
    return digest.hexdigest()


def extract_caddy(archive, destination):
    with tarfile.open(archive) as tar:
        member = tar.getmember('caddy')
        if not member.isfile():
            raise SystemExit('Caddy binary is not a regular archive member.')
        with tar.extractfile(member) as source, destination.open('wb') as target:
            shutil.copyfileobj(source, target)
    destination.chmod(0o755)


def inventory(stage):
    """Normalize modes and list every regular file (by hash) and symlink (by target), without following links."""
    files, links = {}, {}
    stage.chmod(0o755)
    for current, directories, names in os.walk(stage):
        for name in sorted(directories + names):
            path = pathlib.Path(current) / name
            relative = path.relative_to(stage).as_posix()
            if path.is_symlink():
                links[relative] = os.readlink(path)
            elif path.is_dir():
                path.chmod(0o755)
            elif path.is_file():
                if path.stat().st_nlink != 1:
                    raise SystemExit('Bundle files must not be hard links: ' + relative)
                path.chmod(0o755 if path.stat().st_mode & 0o111 else 0o644)
                files[relative] = sha(path)
            else:
                raise SystemExit('Bundle entry is not a file, directory or symlink: ' + relative)
    return dict(sorted(files.items())), dict(sorted(links.items()))


def write_archive(stage, archive, metadata):
    """Record the file-by-file manifest in build.json and write the archive, links kept as links."""
    files, links = inventory(stage)
    manifest = dict(metadata, files=files, symlinks=links)
    (stage / 'build.json').write_text(json.dumps(manifest, indent=2) + '\n')
    (stage / 'build.json').chmod(0o644)
    with tarfile.open(archive, 'w:gz') as tar:
        for path in sorted(stage.iterdir()):
            tar.add(path, arcname=path.name)
    return manifest


def copy_tracked(folder, stage):
    for filename in git('ls-files', folder).splitlines():
        source = ROOT / filename
        if not source.is_file() or source.is_symlink():
            raise SystemExit('Bundle source must be a regular file: ' + filename)
        destination = stage / filename
        destination.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(source, destination)


WORKER_FILES = ('deploy/install.py', 'deploy/verify-worker.py', 'runner/requirements.txt', 'runner/server.py')


def worker_bundle(output, revision):
    output.mkdir(parents=True, exist_ok=True)
    archive = output / (revision + '-worker.tar.gz')
    if archive.exists():
        raise SystemExit('An immutable archive already exists for this revision.')
    with tempfile.TemporaryDirectory(prefix='apps-bundle-') as directory:
        stage = pathlib.Path(directory)
        for filename in WORKER_FILES:
            copy_tracked(filename, stage)
        manifest = write_archive(stage, archive, {'revision': revision})
    print(json.dumps({'revision': revision, 'archive': str(archive.resolve()), 'sha256': sha(archive),
                      'size': archive.stat().st_size, 'files': manifest['files']}, indent=2))


def main():
    p = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    p.add_argument('--worker', action='store_true', help='Only what the package checker needs, without the API and Caddy')
    p.add_argument('--caddy', type=pathlib.Path, help='caddy_2.11.7_linux_arm64.tar.gz')
    p.add_argument('--api', type=pathlib.Path, default=ROOT / 'target/aarch64-unknown-linux-gnu/release/apps-server')
    p.add_argument('--output', default=ROOT / '.dev/production', type=pathlib.Path)
    a = p.parse_args()

    if git('status', '--porcelain', '--untracked-files=no'):
        raise SystemExit('Commit reviewed tracked changes before making a production bundle.')
    if git('status', '--porcelain', '--untracked-files=all', '--', 'deploy', 'runner'):
        raise SystemExit('Untracked files under deploy/ or runner/ would not be part of the revision; commit or remove them.')
    revision = git('rev-parse', 'HEAD')
    if a.worker:
        return worker_bundle(a.output, revision)
    if not a.caddy or sha(a.caddy) != CADDY_SHA256:
        raise SystemExit('Caddy ' + CADDY_VERSION + ' Linux ARM64 archive checksum mismatch.')
    if not a.api.is_file():
        raise SystemExit('Build the Linux ARM64 API first (cargo zigbuild ... --bin apps-server) or pass --api.')
    a.output.mkdir(parents=True, exist_ok=True)
    archive = a.output / (revision + '.tar.gz')
    if archive.exists():
        raise SystemExit('An immutable archive already exists for this revision.')

    with tempfile.TemporaryDirectory(prefix='apps-bundle-') as directory:
        stage = pathlib.Path(directory)
        (stage / 'bin').mkdir()
        shutil.copy2(a.api, stage / 'bin/apps-server')
        (stage / 'bin/apps-server').chmod(0o755)
        extract_caddy(a.caddy, stage / 'bin/caddy')
        for folder in ('runner', 'deploy'):
            copy_tracked(folder, stage)
        manifest = write_archive(stage, archive, {
            'revision': revision, 'api_target': 'aarch64-unknown-linux-gnu',
            'caddy_version': CADDY_VERSION, 'caddy_archive_sha256': CADDY_SHA256})
    receipt = {'revision': revision, 'archive': str(archive.resolve()),
               'sha256': sha(archive), 'size': archive.stat().st_size,
               'api_sha256': sha(a.api),
               'files': len(manifest['files']), 'symlinks': len(manifest['symlinks'])}
    (a.output / (revision + '.json')).write_text(json.dumps(receipt, indent=2) + '\n')
    print(json.dumps(receipt, indent=2))


if __name__ == '__main__':
    main()
