#!/usr/bin/env python3
"""Recover one Apps hourly snapshot into a NEW private directory. Requires botocore."""
import argparse
from collections import defaultdict
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import gzip
import hashlib
import json
import os
from pathlib import Path
import re
import tarfile
import tempfile

from backup import check_catalog, digest

OBJECT = re.compile(r'(?:packages/[0-9a-f]{64}|media/[a-z0-9_-]+/[0-9a-f]{64}(?:\.mime)?)')


def copy_checked(src, path, size):
    sha = hashlib.sha256()
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    with path.open('xb') as out:
        while True:
            data = src.read(1024 * 1024)
            if not data:
                break
            sha.update(data)
            out.write(data)
        if out.tell() != size:
            raise ValueError('Object length mismatch.')
    path.chmod(0o600)
    return sha.hexdigest()


def unpack(body, folder):
    # No tar extraction of paths, links, permissions or special files.
    legacy = {}
    with gzip.GzipFile(fileobj=body, mode='rb') as gz:
        with tarfile.open(fileobj=gz, mode='r|', bufsize=1024 * 1024) as tar:
            for member in tar:
                key = member.name
                if not member.isfile() or (key not in ('apps.sqlite', 'manifest.json') and not OBJECT.fullmatch(key)):
                    raise ValueError('Unexpected archive member.')
                with tar.extractfile(member) as data:
                    checksum = copy_checked(data, folder / key, member.size)
                if OBJECT.fullmatch(key):
                    if not key.endswith('.mime') and checksum != Path(key).name:
                        raise ValueError('Legacy object checksum mismatch.')
                    legacy[key] = {'sha256': checksum, 'size': member.size}
        while gz.read(1024 * 1024):
            pass  # consume the gzip trailer and validate its CRC
    if not (folder / 'apps.sqlite').is_file():
        raise ValueError('Missing catalog.')
    return legacy


def restore(s3, bucket, key, output, version=None):
    if not re.fullmatch(r'backups/20[0-9]{6}T[0-9]{6}Z\.tar\.gz', key):
        raise ValueError('Expected an hourly backup key.')
    output = Path(output).absolute()
    if os.path.lexists(output):
        raise FileExistsError('Choose a new destination outside the live data directory.')
    with tempfile.TemporaryDirectory(dir=output.parent, prefix='.apps-restore-') as tmp:
        folder = Path(tmp)
        args = {'VersionId': version} if version else {}
        with closing(s3.get_object(Bucket=bucket, Key=key, **args)['Body']) as body:
            objects = unpack(body, folder)
        manifest = folder / 'manifest.json'
        mode = 'full'
        if manifest.exists():
            mode = 'shared'
            data = json.loads(manifest.read_bytes())
            if objects or data['version'] != 1 or digest(folder / 'apps.sqlite') != data['database_sha256']:
                raise ValueError('Unexpected manifest or catalog checksum mismatch.')
            objects = data['objects']
            if not all(OBJECT.fullmatch(name) and (name.endswith('.mime') or Path(name).name == meta['sha256'])
                       for name, meta in objects.items()):
                raise ValueError('Invalid object manifest.')
            # A 14-day delete marker can hide a valid prior version after a host
            # failure. The bucket keeps these versions for another 14 days.
            prefix = 'backups/objects/'
            versions = defaultdict(list)
            for page in s3.get_paginator('list_object_versions').paginate(Bucket=bucket, Prefix=prefix):
                for v in page.get('Versions', []):
                    versions[v['Key']].append(v)

            def retrieve(item):
                name, meta = item
                path = folder / name
                for obj in versions[prefix + name]:
                    if obj['Size'] != meta['size']:
                        continue
                    with closing(s3.get_object(Bucket=bucket, Key=obj['Key'], VersionId=obj['VersionId'])['Body']) as stream:
                        if copy_checked(stream, path, meta['size']) == meta['sha256']:
                            return
                    path.unlink()
                raise ValueError('No matching object version. Restore was discarded.')

            with ThreadPoolExecutor(max_workers=6) as pool:
                list(pool.map(retrieve, objects.items()))
            manifest.unlink()
        stats = check_catalog(folder / 'apps.sqlite', objects)
        for path in folder.rglob('*'):
            if path.is_dir():
                path.chmod(0o700)
        if os.path.lexists(output):
            raise FileExistsError('Destination already exists.')
        folder.rename(output)
        return dict(stats, format=mode, objects=len(objects), bytes=sum(x['size'] for x in objects.values()),
                    packages=sum(k.startswith('packages/') for k in objects), media=sum(k.startswith('media/') for k in objects))


def main():
    import botocore.session
    os.umask(0o077)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--bucket', required=True)
    parser.add_argument('--key', required=True)
    parser.add_argument('--version-id')
    parser.add_argument('--region', default='us-east-2')
    parser.add_argument('--profile', required=True)
    parser.add_argument('--output', required=True)
    args = parser.parse_args()
    s3 = botocore.session.Session(profile=args.profile).create_client('s3', region_name=args.region)
    print(json.dumps(restore(s3, args.bucket, args.key, args.output, args.version_id)))


if __name__ == '__main__':
    main()
