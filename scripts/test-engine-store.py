import base64
import hashlib
import io
import json
import importlib.util
from pathlib import Path
import subprocess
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
    def test_legacy_npm_keeps_official_source_without_worktree_capability(self):
        source = 'environmentId: body.environment_id, // upstream legacy environment binding'
        for version in ['2.8.1', '2.8.0', '2.7.3', '2.7.2']:
            with self.subTest(version=version):
                adapted, marker = engine_store.adapt_npm_source(source, version)
                self.assertEqual(adapted, source)
                self.assertIsNone(marker)
        for version in ['2.9.0', '2.9.1', '3.0.0']:
            with self.subTest(version=version), self.assertRaisesRegex(ValueError, 'anchor'):
                engine_store.adapt_npm_source(source, version)
        with self.assertRaisesRegex(ValueError, 'anchor'):
            engine_store.adapt_npm_source('unrecognized layout', '2.8.1')
        with self.assertRaisesRegex(ValueError, 'anchor'):
            engine_store.adapt_npm_source(source + source, '2.8.1')

    def mailbox_source(self):
        anchors = [old for old, _ in engine_store.WORKTREE_REPLACEMENTS
                   if 'hasPendingRequests() {' not in old]
        return '\n'.join(anchors) + '''
            hasPendingWork: this.hasPendingWork(this.actor.state),
		hasPendingRequests() {
			if (this.disposing) return false;
			return this.loop.state.hasPendingWork;
		}
		hasPendingWork(state) {
			if (!this.open()) return false;
			if (state.status !== "idle" || state.pendingContinue !== void 0) return true;
			if (this.durable.unfinished !== void 0 || this.hasPendingCompletions || this.completionHandoff) return true;
			if (this.mailbox.hasTrigger) return true;
			return !this.held && this.mailbox.hasReminders;
		}
					this.loop.flushReminders();
					await this.loop.close();
					await this.turns.drain();
					await this.journal.settled();'''

    def test_mailbox_worktree_preserves_native_reminder_flush(self):
        source = self.mailbox_source()
        patched, marker = engine_store.adapt_npm_source(source, '2.10.0')
        self.assertEqual(marker, 'fnos-worktree-v1')
        self.assertIn('environmentId: body.environment_id', patched)
        self.assertIn('failedEnvironmentCwd: nextEnvironmentCwd', patched)
        self.assertNotIn('pendingReminderAgents', patched)
        self.assertNotIn('pendingDiagnostics', patched)
        self.assertEqual(patched.count('this.loop.flushReminders();'), 1)
        self.assertIn('snapshot.queue.length > 0', patched)
        self.assertIn('TURN_AGENT_BUSY', patched)

    def test_mailbox_move_only_exempts_reminders(self):
        patched, _ = engine_store.adapt_npm_source(self.mailbox_source(), '2.10.0')
        methods = patched[patched.index('hasPendingRequests() {'):patched.index('this.loop.flushReminders();')]
        program = 'class Loop {\n' + methods + '''
        }
        const assert = require('node:assert/strict');
        function check(overrides, expected = true) {
            const loop = Object.assign(new Loop(), {
                open: () => true, durable: {}, actor: {state: {status: 'idle'}},
                state: {resetting: false}, mailbox: {hasReminders: true},
            }, overrides);
            const service = Object.assign(new Loop(), {loop, disposing: false});
            assert.equal(service.hasBlockingRequestsForMove(), expected);
            return loop;
        }
        const reminders = check({}, false);
        assert.equal(reminders.hasPendingWork(reminders.actor.state), true);
        check({mailbox: {}}, false);
        check({mailbox: {hasReminders: true, hasTrigger: true}});
        check({actor: {state: {status: 'running'}}});
        check({actor: {state: {status: 'idle', pendingContinue: {}}}});
        check({durable: {unfinished: {}}});
        check({state: {resetting: true}});
        check({hasPendingCompletions: true});
        check({completionHandoff: true});
        check({open: () => false});
        '''
        subprocess.run([engine_store.node_program(), '-e', program], check=True, timeout=10)

    def test_mailbox_rejects_incomplete_ambiguous_or_wrong_version(self):
        source = self.mailbox_source()
        for bad in [source.replace('this.mailbox.hasTrigger', 'other'),
                    source.replace('this.loop.flushReminders();', ''),
                    source.replace('this.loop.state.hasPendingWork', 'other'),
                    source.replace('this.actor.state', 'other'),
                    source + source, engine_store.WORKTREE_MARKER + source,
                    '\n'.join(old for old, _ in engine_store.WORKTREE_REPLACEMENTS)]:
            with self.assertRaisesRegex(ValueError, 'anchor'):
                engine_store.adapt_npm_source(bad, '2.10.0')
        with self.assertRaisesRegex(ValueError, 'anchor'):
            engine_store.adapt_npm_source(source, '2.9.1')

    def test_installer_errors_are_structured_without_exception_text(self):
        import errno
        import urllib.error
        for error, code in [(ValueError('worktree adaptation anchor is missing or ambiguous'), 'adaptation_unsupported'),
                            (ValueError('Kimi 2.9 needs Node.js 24.16 or newer'), 'node_required'),
                            (ValueError('official npm package integrity mismatch'), 'integrity_mismatch'),
                            (OSError(errno.ENOSPC, 'sensitive-path'), 'disk_full'),
                            (PermissionError('sensitive-path'), 'permission_denied'),
                            (urllib.error.URLError('secret-url'), 'network_error')]:
            with self.subTest(code=code):
                result = engine_store.failure_payload(error)
                self.assertEqual(result['error']['code'], code)
                self.assertNotIn('sensitive', json.dumps(result))
                self.assertNotIn('secret-url', json.dumps(result))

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


class InstallSourceTest(unittest.TestCase):
    def test_explicit_native_does_not_probe_node(self):
        with mock.patch.object(engine_store, 'install_native', return_value={'runtime': 'native'}) as native, \
             mock.patch.object(engine_store, 'node_program') as node:
            result = engine_store.install_official('2.9.0-o1-native', Path('/root'), Path('/tmp'), 'official')
        self.assertEqual(result['runtime'], 'native')
        native.assert_called_once_with('2.9.0-o1-native', Path('/root'), Path('/tmp'))
        node.assert_not_called()

    def test_explicit_npm_requires_node_and_never_falls_back(self):
        with mock.patch.object(engine_store, 'baseline_root'), \
             mock.patch.object(engine_store, 'node_program', side_effect=ValueError('missing')), \
             mock.patch.object(engine_store, 'install_native') as native:
            with self.assertRaises(ValueError):
                engine_store.install_official('2.9.0-o1-node', Path('/root'), Path('/tmp'), 'npmjs')
        native.assert_not_called()

    def test_invalid_source_or_runtime_pair_is_rejected_before_network(self):
        for engine_id, source in [('2.9.0-o1-native', 'npmmirror'), ('2.9.0-o1-node', 'official'),
                                  ('2.9.0-o1-node', 'https://example.org'), ('2.9.0-o1', 'npmmirror')]:
            with self.subTest(engine_id=engine_id, source=source), \
                 mock.patch.object(engine_store, 'download') as download:
                with self.assertRaises(ValueError):
                    engine_store.install_official(engine_id, Path('/root'), Path('/tmp'), source)
                download.assert_not_called()

    def test_catalog_keeps_legacy_default_and_supports_both_variants(self):
        entry = {'id': '2.9.0-o1', 'version': '2.9.0', 'device_login': False, 'source': 'official'}
        with mock.patch.object(engine_store, 'official_entry', return_value=entry), \
             mock.patch.object(engine_store, 'official_history', return_value=[]):
            self.assertEqual(engine_store.catalog(Path('/tmp')), [entry])
            for runtime in ['node', 'native']:
                item = engine_store.catalog(Path('/tmp'), runtime)[0]
                self.assertEqual(item['id'], '2.9.0-o1-' + runtime)
                self.assertEqual(item['runtime'], runtime)

    def test_catalog_includes_older_versions_and_skips_prereleases(self):
        entry = {'id': '2.9.0-o1', 'version': '2.9.0', 'device_login': False, 'source': 'official'}
        packument = {
            'versions': {'2.9.0': {}, '2.8.1': {}, '2.8.0': {}, '2.8.0-canary.1': {}, 'not-a-version': {}},
            'dist-tags': {'latest': '2.9.0'},
        }
        with mock.patch.object(engine_store, 'official_entry', return_value=entry), \
             mock.patch.object(engine_store, 'download') as download:
            download.side_effect = lambda url, path, *args: Path(path).write_text(json.dumps(packument))
            items = engine_store.catalog(Path('/tmp'))
            self.assertEqual([item['id'] for item in items], ['2.9.0-o1', '2.8.1-o1', '2.8.0-o1'])
            native = engine_store.catalog(Path('/tmp'), 'native')
            self.assertEqual([item['id'] for item in native], ['2.9.0-o1-native', '2.8.1-o1-native', '2.8.0-o1-native'])

    def test_npm_history_excludes_external_dependency_releases(self):
        entry = {'id':'2.9.1-o1', 'version':'2.9.1', 'device_login':False, 'source':'official'}
        versions = {'versions': {version:{} for version in ['2.9.1','2.8.1','2.8.0','2.7.3','2.7.2']}}
        with mock.patch.object(engine_store, 'official_entry', return_value=entry), mock.patch.object(engine_store, 'download') as download:
            download.side_effect = lambda url, path, *args: path.write_text(json.dumps(versions))
            self.assertEqual([item['version'] for item in engine_store.catalog(Path('/tmp'), 'node')], ['2.9.1','2.8.1','2.8.0'])
        with mock.patch.object(engine_store, 'download') as download:
            with self.assertRaisesRegex(ValueError, 'external dependencies'):
                engine_store.install_official('2.7.3-o1-node', Path('/unused'), Path('/unused'), 'npmjs')
            download.assert_not_called()

    def test_catalog_falls_back_to_latest_when_history_unavailable(self):
        entry = {'id': '2.9.0-o1', 'version': '2.9.0', 'device_login': False, 'source': 'official'}
        with mock.patch.object(engine_store, 'official_entry', return_value=entry), \
             mock.patch.object(engine_store, 'download', side_effect=OSError('offline')):
            self.assertEqual(engine_store.catalog(Path('/tmp')), [entry])
            native = engine_store.catalog(Path('/tmp'), 'native')
            self.assertEqual(native[0]['id'], '2.9.0-o1-native')

    def npm_payload(self):
        data = '\n'.join(old for old, _ in engine_store.WORKTREE_REPLACEMENTS).encode()
        stream = io.BytesIO()
        with tarfile.open(fileobj=stream, mode='w:gz') as archive:
            info = tarfile.TarInfo('package/dist/main.mjs')
            info.size = len(data)
            archive.addfile(info, io.BytesIO(data))
        return stream.getvalue()

    def test_mirror_uses_official_integrity_and_preserves_installed_origin(self):
        payload = self.npm_payload()
        integrity = 'sha512-' + base64.b64encode(hashlib.sha512(payload).digest()).decode()
        calls = []
        def download(url, output, limit, hosts):
            calls.append((url, hosts))
            if url.endswith('/2.9.0'):
                output.write_text(json.dumps({'version': '2.9.0', 'dist': {'integrity': integrity,
                    'tarball': 'https://registry.npmjs.org/@moonshot-ai/kimi-code/-/kimi-code-2.9.0.tgz'}}))
            else:
                output.write_bytes(payload)
        with tempfile.TemporaryDirectory() as directory, \
             mock.patch.object(engine_store, 'baseline_root'), \
             mock.patch.object(engine_store, 'copy_baseline_web'), \
             mock.patch.object(engine_store, 'node_program', return_value=Path('/usr/bin/node')), \
             mock.patch.object(engine_store, 'run_version', return_value='2.9.0'), \
             mock.patch.object(engine_store, 'download', side_effect=download):
            root = Path(directory)
            for source in ['npmmirror', 'npmjs']:
                with tempfile.TemporaryDirectory(dir=root) as temporary:
                    result = engine_store.install_official('2.9.0-o1-node', root, Path(temporary), source)
                self.assertEqual(result['download_source'], 'npmmirror')
                self.assertEqual(result['runtime'], 'node')
            self.assertEqual(calls[0][0], 'https://registry.npmjs.org/@moonshot-ai/kimi-code/2.9.0')
            self.assertEqual(calls[0][1], {'registry.npmjs.org'})
            self.assertTrue(calls[1][0].startswith('https://registry.npmmirror.com/'))
            self.assertEqual(calls[1][1], {'registry.npmmirror.com', 'cdn.npmmirror.com'})
            self.assertEqual(calls[3][1], {'registry.npmjs.org'})
            self.assertTrue(calls[3][0].startswith('https://registry.npmjs.org/'))

    def test_native_manifest_network_error_has_its_own_stage(self):
        import urllib.error
        with mock.patch.object(engine_store, 'baseline_root'), \
             mock.patch.object(engine_store, 'download', side_effect=urllib.error.URLError('private-url')), \
             self.assertRaises(urllib.error.URLError) as caught:
            engine_store.install_native('2.10.0-o1-native', Path('/unused'), Path('/unused'))
        self.assertEqual(engine_store.failure_payload(caught.exception),
                         {'error': {'code': 'network_error', 'stage': 'manifest'}})

    def test_native_manifest_checksums_and_runtime_are_published_separately(self):
        binary = b'official native binary'
        compressed = b'compressed native binary'
        manifest = {'version': '2.9.0', 'platforms': {'linux-x64': {
            'checksum': hashlib.sha256(binary).hexdigest(), 'filename': 'kimi-linux-x64',
            'zstd': {'file': 'kimi-linux-x64.zst', 'sha256': hashlib.sha256(compressed).hexdigest()}}}}
        def download(url, output, limit, hosts):
            self.assertEqual(hosts, engine_store.OFFICIAL_HOSTS)
            if url.endswith('/manifest.json'):
                output.write_text(json.dumps(manifest))
            else:
                output.write_bytes(compressed)
        with tempfile.TemporaryDirectory() as directory, \
             mock.patch.object(engine_store, 'baseline_root'), \
             mock.patch.object(engine_store, 'copy_baseline_web'), \
             mock.patch.object(engine_store, 'run_version', return_value='2.9.0'), \
             mock.patch.object(engine_store, 'download', side_effect=download), \
             mock.patch.object(engine_store, 'expand_zstd', side_effect=lambda source, output, limit: output.write_bytes(binary)):
            root = Path(directory)
            node = root / '2.9.0-o1-node'
            node.mkdir()
            (node / 'sentinel').write_text('keep npm install')
            with tempfile.TemporaryDirectory(dir=root) as temporary:
                result = engine_store.install_official('2.9.0-o1-native', root, Path(temporary), 'official')
            self.assertEqual(result['runtime'], 'native')
            self.assertEqual(result['download_source'], 'official')
            self.assertEqual((root / result['id'] / 'kimi').read_bytes(), binary)
            self.assertEqual((node / 'sentinel').read_text(), 'keep npm install')

    def test_mirror_digest_mismatch_never_publishes_or_changes_existing_data(self):
        def download(url, output, limit, hosts):
            if url.endswith('/2.9.0'):
                output.write_text(json.dumps({'version': '2.9.0', 'dist': {
                    'integrity': 'sha512-' + base64.b64encode(b'\x00' * 64).decode(),
                    'tarball': 'https://registry.npmjs.org/package.tgz'}}))
            else:
                output.write_bytes(b'tampered package')
        with tempfile.TemporaryDirectory() as directory, \
             mock.patch.object(engine_store, 'baseline_root'), \
             mock.patch.object(engine_store, 'node_program', return_value=Path('/usr/bin/node')), \
             mock.patch.object(engine_store, 'download', side_effect=download):
            root = Path(directory)
            old = root / '2.8.1-o1'
            old.mkdir()
            (old / 'sentinel').write_text('keep')
            with tempfile.TemporaryDirectory(dir=root) as temporary:
                with self.assertRaisesRegex(ValueError, 'integrity mismatch'):
                    engine_store.install_official('2.9.0-o1-node', root, Path(temporary), 'npmmirror')
            self.assertEqual((old / 'sentinel').read_text(), 'keep')
            self.assertFalse((root / '2.9.0-o1-node').exists())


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

    def test_mirror_redirect_cannot_escape_its_fixed_https_hosts(self):
        handler = engine_store.DownloadRedirectHandler(engine_store.MIRROR_HOSTS)
        request = urllib.request.Request('https://registry.npmmirror.com/package.tgz')
        for url in ['http://cdn.npmmirror.com/package.tgz', 'https://example.org/package.tgz',
                    'https://registry.npmmirror.com.example.org/package.tgz',
                    'https://user:password@cdn.npmmirror.com/package.tgz']:
            with self.subTest(url=url), self.assertRaises(ValueError):
                handler.redirect_request(request, None, 302, 'Found', {}, url)
        redirected = handler.redirect_request(request, None, 302, 'Found', {}, 'https://cdn.npmmirror.com/package.tgz')
        self.assertEqual(redirected.full_url, 'https://cdn.npmmirror.com/package.tgz')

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
