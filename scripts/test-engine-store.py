import importlib.util
from pathlib import Path
import tarfile
import tempfile
import unittest
from unittest import mock
import urllib.request


ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location('engine_store', ROOT / 'cmd/engine-store.py')
engine_store = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(engine_store)


class Response:
    def __init__(self, url, body=b'payload'):
        self.url = url
        self.body = body

    def __enter__(self):
        return self

    def __exit__(self, *args):
        return None

    def geturl(self):
        return self.url

    def read(self, size):
        body, self.body = self.body, b''
        return body


class Opener:
    def __init__(self, response):
        self.response = response

    def open(self, url, timeout):
        return self.response


class WorktreePatchTest(unittest.TestCase):
    def test_native_fallback_preserves_installs_without_node(self):
        expected = {'id': '2.9.0-o1', 'runtime': None}
        with mock.patch.object(engine_store, 'baseline_root'), \
             mock.patch.object(engine_store, 'node_program', side_effect=ValueError('missing')), \
             mock.patch.object(engine_store, 'install_native', return_value=expected) as native:
            result = engine_store.install_official('2.9.0-o1', Path('/root'), Path('/tmp'))
        self.assertEqual(result, expected)
        native.assert_called_once_with('2.9.0-o1', Path('/root'), Path('/tmp'))

    def test_package_extraction_rejects_unsafe_members(self):
        for name, kind in [('../outside', tarfile.REGTYPE), ('package/link', tarfile.SYMTYPE)]:
            member = tarfile.TarInfo(name)
            member.type = kind
            archive = mock.Mock()
            archive.getmembers.return_value = [member]
            with self.assertRaisesRegex(ValueError, 'unsafe member'):
                engine_store.extract_package(archive, Path('/unused'))
            archive.extractall.assert_not_called()

    def test_patch_is_idempotent_and_rejects_missing_anchors(self):
        source = '\n'.join(old for old, _ in engine_store.WORKTREE_REPLACEMENTS)
        patched = engine_store.apply_worktree_patch(source)
        self.assertIn('FNOS_WORKTREE_ADAPTATION', patched)
        self.assertEqual(engine_store.apply_worktree_patch(patched), patched)
        for _, new in engine_store.WORKTREE_REPLACEMENTS:
            self.assertIn(new, patched)
        with self.assertRaisesRegex(ValueError, 'anchor'):
            engine_store.apply_worktree_patch('upstream changed')


class DownloadTest(unittest.TestCase):
    def test_download_rejects_an_http_final_response(self):
        with tempfile.TemporaryDirectory() as tmp:
            output = Path(tmp) / 'download'
            response = Response('http://code.kimi.com/artifact')
            with mock.patch('urllib.request.build_opener', return_value=Opener(response)):
                with self.assertRaisesRegex(ValueError, 'not allowed|redirected'):
                    engine_store.download(
                        'https://code.kimi.com/artifact', output, 1024,
                        {'code.kimi.com'},
                    )
    def test_redirect_handler_rejects_a_downgrade_before_following_it(self):
        handler = engine_store.DownloadRedirectHandler({'code.kimi.com'})
        request = urllib.request.Request('https://code.kimi.com/artifact')
        with self.assertRaisesRegex(ValueError, 'not allowed'):
            handler.redirect_request(
                request, None, 302, 'Found', {},
                'http://code.kimi.com/artifact',
            )

    def test_redirect_handler_allows_an_https_cdn_redirect(self):
        handler = engine_store.DownloadRedirectHandler({'code.kimi.com', 'cdn.kimi.com'})
        request = urllib.request.Request('https://code.kimi.com/artifact')
        redirected = handler.redirect_request(
            request, None, 302, 'Found', {},
            'https://cdn.kimi.com/artifact',
        )
        self.assertEqual(redirected.full_url, 'https://cdn.kimi.com/artifact')


if __name__ == '__main__':
    unittest.main()
