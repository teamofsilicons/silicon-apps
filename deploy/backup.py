#!/usr/bin/env python3
"""Back up a consistent SQLite snapshot with its immutable package/media objects."""
import argparse
from contextlib import closing
import datetime
import fcntl
import hashlib
import json
import os
import pathlib
import re
import sqlite3
import stat
import subprocess
import tarfile
import tempfile
import time

# The host can only write. Refresh weekly. If the host disappears, S3 keeps
# the data version for another 14 days after a 14-day expiry marker. Restore
# reads versions, including those hidden by markers. Keep objects outside
# backups/20, which has only one day of noncurrent retention.
UPLOADED = 'backup-objects.json'
REUPLOAD_SECONDS = 7 * 24 * 3600


def committed_objects(root):
    """Ignore upload staging names before stat: they may disappear at any time."""
    def checked(path):
        if not stat.S_ISREG(path.lstat().st_mode):
            raise ValueError('Committed object must be a regular file: ' + str(path))
        return path

    objects = []
    packages = root / 'packages'
    if packages.exists():
        if packages.is_symlink() or not packages.is_dir():
            raise ValueError('Package storage must be a directory.')
        for path in packages.iterdir():
            if re.fullmatch(r'[0-9a-f]{64}', path.name):
                objects.append(checked(path))
    media = root / 'media'
    if media.exists():
        if media.is_symlink() or not media.is_dir():
            raise ValueError('Media storage must be a directory.')
        for app in media.iterdir():
            if app.is_symlink() or not app.is_dir():
                raise ValueError('App media storage must be a directory.')
            for path in app.iterdir():
                if re.fullmatch(r'[0-9a-f]{64}(?:\.mime)?', path.name):
                    objects.append(checked(path))
    return objects


def digest(path):
    sha = hashlib.sha256()
    with path.open('rb') as src:
        for chunk in iter(lambda: src.read(1024 * 1024), b''):
            sha.update(chunk)
    return sha.hexdigest()


def check_catalog(snapshot, objects):
    with closing(sqlite3.connect(snapshot.as_uri() + '?mode=ro&immutable=1', uri=True)) as db:
        if db.execute('PRAGMA integrity_check').fetchone() != ('ok',) or db.execute('PRAGMA foreign_key_check').fetchone():
            raise ValueError('Catalog integrity check failed.')
        document, = db.execute('SELECT document FROM catalog WHERE id=1').fetchone()
    apps = json.loads(document)['apps']
    packages = [pkg for app in apps.values() for pkg in app.get('packages', [])]
    for pkg in packages:
        obj = objects.get('packages/' + pkg['sha256'])
        if not obj or obj['size'] != pkg['size'] or obj['sha256'] != pkg['sha256']:
            raise ValueError('Missing or inconsistent package in snapshot.')
    for app, key in re.findall(r'/v1/apps/([a-z0-9_-]+)/media/([a-f0-9]{64})', document):
        name = f'media/{app}/{key}'
        if name not in objects and app == 'silicon-apps' and any(
                event.get('kind') == 'app.id_migrated' for event in apps.get(app, {}).get('history', [])):
            name = 'media/apps/' + key
        if name not in objects or name + '.mime' not in objects or objects[name]['sha256'] != key:
            raise ValueError('Missing media or MIME type in snapshot.')
    return {'apps': len(apps), 'package_references': len(packages)}


def backup(root, bucket, region, now=None):
    if not (root / 'apps.sqlite').is_file():
        raise SystemExit('Catalog database is missing; refusing to create an empty backup.')
    # A pre-deploy backup and the hourly timer may overlap.
    lock = os.open(root, os.O_RDONLY | os.O_DIRECTORY)
    try:
        fcntl.flock(lock, fcntl.LOCK_EX)
        _backup(root, bucket, region, time.time() if now is None else now)
    finally:
        os.close(lock)


def _backup(root, bucket, region, now):
    aws = ['aws', '--region', region, 's3', 'cp', '--only-show-errors']
    stamp = datetime.datetime.fromtimestamp(now, datetime.timezone.utc).strftime('%Y%m%dT%H%M%SZ')
    with tempfile.TemporaryDirectory(prefix='backup-', dir=root) as folder:
        folder = pathlib.Path(folder)
        snapshot = folder / 'apps.sqlite'
        with closing(sqlite3.connect((root / 'apps.sqlite').as_uri() + '?mode=ro', uri=True)) as source, closing(sqlite3.connect(snapshot)) as target:
            source.backup(target)
        state = root / UPLOADED
        try:
            cache = json.loads(state.read_text())
        except (OSError, ValueError):
            cache = {}
        destination = f's3://{bucket}/backups/'
        previous = cache.get('files', {}) if isinstance(cache, dict) and cache.get('destination') == [region, bucket] else {}
        uploaded, objects = {}, {}
        staging = folder / 'objects'
        count = 0
        for path in committed_objects(root):
            key = path.relative_to(root).as_posix()
            info = path.stat()
            signature = [info.st_ino, info.st_size, info.st_mtime_ns]
            record = previous.get(key) if isinstance(previous, dict) else None
            if not (isinstance(record, dict) and record.get('file') == signature
                    and isinstance(record.get('time'), (int, float)) and 0 <= now - record['time'] < REUPLOAD_SECONDS
                    and re.fullmatch('[a-f0-9]{64}', str(record.get('sha256', '')))):
                name = staging / key
                name.parent.mkdir(parents=True, exist_ok=True)
                os.link(path, name, follow_symlinks=False)
                if not stat.S_ISREG(name.lstat().st_mode):
                    raise ValueError('Staged object must be a regular file.')
                record = {'file': signature, 'time': now, 'sha256': digest(name)}
                count += 1
            if path.suffix != '.mime' and record['sha256'] != path.name:
                raise ValueError('Immutable object checksum does not match its name.')
            uploaded[key] = record
            objects[key] = {'size': info.st_size, 'sha256': record['sha256']}
        check_catalog(snapshot, objects)
        manifest = folder / 'manifest.json'
        manifest.write_text(json.dumps({'version': 1, 'database_sha256': digest(snapshot), 'objects': objects}, sort_keys=True))
        archive = folder / (stamp + '.tar.gz')
        with tarfile.open(archive, 'w:gz') as tar:
            tar.add(snapshot, arcname='apps.sqlite')
            tar.add(manifest, arcname=manifest.name)
        # Never publish references to a failed upload or advance its cache.
        if count:
            subprocess.run(aws + ['--recursive', str(staging), destination + 'objects/'], check=True)
        subprocess.run(aws + [str(archive), destination + archive.name], check=True)
        written = folder / UPLOADED
        written.write_text(json.dumps({'destination': [region, bucket], 'files': uploaded}, sort_keys=True))
        written.chmod(0o600)
        if os.geteuid() == 0:
            # The installer also takes a backup as root before a cutover.
            os.chown(written, root.stat().st_uid, root.stat().st_gid)
        written.replace(state)
        print(f'Uploaded {archive.name} ({archive.stat().st_size} bytes), refreshed {count} of {len(objects)} objects.')


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--bucket', required=True)
    parser.add_argument('--region', default='us-east-2')
    args = parser.parse_args()
    backup(pathlib.Path('/var/lib/silicon-apps'), args.bucket, args.region)


if __name__ == '__main__':
    main()
