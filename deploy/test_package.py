"""Packager tests with synthetic inputs: no network, no build tools and no real release archives."""
import contextlib
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import stat
import tempfile
import unittest
import unittest.mock

HERE = Path(__file__).resolve().parent


def load(name, filename):
    spec = importlib.util.spec_from_file_location(name, HERE / filename)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


package = load('apps_deploy_package', 'package.py')
installer = load('apps_deploy_install_for_package', 'install.py')
REVISION = 'c' * 40


def write(path, data=b'', mode=0o644):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    path.chmod(mode)


class PackageTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name).resolve()

    def test_worker_bundle_holds_only_the_checker_and_can_be_installed(self):
        copy = lambda name, stage: write(stage / name, (HERE.parent / name).read_bytes())
        with unittest.mock.patch.object(package, 'copy_tracked', copy), contextlib.redirect_stdout(io.StringIO()) as printed:
            package.worker_bundle(self.root / 'out', REVISION)
        receipt = json.loads(printed.getvalue())
        self.assertEqual(sorted(receipt['files']), sorted(package.WORKER_FILES))
        release = installer.prepare_release(Path(receipt['archive']), receipt['sha256'], REVISION, root=self.root / 'host')
        for name in package.WORKER_FILES:
            self.assertEqual((release / name).read_bytes(), (HERE.parent / name).read_bytes())

    def test_inventory_hashes_files_records_links_and_normalizes_modes(self):
        stage = self.root / 'stage'
        write(stage / 'bin/apps-server', b'api', 0o700)
        write(stage / 'deploy/install.sh', b'installer', 0o600)
        (stage / 'deploy/install-link').symlink_to('install.sh')
        files, links = package.inventory(stage)
        self.assertEqual(files, {'bin/apps-server': hashlib.sha256(b'api').hexdigest(),
                                 'deploy/install.sh': hashlib.sha256(b'installer').hexdigest()})
        self.assertEqual(links, {'deploy/install-link': 'install.sh'})
        self.assertEqual(stat.S_IMODE((stage / 'bin/apps-server').stat().st_mode), 0o755)
        self.assertEqual(stat.S_IMODE((stage / 'deploy/install.sh').stat().st_mode), 0o644)
        os.link(stage / 'deploy/install.sh', stage / 'deploy/hard')
        with self.assertRaisesRegex(SystemExit, 'hard links'):
            package.inventory(stage)

    def test_a_packaged_bundle_passes_the_installer_verification(self):
        stage = self.root / 'stage'
        write(stage / 'bin/apps-server', b'api', 0o755)
        write(stage / 'deploy/install.py', b'installer')
        archive = self.root / (REVISION + '.tar.gz')
        package.write_archive(stage, archive, {'revision': REVISION})
        digest = hashlib.sha256(archive.read_bytes()).hexdigest()
        release = installer.prepare_release(archive, digest, REVISION, self.root / 'install')
        self.assertEqual((release / 'deploy/install.py').read_bytes(), b'installer')
        self.assertEqual(stat.S_IMODE((release / 'bin/apps-server').stat().st_mode), 0o755)
        self.assertEqual(installer.prepare_release(archive, digest, REVISION, self.root / 'install'), release)

    def test_pinned_versions(self):
        self.assertEqual(package.CADDY_VERSION, '2.11.7')


if __name__ == '__main__':
    unittest.main()
