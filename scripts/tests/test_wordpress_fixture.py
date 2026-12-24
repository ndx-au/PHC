"""Validate the bootstrap's archive and resource ownership boundaries without Docker."""
import hashlib
import importlib.util
from pathlib import Path
import stat
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch
import zipfile

spec = importlib.util.spec_from_file_location('wordpress_fixture', Path(__file__).resolve().parents[1] / 'wordpress-fixture.py')
fixture = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixture)


class ArchiveTests(unittest.TestCase):
    def verify(self, name, data=b'fixture', mode=None, checksums=None):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            archive = root / 'input.zip'
            member = zipfile.ZipInfo(name)
            if mode is not None:
                member.create_system = 3
                member.external_attr = mode << 16
            with zipfile.ZipFile(archive, 'w') as bundle:
                bundle.writestr(member, data)
            fixture.extract_verified(archive, root / 'out', checksums or {'index.php': hashlib.md5(data, usedforsecurity=False).hexdigest()})
            return (root / 'out/index.php').read_bytes()

    def test_valid_stock_file(self):
        self.assertEqual(self.verify('wordpress/index.php'), b'fixture')

    def test_traversal_and_absolute_paths_are_rejected(self):
        for name in ['wordpress/../escape', '/wordpress/index.php', 'wordpress/..\\escape']:
            with self.subTest(name=name), self.assertRaises(ValueError):
                self.verify(name)

    def test_symlink_is_rejected(self):
        with self.assertRaises(ValueError):
            self.verify('wordpress/index.php', mode=stat.S_IFLNK | 0o777)

    def test_checksum_and_missing_file_are_rejected(self):
        for sums in [{'index.php': '0' * 32}, {'index.php': hashlib.md5(b'fixture', usedforsecurity=False).hexdigest(), 'missing.php': '0' * 32}]:
            with self.subTest(sums=sums), self.assertRaises(ValueError):
                self.verify('wordpress/index.php', checksums=sums)

    def test_unowned_database_is_never_removed(self):
        with patch.object(fixture, 'command', return_value=SimpleNamespace(returncode=0, stdout='{"org.phc.wordpress-fixture":"different"}')) as command:
            with self.assertRaises(ValueError):
                fixture.remove_owned({'container': 'fixture', 'volume': 'fixture-data', 'token': 'expected'})
            self.assertEqual(command.call_count, 1)
            self.assertNotIn('rm', command.call_args.args)

    def test_private_configuration_mode(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / 'config'
            fixture.write_private(path, 'synthetic fixture')
            self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o600)
            with self.assertRaises(FileExistsError):
                fixture.write_private(path, 'replacement')

    def test_unowned_volume_prevents_all_resource_deletion(self):
        labels = [SimpleNamespace(returncode=0, stdout='{"org.phc.wordpress-fixture":"expected"}'),
                  SimpleNamespace(returncode=0, stdout='{"org.phc.wordpress-fixture":"different"}')]
        with patch.object(fixture, 'command', side_effect=labels) as command:
            with self.assertRaises(ValueError):
                fixture.remove_owned({'container': 'fixture', 'volume': 'fixture-data', 'token': 'expected'})
            self.assertEqual(command.call_count, 2)
            for call in command.call_args_list:
                self.assertNotIn('rm', call.args)

    def test_acceptance_roots_cannot_select_retained_or_external_trees(self):
        scratch = fixture.REPO / 'scratch'
        accepted = scratch / 'wordpress-acceptance-synthetic'
        self.assertEqual(fixture.fixture_root(accepted, 'standard'), accepted)
        for root in [scratch / 'wordpress-standard', scratch / 'wordpress-standard-mysql',
                     scratch / 'nested/wordpress-acceptance-test', Path('/tmp/wordpress-acceptance-test')]:
            with self.subTest(root=root), self.assertRaises(ValueError):
                fixture.fixture_root(root, 'standard')

    def test_acceptance_root_symlinks_are_rejected(self):
        with tempfile.TemporaryDirectory() as temp:
            repo = Path(temp)
            (repo / 'scratch').mkdir()
            root = repo / 'scratch/wordpress-acceptance-link'
            root.symlink_to(repo, target_is_directory=True)
            with patch.object(fixture, 'REPO', repo), self.assertRaises(ValueError):
                fixture.fixture_root(root, 'standard')


if __name__ == '__main__':
    unittest.main()
