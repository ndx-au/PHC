"""Failure cleanup must not modify unexpected fixture trees or databases."""
import importlib.util
import json
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location('wordpress_acceptance', Path(__file__).resolve().parents[1] / 'accept-wordpress.py')
acceptance = importlib.util.module_from_spec(spec)
spec.loader.exec_module(acceptance)


class CleanupTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.repo = Path(self.temp.name)
        (self.repo / 'scratch').mkdir()
        self.root = self.repo / 'scratch/wordpress-acceptance-test'
        self.root.mkdir()
        patcher = patch.object(acceptance.fixture, 'REPO', self.repo)
        patcher.start()
        self.addCleanup(patcher.stop)

    def marker(self, owner=None):
        (self.root / '.fixture.json').write_text(json.dumps({
            'owner': owner or acceptance.fixture.OWNER, 'token': 'synthetic',
            'container': 'synthetic-container', 'volume': 'synthetic-volume'}))

    def test_missing_or_foreign_marker_cannot_delete_resources(self):
        with patch.object(acceptance.fixture, 'command') as command:
            with self.assertRaises(acceptance.CheckFailed):
                acceptance.cleanup(self.root)
            self.marker(owner='someone-else')
            with self.assertRaises(acceptance.CheckFailed):
                acceptance.cleanup(self.root)
            command.assert_not_called()
            self.assertTrue(self.root.exists())

    def test_symlink_marker_is_rejected(self):
        outside = self.repo / 'outside.json'
        outside.write_text('{}')
        (self.root / '.fixture.json').symlink_to(outside)
        with patch.object(acceptance.fixture, 'command') as command:
            with self.assertRaises(acceptance.CheckFailed):
                acceptance.cleanup(self.root)
            command.assert_not_called()
        self.assertEqual(outside.read_text(), '{}')

    def test_cleanup_validates_both_labels_then_removes_owned_resources(self):
        self.marker()
        labelled = SimpleNamespace(returncode=0, stdout=json.dumps({acceptance.fixture.OWNER: 'synthetic'}))
        with patch.object(acceptance.fixture, 'command', return_value=labelled) as command:
            acceptance.cleanup(self.root)
            self.assertEqual([call.args[2] for call in command.call_args_list], ['inspect', 'inspect', 'rm', 'rm'])
        # The runner decides whether to retain private logs; resource cleanup
        # itself never removes an application tree.
        self.assertTrue(self.root.is_dir())


class SaveResponseTests(unittest.TestCase):
    def test_another_attempt_cannot_overwrite_existing_evidence(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / 'result.json'
            acceptance.write_evidence(path, '{"passed": false}\n')
            with self.assertRaises(FileExistsError):
                acceptance.write_evidence(path, '{"passed": true}\n')
            self.assertEqual(path.read_text(), '{"passed": false}\n')

    def response(self, url, method='POST'):
        return SimpleNamespace(url=url, request=SimpleNamespace(method=method))

    def test_pretty_and_encoded_query_routes_identify_the_same_save(self):
        for url in ['http://127.0.0.1/wp-json/wp/v2/posts/42',
                    'http://127.0.0.1/index.php?rest_route=/wp/v2/posts/42&_locale=user',
                    'http://127.0.0.1/?rest_route=%2Fwp%2Fv2%2Fposts%2F42&_locale=user']:
            for method in ['POST', 'PUT', 'PATCH']:
                with self.subTest(url=url, method=method):
                    self.assertTrue(acceptance.is_post_save(self.response(url, method), 42))

    def test_reads_autosaves_and_other_post_ids_cannot_satisfy_save(self):
        for url, method in [('http://127.0.0.1/wp-json/wp/v2/posts/42', 'GET'),
                            ('http://127.0.0.1/?rest_route=/wp/v2/posts/42/autosaves', 'POST'),
                            ('http://127.0.0.1/wp-json/wp/v2/posts/420', 'POST')]:
            with self.subTest(url=url, method=method):
                self.assertFalse(acceptance.is_post_save(self.response(url, method), 42))


if __name__ == '__main__':
    unittest.main()
