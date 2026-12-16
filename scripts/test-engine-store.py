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
engine_store.ACORN = ROOT / 'web/node_modules/acorn/dist/acorn.js'


def js_fixture(mailbox=True, *, local_only=False):
    rules = engine_store.WORKTREE_MAILBOX_REPLACEMENTS if mailbox else engine_store.WORKTREE_REPLACEMENTS
    if local_only:
        rules = engine_store.ENVIRONMENT_BINDINGS_2101 + [
            rule for rule in engine_store.WORKTREE_MAILBOX_2101_REPLACEMENTS
            if rule not in engine_store.WORKTREE_BINDINGS[:2] + engine_store.WORKTREE_BINDINGS[-1:]
        ]
    methods, statements = [], []
    for kind, old, _ in rules:
        if kind == 'method':
            methods.append(old)
        elif kind == 'props':
            statements.append('void ({' + old + '});')
        elif kind == 'expression':
            statements.append('void (' + old + ');')
        else:
            statements.append(old)
    return '\n'.join(['class Example {', *methods, 'async check() {', *statements, '}', '}'])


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
    @classmethod
    def setUpClass(cls):
        cls.node = engine_store.node_program()

    def prepare(self, source, version='2.10.0', suffix='-o1-node'):
        return engine_store.prepare_npm_source(source.encode(), version, version + suffix, self.node)

    def full_patch(self, source, version='2.10.0'):
        patched, marker, identity = self.prepare(source, version)
        self.assertEqual((marker, identity), ('fnos-worktree-v1', version + '-o1-node'))
        subprocess.run([self.node, '--input-type=module', '--check'], input=patched, check=True, timeout=10)
        return patched.decode()

    def test_legacy_npm_keeps_official_source_without_worktree_capability(self):
        source = 'void ({environmentId: body.environment_id});'
        for version in ['2.8.1', '2.8.0', '2.7.3', '2.7.2']:
            with self.subTest(version=version):
                self.assertEqual(self.prepare(source, version), (source.encode(), None, version + '-o1-node'))
        for version in ['2.9.0', '2.9.1', '3.0.0']:
            with self.subTest(version=version), self.assertRaisesRegex(ValueError, 'anchor'):
                self.prepare(source, version)
        for bad in ['unrecognized layout', source + source]:
            with self.assertRaisesRegex(ValueError, 'anchor'):
                self.prepare(bad, '2.8.1')

    def test_2101_local_only_session_layout_must_restore_real_bindings(self):
        source = js_fixture(local_only=True)
        version = '2.10.1'
        with self.assertRaisesRegex(ValueError, 'anchor'):
            self.prepare(source, '2.10.0')
        patched = self.full_patch(source, version)
        self.assertIn('environmentId: body.environment_id', patched)
        self.assertIn('environmentCwd: body.environment_cwd', patched)
        self.assertIn('environment_id: fields.environmentId', patched)
        self.assertIn('environment_cwd: fields.environmentCwd', patched)
        self.assertIn('IAgentEnvironmentBindingService).current', patched)
        self.assertIn('/sessions/{session_id}/environment', patched)
        self.assertIn('FNOS_WORKTREE_ADAPTATION', patched)
        methods = patched[patched.index('hasPendingWork(state,'):patched.index('async rebindWorkDir(')]
        subprocess.run([self.node, '-e', 'class Loop {\n' + methods + '''
        }
        const assert = require('node:assert/strict');
        const loop = Object.assign(new Loop(), {open: () => true, durable: {}, actor: {state: {status: 'idle'}},
            state: {resetting: false}, mailbox: {hasReminders: true}});
        const service = Object.assign(new Loop(), {loop, suspensionBarriers: new Set()});
        assert.equal(service.hasBlockingRequestsForMove(), false);
        service.suspensionBarriers.add({hasPendingWork: () => true});
        assert.equal(service.hasBlockingRequestsForMove(), true);
        '''], check=True, timeout=10)
        self.assertIn('snapshot.queue.length > 0', patched)
        self.assertIn('environment_cwd requires environment_id', patched)
        self.assertIn('tower_mode cannot be enabled', patched)
        self.assertNotIn('worktree cannot be combined', patched)
        self.assertIn('ensureMainAgent: planned === void 0', patched)
        for anchor in ['fields.workspaceRoot', 'LOCAL_ENVIRONMENT_ID, mainAgentBinding', 'opts.environmentId',
                       'worktreeSetupRequestSchema', 'updateProfileRoute.handler', 'ensureMainAgent(session)', 'workspaceIdSchema']:
            with self.subTest(anchor=anchor), self.assertRaisesRegex(ValueError, 'anchor'):
                self.prepare(source.replace(anchor, 'other'), version)
        for duplicate in [engine_store.PROFILE_REGISTRATION, engine_store.CREATE_SCHEMA,
                          'void ({environmentCwd: body.environment_cwd});', 'void "/sessions/{session_id}/environment";']:
            with self.subTest(duplicate=duplicate[:20]), self.assertRaisesRegex(ValueError, 'anchor'):
                self.prepare(source.replace('async check() {', 'async check() {\n' + duplicate), version)
        with self.assertRaisesRegex(ValueError, 'parser failed'):
            self.prepare(source + 'class {', version)
        with self.assertRaisesRegex(ValueError, 'anchor'):
            self.prepare(patched, version)

    def test_2101_basic_preserves_only_the_required_session_contract(self):
        source = js_fixture(local_only=True)
        for anchor in ['this.suspensionBarriers', 'this.mailbox.hasTrigger', 'snapshot.queue.length', 'relocation.pendingBaseline']:
            changed = source.replace(anchor, 'other')
            with self.subTest(anchor=anchor):
                basic, marker, identity = self.prepare(changed, '2.10.1')
                self.assertEqual((marker, identity), (None, '2.10.1-o1-node-basic'))
                self.assertIn(engine_store.BINDING.encode(), basic)
                self.assertIn(b'environment_cwd: fields.environmentCwd', basic)
                self.assertIn(b'IAgentEnvironmentBindingService).current', basic)
                self.assertIn(b'worktree cannot be combined', basic)
                self.assertNotIn(b'FNOS_WORKTREE_ADAPTATION', basic)
                self.assertNotIn(b'hasBlockingRequestsForMove', basic)
                with self.assertRaisesRegex(ValueError, 'anchor'):
                    self.prepare(changed, '2.10.1', '-o1')

    def test_mailbox_worktree_preserves_native_reminder_flush(self):
        patched = self.full_patch(js_fixture())
        self.assertIn('environmentId: body.environment_id', patched)
        self.assertIn('failedEnvironmentCwd: nextEnvironmentCwd', patched)
        self.assertNotIn('pendingReminderAgents', patched)
        self.assertNotIn('pendingDiagnostics', patched)
        self.assertEqual(patched.count('this.loop.flushReminders();'), 1)
        self.assertIn('snapshot.queue.length > 0', patched)
        self.assertIn('TURN_AGENT_BUSY', patched)

    def test_mailbox_move_only_exempts_reminders(self):
        patched = self.full_patch(js_fixture())
        methods = patched[patched.index('hasPendingWork(state,'):patched.index('async rebindWorkDir(')]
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

    def test_format_changes_preserve_capability_and_unmodified_bytes(self):
        prefix = '\ufeff// 项目 📁\r\n'
        suffix = '\r\nconst note = "原样保留";\r\n'
        for mailbox, version in [(True, '2.10.1'), (True, '2.10.0'), (False, '2.9.1')]:
            source = js_fixture(mailbox, local_only=version == '2.10.1')
            changed = (source.replace('if (this.mailbox.hasTrigger)', 'if /*备注*/  (\nthis.mailbox.hasTrigger\n)')
                       .replace('environmentId: planned', 'environmentId /*格式*/ :\n planned')
                       .replace('oldMeta.environmentCwd ===', 'oldMeta.environmentCwd\n ===')
                       .replace('async rebindLocalWorkDir(input)', 'async rebindLocalWorkDir ( input )')
                       .replace('snapshot.queue.length > 0', 'snapshot.queue /*ok*/.length > 0'))
            with self.subTest(version=version):
                self.assertEqual(self.full_patch(prefix + changed + suffix, version),
                                 prefix + self.full_patch(source, version) + suffix)
        guard = engine_store.WORKTREE_BINDINGS[0][1]
        patched = self.full_patch(js_fixture().replace(guard, guard + 'this.afterGuard();'))
        self.assertIn('\nthis.afterGuard();', patched)
        adjacent = self.full_patch(js_fixture().replace(guard, 'this.before()\n' + guard + '\n(this.after)();'))
        self.assertIn('; // FNOS_WORKTREE_ADAPTATION', adjacent)

    def test_optional_logic_changes_preserve_the_whole_original_in_basic_mode(self):
        source = js_fixture()
        for before, after in [
            ('this.mailbox.hasTrigger', 'this.mailbox.otherTrigger'),
            ('this.loop.flushReminders();', ''),
            ('this.loop.state.hasPendingWork', 'false'),
            ('this.actor.state', 'other'),
            ('return !this.held', 'return\n!this.held'),
            ('return !this.held', 'return this.held'),
            ('snapshot.queue.length > 0', 'snapshot.queue.length >= 0'),
            ('a turn or queued message', 'a turn or other message'),
            ('pendingBaseline: relocation.pendingBaseline', 'pendingBaseline: other'),
            ('checkReaderVersion: false', 'checkReaderVersion: true'),
            ('await this.loop.close();', 'this.changed(); await this.loop.close();'),
        ]:
            changed = source.replace(before, after)
            with self.subTest(before=before, after=after):
                self.assertNotEqual(changed, source)
                self.assertEqual(self.prepare(changed), (changed.encode(), None, '2.10.0-o1-node-basic'))
                with self.assertRaisesRegex(ValueError, 'anchor'):
                    self.prepare(changed, suffix='-o1')
        for wrong, version in [(js_fixture(False), '2.10.0'), (source, '2.9.1')]:
            with self.assertRaisesRegex(ValueError, 'anchor'):
                self.prepare(wrong, version, '-o1')

    def test_strings_comments_and_wrong_syntax_context_are_not_anchors(self):
        close = engine_store.MAILBOX_CLOSE
        fake = '\n/*' + close + '*/\nvoid ' + json.dumps(close) + ';'
        source = js_fixture()
        self.assertTrue(self.full_patch(source + fake).endswith(fake))
        changed = source.replace(close, fake)
        self.assertEqual(self.prepare(changed), (changed.encode(), None, '2.10.0-o1-node-basic'))
        wrong = source.replace(engine_store.MAILBOX_REQUESTS, '') + '\nvoid ({' + engine_store.MAILBOX_REQUESTS + '});'
        self.assertEqual(self.prepare(wrong), (wrong.encode(), None, '2.10.0-o1-node-basic'))

    def test_missing_split_reordered_or_duplicate_core_is_rejected_even_in_basic_mode(self):
        source = js_fixture().replace('this.mailbox.hasTrigger', 'other')
        binding, cwd = engine_store.BINDING, engine_store.ENV_CWD
        pair = binding + ', ' + cwd
        for replacement in [binding, cwd, cwd + ', ' + binding, binding + '}); void ({' + cwd,
                            binding + ', extra, ' + cwd, pair + ', ' + cwd, '/*' + pair + '*/other']:
            with self.subTest(replacement=replacement), self.assertRaisesRegex(ValueError, 'anchor'):
                self.prepare(source.replace(pair, replacement))

    def test_ambiguous_optional_rules_never_select_basic_mode(self):
        source = js_fixture()
        duplicate = engine_store.COLD_BINDING.replace('async ', 'async /*second*/ ')
        for bad in [source + '\nclass Other {' + duplicate + '}',
                    source.replace('this.mailbox.hasTrigger', 'other') + '\nclass Other {' + duplicate + '}',
                    source + '\nasync function duplicate() {' + engine_store.MAILBOX_CLOSE + '}',
                    source + '\n//' + engine_store.WORKTREE_MARKER]:
            with self.assertRaisesRegex(ValueError, 'anchor'):
                self.prepare(bad)

    def test_parser_failures_invalid_ranges_and_overlap_never_select_basic_mode(self):
        source = js_fixture()
        with self.assertRaisesRegex(ValueError, 'parser failed'):
            self.prepare(source + '\nclass {')
        with self.assertRaisesRegex(ValueError, 'parser failed'):
            engine_store.prepare_npm_source(b'\xff', '2.10.0', '2.10.0-o1-node', self.node)
        count = 3 + len(engine_store.WORKTREE_MAILBOX_REPLACEMENTS)
        overlapping = [[[1, 2]]] * count
        invalid = [b'bad json', b'{}', b'[]', json.dumps(overlapping[:-1] + [[]]).encode()]
        for pair in [[False, 1], [-1, 1], [1, 1], [1, len(source) + 1], [1, 2]]:
            invalid.append(json.dumps([[pair]] * count).encode())
        for output in invalid:
            with self.subTest(output=output), mock.patch.object(subprocess, 'run', return_value=mock.Mock(
                    returncode=0, stdout=output)), self.assertRaises(ValueError):
                self.prepare(source)
        with mock.patch.object(engine_store, 'syntax_matches', side_effect=ValueError('unrelated')):
            with self.assertRaisesRegex(ValueError, 'unrelated'):
                self.prepare(source)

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

    def test_repeated_installs_are_deterministic_and_reject_already_patched_input(self):
        source = js_fixture(False)
        patched = self.full_patch(source, '2.9.0')
        self.assertEqual(self.full_patch(source, '2.9.0'), patched)
        for _, _, new in engine_store.WORKTREE_REPLACEMENTS:
            self.assertIn(new.lstrip(), patched)
        with self.assertRaisesRegex(ValueError, 'anchor'):
            self.prepare(patched, '2.9.0')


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
        data = js_fixture(False).encode()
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
             mock.patch.object(engine_store, 'run_version', return_value='2.9.0'), \
             mock.patch.object(engine_store, 'download', side_effect=download):
            root = Path(directory)
            for source in ['npmmirror', 'npmjs']:
                with tempfile.TemporaryDirectory(dir=root) as temporary:
                    result = engine_store.install_official('2.9.0-o1-node', root, Path(temporary), source)
                self.assertEqual(result['download_source'], 'npmmirror')
                self.assertEqual(result['runtime'], 'node')
            # The same official archive can be kept unmodified under a separate ID.
            # Simulate an unsupported optional anchor in the installer, not a new digest.
            extra = [('block', 'this.missingOptionalRelocation();', 'void 0;')]
            with mock.patch.object(engine_store, 'WORKTREE_REPLACEMENTS', engine_store.WORKTREE_REPLACEMENTS + extra), \
                 tempfile.TemporaryDirectory(dir=root) as temporary:
                basic = engine_store.install_official('2.9.0-o1-node', root, Path(temporary), 'npmjs')
            self.assertEqual(basic['id'], '2.9.0-o1-node-basic')
            self.assertNotIn('adaptation', basic)
            self.assertEqual(basic['package_integrity'], result['package_integrity'])
            with tarfile.open(fileobj=io.BytesIO(payload)) as package:
                original = package.extractfile('package/dist/main.mjs').read()
            self.assertEqual((root / basic['id'] / 'package/dist/main.mjs').read_bytes(), original)
            self.assertIn(engine_store.WORKTREE_MARKER, (root / result['id'] / 'package/dist/main.mjs').read_text())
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
             mock.patch.object(engine_store, 'baseline_root', side_effect=AssertionError('native uses embedded web')), \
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
