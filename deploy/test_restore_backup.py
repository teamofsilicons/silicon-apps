"""Round trips in a private scratch directory, including noncurrent S3 versions."""
from contextlib import closing, redirect_stdout
import hashlib
import io
import json
import pathlib
import sqlite3
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import backup
import restore_backup


class Storage:
    def __init__(self):
        self.objects = {}

    def upload(self, command, check):
        local = pathlib.Path(command[-2])
        dest = command[-1].split('/', 3)[3]
        if '--recursive' in command:
            for f in local.rglob('*'):
                if f.is_file():
                    self.objects[dest + f.relative_to(local).as_posix()] = f.read_bytes()
        else:
            self.key = dest
            self.objects[dest] = local.read_bytes()

    def get_paginator(self, action):
        assert action == 'list_object_versions'
        return self

    def paginate(self, Bucket, Prefix):
        for k, v in self.objects.items():
            if k.startswith(Prefix):
                yield {'DeleteMarkers': [{'Key': k, 'IsLatest': True}],
                       'Versions': [{'Key': k, 'Size': len(v), 'VersionId': 'older', 'IsLatest': False}]}

    def get_object(self, Bucket, Key, VersionId=None):
        if Key.startswith('backups/objects/') and VersionId != 'older':
            raise ValueError('Hidden behind a delete marker.')
        return {'Body': io.BytesIO(self.objects[Key])}


class RecoveryTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = root = pathlib.Path(directory.name)
        self.out = root / 'restored'
        (root / 'packages').mkdir()
        pkg = b'package'
        sha = hashlib.sha256(pkg).hexdigest()
        self.pkg = 'packages/' + sha
        (root / self.pkg).write_bytes(pkg)
        doc = {'apps': {'widget': {'packages': [{'sha256': sha, 'size': len(pkg)}]}}}
        with closing(sqlite3.connect(root / 'apps.sqlite')) as db, db:
            db.execute('CREATE TABLE catalog(id INTEGER PRIMARY KEY, document TEXT)')
            db.execute('INSERT INTO catalog VALUES (1,?)', (json.dumps(doc),))
        self.s3 = Storage()
        with patch.object(backup.subprocess, 'run', self.s3.upload), redirect_stdout(io.StringIO()):
            backup.backup(root, 'bucket', 'us-east-2')

    def restore(self):
        return restore_backup.restore(self.s3, 'bucket', self.s3.key, self.out)

    def test_prior_version_and_no_overwrite(self):
        self.assertEqual(self.restore()['format'], 'shared')
        self.assertEqual((self.out / self.pkg).read_bytes(), b'package')
        with self.assertRaises(FileExistsError):
            self.restore()

    def test_corrupt_and_missing_data_leave_no_partial_output(self):
        k = 'backups/objects/' + self.pkg
        self.s3.objects[k] = b'damaged'
        for attempt in range(2):
            with self.assertRaisesRegex(ValueError, 'matching object'):
                self.restore()
            self.assertFalse(self.out.exists())
            self.s3.objects.pop(k, None)

    def test_legacy_and_unsafe_archive(self):
        for name in ['../escape', self.pkg]:
            body = io.BytesIO()
            with tarfile.open(fileobj=body, mode='w:gz') as archive:
                archive.add(self.root / 'apps.sqlite', arcname='apps.sqlite')
                archive.add(self.root / self.pkg, arcname=name)
            self.s3.objects[self.s3.key] = body.getvalue()
            if name == self.pkg:
                self.assertEqual(self.restore()['format'], 'full')
            else:
                with self.assertRaisesRegex(ValueError, 'archive member'):
                    self.restore()
                self.assertFalse(self.out.exists())
                self.assertFalse((self.root / 'escape').exists())


if __name__ == '__main__':
    unittest.main()
