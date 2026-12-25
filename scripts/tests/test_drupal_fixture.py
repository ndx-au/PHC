"""Drupal acceptance ownership and cleanup boundaries without a database daemon."""
import importlib.util
import json
import os
from pathlib import Path
import stat
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location('drupal_fixture', Path(__file__).resolve().parents[1] / 'drupal-fixture.py')
fixture = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixture)


class FixtureTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.repo = Path(self.temp.name)
        (self.repo / 'scratch').mkdir()
        patcher = patch.object(fixture, 'REPO', self.repo)
        patcher.start()
        self.addCleanup(patcher.stop)
        self.root = self.repo / 'scratch/drupal-acceptance-test'
        self.root.mkdir(mode=0o700)
        self.state = {'owner': fixture.OWNER, 'token': 'synthetic', 'backend': 'pgsql',
                      'container': 'synthetic-container', 'reference': False}
        fixture.save_state(self.root, self.state)

    def test_postgres_waits_for_tcp_after_socket_only_initialization(self):
        with patch.object(fixture.time, 'sleep') as sleep, patch.object(
                fixture, 'command', side_effect=[SimpleNamespace(returncode=2),
                                                 SimpleNamespace(returncode=0)]) as probe:
            fixture.wait_for_postgres('synthetic-container')
        sleep.assert_called_once_with(0.5)
        for attempt in probe.call_args_list:
            self.assertEqual(attempt.args[:6], ('docker', 'exec', 'synthetic-container',
                                                'pg_isready', '-h', '127.0.0.1'))

    def test_retained_nested_external_and_symlink_roots_are_rejected(self):
        link = self.repo / 'scratch/drupal-acceptance-link'
        link.symlink_to(self.repo, target_is_directory=True)
        for root in [self.repo / 'scratch/drupal-standard', self.repo / 'scratch/drupal-pgsql',
                     self.root / 'drupal-acceptance-nested', self.repo / 'drupal-acceptance-outside', link]:
            with self.subTest(root=root), self.assertRaises(ValueError):
                fixture.fixture_root(root)

    def test_foreign_marker_and_foreign_container_cannot_be_removed(self):
        with patch.object(fixture, 'command', return_value=SimpleNamespace(
                returncode=0, stdout=json.dumps({fixture.OWNER: 'someone-else'}))) as command:
            with self.assertRaises(ValueError):
                fixture.remove_owned(self.state)
            self.assertEqual(command.call_count, 1)
            self.assertNotIn('rm', command.call_args.args)
        self.state['owner'] = 'someone-else'
        fixture.save_state(self.root, self.state)
        with self.assertRaises(ValueError):
            fixture.read_state(self.root)
        with self.assertRaises(ValueError):
            fixture.remove_tree(self.root)
        self.assertTrue(self.root.exists())

    def test_state_is_private_and_updates_are_complete_json(self):
        marker = self.root / '.fixture.json'
        self.assertEqual(stat.S_IMODE(marker.stat().st_mode), 0o600)
        self.state['complete'] = True
        fixture.save_state(self.root, self.state)
        self.assertEqual(json.loads(marker.read_text()), self.state)
        self.assertEqual(stat.S_IMODE(marker.stat().st_mode), 0o600)

    def test_cleanup_can_remove_hardened_directories_without_following_links(self):
        directory = self.root / 'web/sites/default'
        directory.mkdir(parents=True)
        (directory / 'settings.php').write_text('synthetic')
        outside = self.repo / 'outside'
        outside.mkdir(mode=0o700)
        sentinel = outside / 'sentinel'
        sentinel.write_text('preserve')
        (directory / 'outside').symlink_to(outside, target_is_directory=True)
        directory.chmod(0o500)
        before = outside.stat().st_mode
        fixture.remove_tree(self.root)
        self.assertFalse(self.root.exists())
        self.assertEqual(sentinel.read_text(), 'preserve')
        self.assertEqual(outside.stat().st_mode, before)

    def test_existing_tree_is_rejected_before_provisioning_or_docker(self):
        with patch.object(fixture, 'command') as command:
            with self.assertRaises(ValueError):
                fixture.provision(self.root, 'sqlite', False)
            command.assert_not_called()

    def test_symlink_marker_is_rejected(self):
        (self.root / '.fixture.json').unlink()
        outside = self.repo / 'marker.json'
        outside.write_text(json.dumps(self.state))
        (self.root / '.fixture.json').symlink_to(outside)
        with self.assertRaises(ValueError):
            fixture.read_state(self.root)


if __name__ == '__main__':
    unittest.main()
