"""Backup traversal tests without AWS, service management or production data."""
import importlib.util
import io
import json
import hashlib
import subprocess
import tarfile
from contextlib import closing, redirect_stdout
from pathlib import Path
import sqlite3
import tempfile
import unittest
from unittest.mock import patch

SPEC = importlib.util.spec_from_file_location('apps_backup', Path(__file__).with_name('backup.py'))
backup = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(backup)


def catalog(root, packages=()):
    with closing(sqlite3.connect(root / 'apps.sqlite')) as db, db:
        db.execute("CREATE TABLE catalog (id INTEGER PRIMARY KEY, document TEXT)")
        db.execute("INSERT INTO catalog VALUES (1, ?)", (json.dumps({'apps': {'example': {'packages': packages}}}),))


def sha(data):
    return hashlib.sha256(data).hexdigest()


class BackupTests(unittest.TestCase):
    def test_disappearing_staging_files_are_skipped_and_committed_objects_remain(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            packages = root / 'packages'
            media = root / 'media/example'
            packages.mkdir()
            media.mkdir(parents=True)
            objects = {
                packages / ('a' * 64): b'complete package',
                media / ('b' * 64): b'complete image',
                media / ('b' * 64 + '.mime'): b'image/png',
            }
            for path, data in objects.items():
                path.write_bytes(data)
            for parent in (packages, media):
                (parent / '.upload.tmp').write_bytes(b'partial bytes')
                (parent / ('c' * 64 + '.old-upload.tmp')).write_bytes(b'old staging format')
            original = Path.iterdir

            def disappearing(path):
                children = list(original(path))
                for child in children:
                    if child.name.endswith('.tmp'):
                        child.unlink()
                return iter(children)

            with patch.object(Path, 'iterdir', disappearing):
                found = backup.committed_objects(root)
            self.assertEqual(set(found), set(objects))

    def test_committed_symlink_is_rejected(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / 'packages').mkdir()
            (root / 'packages' / ('a' * 64)).symlink_to(root / 'unrelated')
            with self.assertRaisesRegex(ValueError, 'regular file'):
                backup.committed_objects(root)

    def test_objects_upload_once_then_weekly_and_before_the_snapshot(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            catalog(root)
            (root / 'packages').mkdir()
            (root / 'packages' / sha(b'package')).write_bytes(b'package')
            (root / 'media/example').mkdir(parents=True)
            (root / 'media/example' / sha(b'image')).write_bytes(b'image')
            uploads = []

            def upload(command, check):
                source, destination = command[-2:]
                staged = sorted(str(p.relative_to(source)) for p in Path(source).rglob('*') if p.is_file()) if '--recursive' in command else None
                uploads.append((destination, staged))

            def run(now):
                uploads.clear()
                with patch.object(backup.subprocess, 'run', upload), redirect_stdout(io.StringIO()):
                    backup.backup(root, 'bucket', 'us-east-2', now=now)
                return uploads[:]

            start = 1_800_000_000
            first = run(start)
            self.assertEqual(first[0], ('s3://bucket/backups/objects/', ['media/example/' + sha(b'image'), 'packages/' + sha(b'package')]))
            self.assertTrue(first[1][0].startswith('s3://bucket/backups/2027') and first[1][0].endswith('.tar.gz'))
            self.assertEqual(len(run(start + 3600)), 1, 'an hour later only the snapshot is uploaded')
            (root / 'packages' / sha(b'new package')).write_bytes(b'new package')
            self.assertEqual(run(start + 7200)[0][1], ['packages/' + sha(b'new package')])
            self.assertEqual(len(run(start + 8 * 24 * 3600)[0][1]), 3, 'a week later every object is refreshed')


    def test_missing_or_corrupt_package_cannot_publish(self):
        with tempfile.TemporaryDirectory() as directory, patch.object(backup.subprocess, 'run') as upload:
            root = Path(directory)
            catalog(root, [{'sha256': sha(b'good'), 'size': 4}])
            with self.assertRaisesRegex(ValueError, 'package'):
                backup.backup(root, 'bucket', 'us-east-2')
            (root / 'packages').mkdir()
            (root / 'packages' / sha(b'good')).write_bytes(b'evil')
            with self.assertRaisesRegex(ValueError, 'checksum'):
                backup.backup(root, 'bucket', 'us-east-2')
            upload.assert_not_called()

    def test_failure_retry_manifest_and_bucket_change(self):
        with tempfile.TemporaryDirectory() as directory, redirect_stdout(io.StringIO()):
            root = Path(directory)
            key = 'packages/' + sha(b'pkg')
            catalog(root, [{'sha256': sha(b'pkg'), 'size': 3}])
            (root / 'packages').mkdir()
            (root / key).write_bytes(b'pkg')
            with patch.object(backup.subprocess, 'run', side_effect=subprocess.CalledProcessError(1, [])) as upload:
                with self.assertRaises(subprocess.CalledProcessError):
                    backup.backup(root, 'b', 'us-east-2')
                self.assertEqual(upload.call_count, 1)
                self.assertFalse((root / backup.UPLOADED).exists())

            def upload(command, check):
                if '--recursive' not in command:
                    with tarfile.open(command[-2]) as tar:
                        self.assertEqual(tar.getnames(), ['apps.sqlite', 'manifest.json'])
                        manifest = json.load(tar.extractfile('manifest.json'))
                        self.assertEqual(manifest['database_sha256'], sha(tar.extractfile('apps.sqlite').read()))
                        self.assertEqual(manifest['objects'], {key: {'size': 3, 'sha256': sha(b'pkg')}})

            for bucket, now, calls in [('b', 22, 2), ('b', 23, 1), ('new', 24, 2), ('new', 4, 2)]:
                with patch.object(backup.subprocess, 'run', side_effect=upload) as run:
                    backup.backup(root, bucket, 'us-east-2', now=now)
                    self.assertEqual(run.call_count, calls)


if __name__ == '__main__':
    unittest.main()
